//! A right click on a field to sign in with, in any app: Passwords opens a
//! small menu there (also to copy and paste, when the app has none itself). The splash-windows plugin tells where was clicked, the
//! accessibility bus what is there. Only where that is goes to Passwords, and
//! the site; which logins there are stays with it.

use super::*;
use crate::wayfire::windows::{Watch, RIGHT};

const PASSWORDS: &str = "/usr/bin/splash-passwords";
/// How many things of a page are looked at for the password next to a name.
const NEARBY: usize = 250;
const LEVELS: usize = 10;
/// How long an app may take to describe its window for the first time.
const WAKING: Duration = Duration::from_secs(3);
/// Less high than this is one line, whatever the scale.
const ONE_LINE: i32 = 150;
/// How long after the click a menu of the app itself is waited for.
const MENU: Duration = Duration::from_millis(220);

/// What is asked for at a field, as Passwords calls it.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Asks {
    Password,
    /// a name, with the password in the same form
    Both,
    /// a name alone: the password comes on the next page
    User,
    /// a one-time code
    Code,
}

#[derive(Debug)]
struct Field {
    asks: Asks,
    /// on the monitor
    place: Place,
    /// the address of the page, or nothing
    page: String,
}

/// Which click it is about: one that comes later makes a look pointless.
fn turn(next: bool) -> u64 {
    thread_local!(static TURN: Cell<u64> = const { Cell::new(0) });
    if next {
        TURN.set(TURN.get() + 1);
    }
    TURN.get()
}

pub fn follow() {
    if !std::path::Path::new(PASSWORDS).exists() && std::env::var_os("SPLASH_PASSWORDS_TEST").is_none() {
        return;
    }
    let watch = Watch::new(RIGHT, |event| glib::MainContext::default().invoke(move || heard(event)));
    // for as long as the shell runs
    std::mem::forget(watch);
}

fn heard(event: Value) {
    thread_local!(static BESIDE: Cell<bool> = const { Cell::new(false) });
    if event["event"] == "splash-windows-chosen" {
        // the app's menu took the click on ours
        if BESIDE.take() {
            tell("Choose", None);
        }
        return;
    }
    let now = turn(true);
    BESIDE.set(false);
    if event["event"] != "splash-windows-right" {
        return tell("Withdraw", None);
    }
    let (Some(id), Some(x), Some(y)) = (event["id"].as_u64(), event["x"].as_i64(), event["y"].as_i64()) else { return };
    let Some(h) = NOW.with(|n| n.borrow().clone()) else { return };
    let clicked = Instant::now();
    glib::spawn_future_local(async move {
        // the click gives the window the focus, and the app its field
        glib::timeout_future(Duration::from_millis(60)).await;
        // (a menu of the app may have the focus by now: so not the window in front)
        let Some(info) = wayfire::call("window-rules/view-info", json!({ "id": id })) else { return };
        let Some(f) = read(&info["info"]) else { return };
        let title = info["info"]["title"].as_str().unwrap_or("").to_string();
        let (output, pid) = (f.output.clone(), f.pid);
        if let Some(field) = h.field(f, &title, (x as i32, y as i32)).await.filter(|_| turn(false) == now) {
            let asks = match field.asks {
                Asks::Password => "password",
                Asks::Both => "both",
                Asks::User => "user",
                Asks::Code => "code",
            };
            let mut menu = own_menu(pid);
            while !menu && clicked.elapsed() < MENU {
                glib::timeout_future(Duration::from_millis(30)).await;
                menu = own_menu(pid);
            }
            if turn(false) != now {
                return;
            }
            BESIDE.set(menu);
            let p = field.place;
            tell("Offer", Some((id, output, (p.x, p.y, p.w, p.h), (x as i32, y as i32), menu, field.page, asks).to_variant()));
        }
    });
}

/// Does this app have a menu of its own open? Wayfire does not tell of which
/// window; one line high is a tooltip.
fn own_menu(pid: i64) -> bool {
    let views = wayfire::call("window-rules/list-views", json!({}));
    views.as_ref().and_then(Value::as_array).is_some_and(|all| all.iter().any(|v| v["mapped"] == true && v["role"] == "unmanaged" && v["pid"].as_i64() == Some(pid) && v["geometry"]["height"].as_f64().is_some_and(|h| h > 60.0)))
}

