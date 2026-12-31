//! One scroll viewport. The sidebar, page layout and scroll observer share these offsets.
use super::*;
use crate::apps::App;
use rune::{Drag, Key, KeyEvent, Phase};
use settings::{Close, Shortcut};
const SCROLL: &str = "settings-scroll";
const SECTIONS: [(&str, f32); 7] = [
    ("Capture", 0.),
    ("Replay", 1333.),
    ("Audio", 1713.),
    ("Keys", 2289.),
    ("Games", 2521.),
    ("Storage", 2705.),
    ("App", 3037.),
];
const TOP: f32 = 43.;
const TRACK: f32 = 920.;
const QUALITY: [(&str, i32); 4] = [
    ("Low", 7465),
    ("Medium", 13686),
    ("High", 22395),
    ("Ultra", 37325),
];
#[derive(Default)]
pub(super) struct State {
    /// The open app picker, if any.
    pub apps: Option<Vec<App>>,
    pub active: usize,
    pub edit: Option<Edit>,
    key_error: Option<&'static str>,
    space: Option<(u64, u64)>,
    microphone: String,
    startup: bool,
    request: u64,
    offset: f32,
    goal: f32,
}
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Edit {
    Height,
    Fps,
    Key(usize),
}
impl Model {
    pub(super) fn resume_settings(&mut self, tx: &mut Tx) {
        self.prefs.goal = self.prefs.offset;
        tx.scroll_to_y(SCROLL, self.prefs.offset);
        self.inspect_preferences();
    }
    pub fn window_opened(&mut self) {
        if self.page == 2 {
            self.prefs.active = 0;
            self.prefs.goal = 0.;
            self.prefs.offset = 0.;
            self.scroll_thumb.set([0., 0.]);
            self.prefs.edit = None;
            self.inspect_preferences();
        }
    }
    pub(super) fn inspect_preferences(&mut self) {
        let Some(handle) = self.handle.clone() else {
            return;
        };
        self.prefs.request += 1;
        let id = self.prefs.request;
        let dir = self.applied.directory();
        std::thread::spawn(move || {
            let space = windows::space(&dir);
            let name = windows::microphone();
            let startup = crate::startup::enabled().unwrap_or_default();
            handle.update(move |m, _| {
                if m.prefs.request == id {
                    m.prefs.space = space;
                    m.prefs.microphone = name;
                    m.prefs.startup = startup;
                }
            });
        });
    }
}
fn block(x: f32, y: f32, w: f32, h: f32, r: f32, color: &str) -> El {
    el().size(w, h).absolute(x, y).radius(r).fill(c(color))
}
fn label(t: &str, x: f32, y: f32) -> El {
    txt(t, 14., GREY).absolute(x, y)
}
pub(super) fn flag(on: bool) -> El {
    el().size(36., 20.)
        .radius(10.)
        .fill(c(if on { WHITE } else { "#383838" }))
        .child(block(
            if on { 18. } else { 2. },
            2.,
            16.,
            16.,
            8.,
            if on { "#030303" } else { GREY },
        ))
}
fn option(name: &str, on: bool, f: impl Fn(&mut Model) + 'static) -> El {
    press(name, name, move |s, _| f(s))
        .role("switch")
        .checked(on)
        .gap(16.)
        .h(44.)
        .child(flag(on))
        .child(txt(name, 18., WHITE))
}
fn choice(name: &str, selected: bool, f: impl Fn(&mut Model) + 'static) -> El {
    press(name, name, move |s, _| f(s))
        .role("radio")
        .checked(selected)
        .h(32.)
        .child(txt(name, 18., if selected { WHITE } else { DIM }))
}
fn number(s: &Model, which: Edit, value: i32) -> El {
    let key = if which == Edit::Fps {
        "custom-fps"
    } else {
        "custom-height"
    };
    let expanded = s.prefs.edit == Some(which);
    let mut line = el()
        .size(if expanded { 190. } else { 56. }, 38.)
        .child(link(key, "Custom", true, 14., move |s, _| {
            s.prefs.edit = if expanded { None } else { Some(which) };
            s.number.clear();
        }));
    if expanded {
        let text = if s.number.is_empty() {
            value.to_string()
        } else {
            s.number.clone()
        };
        line = line.child(
            press(&format!("{key}-apply"), "Apply", |m, _| apply_number(m))
                .absolute(78., -14.)
                .size(112., 48.)
                .radius(8.)
                .fill(c("#1b1b1b"))
                .px(16.)
                .child(txt(&text, 18., WHITE)),
        );
    }
    line
}
fn apply_number(s: &mut Model) {
    if s.number.is_empty() {
        s.prefs.edit = None;
        return;
    }
    let n = s.number.parse::<i32>().unwrap_or_default();
    match s.prefs.edit {
        Some(Edit::Fps) if (1..=240).contains(&n) => s.draft.fps = n,
        Some(Edit::Height) if (144..=4320).contains(&n) && n % 2 == 0 => s.draft.height = n as u32,
        Some(Edit::Fps) => {
            s.message = "Choose 1 to 240 fps".into();
            return;
        }
        _ => {
            s.message = "Choose an even height from 144 to 4320 pixels".into();
            return;
        }
    }
    s.prefs.edit = None;
    s.changed()
}
// A hotkey can change mid-replay even if encoder edits must wait until Stop.
fn update_keys(s: &mut Model, edit: impl FnOnce(&mut Settings)) {
    s.prefs.edit = None;
    s.prefs.key_error = None;
    let mut saved = s.applied.clone();
    edit(&mut saved);
    if saved.keys == s.applied.keys {
        return;
    }
    if let Err(error) = saved.save() {
        s.message = error.to_string();
        return;
    }
    s.draft.keys = saved.keys;
    s.draft.alternate_save_key = saved.alternate_save_key;
    s.commit(saved);
}

