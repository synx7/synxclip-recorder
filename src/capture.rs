use crate::{
    replay::{Replay, Snapshot},
    settings::Settings,
};
use std::{
    ffi::{CStr, c_char, c_void},
    path::Path,
    sync::{
        Arc, Condvar, Mutex, OnceLock,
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
        excluded: *const u16,
        window: usize,
        split: i32,
        gains: extern "C" fn(*mut c_void) -> u64,
        source_now: extern "C" fn(*mut c_void) -> i32,
        ctx: *mut c_void,
        stop: Stop,
        packet: extern "C" fn(*mut c_void, *const u8, usize, i64, i64, i32),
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
    // Both change under the `replay` lock, so `audio_ready` cannot miss one.
    audio_end: [AtomicI64; 2],
    audio_open: AtomicBool,
    audio_ready: Condvar,
    audio_source: AtomicI32,
    // Null-terminated executable names with an empty one last, as clip_audio
    // expects. Changes under the `replay` lock.
    excluded: Mutex<Arc<[u16]>>,
    split: AtomicBool,
    // One audio worker owns each encoder until clip_audio returns. Reject
    // its delayed output, including drain packets, across routing changes.
    reset_audio: AtomicBool,
    gains: AtomicU64,
    preview_fps: AtomicU8,
    preview_busy: OnceLock<Arc<AtomicBool>>,
    preview_ready: OnceLock<Box<dyn Fn() + Send + Sync>>,
    preview: Mutex<Option<Vec<u8>>>,
}
fn excluded_names(cfg: &Settings) -> Arc<[u16]> {
    cfg.exclude_apps
        .iter()
        .flat_map(|app| app.exe.encode_utf16().chain([0]))
        .chain([0])
        .collect()
}

impl Context {
    fn new(s: &Settings, source: i32) -> Self {
        let mut replay = Replay::new(s.seconds, s.cap());
        replay.set_split(s.separate_audio);
        Self {
            stop: AtomicBool::new(false),
            replay: Mutex::new(replay),
            note: Mutex::new(String::new()),
            audio_warning: Mutex::new(String::new()),
            frames: AtomicU64::new(0),
            audio: AtomicU64::new(0),
            audio_end: Default::default(),
            audio_open: AtomicBool::new(source != 0),
            audio_ready: Condvar::new(),
            audio_source: AtomicI32::new(source),
            split: AtomicBool::new(s.separate_audio),
            excluded: Mutex::new(excluded_names(s)),
            reset_audio: AtomicBool::new(false),
            gains: AtomicU64::new(levels(s.gains)),
            preview_fps: AtomicU8::new(0),
            preview_busy: OnceLock::new(),
            preview_ready: OnceLock::new(),
            preview: Mutex::new(None),
        }
    }
    fn begin_audio(&self) -> (i32, Arc<[u16]>, i32) {
        let _ring = self.replay.lock().unwrap();
        self.reset_audio.store(false, Ordering::Release);
        (
            self.audio_source.load(Ordering::Acquire),
            self.excluded.lock().unwrap().clone(),
            self.split.load(Ordering::Relaxed) as i32,
        )
    }
    // Called with the replay lock held. A fast encoder must not end the
    // bounded save wait while another enabled track is still catching up.
    fn waiting_for_audio(&self, end: i64) -> bool {
        let inputs = self.audio_source.load(Ordering::Relaxed).abs();
        let tracks = if self.split.load(Ordering::Relaxed) {
            inputs
        } else {
            i32::from(inputs != 0)
        };
        self.audio_end
            .iter()
            .enumerate()
            .any(|(i, at)| tracks & (1 << i) != 0 && at.load(Ordering::Relaxed) < end)
    }
    // While audio is closed no packet can arrive, so a save must not wait.
    fn set_audio_open(&self, open: bool) {
        if self.audio_open.load(Ordering::Acquire) != open {
            let ring = self.replay.lock().unwrap();
            self.audio_open.store(open, Ordering::Release);
            drop(ring);
            self.audio_ready.notify_all();
        }
    }
    // AAC trails video by a few blocks. Wait until audio covers the saved
    // video, audio closes, or `limit` passes. The wait releases the ring lock.
    fn finish_save(&self, mut saved: Snapshot, limit: Duration) -> Snapshot {
        let end = saved.video_end();
        let (ring, _) = self
            .audio_ready
            .wait_timeout_while(self.replay.lock().unwrap(), limit, |_| {
                self.audio_open.load(Ordering::Acquire) && self.waiting_for_audio(end)
            })
            .unwrap();
        ring.finish_audio(&mut saved);
        drop(ring);
        saved
    }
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
    {
        let notify = slot.is_none();
        let mut bytes = slot
            .take()
            .unwrap_or_else(|| Vec::with_capacity(640 * 360 * 4));
        bytes.clear();
        for y in 0..360 {
            // SAFETY: held by the native Map/Unmap pair for the callback.
            bytes.extend_from_slice(unsafe {
                std::slice::from_raw_parts(ptr.add(y * pitch as usize), 640 * 4)
            });
        }
        *slot = Some(bytes);
        drop(slot);
        if notify && let Some(ready) = c.preview_ready.get() {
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
extern "C" fn audio(ctx: *mut c_void, data: *const u8, len: usize, pts: i64, dur: i64, track: i32) {
    let c = unsafe { &*ctx.cast::<Context>() };
    if data.is_null() || len == 0 || !(0..=1).contains(&track) {
        return;
    }
    let mut ring = c.replay.lock().unwrap();
    if c.reset_audio.load(Ordering::Acquire) {
        return;
    }
    ring.audio_track(
        track as usize,
        unsafe { std::slice::from_raw_parts(data, len) },
        pts,
        dur,
    );
    c.audio_end[track as usize].fetch_max(pts.saturating_add(dur), Ordering::Release);
    drop(ring);
    c.audio_ready.notify_all();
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
    let c = unsafe { &*ctx.cast::<Context>() };
    if c.reset_audio.load(Ordering::Acquire) {
        return 0;
    }
    c.audio_source.load(Ordering::Acquire)
}
fn source_for(hwnd: usize, inputs: i32) -> i32 {
    // Synthetic sessions must never open real devices, even on live edits.
    if hwnd == 0 { -inputs } else { inputs }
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
        let (fps, kbps, speed) = (s.fps, s.kbps, s.speed);
        let source = source_for(hwnd, s.audio_inputs());
        let ctx = Arc::new(Context::new(s, source));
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
                    if c.audio_source.load(Ordering::Acquire) == 0 {
                        c.set_audio_open(false);
                        // Check again after taking any locks. A concurrent change
                        // or stop leaves a wake token even if it beats park().
                        if !c.stop.load(Ordering::Acquire)
                            && c.audio_source.load(Ordering::Acquire) == 0
                        {
                            thread::park();
                        }
                        continue;
                    }
                    run_audio(&c.stop, || {
                        let (selected, excluded, split) = c.begin_audio();
                        if selected == 0 {
                            return 0;
                        }
                        c.set_audio_open(true);
                        let code = unsafe {
                            clip_audio(
                                selected,
                                excluded.as_ptr(),
                                hwnd,
                                split,
                                gains,
                                audio_source,
                                Arc::as_ptr(&c).cast_mut().cast(),
                                stopping,
                                audio,
                                audio_status,
                            )
                        };
                        c.set_audio_open(false);
                        code
                    });
                }
                c.set_audio_open(false);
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
    /// Encoded bytes held by the ring and by saves that are still in progress.
    pub fn retained_bytes(&self) -> usize {
        self.ctx.replay.lock().unwrap().retained_bytes()
    }
    pub fn snapshot(&self) -> Result<Snapshot, String> {
        self.ctx.replay.lock().unwrap().snapshot()
    }
    pub fn pending_save(&self) -> Result<impl FnOnce() -> Snapshot + Send + use<>, String> {
        self.prepare_save(false)
    }
    pub fn prepare_save(
        &self,
        queued: bool,
    ) -> Result<impl FnOnce() -> Snapshot + Send + use<>, String> {
        let saved = self.ctx.replay.lock().unwrap().snapshot_for_save(queued)?;
        let ctx = self.ctx.clone();
        Ok(move || ctx.finish_save(saved, Duration::from_millis(200)))
    }
    pub fn resize(&self, cfg: &Settings) {
        self.set_audio(cfg);
        self.ctx
            .replay
            .lock()
            .unwrap()
            .set_limits(cfg.seconds, cfg.cap());
    }
    fn wake_audio(&self) {
        if let Some(audio) = self.threads.get(1) {
            audio.thread().unpark();
        }
    }
    pub fn set_audio(&self, cfg: &Settings) {
        let c = &self.ctx;
        let next = source_for(self.hwnd, cfg.audio_inputs());
        let mut ring = c.replay.lock().unwrap();
        c.gains.store(levels(cfg.gains), Ordering::Release);
        let old = c.audio_source.load(Ordering::Relaxed);
        let excluded = excluded_names(cfg);
        let changed_filter = *c.excluded.lock().unwrap() != excluded;
        let changed_layout = c.split.load(Ordering::Relaxed) != cfg.separate_audio;
        if (next.abs() | old.abs()) & 1 == 0 && !changed_layout {
            // A filter edit while only the microphone is armed must not
            // restart that input or throw away its buffered audio.
            *c.excluded.lock().unwrap() = excluded.clone();
            if old == next {
                return;
            }
        }
        if old == next && !changed_layout && !changed_filter {
            return;
        }
        c.reset_audio.store(true, Ordering::Release);
        c.audio_source.store(next, Ordering::Release);
        *c.excluded.lock().unwrap() = excluded;
        c.split.store(cfg.separate_audio, Ordering::Relaxed);
        ring.set_split(cfg.separate_audio);
        // A mixed AAC packet cannot be unmixed. With separate tracks, keep
        // the unaffected input's entire history, including on recovery saves.
        let removed = (old.abs() & !next.abs()) | i32::from(changed_filter && old.abs() & 1 != 0);
        if cfg.separate_audio {
            for i in 0..2 {
                if removed & (1 << i) != 0 {
                    ring.discard_track(i);
                }
            }
        } else if removed != 0 {
            ring.discard_audio();
        }
        for at in &c.audio_end {
            at.store(0, Ordering::Relaxed);
        }
        drop(ring);
        c.audio_warning.lock().unwrap().clear();
        c.audio_ready.notify_all();
        self.wake_audio();
    }
    pub fn stop(&mut self) -> bool {
        self.ctx.stop.store(true, Ordering::Release);
        self.wake_audio();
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

#[cfg(test)]
fn feed(c: &Context, pts: i64, video_frame: bool) {
    let ctx = std::ptr::from_ref(c).cast_mut().cast::<c_void>();
    let data = [1u8];
    if video_frame {
        let key = i32::from(pts == 0);
        video(ctx, data.as_ptr(), 1, pts, 1_000, key, 640, 480);
    } else {
        audio(ctx, data.as_ptr(), 1, pts, 500, 0);
    }
}

#[test]
fn muting_revokes_buffered_and_delayed_mic_packets_even_after_quick_unmute() {
    for (audio, gain) in [(1, 0), (3, -60), (0, 0)] {
        let c = Arc::new(Context::new(&Settings::default(), 3));
        let session = Session {
            ctx: c.clone(),
            hwnd: 1,
            threads: vec![],
        };
        feed(&c, 0, true);
        feed(&c, 0, false);
        assert_eq!(session.snapshot().unwrap().audio_packets(), 1);
        let mut cfg = Settings {
            audio,
            gains: [0, gain],
            ..Default::default()
        };
        session.resize(&cfg);
        assert_eq!(c.audio_source.load(Ordering::Acquire), audio & 1);
        assert_eq!(session.stats().1, 1, "keep video only");
        assert_eq!(session.retained_bytes(), 1);
        feed(&c, 500, false);
        assert_eq!(session.snapshot().unwrap().audio_packets(), 0);
        cfg.audio = 3;
        cfg.gains[1] = 0;
        session.set_audio(&cfg);
        feed(&c, 500, false);
        assert_eq!(session.snapshot().unwrap().audio_packets(), 0);
        assert_eq!(c.begin_audio(), (3, [0].into(), 0));
        feed(&c, 500, false);
        assert_eq!(session.snapshot().unwrap().audio_packets(), 1);
    }
}

#[test]
fn split_waits_for_both_tracks_and_discards_only_affected_audio() {
    let mut cfg = Settings {
        audio: 3,
        separate_audio: true,
        ..Default::default()
    };
    let ctx = Arc::new(Context::new(&cfg, 3));
    let session = Session {
        ctx: ctx.clone(),
        hwnd: 1,
        threads: vec![],
    };
    let push = |index| {
        audio(
            Arc::as_ptr(&ctx).cast_mut().cast(),
            [42u8].as_ptr(),
            1,
            0,
            1000,
            index,
        )
    };
    feed(&ctx, 0, true);
    push(0);
    assert!(ctx.waiting_for_audio(1000));
    push(1);
    assert!(!ctx.waiting_for_audio(1000));
    assert_eq!(session.snapshot().unwrap().audio_packets(), 2);
    cfg.exclude_app("Spotify.exe", "Spotify", true);
    cfg.exclude_app("Liner.exe", "Liner", true);
    let names: Arc<[u16]> = "Spotify.exe\0Liner.exe\0\0".encode_utf16().collect();
    session.set_audio(&cfg);
    push(0); // stale output from the unfiltered desktop
    assert_eq!(session.snapshot().unwrap().audio_packets(), 1);
    assert_eq!(ctx.begin_audio(), (3, names.clone(), 1));
    push(0);
    assert_eq!(session.snapshot().unwrap().audio_packets(), 2);
    cfg.audio = 1;
    session.set_audio(&cfg);
    assert_eq!(session.snapshot().unwrap().audio_packets(), 1);
    cfg.separate_audio = false;
    session.set_audio(&cfg);
    assert_eq!(session.snapshot().unwrap().audio_packets(), 0);
    assert_eq!(ctx.begin_audio(), (1, names, 0));
    push(0);
    cfg.exclude_app("liner.exe", "", false);
    session.set_audio(&cfg);
    assert_eq!(session.snapshot().unwrap().audio_packets(), 0);
    assert_eq!(session.stats().1, 1);
}

#[test]
#[ignore = "Windows hardware encoder and FFmpeg required"]
fn saved_replay_after_mute_has_system_tone_but_no_mic_tone() {
    let mut cfg = Settings {
        audio: 3,
        ..Default::default()
    };
    let mut session = Session::start(0, &cfg);
    let measure = |snapshot: Snapshot, name: &str, track: &str| {
        let path =
            std::env::temp_dir().join(format!("synxclip-tones-{}-{name}.mp4", std::process::id()));
        snapshot.write_mp4(&path).unwrap();
        let output = std::process::Command::new("ffmpeg.exe")
            .args(["-v", "error", "-xerror", "-i"])
            .arg(&path)
            .args([
                "-map", track, "-ac", "1", "-ar", "48000", "-f", "f32le", "-",
            ])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        std::fs::remove_file(path).unwrap();
        let samples: Vec<_> = output
            .stdout
            .chunks_exact(4)
            .map(|x| f32::from_le_bytes(x.try_into().unwrap()) as f64)
            .collect();
        assert!(samples.len() > 24000);
        // Check every block, including the first after the encoder restarts.
        let peak = |freq: f64| {
            samples
                .chunks(2048)
                .map(|block| {
                    let (mut x, mut y) = (0., 0.);
                    for (i, sample) in block.iter().enumerate() {
                        let (s, c) = (i as f64 * freq).sin_cos();
                        x += sample * c;
                        y += sample * s;
                    }
                    x.hypot(y) / 2048.
                })
                .fold(0., f64::max)
        };
        let tones = (peak(0.1), peak(0.3));
        eprintln!("{name} system and microphone peaks {tones:?}");
        tones
    };
    thread::sleep(Duration::from_secs(2));
    let before = session.snapshot().unwrap();
    cfg.audio = 1;
    session.resize(&cfg);
    let immediate = session.snapshot().unwrap();
    assert!(immediate.video_end() >= before.video_end());
    assert_eq!(immediate.audio_packets(), 0);
    thread::sleep(Duration::from_secs(2));
    assert!(session.stop());
    let (system, mic) = measure(before, "before", "0:a:0");
    assert!(system > 0.05 && mic > 0.05);
    let (system, mic) = measure(session.snapshot().unwrap(), "after", "0:a:0");
    assert!(system > 0.05 && mic < 0.005);

    cfg.separate_audio = true;
    cfg.audio = 3;
    let mut split = Session::start(0, &cfg);
    thread::sleep(Duration::from_secs(2));
    let save = split.pending_save().unwrap();
    let desktop = save();
    let voice = split.snapshot().unwrap();
    cfg.gains[1] = -60;
    split.set_audio(&cfg);
    let after = split.snapshot().unwrap();
    assert!(split.stop());
    let (system, mic) = measure(desktop, "desktop", "0:a:0");
    assert!(system > 0.05 && mic < 0.005);
    let (system, mic) = measure(voice, "voice", "0:a:1");
    assert!(system < 0.005 && mic > 0.05);
    let (system, mic) = measure(after, "kept-desktop", "0:a:0");
    assert!(system > 0.05 && mic < 0.005);
}

#[test]
fn save_wait_ends_when_audio_covers_the_saved_video() {
    let c = Context::new(&Settings::default(), -1);
    feed(&c, 0, true);
    feed(&c, 0, false);
    let saved = c.replay.lock().unwrap().snapshot().unwrap();
    assert_eq!(saved.audio_packets(), 1);
    let start = Instant::now();
    let saved = thread::scope(|s| {
        let save = s.spawn(|| c.finish_save(saved, Duration::from_secs(20)));
        thread::sleep(Duration::from_millis(50));
        // Both callbacks need the ring lock while the save is waiting.
        feed(&c, 1_000, true);
        feed(&c, 500, false);
        feed(&c, 1_000, false);
        save.join().unwrap()
    });
    assert!(start.elapsed() < Duration::from_secs(10));
    assert_eq!(saved.video_end(), 1_000);
    assert_eq!(saved.audio_packets(), 2);
}

#[test]
fn save_wait_is_bounded_and_skipped_when_audio_is_closed() {
    let c = Context::new(&Settings::default(), -1);
    feed(&c, 0, true);
    let snapshot = || c.replay.lock().unwrap().snapshot().unwrap();

    // Open but silent: give up at the limit and keep the video.
    let limit = Duration::from_millis(60);
    let start = Instant::now();
    let saved = c.finish_save(snapshot(), limit);
    assert!(start.elapsed() >= limit);
    assert!(start.elapsed() < Duration::from_secs(10));
    assert_eq!((saved.video_end(), saved.audio_packets()), (1_000, 0));

    // Closing audio, as stop and device loss do, releases a waiting save.
    let start = Instant::now();
    let saved = snapshot();
    thread::scope(|s| {
        let save = s.spawn(|| c.finish_save(saved, Duration::from_secs(20)));
        thread::sleep(Duration::from_millis(50));
        c.set_audio_open(false);
        save.join().unwrap();
    });
    c.finish_save(snapshot(), Duration::from_secs(20));
    assert!(start.elapsed() < Duration::from_secs(10));
}

#[test]
fn preview_keeps_latest_frame_but_only_notifies_once() {
    let c = Context::new(&Settings::default(), 0);
    c.preview_fps.store(30, Ordering::Relaxed);
    let count = Arc::new(AtomicU64::default());
    let signal = count.clone();
    assert!(
        c.preview_ready
            .set(Box::new(move || {
                signal.fetch_add(1, Ordering::Relaxed);
            }))
            .is_ok()
    );
    for color in [17, 63] {
        let pixels = vec![color; 640 * 360 * 4];
        preview(
            std::ptr::from_ref(&c).cast_mut().cast(),
            pixels.as_ptr(),
            640 * 4,
        );
    }
    assert_eq!(count.load(Ordering::Relaxed), 1);
    assert_eq!(c.preview.lock().unwrap().as_ref().unwrap()[0], 63);
}
