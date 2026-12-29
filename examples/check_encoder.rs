use std::{env, path::Path};
fn main() -> Result<(), String> {
    let args: Vec<_> = env::args().skip(1).collect();
    let path = args
        .first()
        .ok_or("Usage: check_encoder OUTPUT.mp4 [speed] [seconds]")?;
    let speed = args
        .get(1)
        .map(|s| s.parse::<i32>())
        .transpose()
        .map_err(|e| e.to_string())?
        .unwrap_or(-1);
    let secs = args
        .get(2)
        .map(|s| s.parse::<u64>())
        .transpose()
        .map_err(|e| e.to_string())?
        .unwrap_or(5)
        .clamp(2, 120);
    if args.iter().any(|a| a == "--split" || a == "--mixed") {
        let cfg = synxclip::settings::Settings {
            audio: 3,
            separate_audio: args.iter().any(|a| a == "--split"),
            speed,
            ..Default::default()
        };
        let mut session = synxclip::capture::Session::start(0, &cfg);
        std::thread::sleep(std::time::Duration::from_secs(secs));
        let start = std::time::Instant::now();
        session.pending_save()?().write_mp4(Path::new(path))?;
        println!(
            "save_ms={} bytes={}",
            start.elapsed().as_millis(),
            session.stats().1
        );
        if !session.stop() {
            return Err(session.note());
        }
        Ok(())
    } else if args.iter().any(|a| a == "--preview") {
        preview_test(Path::new(path), speed, secs)
    } else {
        synxclip::capture::smoke(Path::new(path), speed, secs)
    }
}

// Exercise the real preview mailbox, audio readiness and muxer using only
// generated frames and synthetic audio. No screen or device is opened.
fn preview_test(path: &Path, speed: i32, secs: u64) -> Result<(), String> {
    use std::{
        sync::{Arc, atomic::AtomicBool, mpsc},
        time::{Duration, Instant},
    };
    use synxclip::{capture::Session, settings::Settings};
    let mut session = Session::start(
        0,
        &Settings {
            speed,
            height: 1080,
            ..Default::default()
        },
    );
    let (tx, rx) = mpsc::channel();
    let busy = Arc::new(AtomicBool::new(false));
    session.configure_preview(30, &busy, || {
        Box::new(move || {
            let _ = tx.send(());
        })
    });
    let start = Instant::now();
    let mut stamps = Vec::new();
    while start.elapsed() < Duration::from_secs(secs) && !session.finished() {
        if rx.recv_timeout(Duration::from_secs(1)).is_ok() && session.take_preview(true).is_some() {
            stamps.push(Instant::now());
        }
    }
    if stamps.len() < 2 {
        return Err(format!("Preview failed. {}", session.note()));
    }
    let hz = (stamps.len() - 1) as f64
        / stamps
            .last()
            .unwrap()
            .duration_since(stamps[0])
            .as_secs_f64();
    let begin = Instant::now();
    let save = session.pending_save()?;
    let snapshot = begin.elapsed();
    let clip = save();
    let ready = begin.elapsed();
    clip.write_mp4(path)?;
    println!(
        "preview={hz:.2} fps, snapshot={snapshot:?}, ready={ready:?}, published={:?}",
        begin.elapsed()
    );
    if !session.stop() {
        return Err(session.note());
    }
    Ok(())
}
