//! Copying, moving and deleting, in a thread, with progress and a way to
//! stop. Nothing is overwritten unless asked, and an interrupted copy leaves
//! no half file under the real name.

use std::fs;
use std::io::{self, Read};
use std::os::unix::fs::{symlink, FileTypeExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::Mutex;

/// What to do where the name is taken.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Taken {
    Skip,
    /// files are replaced, folders merged
    Replace,
    /// under a new name
    KeepBoth,
}

#[derive(Default)]
pub struct Progress {
    pub stop: AtomicBool,
    pub total: AtomicU64,
    pub done: AtomicU64,
    pub current: Mutex<String>,
}

#[derive(Debug, Default)]
pub struct Report {
    /// what is where now: (from, to)
    pub moved: Vec<(PathBuf, PathBuf)>,
    pub errors: Vec<String>,
    pub stopped: bool,
}

const CHUNK: u64 = 8 << 20;

fn stopped() -> io::Error {
    io::Error::new(io::ErrorKind::Interrupted, "stopped")
}

impl Progress {
    fn check(&self) -> io::Result<()> {
        if self.stop.load(Relaxed) { Err(stopped()) } else { Ok(()) }
    }

    fn name(&self, p: &Path) {
        *self.current.lock().unwrap() = p.file_name().unwrap_or_default().to_string_lossy().into_owned();
    }
}

/// The path or a free one like it: "notes (2).txt".
pub fn free_name(path: &Path) -> PathBuf {
    if path.symlink_metadata().is_err() {
        return path.to_path_buf();
    }
    let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
    let (stem, ext) = split_name(&name, path.is_dir());
    // notes (2) becomes notes (3), not notes (2) (2)
    let (stem, from) = match stem.strip_suffix(')').and_then(|s| s.rsplit_once(" (")).and_then(|(s, n)| Some((s, n.parse::<u32>().ok()?))) {
        Some((s, n)) if !s.is_empty() && n < 1_000_000 => (s, n + 1),
        _ => (stem, 2),
    };
    (from..).map(|n| path.with_file_name(format!("{stem} ({n}){ext}"))).find(|p| p.symlink_metadata().is_err()).expect("a free name")
}

/// "notes.tar.gz" is ("notes", ".tar.gz"); folders have no extension.
pub fn split_name(name: &str, folder: bool) -> (&str, &str) {
    if folder {
        return (name, "");
    }
    let at = name[..].rfind('.').filter(|i| *i > 0).unwrap_or(name.len());
    let at = name[..at].strip_suffix(".tar").map_or(at, str::len);
    if at == 0 { (name, "") } else { name.split_at(at) }
}

/// Is `inner` `outer` or somewhere in it, links resolved?
fn is_inside(inner: &Path, outer: &Path) -> bool {
    match (inner.canonicalize(), outer.canonicalize()) {
        (Ok(i), Ok(o)) => i.starts_with(o),
        _ => false,
    }
}

/// Bytes and files below a path.
pub fn measure(path: &Path, stop: &AtomicBool) -> (u64, u64) {
    let mut sum = (0, 0);
    let mut todo = vec![path.to_path_buf()];
    while let Some(p) = todo.pop() {
        if stop.load(Relaxed) {
            break;
        }
        let Ok(m) = p.symlink_metadata() else { continue };
        if m.is_dir() {
            todo.extend(fs::read_dir(&p).into_iter().flatten().flatten().map(|e| e.path()));
        } else {
            sum.0 += m.len();
            sum.1 += 1;
        }
    }
    sum
}