fn single_vk(key: &Key, tx: &Tx) -> u32 {
    use rune::PhysicalKeyCode as P;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::VkKeyScanW;
    // Text alone cannot distinguish the number row from the keypad.
    match tx.physical_key() {
        Some(
            k @ (P::Numpad0
            | P::Numpad1
            | P::Numpad2
            | P::Numpad3
            | P::Numpad4
            | P::Numpad5
            | P::Numpad6
            | P::Numpad7
            | P::Numpad8
            | P::Numpad9),
        ) if matches!(key, Key::Text(_)) => return 96 + (k as u32 - P::Numpad0 as u32),
        Some(P::NumpadAdd) => return 107,
        Some(P::NumpadSubtract) => return 109,
        Some(P::NumpadMultiply) => return 106,
        Some(P::NumpadDivide) => return 111,
        Some(P::NumpadDecimal) if matches!(key, Key::Text(_)) => return 110,
        _ => {}
    }
    match key {
        Key::Function(n @ 1..=24) => 111 + u32::from(*n),
        Key::Backspace => 8,
        Key::Tab => 9,
        Key::Enter => 13,
        Key::Pause => 19,
        Key::CapsLock => 20,
        Key::PageUp => 33,
        Key::PageDown => 34,
        Key::End => 35,
        Key::Home => 36,
        Key::Left => 37,
        Key::Up => 38,
        Key::Right => 39,
        Key::Down => 40,
        Key::PrintScreen => 44,
        Key::Insert => 45,
        Key::Delete => 46,
        Key::ContextMenu => 93,
        Key::NumLock => 144,
        Key::ScrollLock => 145,
        Key::Text(t) if t.chars().count() == 1 => {
            let ch = tx.key_base().unwrap_or_else(|| t.chars().next().unwrap());
            if ch.is_ascii_alphanumeric() {
                return ch.to_ascii_uppercase() as u32;
            }
            // Resolve punctuation using the current Windows keyboard layout.
            let Ok(ch) = u16::try_from(ch as u32) else {
                return 0;
            };
            let code = unsafe { VkKeyScanW(ch) };
            if code == -1 { 0 } else { (code & 255) as u32 }
        }
        _ => 0,
    }
}

