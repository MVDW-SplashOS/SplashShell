//! The keyboard, mouse and touchpad settings (Settings › Keyboard, Mouse &
//! Touchpad), the size of the pointer (Accessibility) and when the screen goes
//! off (Power) in Wayfire. They are GNOME's own keys, so other tools that know
//! those work too. A key nobody has set leaves what wayfire.ini says;
//! data/10_splashos-input.gschema.override makes the defaults say the same.

use crate::{effects, wayfire};
use gtk::gio;
use gtk::glib::Variant;
use gtk::prelude::*;
use serde_json::{Map, Value};
use std::rc::Rc;

const SOURCES: &str = "org.gnome.desktop.input-sources";
const KEYBOARD: &str = "org.gnome.desktop.peripherals.keyboard";
const MOUSE: &str = "org.gnome.desktop.peripherals.mouse";
const TOUCHPAD: &str = "org.gnome.desktop.peripherals.touchpad";

const INTERFACE: &str = "org.gnome.desktop.interface";
const SESSION: &str = "org.gnome.desktop.session";

const OPTIONS: [&str; 18] = [
    "input/xkb_layout",
    "input/xkb_variant",
    "input/xkb_options",
    "input/kb_repeat_delay",
    "input/kb_repeat_rate",
    "input/left_handed_mode",
    "input/middle_emulation",
    "input/mouse_cursor_speed",
    "input/mouse_accel_profile",
    "input/mouse_natural_scroll",
    "input/touchpad_cursor_speed",
    "input/tap_to_click",
    "input/natural_scroll",
    "input/disable_touchpad_while_typing",
    "input/click_method",
    "input/scroll_method",
    "input/cursor_size",
    "idle/dpms_timeout",
];

/// A keyboard has room for this many layouts at once (XKB groups).
const MAX_LAYOUTS: usize = 4;
const SWITCH: &str = "grp:win_space_toggle";

/// [("xkb", "us+dvorak"), ("xkb", "fr")] → ("us,fr", "dvorak,")
fn layouts(sources: &[(String, String)]) -> Option<(String, String)> {
    let split: Vec<(&str, &str)> = sources.iter().filter(|s| s.0 == "xkb").map(|s| s.1.split_once('+').unwrap_or((&s.1, ""))).take(MAX_LAYOUTS).collect();
    if split.is_empty() {
        return None;
    }
    let join = |part: fn(&(&str, &str)) -> String| split.iter().map(part).collect::<Vec<_>>().join(",");
    Some((join(|l| l.0.to_string()), join(|l| l.1.to_string())))
}