fn tell(method: &'static str, args: Option<glib::Variant>) {
    glib::spawn_future_local(async move {
        let Ok(bus) = gio::bus_get_future(gio::BusType::Session).await else { return };
        // (nothing to take back when it does not run)
        let flags = if args.is_some() { gio::DBusCallFlags::NONE } else { gio::DBusCallFlags::NO_AUTO_START };
        let done = bus.call_future(Some("com.splashos.Passwords"), "/com/splashos/Passwords/Fields", "com.splashos.Passwords.Fields", method, args.as_ref(), None, flags, 10_000).await;
        if let (Err(e), true) = (done, args.is_some()) {
            eprintln!("splash-shell: no logins at a field: {e}");
        }
    });
}

/// How an app counts: how many of its points one of Wayfire's is, and where
/// its corner is. Its own window is as large as the surface with the shadow
/// (GTK 3, Chromium) or without; Chromium does not divide by the screen's scale.
fn counted(f: &Front, (w, h): (i32, i32)) -> (f64, (i32, i32)) {
    let near = |(a, b): (i32, i32), k: f64| (a as f64 * k - w as f64).abs() <= 2.0 * k && (b as f64 * k - h as f64).abs() <= 2.0 * k;
    let (surface, at) = ((f.surface.w, f.surface.h), (f.surface.x, f.surface.y));
    if near(f.size, 1.0) || surface.0 <= 0 {
        return (1.0, (f.x, f.y));
    }
    if near(surface, 1.0) {
        return (1.0, at);
    }
    for (size, corner) in [(surface, at), (f.size, (f.x, f.y))] {
        let k = w as f64 / size.0.max(1) as f64;
        if near(size, k) {
            return (k, corner);
        }
    }
    (1.0, (f.x, f.y))
}

/// Does the name of a field say that it is for who signs in?
fn names_user(attributes: &HashMap<String, String>) -> bool {
    let get = |k: &str| attributes.get(k).map(|v| v.to_lowercase()).unwrap_or_default();
    get("text-input-type") == "email" || ["html-input-name", "id"].iter().any(|k| {
        let v = get(k);
        ["user", "login", "email", "identifier"].iter().any(|w| v.contains(w))
    })
}

/// Is it for a one-time code? Many only say so in the words that people read:
/// Discord's field has no name, and "6-digit authentication code" in it.
fn names_code(attributes: &HashMap<String, String>, label: &str) -> bool {
    let get = |k: &str| attributes.get(k).map(|v| v.to_lowercase()).unwrap_or_default();
    let text = [get("html-input-name"), get("id"), get("placeholder"), get("placeholder-text"), label.to_lowercase()].join(" ");
    let has = |all: &[&str]| all.iter().any(|w| text.contains(w));
    if has(&["one-time", "onetime", "one time", "totp", "2fa", "mfa"]) || text.split(|c: char| !c.is_alphanumeric()).any(|w| w.starts_with("otp")) {
        return true;
    }
    let short = get("maxlength").parse().is_ok_and(|n: u32| (4..=10).contains(&n));
    let secret = has(&["auth", "verif", "secur", "factor", "digit", "cijfer", "ziffer", "chiffre", "login", "log-in", "sign"]);
    has(&["code", "kode", "codice", "código", "codigo"]) && (short || secret) && !has(&["post", "zip", "promo", "coupon", "country", "land", "area", "gift", "cadeau", "discount", "korting", "voucher", "refer", "invit"])
}

impl Handles {
    async fn attributes(&self, t: &Text) -> HashMap<String, String> {
        self.ask(t, ACCESSIBLE, "GetAttributes", None).await.and_then(|v| v.child_value(0).get()).unwrap_or_default()
    }

    async fn name(&self, t: &Text) -> String {
        self.ask(t, PROPERTIES, "Get", Some((ACCESSIBLE, "Name").to_variant())).await.and_then(|v| v.child_value(0).as_variant()?.get()).unwrap_or_default()
    }

    async fn children(&self, t: &Text) -> Vec<Text> {
        let Some(all) = self.ask(t, ACCESSIBLE, "GetChildren", None).await else { return Vec::new() };
        all.child_value(0).iter().filter_map(|c| Text::read(&c)).collect()
    }

    async fn parent(&self, t: &Text) -> Option<Text> {
        Text::read(&self.ask(t, PROPERTIES, "Get", Some((ACCESSIBLE, "Parent").to_variant())).await?.child_value(0).as_variant()?)
    }