/// Copy or move `sources` into the folder `to`.
pub fn transfer(sources: &[PathBuf], to: &Path, moving: bool, taken: Taken, p: &Progress) -> Report {
    let mut r = Report::default();
    let total = sources.iter().map(|s| measure(s, &p.stop).0).sum();
    p.total.store(total, Relaxed);
    for s in sources {
        let Some(name) = s.file_name() else { continue };
        p.name(s);
        let mut target = to.join(name);
        let same = s.parent().is_some_and(|d| d.canonicalize().ok() == to.canonicalize().ok() && to.exists());
        if same && moving {
            continue;
        }
        if s.symlink_metadata().is_ok_and(|m| m.is_dir()) && is_inside(to, s) {
            r.errors.push(format!("“{}” cannot go into itself", name.to_string_lossy()));
            continue;
        }
        if target.symlink_metadata().is_ok() {
            match taken {
                _ if same => target = free_name(&target),
                Taken::Skip => continue,
                Taken::KeepBoth => target = free_name(&target),
                Taken::Replace => {}
            }
        }
        match put(s, &target, moving, p, &mut r.errors) {
            Ok(()) => r.moved.push((s.clone(), target)),
            Err(_) if p.stop.load(Relaxed) => {
                r.stopped = true;
                break;
            }
            Err(e) => r.errors.push(format!("“{}”: {}", name.to_string_lossy(), explain(&e))),
        }
    }
    r
}

/// The outcome is `Err` when something stayed behind: the source must then
/// stay too.
fn put(from: &Path, to: &Path, moving: bool, p: &Progress, errors: &mut Vec<String>) -> io::Result<()> {
    p.check()?;
    let m = from.symlink_metadata()?;
    let there = to.symlink_metadata().ok();
    if let Some(t) = &there {
        if t.is_dir() != m.is_dir() {
            return Err(io::Error::other(if t.is_dir() { "there is a folder with this name" } else { "there is a file with this name" }));
        }
        // two names of one file: replacing would leave neither
        if !m.is_dir() && (t.dev(), t.ino()) == (m.dev(), m.ino()) {
            return Err(io::Error::other("they are the same file"));
        }
    }
    // on the same filesystem a move is a new name
    if moving && (there.is_none() || !m.is_dir()) {
        match fs::rename(from, to) {
            Ok(()) => {
                p.done.fetch_add(if m.is_dir() { measure(to, &p.stop).0 } else { m.len() }, Relaxed);
                return Ok(());
            }
            Err(e) if e.raw_os_error() == Some(libc::EXDEV) => {}
            Err(e) => return Err(e),
        }
    }
    let kind = m.file_type();
    if kind.is_dir() {
        if there.is_none() {
            fs::create_dir(to)?;
            splash_folder::copy(from, to);
        }
        let mut whole = true;
        let mut entries: Vec<PathBuf> = fs::read_dir(from)?.collect::<io::Result<Vec<_>>>()?.into_iter().map(|e| e.path()).collect();
        entries.sort();
        for e in entries {
            let Some(name) = e.file_name() else { continue };
            match put(&e, &to.join(name), moving, p, errors) {
                Ok(()) => {}
                Err(x) if p.stop.load(Relaxed) => return Err(x),
                Err(x) => {
                    whole = false;
                    errors.push(format!("“{}”: {}", name.to_string_lossy(), explain(&x)));
                }
            }
        }
        if there.is_none() {
            // last: a folder without w could not be filled
            fs::set_permissions(to, m.permissions())?;
            if let Ok(t) = m.modified() {
                let _ = fs::File::open(to).and_then(|f| f.set_modified(t));
            }
        }
        if moving {
            // only when empty: what failed is still in it
            if whole { fs::remove_dir(from)? } else { return Err(io::Error::other("not everything could be moved")) }
        }
        return Ok(());
    }
    p.name(from);
    let part = to.with_file_name(format!(".{}.{}.part", to.file_name().unwrap_or_default().to_string_lossy().chars().take(60).collect::<String>(), std::process::id()));
    let copied = if kind.is_symlink() {
        symlink(fs::read_link(from)?, &part)
    } else if kind.is_file() {
        copy_file(from, &part, &m, p)
    } else if kind.is_fifo() || kind.is_socket() || kind.is_block_device() || kind.is_char_device() {
        Err(io::Error::other("it is not a regular file"))
    } else {
        Err(io::Error::other("it is of an unknown kind"))
    };
    if let Err(e) = copied.and_then(|_| fs::rename(&part, to)) {
        let _ = fs::remove_file(&part);
        return Err(e);
    }
    if moving {
        fs::remove_file(from)?;
    }
    Ok(())
}