/// Wayfire's options for what the user chose (`get`: None when they did
/// not); `own` has them as wayfire.ini set them.
fn options(own: &Map<String, Value>, get: impl Fn(&str, &str) -> Option<Variant>) -> Map<String, Value> {
    let mut out = own.clone();
    let mut put = |key: &str, value: Option<String>| {
        if let (Some(now), Some(value)) = (out.get_mut(key), value) {
            *now = value.into();
        }
    };
    let flag = |schema, key| get(schema, key)?.get::<bool>();
    let number = |schema, key| get(schema, key)?.get::<u32>();
    let text = |schema, key| get(schema, key)?.get::<String>();
    let speed = |schema| Some(get(schema, "speed")?.get::<f64>()?.clamp(-1.0, 1.0).to_string());

    let chosen = get(SOURCES, "sources").and_then(|v| v.get::<Vec<(String, String)>>()).and_then(|s| layouts(&s));
    let mut xkb = get(SOURCES, "xkb-options").and_then(|v| v.get::<Vec<String>>());
    if chosen.as_ref().is_some_and(|c| c.0.contains(',')) {
        let xkb = xkb.get_or_insert_with(Vec::new);
        if !xkb.iter().any(|o| o.starts_with("grp:")) {
            xkb.push(SWITCH.into());
        }
    }
    let (layout, variant) = chosen.unzip();
    put("input/xkb_layout", layout);
    put("input/xkb_variant", variant);
    put("input/xkb_options", xkb.map(|x| x.join(",")));

    put("input/kb_repeat_delay", number(KEYBOARD, "delay").map(|d| d.clamp(50, 5000).to_string()));
    let rate = number(KEYBOARD, "repeat-interval").map(|i| (1000 / i.max(1)).clamp(1, 200).to_string());
    put("input/kb_repeat_rate", if flag(KEYBOARD, "repeat") == Some(false) { Some("0".into()) } else { rate });

    put("input/left_handed_mode", flag(MOUSE, "left-handed").map(|b| b.to_string()));
    put("input/middle_emulation", flag(MOUSE, "middle-click-emulation").map(|b| b.to_string()));
    put("input/mouse_cursor_speed", speed(MOUSE));
    put("input/mouse_accel_profile", text(MOUSE, "accel-profile"));
    put("input/mouse_natural_scroll", flag(MOUSE, "natural-scroll").map(|b| b.to_string()));

    put("input/touchpad_cursor_speed", speed(TOUCHPAD));
    put("input/tap_to_click", flag(TOUCHPAD, "tap-to-click").map(|b| b.to_string()));
    put("input/natural_scroll", flag(TOUCHPAD, "natural-scroll").map(|b| b.to_string()));
    put("input/disable_touchpad_while_typing", flag(TOUCHPAD, "disable-while-typing").map(|b| b.to_string()));
    put(
        "input/click_method",
        text(TOUCHPAD, "click-method").map(|m| match m.as_str() {
            "fingers" => "clickfinger".into(),
            "areas" => "button-areas".into(),
            _ => m,
        }),
    );
    let (edge, fingers) = (flag(TOUCHPAD, "edge-scrolling-enabled"), flag(TOUCHPAD, "two-finger-scrolling-enabled"));
    put(
        "input/scroll_method",
        match (edge, fingers) {
            (None, None) => None,
            // (GNOME: two fingers when both are on)
            (Some(true), Some(false)) => Some("edge".into()),
            (_, Some(false)) => Some("none".into()),
            _ => Some("two-finger".into()),
        },
    );
    put("input/cursor_size", get(INTERFACE, "cursor-size").and_then(|v| v.get::<i32>()).map(|s| s.clamp(16, 256).to_string()));
    // (-1: never)
    put("idle/dpms_timeout", number(SESSION, "idle-delay").map(|s| if s == 0 { -1 } else { i64::from(s) }.to_string()));
    out
}