    /// The window that was clicked, on the accessibility bus.
    async fn frame(&self, f: &Front, title: &str) -> Option<Text> {
        let root = Text { app: "org.a11y.atspi.Registry".into(), path: "/org/a11y/atspi/accessible/root".into() };
        let mut found = Vec::new();
        for app in self.children(&root).await {
            if !self.is_front(&app, f).await {
                continue;
            }
            for w in self.children(&app).await {
                if !WINDOWS.contains(&self.role(&w).await.unwrap_or(0)) {
                    continue;
                }
                let Some(p) = self.extents(&w).await else { continue };
                let name = self.name(&w).await;
                let fits = counted(f, (p.w, p.h)) != (1.0, (f.x, f.y)) || (p.w - f.size.0).abs() <= 2;
                // (in a Flatpak only the title and the size tell which app it is)
                found.push(((name == title) as u8 * 2 + fits as u8, w));
            }
        }
        found.into_iter().filter(|(n, _)| *n > 0).max_by_key(|(n, _)| *n).map(|(_, w)| w)
    }

    /// What is at this place of the window: as deep as the app itself goes.
    async fn deepest(&self, window: &Text, at: (i32, i32)) -> Option<Text> {
        let mut now = window.clone();
        for _ in 0..12 {
            let next = self.ask(&now, COMPONENT, "GetAccessibleAtPoint", Some((at.0, at.1, WINDOW).to_variant())).await.and_then(|v| Text::read(&v.child_value(0)));
            match next {
                // (another process inside is Surf's page, that has its own)
                Some(n) if n != now && n.app == window.app => now = n,
                _ => break,
            }
        }
        (now != *window).then_some(now)
    }

    async fn field(&self, f: Front, title: &str, at: (i32, i32)) -> Option<Field> {
        let window = self.frame(&f, title).await?;
        let size = self.extents(&window).await?;
        let (k, corner) = counted(&f, (size.w, size.h));
        let inside = |v: i32, c: i32| ((v - c) as f64 * k).round() as i32;
        let point = (inside(at.0, corner.0), inside(at.1, corner.1));
        let root = Text { app: window.app.clone(), path: "/org/a11y/atspi/accessible/root".into() };
        let toolkit = self.ask(&root, PROPERTIES, "Get", Some(("org.a11y.atspi.Application", "ToolkitName").to_variant())).await.and_then(|v| v.child_value(0).as_variant()?.get::<String>());
        // Chromium's window does not tell what is on its page: ask that. It is
        // only there once somebody asked for attributes, and a moment later
        let chromium = toolkit.as_deref() == Some("Chromium");
        if chromium {
            self.ask(&window, ACCESSIBLE, "GetAttributes", None).await;
        }
        // (it is empty at first, and answers with what it found the time before)
        let (mut answers, begun) = (0, Instant::now());
        while answers < 5 && begun.elapsed() < WAKING {
            // (a new one takes its place while it wakes up)
            let from = if chromium { self.page(&window).await? } else { window.clone() };
            if let Some(t) = self.deepest(&from, point).await {
                answers += 1;
                if let Some((t, role)) = self.entry(t).await {
                    let p = self.extents(&t).await?;
                    if (p.x..=p.x + p.w).contains(&point.0) && (p.y..=p.y + p.h).contains(&point.1) {
                        let out = |v: i32| (v as f64 / k).round() as i32;
                        let place = Place { x: corner.0 + out(p.x), y: corner.1 + out(p.y), w: out(p.w), h: out(p.h) };
                        let attributes = self.attributes(&t).await;
                        let asks = if names_code(&attributes, &self.name(&t).await) {
                            Asks::Code
                        } else if role == PASSWORD {
                            Asks::Password
                        } else if role == ENTRY || (role == TEXT_BOX && p.h < ONE_LINE) {
                            self.beside(&t, &attributes).await?
                        } else {
                            return None;
                        };
                        return Some(Field { asks, place, page: self.address(&t).await });
                    }
                }
            }
            glib::timeout_future(Duration::from_millis(60)).await;
        }
        None
    }

    /// The page in a window of Chromium.
    async fn page(&self, window: &Text) -> Option<Text> {
        let begun = Instant::now();
        while begun.elapsed() < WAKING {
            let mut all = std::collections::VecDeque::from([window.clone()]);
            let mut seen = 0;
            while let Some(t) = all.pop_front() {
                seen += 1;
                if self.role(&t).await == Some(PAGE) {
                    return Some(t);
                }
                if seen > NEARBY {
                    return None;
                }
                all.extend(self.children(&t).await);
            }
            glib::timeout_future(Duration::from_millis(80)).await;
        }
        None
    }

