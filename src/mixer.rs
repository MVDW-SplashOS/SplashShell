//! The sound page of the quick settings: which output and microphone to
//! use, and the volume of every app that plays something. From pactl
//! (PipeWire's PulseAudio side).

use crate::system;
use adw::prelude::*;
use gtk::{gio, glib, pango};
use serde_json::Value;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::time::{Duration, Instant};

#[derive(Clone, Debug, PartialEq)]
pub struct Device {
    pub name: String,
    pub description: String,
    pub default: bool,
}

/// An app that plays.
#[derive(Clone, Debug, PartialEq)]
pub struct Stream {
    pub index: u64,
    pub app: String,
    /// the track, the page..
    pub what: String,
    /// names to look for an icon with, the best first
    pub icons: Vec<String>,
    pub level: f64,
    pub muted: bool,
}

fn list(json: &str) -> Vec<Value> {
    serde_json::from_str(json).unwrap_or_default()
}

fn text<'a>(v: &'a Value, key: &str) -> &'a str {
    v[key].as_str().unwrap_or("")
}

fn devices(json: &str, default: &str) -> Vec<Device> {
    list(json)
        .iter()
        // what an output plays is no microphone
        .filter(|d| text(&d["properties"], "device.class") != "monitor" && !text(d, "name").ends_with(".monitor"))
        .map(|d| Device { name: text(d, "name").into(), description: [text(d, "description"), text(d, "name")].into_iter().find(|t| !t.is_empty() && *t != "(null)").unwrap_or("").into(), default: text(d, "name") == default })
        .filter(|d| !d.name.is_empty())
        .collect()
}

fn streams(json: &str) -> Vec<Stream> {
    list(json)
        .iter()
        .filter_map(|s| {
            let p = &s["properties"];
            // short sounds would come and go
            if text(p, "media.role") == "event" {
                return None;
            }
            let what = text(p, "media.name");
            let app = ["application.name", "application.process.binary", "node.name", "media.name"].iter().map(|k| text(p, k)).find(|t| !t.is_empty()).unwrap_or("Unknown");
            let level = s["volume"].as_object().and_then(|v| v.values().next()).and_then(|c| c["value_percent"].as_str()).and_then(|t| t.trim().trim_end_matches('%').parse::<f64>().ok())?;
            Some(Stream {
                index: s["index"].as_u64()?,
                what: if what == app || what == "(null)" { String::new() } else { what.into() },
                app: app.into(),
                icons: ["pipewire.access.portal.app_id", "application.id", "application.icon_name", "application.process.binary"].iter().map(|k| text(p, k)).filter(|t| !t.is_empty()).map(String::from).collect(),
                level: level / 100.0,
                muted: s["mute"].as_bool().unwrap_or(false),
            })
        })
        .collect()
}

/// Is an app listening to the microphone? Level meters are not.
pub fn recording(done: impl FnOnce(bool) + 'static) {
    system::run(&["pactl", "-f", "json", "list", "source-outputs"], move |out| done(is_recording(&out.unwrap_or_default())));
}

fn is_recording(json: &str) -> bool {
    list(json).iter().any(|s| !matches!(text(&s["properties"], "application.id"), "org.PulseAudio.pavucontrol" | "org.gnome.VolumeControl" | crate::soundtrack::COMPUTER_ID) && text(&s["properties"], "media.name") != "Peak detect" && text(&s["properties"], "stream.monitor") != "true")
}

struct Row {
    root: gtk::Box,
    icon: gtk::Image,
    app: gtk::Label,
    what: gtk::Label,
    mute: gtk::Button,
    scale: gtk::Scale,
    muted: Cell<bool>,
    /// moved by the user: what pactl says then is already old
    touched: Cell<Option<Instant>>,
}

pub struct Mixer {
    pub page: gtk::Box,
    pub back: gtk::Button,
    outputs: gtk::ListBox,
    inputs: gtk::ListBox,
    inputs_box: gtk::Box,
    apps: gtk::Box,
    nothing: gtk::Label,
    rows: RefCell<HashMap<u64, Rc<Row>>>,
    shown: RefCell<(Vec<Device>, Vec<Device>)>,
}

