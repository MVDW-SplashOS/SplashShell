//! The sound of a recording: what the computer plays, the microphone, or
//! both in one. parecord listens (PipeWire); a thread puts it together and
//! gives it to ffmpeg by the clock, which the pictures go by too. What has
//! nothing to say is silence, so the film never waits for a sound card.

use std::collections::VecDeque;
use std::io::{Read, Write};
use std::os::fd::OwnedFd;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

pub const RATE: usize = 48_000;
const CHANNELS: usize = 2;
/// What is written was heard this long ago: until then it can come in.
const LATE: Duration = Duration::from_millis(80);
/// That, less the time it takes to get here.
const TARGET: usize = samples(Duration::from_millis(50));
/// More than this too much is left out, or it would lag behind the pictures.
const SLACK: usize = samples(Duration::from_millis(100));
/// Silence that is there at once: ffmpeg wants some sound to begin.
const LEAD: Duration = Duration::from_millis(50);
/// Sound cards wake up in this time.
const WAKE: Duration = Duration::from_millis(600);
/// The computer's own sound is not somebody listening in (mixer.rs).
pub const COMPUTER_ID: &str = "org.splashos.Shell.ComputerSound";

const fn samples(d: Duration) -> usize {
    (d.as_millis() as usize * RATE / 1000) * CHANNELS
}

/// Which sound is recorded.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Sound {
    /// what the computer plays
    pub computer: bool,
    pub microphone: bool,
}

impl Sound {
    pub fn any(self) -> bool {
        self.computer || self.microphone
    }
}

/// What came in and was not used yet.
#[derive(Default)]
struct Heard {
    samples: VecDeque<f32>,
    /// there is enough to go on without a gap
    ready: bool,
    ever: bool,
}

impl Heard {
    fn put(&mut self, new: impl Iterator<Item = f32>) {
        self.samples.extend(new);
        self.ever |= !self.samples.is_empty();
        // nobody takes it: ffmpeg has stopped, or is far behind
        let most = 10 * RATE * CHANNELS;
        if self.samples.len() > most {
            self.samples.drain(..self.samples.len() - most);
        }
    }

    /// Adds the next part to `to`.
    fn take(&mut self, to: &mut [f32]) {
        if !self.ready {
            if self.samples.len() < TARGET.max(to.len()) {
                return;
            }
            self.ready = true;
            self.keep(TARGET + to.len());
        }
        self.ready = self.samples.len() >= to.len();
        let n = to.len().min(self.samples.len());
        for (t, s) in to.iter_mut().zip(self.samples.drain(..n)) {
            *t += s;
        }
        if self.samples.len() > TARGET + SLACK {
            self.keep(TARGET);
        }
    }

    /// Only the last `n`.
    fn keep(&mut self, n: usize) {
        self.samples.drain(..self.samples.len().saturating_sub(n));
    }
}

/// parecord, for as long as this is there.
struct Ear {
    name: &'static str,
    child: Child,
    heard: Arc<Mutex<Heard>>,
}

impl Ear {
    fn new(name: &'static str, device: &str, more: &[&str]) -> std::io::Result<Ear> {
        let mut child = Command::new("parecord")
            .args(["--raw", "--format=float32le", "--rate=48000", "--channels=2", "--latency-msec=20", "--client-name=Screen Recorder", "--stream-name=Screen Recorder"])
            .arg(format!("--device={device}"))
            .args(more)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let mut from = child.stdout.take().expect("piped");
        let heard = Arc::new(Mutex::new(Heard::default()));
        let to = heard.clone();
        // ends with parecord
        std::thread::spawn(move || {
            let mut buffer = vec![0; 16 * 1024];
            let mut rest = 0;
            while let Ok(n @ 1..) = from.read(&mut buffer[rest..]) {
                let all = rest + n;
                let whole = all - all % (4 * CHANNELS);
                let new = buffer[..whole].chunks_exact(4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]));
                to.lock().unwrap().put(new);
                buffer.copy_within(whole..all, 0);
                rest = all - whole;
            }
        });
        Ok(Ear { name, child, heard })
    }

    fn ever(&self) -> bool {
        self.heard.lock().unwrap().ever
    }
}

impl Drop for Ear {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Without a microphone, PulseAudio takes what the computer plays for one.
fn has_microphone() -> bool {
    let out = Command::new("pactl").arg("get-default-source").output();
    out.is_ok_and(|o| {
        let name = String::from_utf8_lossy(&o.stdout).trim().to_string();
        o.status.success() && !name.is_empty() && !name.ends_with(".monitor") && name != "@DEFAULT_SOURCE@"
    })
}

/// Everything that is listened to.
pub struct Ears {
    ears: Vec<Ear>,
    deaf: Vec<&'static str>,
}

impl Ears {
    /// Returns when they hear something, silence too, or do not get to.
    pub fn open(sound: Sound) -> Ears {
        let mut all = Ears { ears: Vec::new(), deaf: Vec::new() };
        let computer = format!("--property=application.id={COMPUTER_ID}");
        let wanted = [
            (sound.computer, "the computer", "@DEFAULT_MONITOR@", vec![computer.as_str()]),
            (sound.microphone, "the microphone", "@DEFAULT_SOURCE@", vec![]),
        ];
        for (_, name, device, more) in wanted.into_iter().filter(|w| w.0) {
            if device == "@DEFAULT_SOURCE@" && !has_microphone() {
                all.deaf.push(name);
                continue;
            }
            match Ear::new(name, device, &more) {
                Ok(e) => all.ears.push(e),
                Err(e) => {
                    eprintln!("splash-shell: parecord: {e}");
                    all.deaf.push(name);
                }
            }
        }
        let start = Instant::now();
        while start.elapsed() < WAKE && !all.ears.iter().all(Ear::ever) {
            std::thread::sleep(Duration::from_millis(5));
        }
        all
    }
}

/// Between the first and the last picture.
#[derive(Clone, Default)]
struct Span {
    from: Arc<OnceLock<Instant>>,
    to: Arc<OnceLock<Instant>>,
}

/// Writes the sound to ffmpeg.
pub struct Track {
    span: Span,
    thread: JoinHandle<Vec<&'static str>>,
}

impl Track {
    pub fn start(ears: Ears, to: OwnedFd) -> Track {
        let span = Span::default();
        let s = span.clone();
        Track { span, thread: std::thread::spawn(move || write(ears, to.into(), &s)) }
    }

