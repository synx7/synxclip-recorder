use super::*;
use rune::{Key, KeyEvent};
use settings::Close;
use windows_sys::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN};

pub struct Setup {
    step: usize,
    startup: bool,
    ready: Sender<Option<Settings>>,
}
impl Setup {
    pub fn new(ready: Sender<Option<Settings>>) -> Self {
        Self {
            step: 0,
            startup: std::fs::read(crate::installer::setup_pending())
                .as_deref()
                .ok()
                != Some(b"off"),
            ready,
        }
    }
}
fn finish_setup(
    pending: &std::path::Path,
    startup: bool,
    save: impl FnOnce() -> std::io::Result<()>,
    register: impl FnOnce(bool) -> std::io::Result<()>,
) -> std::io::Result<()> {
    // A profile alone cannot indicate completion. Preserve the user's startup
    // choice until both the profile and registration have succeeded.
    std::fs::create_dir_all(pending.parent().unwrap())?;
    std::fs::write(pending, if startup { "on" } else { "off" })?;
    save()?;
    register(startup)?;
    std::fs::remove_file(pending)
}
fn back(m: &mut Model) {
    let s = m.setup.as_mut().unwrap();
    s.step = s.step.saturating_sub(1);
    m.message.clear();
}
fn next(m: &mut Model) {
    let setup = m.setup.as_mut().unwrap();
    if setup.step < 2 {
        setup.step += 1;
        return;
    }
    let mut cfg = m.draft.clone();
    if cfg.desktop {
        cfg.auto = false;
        cfg.on_launch = false;
    }
    if let Err(e) = finish_setup(
        &crate::installer::setup_pending(),
        setup.startup,
        || cfg.save(),
        |enabled| crate::startup::set(enabled).map(|_| ()),
    ) {
        m.message = format!("Could not finish setup. {e}");
        return;
    }
    if setup.ready.send(Some(cfg.clone())).is_err() {
        m.message = "Could not start replay. Please reopen synxclip.".into();
        return;
    }
    m.setup = None;
    m.message.clear();
    m.applied = cfg.clone();
    m.draft = cfg;
    if let Some(u) = &m.updater {
        u.set(!m.applied.disable_updates)
    }
    m.reload();
    m.window_opened();
    m.update_preview();
}
pub fn key(m: &mut Model, e: &KeyEvent, _: &mut Tx) -> bool {
    if e.key == Key::Escape {
        back(m);
        return true;
    }
    false
}
fn choice(id: &str, name: &str, on: bool, size: f32, action: impl Fn(&mut Model) + 'static) -> El {
    press(id, name, move |m, _| action(m))
        .role("radio")
        .checked(on)
        .h(size * 1.35 + 6.)
        .child(display(name, size, if on { WHITE } else { DIM }))
}
fn capture(d: &Settings) -> El {
    let mut content = el()
        .size(640., 500.)
        .child(
            row()
                .absolute(0., 13.)
                .gap(32.)
                .child(choice("setup-game", "Game only", !d.desktop, 28., |m| {
                    m.draft.desktop = false
                }))
                .child(choice(
                    "setup-desktop",
                    "Full desktop",
                    d.desktop,
                    28.,
                    |m| m.draft.desktop = true,
                )),
        )
        .child(
            picture::monitor(d.desktop, None)
                .absolute(0., 79.)
                .origin(0., 0.)
                .scale(616. / 624.),
        );
    if d.desktop {
        content = content.child(
            txt(
                "Start capture manually to record your primary display.",
                14.,
                GREY,
            )
            .absolute(0., 452.),
        );
    }
    content
}
fn video(d: &Settings) -> El {
    let (w, h) = unsafe {
        (
            GetSystemMetrics(SM_CXSCREEN).max(1) as u32,
            GetSystemMetrics(SM_CYSCREEN).max(1) as u32,
        )
    };
    let out = if d.height == 0 { h } else { d.height.min(h) };
    let width = ((w * out + h) / (2 * h)) * 2;
    let mut diagram = el().absolute(0., 81.).size(410., 230.).fill(c("#141414"));
    for cap in [0, 2160, 1440, 1080, 900, 720] {
        if cap >= h {
            continue;
        }
        let height = if cap == 0 { h } else { cap };
        let ratio = height as f32 / h as f32;
        let name = if cap == 0 {
            format!("Native \u{b7} {h}p")
        } else {
            format!("{height}p")
        };
        let on = d.height == cap;
        diagram = diagram.child(
            row()
                .key(format!("setup-height-{cap}"))
                .role("radio")
                .label(name.clone())
                .checked(on)
                .focusable(true)
                .on_press(move |m: &mut Model| m.draft.height = cap)
                .absolute(0., 230. * (1. - ratio))
                .size(410. * ratio, 230. * ratio)
                .border(1., c("#282828"))
                .px(9.)
                .py(8.)
                .child(el().grow(1.))
                .child(txt(&name, 12., if on { WHITE } else { DIM })),
        );
    }
    let ratio = out as f32 / h as f32;
    diagram = diagram.child(
        el().absolute(0., 230. * (1. - ratio))
            .size(410. * ratio, 230. * ratio)
            .border(2., c(WHITE)),
    );
    let mut pane = el()
        .size(650., 500.)
        .child(txt("Resolution", 14., GREY).absolute(0., 45.))
        .child(diagram)
        .child(
            row()
                .absolute(440., 129.)
                .gap(10.)
                .center_y()
                .child(display(&width.to_string(), 27., WHITE))
                .child(txt("\u{d7}", 20., GREY))
                .child(display(&out.to_string(), 27., WHITE)),
        )
        .child(
            txt(if d.height == 0 { "native" } else { "maximum" }, 14., GREY).absolute(440., 173.),
        )
        .child(txt("Frame rate", 14., GREY).absolute(0., 357.));
    let mut x = 0.;
    for fps in [30, 60, 120, 144, 240] {
        let selected = d.fps == fps;
        let size = if selected { 44. } else { 28. };
        let title = fps.to_string();
        pane = pane.child(
            choice(
                &format!("setup-fps-{fps}"),
                &title,
                selected,
                size,
                move |m| m.draft.fps = fps,
            )
            .absolute(x, 425. - size * 1.12),
        );
        x += size * 0.73 * title.len() as f32 + 36.;
    }
    pane
}
fn startup(d: &Settings, setup: &Setup) -> El {
    let mut actions = row().absolute(0., 219.).gap(32.);
    for (name, value) in [
        ("Minimize to taskbar", Close::Taskbar),
        ("Hide to tray", Close::Tray),
        ("Quit", Close::Quit),
    ] {
        actions = actions.child(
            press(name, name, move |m, _| m.draft.close = value)
                .h(46.)
                .role("radio")
                .checked(d.close == value)
                .child(txt(name, 18., if d.close == value { WHITE } else { DIM })),
        );
    }
    el().size(640., 500.)
        .child(
            row()
                .absolute(0., -19.)
                .gap(62.)
                .child(choice("setup-yes", "Yes", setup.startup, 70., |m| {
                    m.setup.as_mut().unwrap().startup = true
                }))
                .child(choice("setup-no", "No", !setup.startup, 70., |m| {
                    m.setup.as_mut().unwrap().startup = false
                })),
        )
        .child(
            press("setup-tray", "Start minimized", |m, _| {
                m.draft.startup_tray ^= true
            })
            .absolute(0., 113.)
            .h(44.)
            .gap(16.)
            .role("switch")
            .checked(d.startup_tray)
            .child(preferences::flag(d.startup_tray))
            .child(txt(
                "Start minimized",
                18.,
                if d.startup_tray { WHITE } else { GREY },
            )),
        )
        .child(txt("When I close the window", 14., GREY).absolute(0., 205.))
        .child(actions)
}
pub fn view(m: &Model, s: &Setup, w: f32, h: f32) -> El {
    let scale = (w / 1280.).min((h - 46.) / 754.).min(1.3);
    let step = s.step;
    let (line1, line2) = [
        ("What should", "clips show?"),
        ("How should", "they look?"),
        ("Start with", "Windows?"),
    ][step];
    let label = if step == 2 {
        "Start synxclip"
    } else {
        "Continue"
    };
    let right = match step {
        0 => capture(&m.draft),
        1 => video(&m.draft),
        _ => startup(&m.draft, s),
    };
    let bw = if step == 2 { 158. } else { 122. };
    let mut body = el()
        .size(1280., 754.)
        .absolute(
            (w - 1280. * scale) / 2.,
            46. + (h - 46. - 754. * scale) / 2.,
        )
        .origin(0., 0.)
        .scale(scale)
        .child(txt(&format!("{} of 3", step + 1), 12., GREY).absolute(64., 159.))
        .child(display(line1, 51., WHITE).absolute(64., 182.))
        .child(display(line2, 51., WHITE).absolute(64., 242.))
        .child(right.absolute(600., 124.))
        .child(
            press("setup-next", label, |m, _| next(m))
                .absolute(64., 595.)
                .size(bw, 56.)
                .radius(28.)
                .fill(c("#ffffff"))
                .hover(c("#dedede"))
                .center()
                .child(txt(label, 16., BG)),
        );
    if step > 0 {
        body = body.child(
            press("setup-back", "Back", |m, _| back(m))
                .absolute(64. + bw + 20., 595.)
                .size(70., 56.)
                .child(txt("Back", 14., WHITE)),
        );
    }
    if !m.message.is_empty() {
        body = body.child(txt(&m.message, 15., "#ff786e").absolute(64., 673.))
    }
    el().size(w, h).fill(c(BG)).child(body).child(
        el().absolute(0., 45.)
            .size(w, 2.)
            .fill(c("#191919"))
            .child(el().size(w * (step + 1) as f32 / 3., 2.).fill(c(WHITE))),
    )
}
#[cfg(test)]
mod tests {
    use super::*;
    use rune::{Env, Runtime};
    fn click(rt: &mut Runtime<Model>, name: &str) {
        let (x, y) = rt.find(name).unwrap();
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        for _ in 0..3 {
            rt.frame(1. / 60.);
        }
    }
    #[test]
    fn failed_setup_keeps_opt_out_until_success() {
        let path = std::env::temp_dir().join(format!("synx-setup-{}.pending", std::process::id()));
        assert!(
            finish_setup(
                &path,
                false,
                || Ok(()),
                |_| Err(std::io::Error::other("denied"))
            )
            .is_err()
        );
        assert_eq!(std::fs::read(&path).unwrap(), b"off");
        finish_setup(
            &path,
            false,
            || Ok(()),
            |enabled| {
                assert!(!enabled);
                Ok(())
            },
        )
        .unwrap();
        assert!(!path.exists());
    }
    #[test]
    fn wizard_keeps_choices_until_finish() {
        for size in [(940., 626.), (1280., 800.), (1920., 1080.)] {
            let (tx, rx) = std::sync::mpsc::channel();
            let (ready, done) = std::sync::mpsc::channel();
            let mut m = Model::new(tx, Settings::default());
            m.setup = Some(Setup::new(ready));
            let mut rt = Runtime::new(
                m,
                super::super::view,
                size,
                Env {
                    system_dark: true,
                    scale: 1.,
                },
            );
            for _ in 0..3 {
                rt.frame(1. / 60.);
            }
            click(&mut rt, "setup-desktop");
            assert!(rt.state.draft.desktop);
            click(&mut rt, "setup-next");
            click(&mut rt, "setup-fps-120");
            click(&mut rt, "setup-next");
            click(&mut rt, "setup-no");
            click(&mut rt, "setup-tray");
            click(&mut rt, "Quit");
            click(&mut rt, "setup-back");
            assert_eq!(rt.state.setup.as_ref().unwrap().step, 1);
            assert!(!rt.state.setup.as_ref().unwrap().startup);
            assert!(rt.state.draft.startup_tray);
            assert_eq!(rt.state.draft.close, Close::Quit);
            assert_eq!(rt.state.draft.fps, 120);
            assert_eq!(rt.state.applied, Settings::default());
            assert!(rx.try_recv().is_err() && done.try_recv().is_err());
        }
    }
}