impl Mixer {
    pub fn new() -> Rc<Mixer> {
        let back = gtk::Button::builder().icon_name("go-previous-symbolic").tooltip_text("Back").css_classes(["flat", "circular"]).build();
        let head = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        head.append(&back);
        head.append(&gtk::Label::builder().label("Sound").css_classes(["heading"]).build());

        let devices = || gtk::ListBox::builder().css_classes(["boxed-list"]).selection_mode(gtk::SelectionMode::None).build();
        let group = |title: &str, child: &gtk::Widget| {
            let b = gtk::Box::new(gtk::Orientation::Vertical, 6);
            b.append(&gtk::Label::builder().label(title).xalign(0.0).css_classes(["qs-group"]).build());
            b.append(child);
            b
        };
        let (outputs, inputs) = (devices(), devices());
        // room for the knob at the end of a slider
        let apps = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(8).margin_end(8).build();
        let nothing = gtk::Label::builder().label("No app is playing").xalign(0.0).css_classes(["dim-label"]).build();
        apps.append(&nothing);
        let all = gtk::Box::new(gtk::Orientation::Vertical, 14);
        all.append(&group("Output", outputs.upcast_ref()));
        let inputs_box = group("Microphone", inputs.upcast_ref());
        all.append(&inputs_box);
        all.append(&group("Apps", apps.upcast_ref()));
        let scroll = gtk::ScrolledWindow::builder().child(&all).hscrollbar_policy(gtk::PolicyType::Never).propagate_natural_height(true).max_content_height(460).build();
        let page = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(10).css_classes(["quick-settings"]).build();
        page.append(&head);
        page.append(&scroll);
        Rc::new(Mixer { page, back, outputs, inputs, inputs_box, apps, nothing, rows: RefCell::default(), shown: RefCell::default() })
    }

    /// Only of use while the page is open.
    pub fn refresh(self: &Rc<Self>) {
        let m = self.clone();
        system::run(&["pactl", "-f", "json", "list", "sink-inputs"], move |out| m.show_streams(streams(&out.unwrap_or_default())));
        for (kind, get, output) in [("sinks", "get-default-sink", true), ("sources", "get-default-source", false)] {
            let m = self.clone();
            system::run(&["pactl", get], move |default| {
                system::run(&["pactl", "-f", "json", "list", kind], move |out| {
                    m.show_devices(devices(&out.unwrap_or_default(), default.unwrap_or_default().trim()), output);
                });
            });
        }
    }

    fn show_devices(self: &Rc<Self>, devices: Vec<Device>, output: bool) {
        {
            let mut s = self.shown.borrow_mut();
            let old = if output { &mut s.0 } else { &mut s.1 };
            if *old == devices && !devices.is_empty() {
                return;
            }
            old.clone_from(&devices);
        }
        let list = if output { &self.outputs } else { &self.inputs };
        list.remove_all();
        if !output {
            self.inputs_box.set_visible(!devices.is_empty());
        } else if devices.is_empty() {
            list.append(&adw::ActionRow::builder().title("No sound device").build());
        }
        for d in devices {
            let row = adw::ActionRow::builder().title(glib::markup_escape_text(&d.description)).title_lines(1).activatable(true).build();
            if d.default {
                row.add_suffix(&gtk::Image::from_icon_name("object-select-symbolic"));
            }
            let m = self.clone();
            row.connect_activated(move |_| {
                let m = m.clone();
                system::run(&["pactl", if output { "set-default-sink" } else { "set-default-source" }, &d.name], move |_| m.refresh());
            });
            list.append(&row);
        }
    }

    fn show_streams(&self, streams: Vec<Stream>) {
        let mut rows = self.rows.borrow_mut();
        rows.retain(|i, r| {
            let there = streams.iter().any(|s| s.index == *i);
            if !there {
                self.apps.remove(&r.root);
            }
            there
        });
        self.nothing.set_visible(streams.is_empty());
        for s in streams {
            let r = rows.entry(s.index).or_insert_with(|| {
                let r = Row::new(s.index);
                self.apps.append(&r.root);
                r
            });
            r.show(&s);
        }
    }
}