    /// The first picture is in the film now.
    pub fn begin(&self) {
        let _ = self.span.from.set(Instant::now());
    }

    /// The last one is; tells what gave no sound at all.
    pub fn end(self) -> Vec<&'static str> {
        let now = Instant::now();
        let _ = self.span.from.set(now);
        let _ = self.span.to.set(now);
        self.thread.join().unwrap_or_default()
    }
}

fn write(ears: Ears, mut to: std::fs::File, span: &Span) -> Vec<&'static str> {
    let Ears { ears, mut deaf } = ears;
    let mut part: Vec<f32> = vec![0.0; samples(LEAD)];
    let mut written = 0;
    let mut bytes = Vec::new();
    loop {
        bytes.clear();
        bytes.extend(part.iter().flat_map(|s| s.clamp(-1.0, 1.0).to_le_bytes()));
        if !bytes.is_empty() && to.write_all(&bytes).is_err() {
            // ffmpeg is gone; the pictures notice it too
            break;
        }
        written += part.len();
        std::thread::sleep(Duration::from_millis(10));
        part.clear();
        let Some(from) = span.from.get() else { continue };
        let until = Instant::now().checked_sub(LATE).unwrap_or(*from);
        let end = span.to.get().copied();
        let due = samples_in(end.map_or(until, |e| e.min(until)).saturating_duration_since(*from));
        part.resize(due.saturating_sub(written), 0.0);
        for e in &ears {
            e.heard.lock().unwrap().take(&mut part);
        }
        if part.is_empty() && end.is_some_and(|e| e <= until) {
            break;
        }
    }
    deaf.extend(ears.iter().filter(|e| !e.ever()).map(|e| e.name));
    deaf
}

fn samples_in(d: Duration) -> usize {
    (d.as_secs_f64() * RATE as f64) as usize * CHANNELS
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gaps_are_silence() {
        let mut h = Heard::default();
        let mut out = vec![0.0; 960];
        // not enough to go on yet
        h.put(std::iter::repeat_n(0.5, TARGET - 2));
        h.take(&mut out);
        assert!(!h.ready && out.iter().all(|s| *s == 0.0));
        h.put(std::iter::repeat_n(0.5, 962));
        h.take(&mut out);
        assert!(h.ready && out.iter().all(|s| *s == 0.5) && h.samples.len() == TARGET);
        // two are added up
        h.take(&mut out);
        assert!(out.iter().all(|s| *s == 1.0));
        // it stops: the rest, then silence until there is enough again
        let mut long = vec![0.0; TARGET];
        h.take(&mut long);
        assert_eq!((long[0], long[TARGET - 1], h.ready), (0.5, 0.0, false));
        h.put([0.5; 4].into_iter());
        let mut out = vec![0.0; 2];
        h.take(&mut out);
        assert_eq!(out, [0.0, 0.0]);
    }

    #[test]
    fn it_does_not_lag() {
        let mut h = Heard::default();
        // it was listening before the film began: only the last of it
        h.put((0..RATE).map(|i| i as f32));
        let mut out = vec![0.0; 100];
        h.take(&mut out);
        assert_eq!((out[0], h.samples.len()), ((RATE - TARGET - 100) as f32, TARGET));
        h.put(std::iter::repeat_n(0.0, SLACK + 101));
        h.take(&mut out);
        assert_eq!(h.samples.len(), TARGET);
        // and it is not kept for ever
        h.put(std::iter::repeat_n(0.0, 30 * RATE));
        assert_eq!(h.samples.len(), 10 * RATE * CHANNELS);
    }

    #[test]
    fn a_track_is_as_long_as_the_film() {
        let (read, write) = rustix::pipe::pipe().unwrap();
        let track = Track::start(Ears { ears: Vec::new(), deaf: vec!["the microphone"] }, write);
        let all = std::thread::spawn(move || {
            let mut v = Vec::new();
            std::fs::File::from(read).read_to_end(&mut v).unwrap();
            v.len()
        });
        std::thread::sleep(Duration::from_millis(30));
        track.begin();
        let start = Instant::now();
        std::thread::sleep(Duration::from_millis(300));
        let long = start.elapsed().as_secs_f64();
        assert_eq!(track.end(), ["the microphone"]);
        let seconds = all.join().unwrap() as f64 / (4 * CHANNELS * RATE) as f64;
        assert!((seconds - long).abs() < 0.03, "{seconds} for {long}");
    }
}