/// Applies them now, and when they change.
pub fn follow() {
    let Some(session) = effects::session() else { return };
    let kept = gtk::glib::user_runtime_dir().join("splash-shell-wayfire-input.json");
    let own = effects::own_options(&kept, &session, OPTIONS, effects::ask);
    let Some(source) = gio::SettingsSchemaSource::default() else { return };
    let settings: Rc<Vec<(&str, gio::Settings)>> = Rc::new(
        [SOURCES, KEYBOARD, MOUSE, TOUCHPAD, INTERFACE, SESSION]
            .into_iter()
            .filter_map(|id| Some((id, gio::Settings::new_full(&source.lookup(id, true)?, None::<&gio::SettingsBackend>, None))))
            .collect(),
    );
    let last = std::cell::RefCell::new(Map::new());
    let all = settings.clone();
    let apply = Rc::new(move || {
        let wanted = options(&own, |schema, key| {
            let s = &all.iter().find(|s| s.0 == schema)?.1;
            s.settings_schema().filter(|d| d.has_key(key))?;
            s.user_value(key)
        });
        // only what is new: a changed layout option loads the keyboard again
        let before = last.replace(wanted.clone());
        let new: Map<String, Value> = wanted.into_iter().filter(|(k, v)| before.get(k) != Some(v)).collect();
        if !new.is_empty() {
            wayfire::set_options(Value::Object(new));
        }
    });
    apply();
    for (_, s) in settings.iter() {
        let a = apply.clone();
        s.connect_changed(None, move |_, _| a());
    }
    // followed for as long as the shell runs
    std::mem::forget(settings);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chosen(values: &[(&str, &str, Variant)]) -> Map<String, Value> {
        let own: Map<String, Value> = OPTIONS.iter().map(|o| (o.to_string(), Value::from("ini"))).collect();
        let all = options(&own, |s, k| values.iter().find(|v| (v.0, v.1) == (s, k)).map(|v| v.2.clone()));
        assert_eq!(all.len(), own.len());
        all.into_iter().filter(|(_, v)| v != "ini").collect()
    }

    fn sources(ids: &[(&str, &str)]) -> Variant {
        ids.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect::<Vec<_>>().to_variant()
    }

    #[test]
    fn nothing_chosen() {
        assert!(chosen(&[]).is_empty());
        assert!(chosen(&[(SOURCES, "sources", sources(&[]))]).is_empty());
        assert!(options(&Map::new(), |_, _| Some(true.to_variant())).is_empty(), "only options this Wayfire has");
    }

    #[test]
    fn keyboard() {
        let one = chosen(&[(SOURCES, "sources", sources(&[("xkb", "be")]))]);
        assert_eq!(Value::Object(one), serde_json::json!({ "input/xkb_layout": "be", "input/xkb_variant": "" }));
        let two = chosen(&[
            (SOURCES, "sources", sources(&[("xkb", "us+dvorak"), ("ibus", "anthy"), ("xkb", "fr")])),
            (SOURCES, "xkb-options", vec!["compose:ralt".to_string()].to_variant()),
        ]);
        assert_eq!((&two["input/xkb_layout"], &two["input/xkb_variant"]), (&"us,fr".into(), &"dvorak,".into()));
        assert_eq!(two["input/xkb_options"], "compose:ralt,grp:win_space_toggle");
        let own_switch = chosen(&[(SOURCES, "sources", sources(&[("xkb", "us"), ("xkb", "fr")])), (SOURCES, "xkb-options", vec!["grp:alt_shift_toggle".to_string()].to_variant())]);
        assert_eq!(own_switch["input/xkb_options"], "grp:alt_shift_toggle");
        let many = chosen(&[(SOURCES, "sources", sources(&[("xkb", "us"), ("xkb", "fr"), ("xkb", "de"), ("xkb", "be"), ("xkb", "nl")]))]);
        assert_eq!(many["input/xkb_layout"], "us,fr,de,be");
        assert_eq!(chosen(&[(KEYBOARD, "repeat-interval", 25u32.to_variant()), (KEYBOARD, "delay", 300u32.to_variant())])["input/kb_repeat_rate"], "40");
        assert_eq!(chosen(&[(KEYBOARD, "repeat-interval", 0u32.to_variant())])["input/kb_repeat_rate"], "200");
        assert_eq!(chosen(&[(KEYBOARD, "repeat-interval", 25u32.to_variant()), (KEYBOARD, "repeat", false.to_variant())])["input/kb_repeat_rate"], "0");
    }

    #[test]
    fn screen() {
        let c = chosen(&[(INTERFACE, "cursor-size", 48i32.to_variant()), (SESSION, "idle-delay", 300u32.to_variant())]);
        assert_eq!(Value::Object(c), serde_json::json!({ "input/cursor_size": "48", "idle/dpms_timeout": "300" }));
        assert_eq!(chosen(&[(SESSION, "idle-delay", 0u32.to_variant())])["idle/dpms_timeout"], "-1");
    }

    #[test]
    fn pointers() {
        let c = chosen(&[
            (MOUSE, "speed", 0.25.to_variant()),
            (MOUSE, "accel-profile", "flat".to_variant()),
            (MOUSE, "left-handed", true.to_variant()),
            (TOUCHPAD, "speed", (-3.0).to_variant()),
            (TOUCHPAD, "click-method", "areas".to_variant()),
            (TOUCHPAD, "edge-scrolling-enabled", true.to_variant()),
            (TOUCHPAD, "two-finger-scrolling-enabled", false.to_variant()),
        ]);
        let want = serde_json::json!({ "input/mouse_cursor_speed": "0.25", "input/mouse_accel_profile": "flat", "input/left_handed_mode": "true",
            "input/touchpad_cursor_speed": "-1", "input/click_method": "button-areas", "input/scroll_method": "edge" });
        assert_eq!(Value::Object(c), want);
    }
}