pub fn on_key(s: &mut Model, e: &KeyEvent, tx: &mut Tx) -> bool {
    if s.page != 2 {
        return false;
    }
    let Some(edit) = s.prefs.edit else {
        return false;
    };
    if e.key == Key::Escape {
        s.prefs.edit = None;
        return true;
    }
    if let Edit::Key(i) = edit {
        let single = i == 0 && s.draft.keys[0].single();
        let vk = match &e.key {
            Key::Modifier { .. } => return true,
            key if single => single_vk(key, tx),
            Key::Function(n @ 1..=24) => 111 + u32::from(*n),
            Key::Command(ch) if ch.is_ascii_alphanumeric() => ch.to_ascii_uppercase() as u32,
            Key::Text(t) if t.len() == 1 && t.as_bytes()[0].is_ascii_alphanumeric() => {
                t.as_bytes()[0].to_ascii_uppercase() as u32
            }
            _ => 0,
        };
        // Shift and the equals key produce "+" on US keyboards. Bind the key
        // itself so either legend works without requiring a combination.
        let symbol = single
            && matches!(&e.key, Key::Text(t) if t.starts_with(|c: char| c.is_ascii_punctuation()));
        let key = Shortcut {
            mods: e.mods.alt as u32 + 2 * e.mods.ctrl as u32 + 4 * (e.mods.shift && !symbol) as u32,
            vk,
        };
        if e.mods.logo
            || !key.valid()
            || (i == 0 && key.single() != single)
            || (i == 1 && key.passthrough())
        {
            s.prefs.key_error = Some(match (i, s.draft.keys[0].single()) {
                (0, true) => "Press one key, such as A, 5, = or F10.",
                (0, false) => "Use a combination such as Alt+F10 or Ctrl+K.",
                _ => "Use a function key or a combination such as Alt+F9.",
            });
            return true;
        }
        if s.draft.keys[1 - i] == key {
            s.prefs.key_error = Some("That shortcut is assigned to the other action.");
            return true;
        }
        update_keys(s, |saved| saved.keys[i] = key);
    } else {
        match &e.key {
            Key::Text(t)
                if t.bytes().all(|v| v.is_ascii_digit()) && s.number.len() + t.len() <= 4 =>
            {
                s.number.push_str(t)
            }
            Key::Backspace => {
                s.number.pop();
            }
            Key::Enter => apply_number(s),
            Key::Tab => {
                s.prefs.edit = None;
                return false;
            }
            _ => {}
        }
    }
    true
}
fn capture(s: &Model) -> El {
    let d = &s.draft;
    let mut page = el()
        .child(picture::pane(s))
        .child(number(s, Edit::Height, d.height as i32).absolute(544., 694.))
        .child(label("Frame rate", 0., 870.))
        .child(label("Quality", 0., 1029.));
    if s.status.active && s.applied != s.draft {
        page = page.child(
            txt(
                &format!(
                    "Recording at {} FPS. Video changes apply after stopping replay.",
                    s.applied.fps
                ),
                14.,
                GREY,
            )
            .absolute(148., 870.),
        );
    }
    let mut x = 0.;
    let presets = [30, 60, 120, 144, 240];
    for fps in presets {
        let on = d.fps == fps;
        let size = if on { 72. } else { 44. };
        let width = (if fps < 100 { 2. } else { 3. }) * size * 0.7;
        let title = fps.to_string();
        page = page.child(
            press(&format!("fps-{fps}"), &title, move |s, _| {
                s.prefs.edit = None;
                s.draft.fps = fps;
                s.changed();
            })
            .role("radio")
            .checked(on)
            .absolute(x, 964. - size * 0.9)
            .size(width + 4., size * 1.12)
            .child(display(&title, size, if on { WHITE } else { DIM })),
        );
        x += width + 48.;
    }
    page = page.child(number(s, Edit::Fps, d.fps).absolute(x, 940.));
    if s.prefs.edit == Some(Edit::Fps) {
        let current = match d.speed {
            0 => "Fastest",
            25 => "Fast",
            33 => "Balanced",
            _ => "Driver default",
        };
        page = page.child(
            link(
                "speed",
                &format!("Encoding speed  ·  {current}"),
                true,
                14.,
                |m, _| {
                    m.draft.speed = match m.draft.speed {
                        -1 => 0,
                        0 => 25,
                        25 => 33,
                        _ => -1,
                    };
                    m.changed()
                },
            )
            .absolute(0., 984.),
        );
        for (i, kbps) in [12000, 16000].into_iter().enumerate() {
            let name = format!("{} Mbps", kbps / 1000);
            page = page.child(
                link(&name, &name, d.kbps == kbps, 14., move |m, _| {
                    m.draft.kbps = kbps;
                    m.changed()
                })
                .absolute(290. + 92. * i as f32, 984.),
            );
        }
    }
    if !presets.contains(&d.fps) && s.prefs.edit != Some(Edit::Fps) {
        page = page.child(display(&d.fps.to_string(), 32., WHITE).absolute(x + 76., 939.));
    }
    for (i, (name, rate)) in QUALITY.into_iter().enumerate() {
        let selected = d.kbps == rate;
        let length = 534. * rate as f32 / 37325.;
        let info = format!(
            "{} MB/min · {} Mbps",
            (rate as f64 * 7500. / 1048576.).round() as i32,
            (rate + 500) / 1000
        );
        page = page.child(
            press(name, name, move |s, _| {
                s.draft.kbps = rate;
                s.changed()
            })
            .role("radio")
            .checked(selected)
            .absolute(0., 1054. + 44. * i as f32)
            .size(TRACK, 44.)
            .child(txt(name, 18., if selected { WHITE } else { GREY }).w(128.))
            .child(el().size(length, 8.).radius(4.).fill(c(if selected {
                WHITE
            } else {
                "#272727"
            })))
            .child(el().w(16.))
            .child(txt(&info, 14., if selected { WHITE } else { DIM })),
        );
    }
    if !QUALITY.iter().any(|&(_, v)| v == d.kbps) {
        page = page.child(
            txt(
                &format!("Custom  ·  {:.1} Mbps", d.kbps as f32 / 1000.),
                16.,
                WHITE,
            )
            .absolute(0., 1240.),
        );
    }
    page
}
fn slider(key: &str, update: impl Fn(&mut Settings, f32) + 'static) -> El {
    el().key(key.to_string())
        .role("slider")
        .label(key.to_string())
        .size(TRACK, 48.)
        .on_drag(move |s: &mut Model, d: &mut Drag, _| {
            if d.cancelled || d.escaped {
                if let Some(before) = s.before_drag.take() {
                    s.draft = before;
                }
                return;
            }
            if matches!(d.phase, Phase::Down) {
                s.before_drag = Some(s.draft.clone());
            }
            update(&mut s.draft, (d.x / TRACK).clamp(0., 1.));
            if matches!(d.phase, Phase::Up) {
                s.before_drag = None;
                s.changed();
            }
        })
}
fn replay(s: &Model) -> El {
    let d = &s.draft;
    let length = d.seconds;
    let value = format!("{}:{:02}", length / 60, length % 60);
    let x = TRACK * length as f32 / 300.;
    let info = if d.expected_bytes() > d.cap() {
        format!("About {}s at the 384 MiB limit", d.estimated_seconds())
    } else {
        format!("Estimated replay data: {} MB", d.expected_bytes() / 1000000)
    };
    let mut panel = el()
        .child(label("Replay length", 0., 10.))
        .child(
            row()
                .absolute(0., 20.)
                .gap(25.)
                .child(display(&value, 118., WHITE))
                .child(txt(&info, 14., GREY).pt(102.)),
        )
        .child(
            slider("Replay length", |d, v| {
                d.seconds = ((v * 300.).round() as u32).max(5)
            })
            .absolute(0., 169.)
            .child(block(0., 23., TRACK, 2., 1., "#262626"))
            .child(block(0., 22., x, 4., 2., WHITE))
            .child(block(x - 4., 4., 8., 40., 4., WHITE)),
        );
    for i in 0..=30 {
        let x = TRACK * i as f32 / 30.;
        let (height, ink) = if i % 6 == 0 {
            (14., GREY)
        } else if i % 3 == 0 {
            (10., DIM)
        } else {
            (6., "#272727")
        };
        if (x - TRACK * length as f32 / 300.).abs() > 4. {
            panel = panel.child(block(x.min(TRACK - 1.), 203., 1., height, 0., ink));
        }
        if i % 6 == 0 {
            let label = if i == 0 {
                "0".into()
            } else {
                format!("{}:00", i / 6)
            };
            panel =
                panel.child(txt(&label, 12., DIM).absolute((x - 12.).clamp(0., TRACK - 24.), 222.));
        }
    }
    panel.child(label("Start replay", 0., 274.)).child(
        row()
            .gap(32.)
            .absolute(0., 297.)
            .child(choice("When a game opens", !d.on_launch, |s| {
                s.draft.on_launch = false;
                set_auto(s, true)
            }))
            .child(choice("When synxclip starts", d.on_launch, |s| {
                if s.draft.desktop || !s.draft.game.is_absolute() {
                    s.message = "Choose a game first. Full desktop starts manually.".into();
                    return;
                }
                s.draft.on_launch = true;
                s.draft.auto = false;
                s.changed();
            })),
    )
}
fn set_auto(s: &mut Model, on: bool) {
    if on && (s.draft.desktop || !s.draft.game.is_absolute()) {
        s.message = "Choose a game first. Full desktop starts manually.".into();
        return;
    }
    s.draft.manual_start = !on;
    s.draft.auto = on;
    if on {
        s.draft.on_launch = false;
    }
    if on && !s.busy() {
        s.toggle()
    } else {
        s.changed()
    }
}
/// Removes an app from the list, or adds it.
fn exclude(s: &mut Model, exe: &str, name: &str, on: bool) {
    if s.draft.exclude_app(exe, name, on) {
        s.changed();
    } else {
        s.message = if Settings::can_exclude(exe) {
            "Remove an excluded app before you add another.".into()
        } else {
            "Windows Explorer starts most apps, so its sound cannot be excluded.".into()
        };
    }
}
fn excluded_apps(d: &Settings) -> El {
    const SHOWN: usize = 4;
    let pill = |key: &str, label: &str, f: Box<dyn Fn(&mut Model)>| {
        press(key, label, move |s, _| f(s))
            .h(36.)
            .px(14.)
            .gap(10.)
            .radius(18.)
            .fill(c("#1b1b1b"))
            .hover(c("#2a2a2a"))
    };
    let mut line = row().h(44.).center_y().gap(8.);
    for app in d.exclude_apps.iter().take(SHOWN) {
        let exe = app.exe.clone();
        line = line.child(
            pill(
                &format!("remove-{}", app.exe),
                &format!("Stop excluding {}", app.name),
                Box::new(move |s| exclude(s, &exe, "", false)),
            )
            .child(txt(&app.name, 16., WHITE).max_w(130.).truncate())
            .child(txt("×", 16., GREY)),
        );
    }
    let label = match d.exclude_apps.len() {
        0 => "Choose apps".into(),
        n if n > SHOWN => format!("{} more", n - SHOWN),
        _ => "Edit".into(),
    };
    line.child(
        pill("choose-apps", "Choose apps to exclude", Box::new(open_apps))
            .child(txt(&label, 16., WHITE)),
    )
}
fn open_apps(s: &mut Model) {
    s.prefs.edit = None;
    s.prefs.apps = Some(crate::apps::with_excluded(vec![], &s.draft));
    let Some(handle) = s.handle.clone() else {
        return;
    };
    let games: Vec<_> = s.draft.games().cloned().collect();
    std::thread::spawn(move || {
        let found = crate::apps::scan(&games);
        handle.update(move |m, _| {
            if m.prefs.apps.is_some() {
                m.prefs.apps = Some(crate::apps::with_excluded(found, &m.draft));
            }
        });
    });
}
fn app_picker(s: &Model, apps: &[App], w: f32, h: f32) -> El {
    let (width, height) = (560., (h - 100.).min(620.));
    let mut list = col()
        .key("app-list")
        .absolute(0., 92.)
        .size(width, height - 92. - 76.)
        .px(28.)
        .scroll(ScrollSpec::default());
    let common = apps.iter().filter(|a| a.common).count();
    for (i, app) in apps.iter().enumerate() {
        if i == 0 || i == common {
            let title = if app.common {
                "Most used"
            } else {
                "Other apps on this PC"
            };
            list = list.child(
                row()
                    .h(34.)
                    .pt(if i == 0 { 0. } else { 8. })
                    .center_y()
                    .child(txt(title, 14., DIM)),
            );
        }
        let on = s.draft.excludes(&app.exe);
        let same_name = apps.iter().filter(|a| a.name == app.name).count() > 1;
        let (exe, name) = (app.exe.clone(), app.name.clone());
        list = list.child(
            press(&format!("app-{}", app.exe), &app.name, move |s, _| {
                exclude(s, &exe, &name, !on)
            })
            .role("switch")
            .checked(on)
            .w(width - 56.)
            .h(44.)
            .gap(12.)
            .child(
                txt(&app.name, 17., if on { WHITE } else { "#bcbcbc" })
                    .max_w(300.)
                    .truncate(),
            )
            .child(txt(if app.playing { "Playing now" } else { "" }, 13., GREY))
            .child(txt(if same_name { &app.exe } else { "" }, 13., DIM))
            .child(el().grow(1.))
            .child(flag(on)),
        );
    }
    let card = el()
        .key("app-picker")
        .role("dialog")
        .label("Exclude apps from clips")
        .absolute((w - width) * 0.5, 45. + (h - 45. - height) * 0.5)
        .size(width, height)
        .radius(18.)
        .fill(c("#171717"))
        .modal(true, |s: &mut Model| s.prefs.apps = None)
        .child(display("Exclude apps from clips", 22., WHITE).absolute(28., 24.))
        .child(txt("You still hear them while you play.", 14., GREY).absolute(28., 58.))
        .child(list)
        .child(
            link("browse-app", "Browse for an app", true, 14., |_, tx| {
                tx.open_file(
                    rune::FileDialogOptions {
                        title: "Choose an app to exclude".into(),
                        filters: vec![("Apps".into(), vec!["exe".into()])],
                        add_to_recent: false,
                        ..Default::default()
                    },
                    |s: &mut Model, result, _| match result {
                        Ok(Some(path)) => add_app(s, &path),
                        Ok(None) => {}
                        Err(e) => s.message = e.to_string(),
                    },
                );
            })
            .absolute(28., height - 57.),
        )
        .child(
            library::button("close-apps", "Done", 96., true, |s| s.prefs.apps = None)
                .h(44.)
                .absolute(width - 124., height - 60.),
        );
    el().absolute(0., 0.)
        .size(w, h)
        .child(
            el().absolute(0., 0.)
                .size(w, h)
                .fill(Color::BLACK.alpha(0.6)),
        )
        .child(card)
}
fn add_app(s: &mut Model, path: &std::path::Path) {
    let app = App::new(path, false);
    exclude(s, &app.exe, &app.name, true);
    if let Some(apps) = s.prefs.apps.take() {
        s.prefs.apps = Some(crate::apps::with_excluded(apps, &s.draft));
    }
}
fn audio(s: &Model) -> El {
    let d = &s.draft;
    let mut panel = el().child(label("Audio", 0., 10.));
    for (i, name) in ["Desktop audio", "Microphone"].into_iter().enumerate() {
        let y = 120. * i as f32;
        let bit = 1 << i;
        let enabled = d.audio & bit != 0;
        let db = d.gains[i];
        let x = (db + 60) as f32 / 66. * TRACK;
        let mut line = press(name, name, move |s, _| {
            s.draft.audio ^= bit;
            s.changed()
        })
        .role("switch")
        .checked(enabled)
        .absolute(0., y + 33.)
        .size(TRACK, 40.)
        .child(txt(name, 18., if enabled { WHITE } else { "#626262" }));
        if i == 0 {
            let source = match d.exclude_apps.as_slice() {
                [] => "All system output".into(),
                [app] => format!("Apps except {}", app.name),
                [a, b] => format!("Apps except {} and {}", a.name, b.name),
                [app, rest @ ..] => {
                    format!("Apps except {} and {} others", app.name, rest.len())
                }
            };
            line = line.child(el().w(12.)).child(txt(&source, 14., DIM));
        }
        if i == 1 {
            line = line.child(el().w(12.)).child(txt(
                if s.status.active && s.status.live_mic != (enabled && db > -60) {
                    if s.status.live_mic {
                        "Mic live - applying mute"
                    } else {
                        "Mic off - applying change"
                    }
                } else if !enabled {
                    "Off"
                } else if db <= -60 {
                    "Muted"
                } else {
                    &s.prefs.microphone
                },
                14.,
                GREY,
            ))
        }
        let track = slider(&format!("{name} volume"), move |d, v| {
            d.gains[i] = (v * 66.).round() as i32 - 60
        })
        .absolute(0., y + 69.)
        .child(block(0., 8., TRACK, 32., 8., "#111111"))
        .child(block(0., 8., x, 32., 8., "#1b1b1b"))
        .child(block(x - 3., 2., 6., 44., 3., WHITE))
        .child(txt("−60", 12., DIM).absolute(0., 52.))
        .child(txt("0 dB", 12., DIM).absolute(TRACK * 60. / 66. - 12., 52.))
        .child(txt("+6", 12., DIM).absolute(TRACK - 14., 52.));
        panel = panel
            .child(
                line.child(el().grow(1.))
                    .child(txt(
                        &format!("{db} dB"),
                        14.,
                        if enabled { WHITE } else { DIM },
                    ))
                    .child(el().w(16.))
                    .child(flag(enabled)),
            )
            .child(track.opacity(if enabled { 1. } else { 0.35 }));
    }
    let mute = if d.separate_audio {
        "Muting the mic clears its buffered audio and keeps desktop audio."
    } else {
        "Muting the mic clears all buffered audio."
    };
    let filter = if d.separate_audio {
        "Changing a filter clears buffered desktop audio."
    } else {
        "Changing a filter while capturing desktop audio clears the buffered mix."
    };
    let tracks = if d.separate_audio && !d.separate_tracks() {
        "Needs Desktop audio and Microphone on. Changing this clears all buffered audio."
    } else {
        "Changing this clears all buffered audio."
    };
    panel
        .child(label(
            &format!("{mute} Desktop audio can still include mic monitoring and voice chat."),
            0.,
            270.,
        ))
        .child(label("Exclude from desktop audio", 0., 312.))
        .child(excluded_apps(d).absolute(0., 331.))
        .child(label(
            "You still hear these apps. To leave out music in a browser tab, exclude the browser. Requires Windows build 20348 or later.",
            0.,
            381.,
        ))
        .child(label(filter, 0., 401.))
        .child(label("Tracks", 0., 443.))
        .child(
            option("Separate audio tracks", d.separate_audio, |s| {
                s.draft.separate_audio = !s.draft.separate_audio;
                s.changed()
            })
            .absolute(0., 462.),
        )
        .child(label(
            "Saves Desktop and Microphone as two AAC tracks. Players usually play only the first track, Desktop.",
            0.,
            512.,
        ))
        .child(label(tracks, 0., 532.))
}
fn keys(s: &Model) -> El {
    let single = s.draft.keys[0].single();
    let mut modes = row()
        .absolute(0., 37.)
        .gap(4.)
        .radius(10.)
        .fill(c("#171717"))
        .h(44.)
        .center_y()
        .px(4.);
    for (name, value) in [("Key combination", false), ("Single key", true)] {
        let selected = single == value;
        modes = modes.child(
            press(name, name, move |s, _| {
                update_keys(s, |saved| saved.select_save_mode(value));
            })
            .role("radio")
            .checked(selected)
            .h(36.)
            .px(16.)
            .radius(7.)
            .fill(c(if selected { WHITE } else { "#171717" }))
            .child(txt(name, 16., if selected { BG } else { "#bcbcbc" })),
        );
    }
    let mut panel = el().child(modes);
    for (i, title) in ["Save replay", "Start or stop recording"]
        .into_iter()
        .enumerate()
    {
        let x = 460. * i as f32;
        let y = if i == 0 { 97. } else { 37. };
        let actual = if i == 0 {
            &s.status.key
        } else {
            &s.status.toggle_key
        };
        let configured = s.draft.keys[i].label();
        let recording = s.prefs.edit == Some(Edit::Key(i));
        let mut line = press(title, title, move |s, _| {
            s.prefs.key_error = None;
            s.prefs.edit = if recording { None } else { Some(Edit::Key(i)) }
        })
        .absolute(x, y)
        .h(64.)
        .gap(16.);
        if recording {
            let prompt = match (i, single) {
                (0, true) => "Press a key",
                (0, false) => "Press a key combination",
                _ => "Press a shortcut",
            };
            line = line.child(txt(&format!("{prompt}  ·  Esc to cancel"), 18., WHITE))
        } else {
            let parts: Vec<_> = configured.split_whitespace().collect();
            let compact = parts.len() > 2;
            if compact {
                line = line.gap(8.)
            }
            for (n, item) in parts.iter().enumerate() {
                if n > 0 {
                    line = line.child(txt("+", if compact { 18. } else { 30. }, DIM));
                }
                line = line.child(
                    row()
                        .h(64.)
                        .px(if compact { 12. } else { 24. })
                        .center_y()
                        .radius(8.)
                        .fill(c("#1b1b1b"))
                        .child(display(item, if compact { 20. } else { 28. }, WHITE)),
                );
            }
        }
        panel = panel.child(label(title, x, 10.)).child(line);
        if recording {
            if let Some(error) = s.prefs.key_error {
                panel = panel.child(txt(error, 14., "#ff604a").absolute(x, y + 76.));
            }
        } else if actual != &configured {
            let shortcut = configured.replace(' ', "+");
            let msg = if actual.is_empty() {
                format!("{shortcut} is unavailable")
            } else {
                format!("{shortcut} is in use. Using {}", actual.replace(' ', "+"))
            };
            panel = panel.child(txt(&msg, 14., "#ff604a").absolute(x, y + 76.));
        } else {
            let hint = match (i, single) {
                (0, true) if s.draft.keys[0].passthrough() && s.draft.desktop => {
                    "Also saves while typing during desktop replay."
                }
                (0, true) if s.draft.keys[0].passthrough() => {
                    "Works in the active game, including game chat."
                }
                (0, true) => "Click to choose a letter, number, symbol or function key.",
                (0, false) => "Click to change the combination. Default is Alt+F10.",
                _ => "Click to change the shortcut.",
            };
            panel = panel.child(label(hint, x, y + 76.));
        }
    }
    panel
}
fn game_settings(s: &Model) -> El {
    el().child(label("Games", 0., 10.))
        .child(
            option("Find games automatically", s.draft.auto, |s| {
                set_auto(s, !s.draft.auto)
            })
            .absolute(0., 39.),
        )
        .child(
            link("manage-games", "Manage games", true, 14., |s, _| {
                s.prefs.edit = None;
                s.page = 1;
            })
            .absolute(315., 42.),
        )
        .child(
            option(
                "Preview when replay is off",
                !s.draft.hide_idle_preview,
                |s| {
                    s.draft.hide_idle_preview = !s.draft.hide_idle_preview;
                    s.changed();
                },
            )
            .absolute(500., 39.),
        )
        .child(option("Hide game capture border", true, |_| {}).absolute(0., 93.))
        .child(label(
            "Windows may keep its indicator when permission is denied.",
            315.,
            108.,
        ))
}
fn open(s: &mut Model, path: std::path::PathBuf) {
    if let Err(e) = std::fs::create_dir_all(&path)
        .and_then(|_| std::process::Command::new("explorer.exe").arg(path).spawn())
    {
        s.message = e.to_string()
    }
}
fn gb(v: u64) -> String {
    format!("{:.0} GB", v as f64 / 1073741824.)
}
fn storage(s: &Model) -> El {
    let dir = s.draft.directory();
    let path = dir.to_string_lossy();
    let mut panel = el().child(label("Storage", 0., 10.));
    if let Some((free, total)) = s.prefs.space {
        let drive = path.split('\\').next().unwrap_or_default();
        let used = total.saturating_sub(free);
        let backups = s.library.backups();
        let clips = s.library.bytes().saturating_add(backups).min(used);
        let len = |v: u64| TRACK * (v as f64 / total as f64) as f32;
        let amount = |n: u64| match n {
            0 => "0 B".to_string(),
            1..=1023 => format!("{n} B"),
            1024..=1048575 => format!("{} KB", n / 1024),
            1048576..=1073741823 => format!("{} MB", n / 1048576),
            _ => format!("{:.1} GB", n as f64 / 1073741824.),
        };
        let size = amount(s.library.bytes());
        panel = panel
            .child(
                row()
                    .absolute(0., 29.)
                    .gap(20.)
                    .child(display(&gb(free), 44., WHITE))
                    .child(txt(&format!("free of {} on {drive}", gb(total)), 14., GREY).pt(27.)),
            )
            .child(block(0., 97., TRACK, 12., 6., "#1b1b1b"))
            .child(block(0., 97., len(used), 12., 6., DIM))
            .child(block(0., 97., len(clips), 12., 6., WHITE))
            .child(block(len(used), 97., 2., 12., 0., BG))
            .child(
                row()
                    .absolute(0., 120.)
                    .w(TRACK)
                    .child(txt(
                        &format!("Clips {size}   Backups {}", amount(backups)),
                        12.,
                        WHITE,
                    ))
                    .child(el().grow(1.))
                    .child(txt(
                        &format!("Other files  {}", gb(used - clips)),
                        12.,
                        GREY,
                    ))
                    .child(el().grow(1.))
                    .child(txt(&format!("Free  {}", gb(free)), 12., GREY)),
            );
    } else {
        panel = panel.child(label("Drive space unavailable", 0., 54.))
    }
    let display_path = if path.chars().count() > 62 {
        format!(
            "{}…{}",
            path.chars().take(17).collect::<String>(),
            path.chars()
                .skip(path.chars().count() - 40)
                .collect::<String>()
        )
    } else {
        path.to_string()
    };
    panel
        .child(
            row()
                .absolute(0., 158.)
                .center_y()
                .gap(24.)
                .child(txt(&display_path, 18., WHITE))
                .child(link("change-folder", "Change", true, 14., |s, tx| {
                    if s.library.trimming() {
                        s.message = "Finish trimming before changing folders.".into();
                        return;
                    }
                    tx.open_folder(
                        Default::default(),
                        |s: &mut Model, result, _| match result {
                            Ok(Some(p)) => {
                                s.draft.folder = Some(p);
                                s.changed()
                            }
                            Ok(None) => {}
                            Err(e) => s.message = e.to_string(),
                        },
                    );
                }))
                .child(link("open-folder", "Open folder", true, 14., |s, _| {
                    open(s, s.draft.directory())
                })),
        )
        .child(label("After trimming", 0., 226.))
        .child(
            row()
                .absolute(0., 249.)
                .gap(32.)
                .child(choice("Keep the original", !s.draft.recycle, |s| {
                    s.draft.recycle = false;
                    s.changed()
                }))
                .child(choice(
                    "Move the original to the Recycle Bin",
                    s.draft.recycle,
                    |s| {
                        s.draft.recycle = true;
                        s.changed()
                    },
                )),
        )
}
fn app(s: &Model) -> El {
    let d = &s.draft;
    let mut close = row().absolute(0., 265.).gap(32.);
    for (name, mode) in [
        ("Minimize to taskbar", Close::Taskbar),
        ("Hide to tray", Close::Tray),
        ("Quit", Close::Quit),
    ] {
        close = close.child(choice(name, d.close == mode, move |s| {
            s.draft.close = mode;
            s.changed()
        }));
    }
    let muted = |name: &str| {
        row()
            .gap(16.)
            .h(44.)
            .center_y()
            .child(flag(false))
            .child(txt(name, 18., GREY))
    };
    el().child(label("App", 0., 10.))
        .child(
            option(
                "Start with Windows",
                s.prefs.startup,
                |s| match crate::startup::set(!s.prefs.startup) {
                    Ok(v) => {
                        s.prefs.request += 1;
                        s.prefs.startup = v
                    }
                    Err(e) => s.message = e.to_string(),
                },
            )
            .absolute(0., 31.),
        )
        .child(
            option("Start minimized", d.startup_tray, |s| {
                s.draft.startup_tray = !s.draft.startup_tray;
                s.changed()
            })
            .absolute(0., 75.),
        )
        .child(
            option("Sound when a clip is saved", d.sound, |s| {
                s.draft.sound = !s.draft.sound;
                s.changed()
            })
            .absolute(0., 119.),
        )
        .child(
            option("Show a notification when a clip is saved", d.notify, |s| {
                s.draft.notify = !s.draft.notify;
                s.changed()
            })
            .absolute(0., 163.),
        )
        .child(label("Close button", 0., 242.))
        .child(close)
        .child(label("Diagnostics", 0., 338.))
        .child(muted("Send error reports").absolute(0., 355.))
        .child(label(
            "Error reporting is unavailable in synxclip. Diagnostics stay on this PC.",
            52.,
            398.,
        ))
        .child(label("Updates", 0., 450.))
        .child(
            option("Automatic updates", !s.applied.disable_updates, |s| {
                // Changing this preference must not commit staged encoder changes.
                let mut saved = s.applied.clone();
                saved.disable_updates = !saved.disable_updates;
                if let Err(error) = saved.save() {
                    s.message = error.to_string();
                    return;
                }
                s.applied.disable_updates = saved.disable_updates;
                s.draft.disable_updates = saved.disable_updates;
                if let Some(worker) = &s.updater {
                    worker.set(!saved.disable_updates);
                }
            })
            .absolute(0., 468.),
        )
        .child(if s.update_status.can_check() {
            link("check-updates", "Check now", true, 14., |s, _| {
                if let Some(worker) = &s.updater {
                    s.update_status = crate::updates::Status::Checking;
                    worker.manual();
                }
            })
            .absolute(265., 471.)
        } else {
            el()
        })
        .child(label(
            &s.update_status.message(!s.applied.disable_updates),
            52.,
            515.,
        ))
        .child(
            row()
                .absolute(0., 582.)
                .center_y()
                .gap(24.)
                .child(txt(
                    concat!("synxclip ", env!("CARGO_PKG_VERSION")),
                    12.,
                    DIM,
                ))
                .child(link("logs", "Open logs folder", true, 14., |s, _| {
                    open(s, settings::root().join("logs"))
                })),
        )
}
fn section_at(y: f32) -> usize {
    SECTIONS
        .partition_point(|(_, top)| *top <= y + 1.)
        .saturating_sub(1)
}
pub(super) fn view(s: &Model, w: f32, h: f32) -> El {
    let left = (w - 960.).clamp(164., 320.);
    let scale = ((w - left - 40.) / TRACK).clamp(0.1, 1.);
    let viewport = h - 45.;
    let mut nav = col()
        .key("settings-nav")
        .absolute(40., 88.)
        .w(left - 52.)
        .wheel_passes_below();
    let full = TOP + SECTIONS[6].1 * scale + (viewport - TOP).max(668. * scale);
    let mut body = el().size(w, full);
    let thumb = viewport * viewport / full;
    let limit = full - viewport;
    let panels = [
        capture(s),
        replay(s),
        audio(s),
        keys(s),
        game_settings(s),
        storage(s),
        app(s),
    ];
    for (i, ((name, y), panel)) in SECTIONS.into_iter().zip(panels).enumerate() {
        let target = y * scale;
        nav = nav.child(
            link(
                &format!("nav-{name}"),
                name,
                s.prefs.active == i,
                18.,
                move |s, tx| {
                    s.prefs.edit = None;
                    s.prefs.goal = target;
                    tx.scroll_to_y(SCROLL, target);
                },
            )
            .wheel_passes_below()
            .h(40.),
        );
        let height = SECTIONS.get(i + 1).map_or(668., |next| next.1 - y);
        body = body.child(
            panel
                .key(format!("section-{name}"))
                .absolute(left, TOP + target)
                .size(TRACK, height)
                .origin(0., 0.)
                .scale(scale),
        );
    }
    let scroll = col()
        .key(SCROLL)
        .absolute(0., 45.)
        .size(w, viewport)
        .scroll(ScrollSpec::default())
        .on_wheel(move |m: &mut Model, ev, tx| {
            if ev.precise || ev.touch || ev.dy == 0. || ev.mods.ctrl {
                return false;
            }
            // A three-line Windows wheel notch moved 40 px in the original Settings.
            m.prefs.goal = (m.prefs.goal - ev.dy * 0.4).clamp(0., limit);
            tx.scroll_to(SCROLL, 0., m.prefs.goal);
            tx.live_only();
            true
        })
        .on_scroll_offset_state(move |m: &mut Model, pos, tx| {
            m.prefs.offset = pos.offset[1];
            m.prefs.goal = pos.target.unwrap_or(pos.offset)[1];
            m.scroll_thumb
                .set([0., (viewport - thumb) * pos.offset[1] / limit]);
            let active = section_at(pos.offset[1] / scale);
            if active == m.prefs.active {
                tx.live_only()
            } else {
                m.prefs.active = active;
                m.prefs.edit = None;
            }
        })
        .child(body);
    let bar = el()
        .key("scroll-track")
        .absolute(w - 10., 45.)
        .size(10., viewport)
        .on_drag(move |m: &mut Model, d: &mut Drag, tx| {
            if matches!(d.phase, Phase::Down) {
                let relative = d.y - m.prefs.offset * viewport / full;
                d.data = if (0.0..=thumb).contains(&relative) {
                    relative
                } else {
                    thumb * 0.5
                };
            }
            tx.scroll_to_y(SCROLL, ((d.y - d.data) * full / viewport).clamp(0., limit));
            tx.live_only();
        })
        .child(block(6., 0., 2., thumb, 1., "#484848").live_offset(&s.scroll_thumb));
    let page = el()
        .key("settings-page")
        .size(w, h)
        .child(scroll)
        .child(nav)
        .child(bar);
    match &s.prefs.apps {
        Some(apps) => page.child(app_picker(s, apps, w, h)),
        None => page,
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use rune::{Env, Runtime};
    fn frame(rt: &mut Runtime<Model>) {
        rt.frame(1. / 60.);
    }
    fn settings_window(w: f32, h: f32) -> Runtime<Model> {
        let mut m = Model::new(std::sync::mpsc::channel().0, Settings::default());
        m.page = 2;
        let mut rt = Runtime::new(
            m,
            super::super::view,
            (w, h),
            Env {
                system_dark: true,
                scale: 1.,
            },
        );
        for _ in 0..3 {
            frame(&mut rt);
        }
        rt
    }
    #[test]
    fn save_key_controls_rebind_without_committing_encoder_edits() {
        // Run the real save/load path without touching the user's profile or
        // mutating process-wide environment variables in a multi-threaded test.
        use std::{env, fs, process};
        const PROFILE: &str = "SYNXCLIP_KEYS_TEST_PROFILE";
        if env::var_os(PROFILE).is_none() {
            let dir = env::temp_dir().join(format!("synxclip-keys-{}", process::id()));
            fs::create_dir(&dir).unwrap();
            let result = process::Command::new(env::current_exe().unwrap())
                .args(["--exact", std::thread::current().name().unwrap()])
                .env(PROFILE, &dir)
                .env("LOCALAPPDATA", &dir)
                .status()
                .unwrap();
            assert!(result.success());
            fs::remove_dir_all(dir).unwrap();
            return;
        }
        assert_eq!(env::var_os(PROFILE), env::var_os("LOCALAPPDATA"));
        fn click(rt: &mut Runtime<Model>, name: &str) {
            let (x, y) = rt.find(name).unwrap();
            rt.pointer_down(x, y);
            rt.pointer_up(x, y);
            for _ in 0..8 {
                frame(rt);
            }
        }
        for (w, h) in [(940., 626.), (1280., 800.)] {
            let mut rt = settings_window(w, h);
            let (tx, rx) = std::sync::mpsc::channel();
            rt.state.tx = tx;
            rt.state.status.active = true;
            rt.state.draft.fps = 120;
            click(&mut rt, "nav-Keys");
            click(&mut rt, "Single key");
            assert_eq!(rt.state.applied.keys[0].label(), "F10");
            assert!(
                matches!(rx.try_recv(), Ok(Command::Bind(keys)) if keys == rt.state.applied.keys)
            );
            click(&mut rt, "Save replay");
            let mut alt = KeyEvent::from(Key::Function(9));
            alt.mods.alt = true;
            for invalid in [alt.clone(), KeyEvent::from(Key::Function(0))] {
                assert!(on_key(&mut rt.state, &invalid, &mut Tx::default()));
                assert!(rt.state.prefs.key_error.is_some());
            }
            assert!(rx.try_recv().is_err());
            for ch in ["a", "s", "d", "7", "=", "+", "-", " "] {
                let mut event = KeyEvent::from(Key::Text(ch.into()));
                event.mods.shift = ch == "+";
                assert!(on_key(&mut rt.state, &event, &mut Tx::default()));
                let key = Settings::load().keys[0];
                assert_eq!(key, rt.state.applied.keys[0]);
                assert!(
                    key.passthrough() && rt.state.prefs.edit.is_none(),
                    "{ch} {key:?}"
                );
                if ch == "a" {
                    assert_eq!(key.label(), "A");
                }
                click(&mut rt, "Key combination");
                click(&mut rt, "Single key");
                assert_eq!(Settings::load().keys[0], key);
                click(&mut rt, "Save replay");
            }
            assert!(on_key(
                &mut rt.state,
                &Key::Function(6).into(),
                &mut Tx::default()
            ));
            assert_eq!(Settings::load().keys[0].label(), "F6");
            click(&mut rt, "Key combination");
            assert_eq!(rt.state.applied.keys[0].label(), "Alt F10");
            click(&mut rt, "Save replay");
            for invalid in [alt, Key::Function(7).into()] {
                assert!(on_key(&mut rt.state, &invalid, &mut Tx::default()));
                assert!(rt.state.prefs.key_error.is_some());
            }
            assert!(on_key(
                &mut rt.state,
                &Key::Escape.into(),
                &mut Tx::default()
            ));
            assert!(rt.state.prefs.edit.is_none());
            click(&mut rt, "Single key");
            let saved = Settings::load();
            assert_eq!(saved.keys.map(Shortcut::label), ["F6", "Alt F9"]);
            assert_eq!(saved.fps, 60);
            assert_eq!(rt.state.draft.fps, 120);
            assert!(rx.try_iter().all(|cmd| matches!(cmd, Command::Bind(_))));
            // Exercise the UI -> settings file -> engine path, including the
            // original bug where a pending FPS edit swallowed the mute.
            click(&mut rt, "nav-Audio");
            click(&mut rt, "Microphone");
            assert!(
                matches!(rx.try_recv(), Ok(Command::Apply(s)) if s.audio_inputs() == 3 && s.fps == 60)
            );
            click(&mut rt, "Microphone");
            assert!(matches!(rx.try_recv(), Ok(Command::Apply(s)) if s.audio_inputs() == 1));
            assert_eq!(Settings::load().audio, 1);
            // The audio options also reach the engine and the profile while a
            // video edit is pending.
            let toggle = |rt: &mut Runtime<Model>, name: &str, excluded: &[&str]| {
                click(rt, name);
                let exes = |s: &Settings| -> Vec<_> {
                    s.exclude_apps.iter().map(|a| a.exe.clone()).collect()
                };
                let Ok(Command::Apply(s)) = rx.try_recv() else {
                    panic!("{name} did not reach the recorder");
                };
                assert_eq!((s.audio, s.fps), (1, 60));
                assert_eq!(exes(&s), excluded, "{name}");
                assert_eq!(exes(&Settings::load()), excluded, "{name}");
                s.separate_audio
            };
            assert!(toggle(&mut rt, "Separate audio tracks", &[]));
            assert!(!toggle(&mut rt, "Separate audio tracks", &[]));
            click(&mut rt, "choose-apps");
            toggle(&mut rt, "app-Spotify.exe", &["Spotify.exe"]);
            toggle(&mut rt, "app-Liner.exe", &["Spotify.exe", "Liner.exe"]);
            toggle(&mut rt, "app-Spotify.exe", &["Liner.exe"]);
            // The page behind the picker does not react.
            assert!(rx.try_recv().is_err());
            click(&mut rt, "close-apps");
            assert!(rt.state.prefs.apps.is_none());
            toggle(&mut rt, "remove-Liner.exe", &[]);
            // Recovering the previous profile must never resurrect a live mic.
            fs::write(settings::root().join("settings.json"), b"{").unwrap();
            assert_eq!(Settings::load().audio, 1);
            let m = &mut rt.state;
            m.draft.audio = 3;
            m.draft.recycle = true;
            m.changed();
            assert!(matches!(rx.try_recv(), Ok(Command::Apply(s)) if s.audio == 3 && s.fps == 60));
            m.draft.gains[1] = -60;
            m.draft.recycle = false;
            m.changed();
            assert!(
                matches!(rx.try_recv(), Ok(Command::Apply(s)) if s.gains[1] == -60 && !s.recycle)
            );
            m.draft.audio = 1;
            m.changed();
            assert!(matches!(rx.try_recv(), Ok(Command::Apply(s)) if s.audio == 1));
            let saved = Settings::load();
            assert_eq!(
                (saved.fps, saved.audio, saved.gains[1], saved.recycle),
                (60, 1, -60, false)
            );
            assert_eq!(m.draft.fps, 120);
            m.prefs.edit = Some(Edit::Key(0));
            m.cancel_edit();
            m.shortcut_toggle();
            assert!(matches!(rx.try_recv(), Ok(Command::Stop)));
        }
    }
    #[test]
    fn every_anchor_uses_the_same_scroll_viewport() {
        for (w, h) in [(1280., 800.), (940., 626.), (1920., 1080.)] {
            let mut rt = settings_window(w, h);
            for i in [6, 1, 2, 4, 3, 5, 0] {
                let name = SECTIONS[i].0;
                let (x, y) = rt.find(&format!("nav-{name}")).unwrap();
                rt.pointer_down(x, y);
                rt.pointer_up(x, y);
                for _ in 0..8 {
                    frame(&mut rt);
                }
                let rect = rt.presented(&format!("section-{name}")).unwrap().0;
                assert_eq!(rt.state.prefs.active, i, "{w} {name} {rect:?}");
                assert_eq!(
                    rt.state.demand().preview,
                    i == 0,
                    "preview at {name} ({w}px)"
                );
                assert!((rect[1] - 88.).abs() < 1., "{w} {name} {rect:?}");
                assert_eq!(rt.find("nav-App").unwrap().1, 348.);
                if i == 2 {
                    let end = rt.presented("section-Keys").unwrap().0[1];
                    for key in ["choose-apps", "Separate audio tracks"] {
                        let (x, y) = rt.find(key).unwrap();
                        assert!(x > 0. && x < w && y > 88. && y < h.min(end), "{key} at {y}");
                    }
                }
                if i == 4 {
                    let (x, y) = rt.find("Hide game capture border").unwrap();
                    assert!(x > 0. && x < w && y > 88. && y < h);
                }
                if i == 6 {
                    for key in ["Automatic updates", "check-updates"] {
                        let (_, y) = rt.find(key).unwrap();
                        assert!(y > 88. && y < h, "{key} at {y}");
                    }
                }
            }
        }
    }
    #[test]
    fn returning_to_settings_preserves_scroll_and_sidebar() {
        let mut rt = settings_window(1280., 800.);
        for key in ["nav-Audio", "Moments", "Settings"] {
            let (x, y) = rt.find(key).unwrap();
            rt.pointer_down(x, y);
            rt.pointer_up(x, y);
            for _ in 0..8 {
                frame(&mut rt);
            }
        }
        assert_eq!(rt.state.prefs.active, 2);
        assert_eq!(rt.state.prefs.goal, SECTIONS[2].1);
        assert_eq!(rt.presented("section-Audio").unwrap().0[1], 88.);
        rt.wheel_event(rune::WheelEvent::new(0., -100.).at(650., 405.));
        for _ in 0..70 {
            frame(&mut rt);
        }
        assert!(
            (rt.state.prefs.offset - SECTIONS[2].1 - 40.).abs() < 1.,
            "offset {}",
            rt.state.prefs.offset
        );
    }
    #[test]
    fn replay_slider_tracks_the_rendered_ruler() {
        for (w, h) in [(940., 626.), (1280., 800.)] {
            let mut rt = settings_window(w, h);
            let (x, y) = rt.find("nav-Replay").unwrap();
            rt.pointer_down(x, y);
            rt.pointer_up(x, y);
            for _ in 0..8 {
                frame(&mut rt);
            }
            let (x, y) = rt.find("Replay length").unwrap();
            rt.pointer_down(x, y);
            frame(&mut rt);
            assert_eq!(rt.state.draft.seconds, 150, "{w} {x} {y}");
            assert_eq!(rt.state.applied.seconds, 30);
        }
    }
    #[test]
    fn scrolls_both_directions_without_sidebar_clicks() {
        let mut rt = settings_window(1280., 800.);
        let mut seen = [false; 7];
        for _ in 0..88 {
            rt.wheel_event(rune::WheelEvent::new(0., -100.).at(650., 405.));
            for _ in 0..4 {
                frame(&mut rt);
            }
            seen[rt.state.prefs.active] = true;
        }
        for _ in 0..70 {
            frame(&mut rt);
        }
        assert_eq!(seen, [true; 7]);
        assert_eq!(rt.state.prefs.active, 6);
        for _ in 0..88 {
            rt.wheel_event(rune::WheelEvent::new(0., 100.).at(64., 148.));
            frame(&mut rt);
        }
        for _ in 0..70 {
            frame(&mut rt);
        }
        assert_eq!(rt.state.prefs.active, 0);
        assert!(rt.state.prefs.offset.abs() < 1.);
    }
}