fn copy_file(from: &Path, to: &Path, m: &fs::Metadata, p: &Progress) -> io::Result<()> {
    // a pipe in the place of the file must not hang us
    let mut input = fs::OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK).open(from)?;
    // nobody reads it before its permissions are right
    let mut output = fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(to)?;
    loop {
        p.check()?;
        // io::copy lets the filesystem share the blocks when it can
        let n = io::copy(&mut (&mut input).take(CHUNK), &mut output)?;
        p.done.fetch_add(n, Relaxed);
        if n == 0 {
            break;
        }
    }
    output.set_permissions(m.permissions())?;
    if let Ok(t) = m.modified() {
        let _ = output.set_modified(t);
    }
    // a full disk or a lost stick shows here
    output.sync_data()
}

/// Gone for good. Links are removed, never what they point to.
pub fn delete(paths: &[PathBuf], p: &Progress) -> Report {
    let mut r = Report::default();
    p.total.store(paths.len() as u64, Relaxed);
    for path in paths {
        if p.stop.load(Relaxed) {
            r.stopped = true;
            break;
        }
        p.name(path);
        let result = match path.symlink_metadata() {
            Ok(m) if m.is_dir() => fs::remove_dir_all(path),
            Ok(_) => fs::remove_file(path),
            Err(e) => Err(e),
        };
        match result {
            Ok(()) => r.moved.push((path.clone(), PathBuf::new())),
            Err(e) => r.errors.push(format!("“{}”: {}", path.file_name().unwrap_or_default().to_string_lossy(), explain(&e))),
        }
        p.done.fetch_add(1, Relaxed);
    }
    r
}

pub fn explain(e: &io::Error) -> String {
    match e.kind() {
        io::ErrorKind::PermissionDenied => "you do not have permission".into(),
        io::ErrorKind::NotFound => "it is not there any more".into(),
        io::ErrorKind::AlreadyExists => "there is something with this name already".into(),
        _ => match e.raw_os_error() {
            Some(libc::ENOSPC) => "the disk is full".into(),
            Some(libc::EROFS) => "this place is read-only".into(),
            Some(libc::EFBIG) => "it is too large for this disk".into(),
            Some(libc::ENAMETOOLONG) => "the name is too long".into(),
            _ => e.to_string(),
        },
    }
}

/// Why a name cannot be used; `None`: it can.
pub fn bad_name(name: &str, dir: &Path, old: Option<&str>) -> Option<&'static str> {
    match name {
        _ if Some(name) == old => None,
        "" => Some(""),
        "." | ".." => Some("This name has a special meaning"),
        n if n.contains('/') => Some("A name cannot contain “/”"),
        n if n.len() > 255 => Some("The name is too long"),
        n if dir.join(n).symlink_metadata().is_ok() => Some("There is something with this name already"),
        _ => None,
    }
}