impl Row {
    fn new(index: u64) -> Rc<Row> {
        let label = |classes: &[&str]| gtk::Label::builder().xalign(0.0).ellipsize(pango::EllipsizeMode::End).css_classes(classes).build();
        let (app, what) = (label(&["heading"]), label(&["caption", "dim-label"]));
        what.set_hexpand(true);
        let names = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        names.append(&app);
        names.append(&what);
        let mute = gtk::Button::builder().css_classes(["flat", "circular"]).build();
        let scale = gtk::Scale::with_range(gtk::Orientation::Horizontal, 0.0, 1.0, 0.01);
        scale.set_hexpand(true);
        let line = gtk::Box::builder().spacing(6).css_classes(["slider-row"]).build();
        line.append(&mute);
        line.append(&scale);
        let icon = gtk::Image::builder().pixel_size(20).build();
        names.prepend(&icon);
        let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
        root.append(&names);
        root.append(&line);
        let r = Rc::new(Row { root, icon, app, what, mute, scale, muted: Cell::new(false), touched: Cell::new(None) });
        let weak = Rc::downgrade(&r);
        r.scale.connect_change_value(move |_, _, v| {
            if let Some(r) = weak.upgrade() {
                let v = v.clamp(0.0, 1.0);
                r.touched.set(Some(Instant::now()));
                system::run(&["pactl", "set-sink-input-volume", &index.to_string(), &format!("{}%", (v * 100.0).round())], |_| {});
                if r.muted.get() && v > 0.0 {
                    r.set_muted(index, false);
                }
                r.show_level(v);
            }
            glib::Propagation::Proceed
        });
        let weak = Rc::downgrade(&r);
        r.mute.connect_clicked(move |_| {
            if let Some(r) = weak.upgrade() {
                r.touched.set(Some(Instant::now()));
                r.set_muted(index, !r.muted.get());
                r.show_level(r.scale.value());
            }
        });
        r
    }

    fn set_muted(&self, index: u64, muted: bool) {
        self.muted.set(muted);
        system::run(&["pactl", "set-sink-input-mute", &index.to_string(), if muted { "1" } else { "0" }], |_| {});
    }

    fn show_level(&self, level: f64) {
        self.mute.set_icon_name(system::volume_icon(Some(system::Volume { level, muted: self.muted.get() })));
        self.mute.set_tooltip_text(Some(if self.muted.get() { "Unmute" } else { "Mute" }));
    }

    fn show(&self, s: &Stream) {
        self.app.set_text(&s.app);
        self.what.set_text(&s.what);
        match s.icons.iter().find_map(|i| crate::notify::desktop_entry(i).and_then(|a| gio::prelude::AppInfoExt::icon(&a)).or_else(|| gtk::IconTheme::for_display(&self.icon.display()).has_icon(i).then(|| gio::ThemedIcon::new(i).upcast()))) {
            Some(i) => self.icon.set_from_gicon(&i),
            None => self.icon.set_icon_name(Some("audio-x-generic-symbolic")),
        }
        if self.touched.get().is_some_and(|t| t.elapsed() < Duration::from_millis(800)) {
            return;
        }
        self.muted.set(s.muted);
        self.scale.set_value(s.level);
        self.show_level(s.level);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pactl_json() {
        let d = devices(r#"[{"name":"hdmi","description":"HDMI","properties":{"device.class":"sound"}},{"name":"usb","description":"(null)","properties":{}},{"name":"hdmi.monitor","description":"Monitor of HDMI","properties":{"device.class":"monitor"}}]"#, "usb");
        assert_eq!(d.iter().map(|d| (d.description.as_str(), d.default)).collect::<Vec<_>>(), [("HDMI", false), ("usb", true)]);

        let s = streams(
            r#"[{"index":41,"mute":true,"volume":{"front-left":{"value":32768,"value_percent":"50%","db":"-18 dB"},"front-right":{"value_percent":"50%"}},"properties":{"application.name":"Firefox","media.name":"A song","application.icon_name":"firefox"}},
                {"index":42,"mute":false,"volume":{"mono":{"value_percent":" 120% "}},"properties":{"media.name":"pw-play"}},
                {"index":43,"mute":false,"volume":{"mono":{"value_percent":"100%"}},"properties":{"media.role":"event","media.name":"bell"}}]"#,
        );
        assert_eq!(s.len(), 2);
        assert_eq!((s[0].index, s[0].app.as_str(), s[0].what.as_str(), s[0].level, s[0].muted), (41, "Firefox", "A song", 0.5, true));
        assert_eq!((s[1].app.as_str(), s[1].what.as_str(), s[1].level), ("pw-play", "", 1.2));
        // no PipeWire, or no JSON
        assert!(streams("").is_empty() && devices("Connection failure", "").is_empty());
    }

    #[test]
    fn who_records() {
        assert!(!is_recording("[]"));
        assert!(is_recording(r#"[{"properties":{"application.name":"Meet"}}]"#));
        assert!(!is_recording(r#"[{"properties":{"media.name":"Peak detect"}}]"#));
        assert!(!is_recording(&format!(r#"[{{"properties":{{"application.id":"{}"}}}}]"#, crate::soundtrack::COMPUTER_ID)));
    }
}
