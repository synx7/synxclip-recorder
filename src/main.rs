#![windows_subsystem = "windows"]
mod cache;
mod catalog;
mod engine;
mod installer;
mod library;
mod picture;
mod startup;
mod ui;
mod updates;
mod windows;

use engine::{Command, ReplayIndicator};
use rune::{AppSpec, Tray, TrayEvent, TrayIcon, TrayItem, TraySpec};
use std::{sync::mpsc, thread, time::Duration};
use synxclip::settings::Settings;

impl ReplayIndicator {
    fn icon(self) -> TrayIcon {
        let rgba: &[u8; 32 * 32 * 4] = match self {
            Self::Buffering => include_bytes!("../assets/brand/tray-recording.rgba"),
            _ => include_bytes!("../assets/brand/tray.rgba"),
        };
        TrayIcon::rgba(32, 32, rgba.to_vec())
    }

    fn tooltip(self) -> &'static str {
        match self {
            Self::Off => "synxclip — Replay off",
            Self::Waiting => "synxclip — Waiting for a game",
            Self::Starting => "synxclip — Starting replay",
            Self::Buffering => "synxclip — Replay buffer active",
        }
    }

    fn update_tray(self, tray: &Tray) {
        if let Err(error) = tray.set_icon(self.icon()) {
            eprintln!("Failed to update replay indicator: {error:?}");
        }
        tray.set_tooltip(self.tooltip());
    }
}

#[test]
fn only_buffering_has_a_red_tray_badge() {
    use ReplayIndicator::*;
    assert_eq!(Off.icon(), Waiting.icon());
    assert_eq!(Off.icon(), Starting.icon());
    let active = Buffering.icon();
    let idle = Off.icon();
    let center = (23 * 32 + 23) * 4;
    assert_eq!(&active.rgba[center..center + 4], &[255, 40, 59, 255]);
    assert_ne!(active, idle);
    assert_eq!(active.rgba[..15 * 32 * 4], idle.rgba[..15 * 32 * 4]);
}

