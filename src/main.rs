#![windows_subsystem = "windows"]
mod engine;
mod library;
mod picture;
mod ui;
mod windows;

use engine::Command;
use rune::{AppSpec, Tray, TrayEvent, TrayIcon, TrayItem, TraySpec};
use std::{sync::mpsc, thread, time::Duration};
use synxclip::settings::Settings;

fn icon() -> TrayIcon {
    TrayIcon::rgba(32, 32, include_bytes!("../assets/brand/tray.rgba").to_vec())
}
fn main() {
    rune::set_app_icon_resource(1);
    let test = std::env::args().any(|a| a == "--check-lifecycle");
    let (tx, rx) = mpsc::channel();
    let cfg = if test {
        Settings::default()
    } else {
        Settings::load()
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
    let mut app = spec
        .with_state(ui::Model::new(tx.clone(), cfg.clone()))
        .titlebar(rune::Titlebar::new(46.0).controls(false))
        .on_close_request(|s, tx| {
            use synxclip::settings::Close;
            s.library.pause();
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
            s.library.clear();
            s.clear_previews();
        })
        .keep_running()
        .release_gpu_when_closed();
    let refresh = app.handle();
    app = app.on_window(move |_| {
        let callback = refresh.clone();
        refresh.update(move |m, _| {
            m.handle = Some(callback);
            m.reload();
            m.window_opened();
        });
    });
    let handle = app.handle();
    let menu = TraySpec::new("local.synxclip.recorder", "synxclip", icon())
        .tooltip("synxclip")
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
    if tray.is_ok() && (cfg.startup_tray || test) && !std::env::args().any(|a| a == "--settings") {
        app = app.windowless();
    }
    if tray.is_err() {
        app = app.on_close(|_, tx| tx.quit());
    }
    let handle = app.handle();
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
        thread::spawn(move || engine::run(handle, rx, tx, cfg))
    };
    app.run();
    let _ = tx.send(Command::Quit);
    let _ = worker.join();
    drop(tray);
}