/// Rename without ever replacing something.
pub fn rename(from: &Path, to: &Path) -> io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let c = |p: &Path| std::ffi::CString::new(p.as_os_str().as_bytes()).map_err(io::Error::other);
    let (a, b) = (c(from)?, c(to)?);
    // SAFETY: two C strings that outlive the call
    if unsafe { libc::renameat2(libc::AT_FDCWD, a.as_ptr(), libc::AT_FDCWD, b.as_ptr(), libc::RENAME_NOREPLACE) } == 0 {
        return Ok(());
    }
    let e = io::Error::last_os_error();
    // some filesystems do not know the flag
    if e.raw_os_error() == Some(libc::EINVAL) && to.symlink_metadata().is_err() {
        return fs::rename(from, to);
    }
    Err(e)
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    pub fn temp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("splash-files-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn write(p: &Path, text: &str) {
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, text).unwrap();
    }

    fn read(p: &Path) -> String {
        fs::read_to_string(p).unwrap_or_else(|e| format!("<{e}>"))
    }

    /// Everything below a folder, by name.
    fn list(d: &Path) -> Vec<String> {
        let mut out = Vec::new();
        let mut todo = vec![d.to_path_buf()];
        while let Some(p) = todo.pop() {
            for e in fs::read_dir(p).unwrap().flatten() {
                out.push(e.path().strip_prefix(d).unwrap().display().to_string());
                if e.file_type().unwrap().is_dir() {
                    todo.push(e.path());
                }
            }
        }
        out.sort();
        out
    }

    fn go(s: &[PathBuf], to: &Path, moving: bool, taken: Taken) -> Report {
        transfer(s, to, moving, taken, &Progress::default())
    }

    #[test]
    fn copies_a_tree_as_it_is() {
        let d = temp("copy");
        write(&d.join("a/x.txt"), "x");
        write(&d.join("a/sub/y.sh"), "y");
        fs::set_permissions(d.join("a/sub/y.sh"), fs::Permissions::from_mode(0o750)).unwrap();
        symlink("/nowhere/at/all", d.join("a/broken")).unwrap();
        symlink("x.txt", d.join("a/link")).unwrap();
        fs::create_dir(d.join("to")).unwrap();
        let p = Progress::default();
        let r = transfer(&[d.join("a")], &d.join("to"), false, Taken::Skip, &p);
        assert!(r.errors.is_empty() && !r.stopped);
        assert_eq!(list(&d.join("to/a")), list(&d.join("a")));
        assert_eq!(fs::read_link(d.join("to/a/link")).unwrap(), Path::new("x.txt"));
        let m = |p: &str| d.join(p).metadata().unwrap();
        assert_eq!(m("to/a/sub/y.sh").mode() & 0o777, 0o750);
        assert_eq!(m("to/a/x.txt").modified().unwrap(), m("a/x.txt").modified().unwrap());
        assert_eq!(p.done.load(Relaxed) + 15 + 5, p.total.load(Relaxed), "all but the two links");
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn taken_names() {
        let d = temp("taken");
        write(&d.join("f.txt"), "new");
        write(&d.join("to/f.txt"), "old");
        let to = d.join("to");
        assert!(go(&[d.join("f.txt")], &to, false, Taken::Skip).moved.is_empty());
        assert_eq!(read(&to.join("f.txt")), "old");
        go(&[d.join("f.txt")], &to, false, Taken::KeepBoth);
        go(&[d.join("f.txt")], &to, false, Taken::KeepBoth);
        assert_eq!(list(&to), ["f (2).txt", "f (3).txt", "f.txt"]);
        go(&[d.join("f.txt")], &to, false, Taken::Replace);
        assert_eq!(read(&to.join("f.txt")), "new");
        // into its own folder: a second one, whatever the answer
        go(&[d.join("f.txt")], &d, false, Taken::Replace);
        assert_eq!(read(&d.join("f (2).txt")), "new");
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn folders_merge() {
        let d = temp("merge");
        write(&d.join("a/1"), "new");
        write(&d.join("a/2"), "2");
        write(&d.join("to/a/1"), "old");
        write(&d.join("to/a/3"), "3");
        let r = go(&[d.join("a")], &d.join("to"), true, Taken::Replace);
        assert!(r.errors.is_empty(), "{:?}", r.errors);
        assert_eq!(list(&d.join("to/a")), ["1", "2", "3"]);
        assert_eq!(read(&d.join("to/a/1")), "new");
        assert!(!d.join("a").exists());
        // a file never takes the place of a folder
        write(&d.join("b"), "file");
        fs::create_dir(d.join("to/b")).unwrap();
        assert_eq!(go(&[d.join("b")], &d.join("to"), true, Taken::Replace).errors.len(), 1);
        assert!(d.join("b").is_file() && d.join("to/b").is_dir());
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn never_into_itself() {
        let d = temp("itself");
        write(&d.join("a/sub/x"), "x");
        for moving in [false, true] {
            assert_eq!(go(&[d.join("a")], &d.join("a/sub"), moving, Taken::Replace).errors.len(), 1);
            assert_eq!(go(&[d.join("a")], &d.join("a"), moving, Taken::Replace).errors.len(), 1);
        }
        // the same through a link
        symlink(d.join("a"), d.join("way")).unwrap();
        assert_eq!(go(&[d.join("a")], &d.join("way/sub"), true, Taken::Replace).errors.len(), 1);
        // moving to where it is does nothing; a hard link is not replaced by itself
        assert!(go(&[d.join("a")], &d, true, Taken::Replace).moved.is_empty());
        fs::create_dir(d.join("to")).unwrap();
        fs::hard_link(d.join("a/sub/x"), d.join("to/x")).unwrap();
        assert_eq!(go(&[d.join("a/sub/x")], &d.join("to"), true, Taken::Replace).errors.len(), 1);
        assert_eq!(read(&d.join("a/sub/x")), "x");
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn across_filesystems() {
        // /dev/shm is another filesystem than the temporary folder, or the
        // test shows little
        let (d, e) = (temp("here"), Path::new("/dev/shm").join(format!("splash-files-{}", std::process::id())));
        fs::create_dir_all(&e).unwrap();
        write(&d.join("a/x"), &"x".repeat(100_000));
        symlink("x", d.join("a/l")).unwrap();
        let r = go(&[d.join("a")], &e, true, Taken::Skip);
        assert!(r.errors.is_empty(), "{:?}", r.errors);
        assert_eq!(list(&e), ["a", "a/l", "a/x"]);
        assert!(!d.join("a").exists());
        fs::remove_dir_all(d).unwrap();
        fs::remove_dir_all(e).unwrap();
    }

    #[test]
    fn a_source_stays_when_a_part_fails() {
        let d = temp("part");
        let e = Path::new("/dev/shm").join(format!("splash-files-part-{}", std::process::id()));
        fs::create_dir_all(&e).unwrap();
        write(&d.join("a/good"), "g");
        // a socket cannot be copied
        let _s = std::os::unix::net::UnixListener::bind(d.join("a/socket")).unwrap();
        let r = go(&[d.join("a")], &e, true, Taken::Skip);
        if d.metadata().unwrap().dev() != e.metadata().unwrap().dev() {
            assert!(!r.errors.is_empty() && r.moved.is_empty());
            assert!(d.join("a/socket").symlink_metadata().is_ok());
            assert_eq!(list(&e), ["a", "a/good"]);
        }
        fs::remove_dir_all(d).unwrap();
        fs::remove_dir_all(e).unwrap();
    }

    #[test]
    fn stopping_leaves_no_half_file() {
        let d = temp("stop");
        write(&d.join("f"), "data");
        fs::create_dir(d.join("to")).unwrap();
        let p = Progress::default();
        p.stop.store(true, Relaxed);
        let r = transfer(&[d.join("f")], &d.join("to"), true, Taken::Skip, &p);
        assert!(r.stopped && r.moved.is_empty());
        assert!(list(&d.join("to")).is_empty());
        assert_eq!(read(&d.join("f")), "data");
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn deleting_stops_at_links() {
        let d = temp("delete");
        write(&d.join("keep/x"), "x");
        fs::create_dir(d.join("a")).unwrap();
        symlink(d.join("keep"), d.join("a/link")).unwrap();
        symlink(d.join("keep"), d.join("link")).unwrap();
        let r = delete(&[d.join("a"), d.join("link"), d.join("gone")], &Progress::default());
        assert_eq!((r.moved.len(), r.errors.len()), (2, 1));
        assert_eq!(list(&d), ["keep", "keep/x"]);
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn names() {
        assert_eq!(split_name("a.tar.gz", false), ("a", ".tar.gz"));
        assert_eq!(split_name(".bashrc", false), (".bashrc", ""));
        assert_eq!(split_name("v1.2", true), ("v1.2", ""));
        assert_eq!(split_name("foto.jpg", false), ("foto", ".jpg"));
        let d = temp("names");
        write(&d.join("n (2).txt"), "");
        assert_eq!(free_name(&d.join("n (2).txt")), d.join("n (3).txt"));
        assert_eq!(free_name(&d.join("new")), d.join("new"));
        assert!(bad_name("a/b", &d, None).is_some() && bad_name("..", &d, None).is_some() && bad_name("ok", &d, None).is_none());
        assert!(bad_name("n (2).txt", &d, None).is_some() && bad_name("n (2).txt", &d, Some("n (2).txt")).is_none());
        // renaming does not replace
        write(&d.join("o"), "o");
        assert!(rename(&d.join("o"), &d.join("n (2).txt")).is_err());
        rename(&d.join("o"), &d.join("p")).unwrap();
        assert_eq!(read(&d.join("p")), "o");
        fs::remove_dir_all(d).unwrap();
    }
}