    /// The field itself: some toolkits have parts in it.
    async fn entry(&self, mut t: Text) -> Option<(Text, u32)> {
        for _ in 0..4 {
            let role = self.role(&t).await?;
            if [PASSWORD, ENTRY, NUMBER, TEXT_BOX].contains(&role) {
                return Some((t, role));
            }
            t = self.parent(&t).await?;
        }
        None
    }

    /// What a field with a name is for: is there a password near it?
    async fn beside(&self, t: &Text, attributes: &HashMap<String, String>) -> Option<Asks> {
        let (mut from, mut at, mut seen) = (t.clone(), t.clone(), 0);
        for _ in 0..LEVELS {
            if WINDOWS.contains(&self.role(&at).await?) {
                break;
            }
            at = self.parent(&at).await?;
            // (what is under `from` was looked at)
            let mut all: Vec<Text> = self.children(&at).await.into_iter().filter(|c| *c != from).collect();
            while let Some(c) = all.pop() {
                seen += 1;
                if seen > NEARBY {
                    break;
                }
                if self.role(&c).await == Some(PASSWORD) {
                    return Some(Asks::Both);
                }
                all.extend(self.children(&c).await);
            }
            if seen > NEARBY {
                break;
            }
            from = at.clone();
        }
        names_user(attributes).then_some(Asks::User)
    }

    /// Of the page that it is on: with a frame of another site in it, that one.
    async fn address(&self, t: &Text) -> String {
        let mut at = t.clone();
        for _ in 0..80 {
            match self.role(&at).await {
                Some(PAGE) => {
                    // Chromium's name for it, and that of the others
                    let all = self.ask(&at, DOCUMENT, "GetAttributes", None).await.and_then(|v| v.child_value(0).get::<HashMap<String, String>>()).unwrap_or_default();
                    return ["URI", "DocURL"].iter().find_map(|k| all.get(*k).filter(|u| !u.is_empty()).cloned()).unwrap_or_default();
                }
                Some(r) if !WINDOWS.contains(&r) => {}
                _ => break,
            }
            match self.parent(&at).await {
                Some(up) if up != at => at = up,
                _ => break,
            }
        }
        String::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_as_the_app_does() {
        let surface = Place { x: 84, y: 90, w: 1312, h: 762 };
        let f = Front { id: 1, pid: 1, x: 100, y: 100, size: (1280, 720), surface, output: String::new() };
        assert_eq!(counted(&f, (1280, 720)), (1.0, (100, 100)));
        assert_eq!(counted(&f, (1312, 762)), (1.0, (84, 90)));
        assert_eq!(counted(&f, (2624, 1524)), (2.0, (84, 90)));
        assert_eq!(counted(&f, (2560, 1440)), (2.0, (100, 100)));
        // something else: as most do
        assert_eq!(counted(&f, (300, 900)), (1.0, (100, 100)));
    }

    #[test]
    fn fields_for_a_name() {
        let with = |k: &str, v: &str| names_user(&HashMap::from([(k.to_string(), v.to_string())]));
        assert!(with("html-input-name", "email") && with("id", "Login_Field") && with("text-input-type", "email"));
        assert!(!with("html-input-name", "q") && !with("text-input-type", "text"));
    }

    #[test]
    fn fields_for_a_code() {
        let is = |all: &[(&str, &str)], label: &str| names_code(&all.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(), label);
        // Discord's, in English and Dutch
        assert!(is(&[("id", "_r_f_"), ("maxlength", "6"), ("placeholder", "6-digit authentication code")], "Enter Discord Auth Code"));
        assert!(is(&[("id", "_r_f_"), ("placeholder", "6-cijferige authenticatiecode")], ""));
        assert!(is(&[("html-input-name", "otp")], "") && is(&[("id", "app_totp")], "") && is(&[], "Verification code"));
        assert!(!is(&[("maxlength", "6")], "Postcode") && !is(&[("maxlength", "8")], "Promo code") && !is(&[], "Source code"));
        assert!(!is(&[("html-input-name", "email"), ("id", "uid_14")], "Email or Phone Number") && !is(&[("html-input-name", "password")], "Password"));
        assert!(!is(&[("id", "hotpink")], ""));
    }
}
