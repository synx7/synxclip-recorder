use crate::{
    replay::{Replay, Snapshot},
    settings::Settings,
};
use std::{
    ffi::{CStr, c_char, c_void},
    path::Path,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, AtomicI32, AtomicI64, AtomicU8, AtomicU64, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

type Stop = extern "C" fn(*mut c_void) -> i32;
type Status = extern "C" fn(*mut c_void, *const c_char);
unsafe extern "C" {
    fn clip_video(
        hwnd: usize,
        fps: i32,
        kbps: i32,
        speed: i32,
        height: i32,
        borderless: i32,
        ctx: *mut c_void,
        stop: Stop,
        packet: Option<extern "C" fn(*mut c_void, *const u8, usize, i64, i64, i32, i32, i32)>,
        status: Status,
        preview: extern "C" fn(*mut c_void, *const u8, u32) -> i32,
    ) -> i32;
    fn clip_audio(
        source: i32,
        gains: extern "C" fn(*mut c_void) -> u64,
        source_now: extern "C" fn(*mut c_void) -> i32,
        ctx: *mut c_void,
        stop: Stop,
        packet: extern "C" fn(*mut c_void, *const u8, usize, i64, i64),
        status: Status,
    ) -> i32;
}
struct Context {
    stop: AtomicBool,
    replay: Mutex<Replay>,
    note: Mutex<String>,
    audio_warning: Mutex<String>,
    frames: AtomicU64,
    audio: AtomicU64,
    audio_end: AtomicI64,
    audio_source: AtomicI32,
    gains: AtomicU64,
    preview_fps: AtomicU8,
    preview_busy: OnceLock<Arc<AtomicBool>>,
    preview_ready: OnceLock<Box<dyn Fn() + Send + Sync>>,
    preview: Mutex<Option<Vec<u8>>>,
}
// Each native invocation owns an Arc for the entire blocking call. No callback outlives that call.
extern "C" fn stopping(ctx: *mut c_void) -> i32 {
    let c = unsafe { &*ctx.cast::<Context>() };
    c.stop.load(Ordering::Acquire) as i32
}
extern "C" fn status(ctx: *mut c_void, msg: *const c_char) {
    let c = unsafe { &*ctx.cast::<Context>() };
    let msg = unsafe { CStr::from_ptr(msg) }
        .to_string_lossy()
        .into_owned();
    eprintln!("{msg}");
    *c.note.lock().unwrap() = msg;
}
extern "C" fn audio_status(ctx: *mut c_void, msg: *const c_char) {
    let c = unsafe { &*ctx.cast::<Context>() };
    let msg = unsafe { CStr::from_ptr(msg) }.to_string_lossy();
    *c.audio_warning.lock().unwrap() = msg.into_owned();
}

// Retry only the selected source. Stop remains owned by video and the user's controls.
fn run_audio(stop: &AtomicBool, mut attempt: impl FnMut() -> i32) -> i32 {
    let mut delay = 1;
    while !stop.load(Ordering::Acquire) {
        if attempt() == 0 {
            break;
        }
        for _ in 0..delay * 10 {
            if stop.load(Ordering::Acquire) {
                return 0;
            }
            thread::sleep(Duration::from_millis(100));
        }
        delay = (delay * 2).min(8);
    }
    0
}

// A null pointer queries demand. Copy only the small mapped surface, never
// the game frame. One slot bounds memory even when the UI is slow.
extern "C" fn preview(ctx: *mut c_void, ptr: *const u8, pitch: u32) -> i32 {
    let c = unsafe { &*ctx.cast::<Context>() };
    let fps = c.preview_fps.load(Ordering::Relaxed);
    if fps == 0 {
        return 0;
    }
    if ptr.is_null()
        && c.preview_busy
            .get()
            .is_some_and(|busy| busy.load(Ordering::Acquire))
    {
        return -1;
    }
    if !ptr.is_null()
        && pitch >= 640 * 4
        && let Ok(mut slot) = c.preview.try_lock()
        && slot.is_none()
    {
        let mut bytes = Vec::with_capacity(640 * 360 * 4);
        for y in 0..360 {
            // SAFETY: held by the native Map/Unmap pair for the callback.
            bytes.extend_from_slice(unsafe {
                std::slice::from_raw_parts(ptr.add(y * pitch as usize), 640 * 4)
            });
        }
        *slot = Some(bytes);
        drop(slot);
        if let Some(ready) = c.preview_ready.get() {
            ready();
        }
    }
    i32::from(fps)
}
extern "C" fn video(
    ctx: *mut c_void,
    data: *const u8,
    len: usize,
    pts: i64,
    dur: i64,
    key: i32,
    w: i32,
    h: i32,
) {
    let c = unsafe { &*ctx.cast::<Context>() };
    if data.is_null() || len == 0 {
        return;
    }
    c.replay.lock().unwrap().video(
        unsafe { std::slice::from_raw_parts(data, len) },
        pts,
        dur,
        key != 0,
        w as u32,
        h as u32,
    );
    c.frames.fetch_add(1, Ordering::Relaxed);
}
extern "C" fn audio(ctx: *mut c_void, data: *const u8, len: usize, pts: i64, dur: i64) {
    let c = unsafe { &*ctx.cast::<Context>() };
    if data.is_null() || len == 0 {
        return;
    }
    c.replay
        .lock()
        .unwrap()
        .audio(unsafe { std::slice::from_raw_parts(data, len) }, pts, dur);
    let end = pts.saturating_add(dur);
    let mut previous = c.audio_end.load(Ordering::Relaxed);
    while end > previous {
        match c
            .audio_end
            .compare_exchange_weak(previous, end, Ordering::Release, Ordering::Relaxed)
        {
            Ok(_) => break,
            Err(current) => previous = current,
        }
    }
    c.audio.fetch_add(1, Ordering::Relaxed);
}
// Both gains are read together once per AAC block. Unity is exactly 65536.
fn levels(db: [i32; 2]) -> u64 {
    let [a, b] = db.map(|d| {
        if d <= -60 {
            0
        } else {
            (65536. * 10_f64.powf(d as f64 / 20.)).round() as u64
        }
    });
    a | (b << 32)
}
extern "C" fn gains(ctx: *mut c_void) -> u64 {
    unsafe { &*ctx.cast::<Context>() }
        .gains
        .load(Ordering::Relaxed)
}
extern "C" fn audio_source(ctx: *mut c_void) -> i32 {
    unsafe { &*ctx.cast::<Context>() }
        .audio_source
        .load(Ordering::Acquire)
}
fn game_borderless(hwnd: usize, s: &Settings) -> bool {
    // Game capture should never surprise the player with Windows' yellow
    // indicator. Full-desktop capture keeps its own system indicator.
    !s.desktop && hwnd != 0 && hwnd != usize::MAX
}

#[test]
fn game_capture_always_requests_borderless_but_desktop_does_not() {
    let mut cfg = Settings::default();
    assert!(game_borderless(42, &cfg));
    assert!(!game_borderless(usize::MAX, &cfg));
    assert!(!game_borderless(0, &cfg));
    cfg.desktop = true;
    assert!(!game_borderless(42, &cfg));
}

pub struct Session {
    ctx: Arc<Context>,
    pub hwnd: usize,
    threads: Vec<JoinHandle<i32>>,
}
impl Session {
    pub fn start(hwnd: usize, s: &Settings) -> Self {
        Self::spawn(hwnd, s, false)
    }
    pub fn window_preview(hwnd: usize, fps: u8, hide_game_border: bool) -> Self {
        assert!(hwnd != 0 && hwnd != usize::MAX);
        Self::spawn(
            hwnd,
            &Settings {
                fps: i32::from(fps),
                hide_game_border,
                audio: 0,
                ..Settings::default()
            },
            true,
        )
    }
    fn spawn(hwnd: usize, s: &Settings, preview_only: bool) -> Self {
        let (fps, kbps, speed, source) =
            (s.fps, s.kbps, s.speed, if hwnd == 0 { -1 } else { s.audio });
        let ctx = Arc::new(Context {
            stop: AtomicBool::new(false),
            replay: Mutex::new(Replay::new(s.seconds, s.cap())),
            note: Mutex::new(String::new()),
            audio_warning: Mutex::new(String::new()),
            frames: AtomicU64::new(0),
            audio: AtomicU64::new(0),
            audio_end: AtomicI64::new(0),
            audio_source: AtomicI32::new(source),
            gains: AtomicU64::new(levels(s.gains)),
            preview_fps: AtomicU8::new(0),
            preview_busy: OnceLock::new(),
            preview_ready: OnceLock::new(),
            preview: Mutex::new(None),
        });
        let mut threads = Vec::new();
        let c = ctx.clone();
        let height = s.height as i32;
        let borderless = game_borderless(hwnd, s);
        // A sentinel is never sufficient on its own to authorize screen recording.
        if hwnd == usize::MAX && (!s.desktop || s.auto) {
            *ctx.note.lock().unwrap() = "Start full desktop capture manually.".into();
            ctx.stop.store(true, Ordering::Release);
            return Self { ctx, hwnd, threads };
        }
        threads.push(thread::spawn(move || {
            let code = unsafe {
                clip_video(
                    hwnd,
                    fps,
                    kbps,
                    speed,
                    height,
                    i32::from(borderless),
                    Arc::as_ptr(&c).cast_mut().cast(),
                    stopping,
                    if preview_only { None } else { Some(video) },
                    status,
                    preview,
                )
            };
            c.stop.store(true, Ordering::Release);
            code
        }));
        if !preview_only {
            let c = ctx.clone();
            threads.push(thread::spawn(move || {
                while !c.stop.load(Ordering::Acquire) {
                    let mut selected = c.audio_source.load(Ordering::Acquire);
                    if selected == 0 {
                        thread::sleep(Duration::from_millis(50));
                        continue;
                    }
                    run_audio(&c.stop, || {
                        selected = c.audio_source.load(Ordering::Acquire);
                        if selected == 0 {
                            return 0;
                        }
                        unsafe {
                            clip_audio(
                                selected,
                                gains,
                                audio_source,
                                Arc::as_ptr(&c).cast_mut().cast(),
                                stopping,
                                audio,
                                audio_status,
                            )
                        }
                    });
                }
                0
            }));
        }
        Self { ctx, hwnd, threads }
    }
    pub fn finished(&self) -> bool {
        self.ctx.stop.load(Ordering::Acquire)
    }
    pub fn audio_warning(&self) -> String {
        self.ctx.audio_warning.lock().unwrap().clone()
    }
    pub fn note(&self) -> String {
        self.ctx.note.lock().unwrap().clone()
    }
    pub fn configure_preview(
        &self,
        fps: u8,
        busy: &Arc<AtomicBool>,
        ready: impl FnOnce() -> Box<dyn Fn() + Send + Sync>,
    ) {
        self.ctx.preview_busy.get_or_init(|| busy.clone());
        self.ctx.preview_ready.get_or_init(ready);
        self.ctx.preview_fps.store(fps, Ordering::Relaxed);
        if fps == 0 {
            self.ctx.preview.lock().unwrap().take();
        }
    }
    pub fn take_preview(&self, deliver: bool) -> Option<Vec<u8>> {
        let mut data = self.ctx.preview.lock().unwrap().take()?;
        if !deliver {
            return None;
        }
        for px in data.as_chunks_mut::<4>().0 {
            px.swap(0, 2);
            px[3] = 255;
        }
        Some(data)
    }
    pub fn height(&self) -> u16 {
        self.ctx.replay.lock().unwrap().height()
    }
    pub fn stats(&self) -> (f64, usize) {
        let ring = self.ctx.replay.lock().unwrap();
        (ring.seconds(), ring.bytes())
    }
    pub fn snapshot(&self) -> Result<Snapshot, String> {
        self.ctx.replay.lock().unwrap().snapshot()
    }
    pub fn pending_save(&self) -> Result<impl FnOnce() -> Snapshot + Send + use<>, String> {
        let mut saved = self.snapshot()?;
        let ctx = self.ctx.clone();
        let audio = self.threads.len() > 1;
        Ok(move || {
            if audio {
                // AAC trails video by a few blocks. Wait only until this
                // snapshot's boundary is covered, with a bounded fallback for
                // a missing or disconnected device.
                let end = saved.video_end();
                let deadline = Instant::now() + Duration::from_millis(200);
                while ctx.audio_end.load(Ordering::Acquire) < end && Instant::now() < deadline {
                    thread::sleep(Duration::from_millis(5));
                }
                ctx.replay.lock().unwrap().finish_audio(&mut saved);
            }
            saved
        })
    }
    pub fn resize(&self, cfg: &Settings) {
        self.set_gains(cfg);
        self.ctx
            .replay
            .lock()
            .unwrap()
            .set_limits(cfg.seconds, cfg.cap());
    }
    pub fn set_gains(&self, cfg: &Settings) {
        self.set_gains_values(cfg.gains);
    }
    pub fn set_gains_values(&self, gains: [i32; 2]) {
        self.ctx.gains.store(levels(gains), Ordering::Relaxed);
    }
    pub fn set_audio(&self, cfg: &Settings) {
        self.ctx.audio_source.store(cfg.audio, Ordering::Release);
    }
    pub fn stop(&mut self) -> bool {
        self.ctx.stop.store(true, Ordering::Release);
        let mut ok = !self.threads.is_empty();
        for t in self.threads.drain(..) {
            ok &= matches!(t.join(), Ok(0));
        }
        ok
    }
}
impl Drop for Session {
    fn drop(&mut self) {
        self.stop();
    }
}

pub fn smoke(path: &Path, speed: i32, seconds: u64) -> Result<(), String> {
    let config = Settings {
        speed,
        ..Default::default()
    };
    let start = Instant::now();
    let mut session = Session::start(0, &config);
    while !session.finished() && start.elapsed() < Duration::from_secs(seconds) {
        thread::sleep(Duration::from_millis(50));
    }
    if !session.stop() {
        return Err(format!("Native capture failed: {}", session.note()));
    }
    let frames = session.ctx.frames.load(Ordering::Relaxed);
    let packets = session.ctx.audio.load(Ordering::Relaxed);
    let (length, bytes) = session.stats();
    eprintln!(
        "speed={speed} frames={frames} audio={packets} duration={length:.3} bytes={bytes} elapsed={:.3}",
        start.elapsed().as_secs_f64()
    );
    if frames < 2 || packets < 2 || length < 1.0 {
        return Err("Incomplete synthetic replay".into());
    }
    session.snapshot()?.write_mp4(path)
}

#[test]
fn gain_channels_are_independent() {
    assert_eq!(levels([0, 0]), 65536 | (65536 << 32));
    let both = levels([-60, 6]);
    assert_eq!(both as u32, 0);
    assert!((130700..131000).contains(&(both >> 32)));
    assert_eq!(levels([6, -60]), both >> 32);
}

#[test]
#[ignore = "Windows hardware encoder required"]
fn live_previews_are_opt_in_and_stop() {
    let mut s = Session::start(0, &Settings::default());
    thread::sleep(Duration::from_millis(650));
    assert!(s.take_preview(true).is_none());
    let (tx, rx) = std::sync::mpsc::channel();
    let busy = Arc::new(AtomicBool::new(true));
    s.configure_preview(30, &busy, || {
        Box::new(move || {
            let _ = tx.send(());
        })
    });
    assert!(rx.recv_timeout(Duration::from_millis(330)).is_err());
    busy.store(false, Ordering::Release);
    let mut frames = vec![];
    let start = Instant::now();
    while frames.len() < 12 && start.elapsed() < Duration::from_secs(4) {
        rx.recv_timeout(Duration::from_secs(2))
            .expect("preview ready");
        if let Some(frame) = s.take_preview(true) {
            frames.push(frame);
        }
    }
    assert_eq!(frames.len(), 12, "{}", s.note());
    assert!(start.elapsed() < Duration::from_secs(2));
    assert_eq!(frames[0].len(), 640 * 360 * 4);
    assert_ne!(&frames[0][..4], &frames[1][..4]);
    s.configure_preview(0, &busy, || unreachable!());
    thread::sleep(Duration::from_millis(700));
    assert!(s.take_preview(true).is_none());
    assert!(s.stop());
    assert!(s.stats().0 > 1.);
}

#[test]
fn failed_audio_retries_without_ending_the_video_session() {
    let stop = AtomicBool::new(false);
    let mut attempts = 0;
    run_audio(&stop, || {
        attempts += 1;
        if attempts == 1 { -1 } else { 0 }
    });
    assert_eq!(attempts, 2);
    assert!(!stop.load(Ordering::Acquire));
    run_audio(&stop, || {
        stop.store(true, Ordering::Release);
        -1
    });
    assert!(stop.load(Ordering::Acquire));
}