// Rune forwards later launches. It may permit another window if a process
// hangs, so also hold a session-local lock for the recorder's lifetime.
fn recorder_lock() -> std::io::Result<std::fs::File> {
    use windows_sys::Win32::System::RemoteDesktop::ProcessIdToSessionId;
    let mut session = 0;
    if unsafe { ProcessIdToSessionId(std::process::id(), &mut session) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    let dir = synxclip::settings::root();
    std::fs::create_dir_all(&dir)?;
    let file = std::fs::File::options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(dir.join(format!("recorder-{session}.lock")))?;
    file.try_lock()?;
    Ok(file)
}

fn main() {
    rune::set_app_icon_resource(1);
    let test = std::env::args().any(|a| a == "--check-lifecycle");
    if !test && installer::handled() {
        return;
    }
    let _lock = if test {
        None
    } else {
        if !rune::single_instance("local.synxclip.recorder") {
            return;
        }
        match recorder_lock() {
            Ok(lock) => Some(lock),
            Err(error) => {
                eprintln!("Cannot start another recorder: {error}");
                return;
            }
        }
    };
    let (tx, rx) = mpsc::channel();
    let first = !test && installer::first_run();
    let (ready, configured) = mpsc::channel();
    let mut discover_later = false;
    let cfg = if test {
        Settings::default()
    } else {
        let mut cfg = Settings::load();
        // Saved automatic targets can start without waiting for launcher drives.
        discover_later = cfg.auto && !cfg.desktop && cfg.game.is_absolute();
        if !discover_later {
            let installed = catalog::scan(None);
            cfg.include_detected(installed.iter().map(|g| &g.path));
        }
        cfg
    };
    let mut spec = AppSpec::without_init("synxclip", (1280., 800.), ui::view);
    spec.poll = Some(ui::poll);
    spec.on_key = Some(ui::on_key);
    spec.min_size = Some((940., 626.));
    spec.fonts = &[
        include_bytes!("../assets/ArchivoRegular.ttf"),
        include_bytes!("../assets/ArchivoMedium.ttf"),
        include_bytes!("../assets/ArchivoExpanded.ttf"),
        include_bytes!("../assets/ArchivoSemiExpanded.ttf"),
    ];
    spec.families = ("Archivo, Inter", "Consolas");
    let mut model = ui::Model::new(tx.clone(), cfg.clone());
    if first {
        model.setup = Some(ui::Setup::new(ready.clone()));
    }
    let (control, updater) = updates::channel(!first && !cfg.disable_updates);
    if !test {
        model.updater = Some(control);
    }
    if !first
        && !test
        && let Err(error) = startup::initialize()
    {
        model.message = format!("Could not configure Start with Windows: {error}");
    }
    let mut app = spec
        .with_state(model)
        .on_open_args(|s, launch, _| {
            let settings = launch.args.iter().any(|a| a == "--settings");
            if s.setup.is_some() {
                if let Some(handle) = &s.handle {
                    handle.open();
                }
            } else if settings || !launch.args.iter().any(|a| a == "--startup") {
                let _ = s.tx.send(Command::Open(settings));
            }
        })
        .titlebar(rune::Titlebar::new(46.0).controls(false))
        .on_close_request(|s, tx| {
            use synxclip::settings::Close;
            s.library.pause();
            if s.setup.is_some() {
                tx.quit();
                return rune::CloseResponse::Defer;
            }
            match s.applied.close {
                Close::Taskbar => {
                    tx.minimize();
                    rune::CloseResponse::Defer
                }
                Close::Quit => {
                    tx.quit();
                    rune::CloseResponse::Defer
                }
                Close::Tray => rune::CloseResponse::Close,
            }
        })
        .on_close(|s, _| {
            // Closing to the tray must not leave a shortcut or number editor
            // suppressing the global Alt+F9 toggle.
            s.cancel_edit();
            let _ = s.tx.send(Command::Preview(None));
            s.clear_catalog();
            s.set_preview_demand(Default::default());
            s.library.clear();
            s.clear_previews();
        })
        .keep_running()
        .release_gpu_when_closed()
        .release_gpu_when_minimized(Duration::from_secs(30));
    let refresh = app.handle();
    app = app.on_window(move |_| {
        let callback = refresh.clone();
        refresh.update(move |m, _| {
            m.handle = Some(callback);
            if m.setup.is_some() {
                return;
            }
            m.reload();
            m.window_opened();
            m.update_preview();
            m.load_catalog();
        });
    });
    let handle = app.handle();
    let menu = TraySpec::new(
        "local.synxclip.recorder",
        "synxclip",
        ReplayIndicator::Off.icon(),
    )
    .tooltip(ReplayIndicator::Off.tooltip())
    .menu(vec![
        TrayItem::action("open", "Open synxclip"),
        TrayItem::action("save", "Save clip"),
        TrayItem::action("stop", "Stop replay"),
        TrayItem::Separator,
        TrayItem::action("quit", "Quit"),
    ]);
    let actions = tx.clone();
    let tray = Tray::new(menu, move |event| match event {
        TrayEvent::Activate { .. } => handle.open(),
        TrayEvent::Menu(id) => match id.as_str() {
            "open" => handle.open(),
            "save" => {
                let _ = actions.send(Command::Save);
            }
            "stop" => {
                let _ = actions.send(Command::Stop);
            }
            "quit" => handle.quit(),
            _ => {}
        },
        _ => {}
    });
    if tray.is_ok()
        && !first
        && !std::env::args().any(|a| a == "--show")
        && (cfg.startup_tray || test || std::env::args().any(|a| a == "--startup"))
        && !std::env::args().any(|a| a == "--settings")
    {
        app = app.windowless();
    }
    if tray.is_err() {
        app = app.on_close(|_, tx| tx.quit());
    }
    let handle = app.handle();
    let updates = (!test).then(|| updater.run(handle.clone()));
    let worker = if test {
        thread::spawn(move || {
            for action in ["cold", "open", "close", "reopen", "release"] {
                match action {
                    "open" | "reopen" => handle.open(),
                    "close" | "release" => handle.close(),
                    _ => {}
                }
                thread::sleep(Duration::from_secs(3));
                eprintln!(
                    "{action} visible={} error={:?}",
                    handle.is_visible(),
                    handle.window_error()
                );
            }
            handle.quit();
        })
    } else {
        let tx = tx.clone();
        let tray = tray.ok();
        thread::spawn(move || {
            // No audio, hotkeys or capture session before setup completes.
            let cfg = if first {
                let Ok(Some(cfg)) = configured.recv() else {
                    return;
                };
                cfg
            } else {
                cfg
            };
            engine::run(handle, rx, tx, cfg, discover_later, |state| {
                if let Some(tray) = &tray {
                    state.update_tray(tray);
                }
            })
        })
    };
    // Rune's default fast exit terminates the process before the recorder
    // worker, library and updater can flush. Ask it to return from run() so
    // the explicit shutdown sequence below always executes.
    rune::orderly_exit();
    app.run();
    let _ = ready.send(None);
    library::shutdown();
    drop(updates);
    let _ = tx.send(Command::Quit);
    let _ = worker.join();
}
