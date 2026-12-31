use crate::{ui::Model, windows};
use rune::AppHandle;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::{
    sync::mpsc::{self, Receiver, Sender},
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use synxclip::{
    capture::Session,
    settings::{self, Settings, Shortcut},
};

#[derive(Default, Clone, PartialEq, Eq)]
pub struct Demand {
    pub preview: bool,
    pub timeline: bool,
    pub covers: Option<Arc<std::collections::BTreeSet<std::path::PathBuf>>>,
}
impl Demand {
    pub fn wants(&self, path: &std::path::Path) -> bool {
        self.preview
            && self
                .covers
                .as_ref()
                .is_none_or(|paths| paths.iter().any(|p| windows::same_path(p, path)))
    }
}

pub enum Command {
    Open(bool),
    Arm(Settings),
    Detected(Vec<std::path::PathBuf>),
    Preview(Option<Settings>),
    Demand(Demand),
    FrameReady,
    Apply(Settings),
    #[cfg(test)]
    TestHotkey,
    #[cfg(test)]
    TestPattern,
    Stop,
    Foreground,
    Save,
    Keys([String; 2], bool),
    Bind([Shortcut; 2]),
    Toggle,
    Quit,
    Saved(Result<(std::path::PathBuf, Option<std::fs::Metadata>), String>),
}
#[derive(Default, Clone, PartialEq)]
pub struct Status {
    pub active: bool,
    pub live_mic: bool,
    pub target: std::path::PathBuf,
    pub preview_target: std::path::PathBuf,
    pub preview_error: bool,
    pub minimized: bool,
    pub height: u16,
    pub waiting: bool,
    pub seconds: f64,
    pub bytes: usize,
    pub note: String,
    pub details: String,
    pub audio_warning: String,
    pub result: SaveOutcome,
    pub saving: bool,
    pub key: String,
    pub toggle_key: String,
    pub hook: bool,
}

#[derive(Default, Clone, PartialEq)]
pub enum SaveOutcome {
    #[default]
    None,
    Unavailable,
    Busy,
    Writing(&'static str),
    Failed(String),
    Saved,
}
impl SaveOutcome {
    pub fn notice(&self) -> Option<&str> {
        match self {
            Self::Unavailable => Some("Start replay to save a clip."),
            Self::Busy => Some("Two replays are saving. Please wait."),
            Self::Writing(msg) => Some(msg),
            Self::Failed(msg) => Some(msg),
            Self::Saved | Self::None => None,
        }
    }
}

impl Status {
    pub fn source(&self) -> &std::path::Path {
        if self.active {
            &self.target
        } else {
            &self.preview_target
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReplayIndicator {
    Off,
    Waiting,
    Starting,
    Buffering,
}

impl ReplayIndicator {
    fn from_session(buffered_seconds: Option<f64>, waiting: bool) -> Self {
        match buffered_seconds {
            Some(seconds) if seconds > 0.0 => Self::Buffering,
            Some(_) => Self::Starting,
            None if waiting => Self::Waiting,
            None => Self::Off,
        }
    }
}

fn publish(ui: &AppHandle<Model>, state: &Status) {
    let v = state.clone();
    ui.update(move |m, _| m.receive(v));
}
fn log_engine_error(message: &str) {
    let path = settings::root().join("logs");
    let file = path.join("errors.log");
    let _ = std::fs::create_dir_all(&path);
    if file.metadata().is_ok_and(|v| v.len() > 262144) {
        let _ = std::fs::rename(&file, path.join("previous.log"));
    }
    if let Ok(mut log) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(file)
    {
        use std::io::Write;
        let seconds = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let _ = writeln!(log, "{seconds} {message}");
    }
}
fn expired_fallback(
    since: &mut Option<std::time::Instant>,
    alive: bool,
    now: std::time::Instant,
) -> bool {
    if alive {
        *since = None;
        return false;
    }
    now.duration_since(*since.get_or_insert(now)) >= Duration::from_secs(30)
}

#[test]
fn retry_grace_resets_when_the_game_returns() {
    let t = std::time::Instant::now();
    let mut since = None;
    for (second, alive, expired) in [
        (0, false, false),
        (29, false, false),
        (30, true, false),
        (60, false, false),
        (89, false, false),
        (90, false, true),
    ] {
        assert_eq!(
            expired_fallback(&mut since, alive, t + Duration::from_secs(second)),
            expired
        );
    }
}

/// Limits how often an unknown full screen app starts a catalog scan. Windows
/// can take a few seconds to recognize a game that runs for the first time.
#[derive(Default)]
struct Lookup {
    tries: std::collections::HashMap<std::path::PathBuf, u8>,
    last: Option<std::time::Instant>,
}
impl Lookup {
    fn due(&mut self, path: &std::path::Path, now: std::time::Instant) -> bool {
        if self
            .last
            .is_some_and(|t| now.duration_since(t) < Duration::from_secs(3))
        {
            return false;
        }
        let tries = self.tries.entry(path.into()).or_default();
        if *tries == 3 {
            return false;
        }
        *tries += 1;
        self.last = Some(now);
        true
    }
}
#[test]
fn unknown_apps_are_looked_up_a_few_times() {
    let t = std::time::Instant::now();
    let mut lookup = Lookup::default();
    let (a, b) = (std::path::Path::new("a"), std::path::Path::new("b"));
    for (path, second, due) in [
        (a, 0, true),
        (a, 1, false),
        (b, 2, false),
        (a, 4, true),
        (a, 8, true),
        (a, 12, false),
        (b, 12, true),
    ] {
        assert_eq!(lookup.due(path, t + Duration::from_secs(second)), due);
    }
}

fn target_allowed(cfg: &Settings, target: &std::path::Path) -> bool {
    cfg.desktop || cfg.records(target)
}
// Only known temporary GPU and watchdog failures may start another
// automatic session. Windows cancellation, denied access and service errors
// must wait for an explicit start.
fn retry_delay(note: &str, attempts: u32) -> Option<Duration> {
    (attempts < 3
        && [
            "0x800705B4",
            "0x887A0005",
            "0x887A0006",
            "0x887A0007",
            "0x887A0020",
        ]
        .iter()
        .any(|code| note.contains(code)))
    .then(|| Duration::from_secs(1 << attempts))
}
pub fn run(
    ui: AppHandle<Model>,
    rx: Receiver<Command>,
    tx: Sender<Command>,
    cfg: Settings,
    discover_later: bool,
    indicator: impl FnMut(ReplayIndicator),
) {
    let directory = settings::clips();
    run_in(ui, rx, tx, cfg, directory, discover_later, indicator);
}
fn scan_games(tx: Sender<Command>) {
    thread::spawn(move || {
        let paths = crate::catalog::scan(None)
            .into_iter()
            .map(|g| g.path)
            .collect();
        let _ = tx.send(Command::Detected(paths));
    });
}
fn run_in(
    ui: AppHandle<Model>,
    rx: Receiver<Command>,
    tx: Sender<Command>,
    cfg: Settings,
    output: std::path::PathBuf,
    discover_later: bool,
    mut indicator: impl FnMut(ReplayIndicator),
) {
    let mut events = Some(windows::Listener::spawn(tx.clone(), cfg.keys));
    let startup = (cfg.auto || cfg.on_launch) && !cfg.desktop && cfg.game.is_absolute();
    let mut initial_discovery =
        (discover_later && !startup && !cfg.manual_start && !cfg.desktop).then(|| cfg.clone());
    if discover_later && !cfg.desktop {
        scan_games(tx.clone());
    }
    let mut lookup = Lookup::default();
    let mut state = Status::default();
    let mut armed = startup.then_some(cfg);
    if startup {
        let _ = tx.send(Command::Foreground);
    }
    let mut attempts = 0;
    let mut resume_at: Option<std::time::Instant> = None;
    // Keep at most one stopped session until the same game has fresh video.
    let mut missing_since = None;
    let mut fallback: Option<(std::path::PathBuf, Session)> = None;
    let mut session: Option<Session> = None;
    // A visible, unarmed game preview has no encoder, audio or replay history.
    let mut preview_cfg: Option<Settings> = None;
    let mut demand = Demand::default();
    let mut retry = false;
    let mut idle: Option<Session> = None;
    let mut idle_rate = 0;
    let mut declined = None;
    let mut writer: Option<thread::JoinHandle<()>> = None;
    let mut outstanding = 0usize;
    let mut last_stamp = 0u128;
    let mut previous = Status::default();
    let mut last_indicator = ReplayIndicator::Off;
    let preview_queued = Arc::new(AtomicBool::new(false));
    let mut last_check = std::time::Instant::now();
    loop {
        let cmd = if session.is_some()
            || (demand.preview && preview_cfg.is_some())
            || armed.is_some()
            || initial_discovery.is_some()
        {
            match rx.recv_timeout(if resume_at.is_some() {
                Duration::from_secs(1)
            } else if session.is_none() && idle.is_none() && state.hook && !retry {
                // Foreground changes wake the worker immediately. Keep a fallback
                // for games opened in the background or before their title exists.
                Duration::from_secs(4)
            } else if demand.wants(state.source())
                && ui.is_visible()
                && ui.is_minimized() != Some(true)
                && (!state.target.as_os_str().is_empty() || idle.is_some())
            {
                Duration::from_millis(500)
            } else {
                Duration::from_secs(1)
            }) {
                Ok(c) => Some(c),
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
                Err(mpsc::RecvTimeoutError::Timeout) => None,
            }
        } else {
            match rx.recv() {
                Ok(c) => Some(c),
                Err(_) => break,
            }
        };
        // A frame wakes the worker only when the one-slot mailbox goes from
        // empty to full. Do not re-query the game process on every video frame.
        if matches!(cmd, Some(Command::FrameReady)) {
            let visible = ui.is_visible() && ui.is_minimized() != Some(true);
            let deliver =
                visible && demand.wants(state.source()) && !preview_queued.load(Ordering::Acquire);
            if let Some(s) = session.as_ref().or(idle.as_ref())
                && let Some(data) = s.take_preview(deliver)
            {
                let target = state.source().to_owned();
                preview_queued.store(true, Ordering::Release);
                let queued = preview_queued.clone();
                ui.update(move |m, _| {
                    m.preview(&target, data);
                    queued.store(false, Ordering::Release);
                });
            }
            if visible && last_check.elapsed() < Duration::from_millis(500) {
                continue;
            }
        }
        last_check = std::time::Instant::now();
        // Some games acquire their title just after the foreground event.
        retry = matches!(cmd, Some(Command::Foreground));
        let look = discover_later && matches!(cmd, None | Some(Command::Foreground));
        let mut discover = cmd.is_none() && session.is_none() && armed.is_some();
        match cmd {
            Some(Command::Quit) => break,
            Some(Command::Open(settings)) => {
                if settings {
                    ui.update(|m, tx| m.open_settings(tx));
                }
                ui.open();
            }
            Some(Command::Demand(wanted)) => demand = wanted,
            Some(Command::Preview(cfg)) => {
                if cfg != preview_cfg {
                    idle = None;
                    state.preview_target.clear();
                    if state.preview_error {
                        state.details.clear();
                        state.note.clear();
                    }
                    declined = None;
                    preview_cfg = cfg;
                }
            }
            #[cfg(test)]
            Some(Command::TestHotkey) => events.as_ref().unwrap().test_hotkey(),
            #[cfg(test)]
            Some(Command::TestPattern) => {
                let config = Settings::default();
                session = Some(Session::start(0, &config));
                armed = Some(config);
            }
            Some(Command::Detected(paths)) => {
                // A late scan must never re-arm a stopped recorder.
                if let Some(cfg) = armed.as_mut()
                    && cfg.auto
                    && cfg.include_detected(&paths)
                {
                    discover = session.is_none();
                }
                // Until a scan finds the first game, keep waiting for one.
                if let Some(pending) = initial_discovery.as_mut()
                    && pending.include_detected(&paths)
                    && pending.auto
                    && armed.is_none()
                {
                    armed = initial_discovery.take();
                    idle = None;
                    state.preview_target.clear();
                    discover = true;
                }
                ui.update(move |m, _| {
                    let added = m.applied.include_detected(&paths);
                    m.draft.include_detected(&paths);
                    if added {
                        m.update_preview();
                    }
                });
            }
            Some(Command::Apply(cfg)) => {
                // A disarm can fall straight through to idle preview before
                // the profile write completes and the UI sends Preview.
                if preview_cfg.as_ref().is_some_and(|old| {
                    !cfg.preview_allowed()
                        || old.game != cfg.game
                        || old.other_games != cfg.other_games
                        || old.disabled_games != cfg.disabled_games
                        || old.hide_game_border != cfg.hide_game_border
                }) {
                    idle = None;
                    state.preview_target.clear();
                    declined = None;
                    preview_cfg = cfg.preview_allowed().then(|| cfg.clone());
                }
                if initial_discovery.is_some() {
                    initial_discovery = (!cfg.manual_start && !cfg.desktop).then(|| cfg.clone());
                }
                if let Some(current) = armed.as_mut() {
                    let next = if session.is_some() {
                        cfg.while_recording(current)
                    } else {
                        cfg
                    };
                    if let Some(s) = &session {
                        s.resize(&next);
                    }
                    // Saves can still use the stopped session during recovery.
                    if let Some((_, stopped)) = &fallback {
                        stopped.set_audio(&next);
                    }
                    *current = next;
                    // Revoke on the engine thread before the next queued save,
                    // regardless of the UI's last published active status.
                    if session
                        .as_ref()
                        .is_some_and(|s| s.hwnd != 0 && !target_allowed(current, &state.target))
                    {
                        session = None;
                        state.note.clear();
                    }
                    if fallback
                        .as_ref()
                        .is_some_and(|(path, _)| !target_allowed(current, path))
                    {
                        fallback = None;
                        resume_at = None;
                        attempts = 0;
                    }
                    if session.is_none() {
                        discover = current.auto;
                        if !current.auto {
                            armed = None;
                        }
                    }
                }
            }
            Some(Command::Bind(keys)) => {
                drop(events.take());
                events = Some(windows::Listener::spawn(tx.clone(), keys));
            }
            Some(Command::Toggle) => ui.update(|m, _| m.shortcut_toggle()),
            Some(Command::Keys(k, h)) => {
                [state.key, state.toggle_key] = k;
                state.hook = h;
            }
            Some(Command::Arm(s)) if session.is_none() && armed.is_none() => {
                idle = None;
                declined = None;
                state.preview_target.clear();
                armed = Some(s);
                state.details.clear();
                state.note.clear();
                state.result = SaveOutcome::None;
                initial_discovery = None;
                attempts = 0;
                resume_at = None;
                fallback = None;
                discover = true;
            }
            Some(Command::Stop) => {
                initial_discovery = None;
                resume_at = None;
                attempts = 0;
                fallback = None;
                armed = None;
                session = None;
                state.details.clear();
                state.note.clear();
            }
            Some(Command::Save) => {
                let source = fallback.as_ref().map(|(_, s)| s).or(session.as_ref());
                if outstanding >= 2 {
                    state.result = SaveOutcome::Busy;
                } else if let Some(s) = source {
                    match s.prepare_save(outstanding != 0) {
                        Ok(finish) => {
                            state.saving = true;
                            outstanding += 1;
                            state.result = SaveOutcome::Writing(if outstanding == 2 {
                                "Second replay queued."
                            } else {
                                "Saving replay..."
                            });
                            let done = tx.clone();
                            let path = armed
                                .as_ref()
                                .and_then(|a| a.folder.clone())
                                .unwrap_or_else(|| output.clone());
                            let feedback = armed.as_ref().map(|a| (a.sound, a.notify));
                            let title = if let Some((path, _)) = &fallback {
                                Settings::game_name(path)
                            } else if state.target.as_os_str().is_empty() {
                                armed.as_ref().map(Settings::name).unwrap_or_default()
                            } else {
                                Settings::game_name(&state.target)
                            };
                            // Snapshot at keypress. Only one extra snapshot can be
                            // pending, sharing encoded packets with the bounded ring.
                            let stamp = SystemTime::now()
                                .duration_since(UNIX_EPOCH)
                                .unwrap_or_default()
                                .as_millis()
                                .max(last_stamp + 1);
                            last_stamp = stamp;
                            let prior = writer.take();
                            writer = Some(thread::spawn(move || {
                                let name = format!("{title} - Replay-{stamp}.mp4");
                                let snapshot = finish();
                                if let Some(t) = prior {
                                    let _ = t.join();
                                }
                                let result = std::fs::create_dir_all(&path)
                                    .map_err(|e| e.to_string())
                                    .and_then(|_| snapshot.write_mp4(&path.join(&name)));
                                if let Err(error) = &result {
                                    let message = format!("Save failed: {error}");
                                    eprintln!("{message}");
                                    log_engine_error(&message);
                                }
                                if result.is_ok()
                                    && let Some((sound, notify)) = feedback
                                {
                                    windows::feedback(sound, notify);
                                }
                                let _ = done.send(Command::Saved(result.map(|()| {
                                    let file = path.join(name);
                                    let metadata = file.symlink_metadata().ok();
                                    (file, metadata)
                                })));
                            }));
                        }
                        Err(e) => state.result = SaveOutcome::Failed(format!("Save failed: {e}")),
                    }
                } else {
                    state.result = SaveOutcome::Unavailable;
                }
            }
            Some(Command::Saved(result)) => {
                outstanding = outstanding.saturating_sub(1);
                state.saving = outstanding != 0;
                state.result = match result {
                    Ok((path, metadata)) => {
                        if ui.is_visible() {
                            ui.update(move |m, _| {
                                if path.parent() == Some(m.applied.directory().as_path()) {
                                    let visible = m.handle.as_ref().is_some_and(|h| {
                                        h.is_visible() && h.is_minimized() != Some(true)
                                    });
                                    m.library.saved(path, metadata, visible);
                                }
                            });
                        }
                        if let SaveOutcome::Failed(_) = &state.result {
                            state.result.clone()
                        } else {
                            SaveOutcome::Saved
                        }
                    }
                    Err(e) => SaveOutcome::Failed(format!("Save failed: {e}")),
                };
                if state.saving && !matches!(state.result, SaveOutcome::Failed(_)) {
                    state.result = SaveOutcome::Writing("Saving queued replay...");
                }
                if !state.saving
                    && let Some(t) = writer.take()
                {
                    let _ = t.join();
                }
            }
            Some(Command::Foreground) => discover = session.is_none() && armed.is_some(),
            _ => {}
        }
        if let (Some(s), Some(cfg)) = (&mut session, &armed) {
            let still_allowed = target_allowed(cfg, &state.target);
            let target_alive = (cfg!(test) && s.hwnd == 0)
                || cfg.desktop
                || (still_allowed && windows::still_target(s.hwnd, &state.target));
            if s.finished() || !target_alive {
                if target_alive && !cfg.desktop {
                    declined = Some(s.hwnd);
                }
                let success = s.stop();
                (state.note, state.details) = if success {
                    Default::default()
                } else {
                    windows::capture_details(
                        &s.note(),
                        if cfg.desktop { "desktop" } else { "game" },
                    )
                };
                let stopped = session.take().unwrap();
                if !target_alive && cfg.auto {
                    fallback = None;
                    attempts = 0;
                    discover = true;
                } else if !success
                    && cfg.auto
                    && !cfg.desktop
                    && target_alive
                    && let Some(delay) = retry_delay(&state.note, attempts)
                {
                    if stopped.stats().0 > 0. {
                        fallback = Some((state.target.clone(), stopped));
                    }
                    attempts += 1;
                    resume_at = Some(std::time::Instant::now() + delay);
                    discover = false;
                } else {
                    fallback = None;
                    armed = None;
                }
            }
        }
        if look
            && session.is_none()
            && let Some(path) = windows::fullscreen_app()
            && !armed
                .as_ref()
                .is_some_and(|cfg| cfg.games().any(|g| windows::same_path(g, &path)))
            && lookup.due(&path, std::time::Instant::now())
        {
            if crate::catalog::is_game(&path) {
                let _ = tx.send(Command::Detected(vec![path]));
            } else {
                scan_games(tx.clone());
            }
        }
        if session.is_none() {
            state.target.clear();
        }
        if armed.is_none() {
            resume_at = None;
            fallback = None;
        }
        if fallback.is_none() || session.is_some() {
            missing_since = None;
        }
        if let Some(deadline) = resume_at {
            discover = std::time::Instant::now() >= deadline;
            if discover {
                resume_at = None;
            }
        }
        if discover
            && session.is_none()
            && let Some(s) = &armed
        {
            if s.desktop && !s.auto {
                session = Some(Session::start(usize::MAX, s));
            } else if let Some((hwnd, game)) = windows::find(s) {
                if fallback
                    .as_ref()
                    .is_some_and(|(p, _)| !windows::same_path(p, &game))
                {
                    fallback = None;
                    attempts = 0;
                }
                state.target = game;
                session = Some(Session::start(hwnd, s));
            } else if let Some((path, stopped)) = &fallback {
                // A minimized but still valid game can resume. Retain the
                // last replay only briefly if its window actually disappeared.
                let alive = windows::still_target(stopped.hwnd, path);
                if expired_fallback(&mut missing_since, alive, std::time::Instant::now()) {
                    fallback = None;
                    attempts = 0;
                }
            } else if !s.auto {
                state.note = "Open the selected game first, then start replay.".into();
                armed = None;
            }
        }
        if let Some(listener) = events.as_mut() {
            listener.capture_target(session.as_ref().map_or(0, |s| s.hwnd));
        }
        let visible = ui.is_visible() && ui.is_minimized() != Some(true);
        let preview_visible = visible && demand.preview;
        let rate = if demand.timeline { 30 } else { 2 };
        if !preview_visible || armed.is_some() {
            idle = None;
            state.preview_target.clear();
        } else if let Some(cfg) = &preview_cfg {
            if let Some(s) = &idle {
                let alive = windows::still_target(s.hwnd, &state.preview_target);
                if s.finished()
                    || !alive
                    || idle_rate != rate
                    || !demand.wants(&state.preview_target)
                {
                    // Don't repeatedly reopen a source closed by Windows.
                    if alive && s.finished() {
                        declined = Some(s.hwnd);
                        let note = s.note();
                        if note.contains("(0x") {
                            (state.note, state.details) =
                                windows::capture_details(&note, "game preview");
                        }
                    }
                    idle = None;
                    state.preview_target.clear();
                }
            }
            if idle.is_none()
                && let Some((hwnd, path)) = windows::find(cfg)
                && demand.wants(&path)
                && declined != Some(hwnd)
            {
                declined = None;
                state.preview_target = path;
                idle_rate = rate;
                idle = Some(Session::window_preview(hwnd, rate, cfg.hide_game_border));
            }
        }
        state.preview_error = declined.is_some() && preview_visible && armed.is_none();
        state.minimized = session
            .as_ref()
            .or(idle.as_ref())
            .is_some_and(|s| windows::minimized(s.hwnd));
        state.active = session.is_some();
        state.live_mic = state.active && armed.as_ref().is_some_and(|s| s.audio_inputs() & 2 != 0);
        state.audio_warning = session
            .as_ref()
            .map(Session::audio_warning)
            .unwrap_or_default();
        state.waiting = !state.active && armed.is_some();
        // A session exists before the encoder delivers its first keyframe. Check
        // the actual buffer on the existing worker cadence, even with no window.
        let stats = session.as_ref().map(Session::stats);
        let current = ReplayIndicator::from_session(stats.map(|s| s.0), state.waiting);
        if current != last_indicator {
            indicator(current);
            last_indicator = current;
        }
        if let (Some(s), Some(buffer)) = (&session, stats) {
            if buffer.0 > 0. {
                fallback = None;
            }
            if buffer.0 >= 4. {
                attempts = 0;
            }
            state.details.clear();
            state.note = s.note();
            state.height = s.height();
            if (visible && demand.timeline) || !previous.active {
                (state.seconds, state.bytes) = buffer;
            }
        } else {
            state.seconds = 0.;
            state.bytes = 0;
            state.height = 0;
        }
        if let Some(s) = session.as_ref().or(idle.as_ref()) {
            let wanted =
                visible && !state.source().as_os_str().is_empty() && demand.wants(state.source());
            s.configure_preview(if wanted { rate } else { 0 }, &preview_queued, || {
                let tx = tx.clone();
                Box::new(move || {
                    let _ = tx.send(Command::FrameReady);
                })
            });
        }
        if state.note != previous.note && !state.active && !state.note.is_empty() {
            log_engine_error(if state.details.is_empty() {
                &state.note
            } else {
                &state.details
            });
        }
        if previous != state {
            publish(&ui, &state);
            previous = state.clone();
        }
    }
    drop(session);
    if let Some(t) = writer {
        let _ = t.join();
    }
}

#[test]
fn retry_is_bounded_and_respects_user_and_system_denials() {
    for code in ["0x80070005", "0x800704C7", "0x80070422", "0x80070057", ""] {
        assert_eq!(retry_delay(code, 0), None);
    }
    for i in 0..3 {
        assert_eq!(
            retry_delay("0x800705B4", i),
            Some(Duration::from_secs(1 << i))
        );
    }
    assert_eq!(retry_delay("0x887A0005", 3), None);
}
#[test]
fn save_notices_are_explicit() {
    assert!(
        SaveOutcome::Unavailable
            .notice()
            .unwrap()
            .contains("Start replay")
    );
    assert!(SaveOutcome::Busy.notice().is_some());
    assert!(SaveOutcome::Saved.notice().is_none());
}
#[test]
fn tray_waits_for_buffered_video() {
    use ReplayIndicator::*;
    assert_eq!(ReplayIndicator::from_session(None, false), Off);
    assert_eq!(ReplayIndicator::from_session(None, true), Waiting);
    assert_eq!(ReplayIndicator::from_session(Some(0.0), false), Starting);
    assert_eq!(ReplayIndicator::from_session(Some(0.016), false), Buffering);
}

#[test]
fn target_policy_rejects_revoked_games_but_allows_desktop() {
    let mut cfg = Settings {
        game: std::path::PathBuf::from(r"C:\Games\Example.exe"),
        ..Settings::default()
    };
    let target = std::path::Path::new(r"c:\games\example.exe");
    assert!(target_allowed(&cfg, target));
    cfg.disabled_games.push(cfg.game.clone());
    cfg.game.clear();
    assert!(!target_allowed(&cfg, target));
    cfg.desktop = true;
    assert!(target_allowed(&cfg, target));
}

#[test]
#[ignore = "Windows hardware encoder and desktop message queue required"]
fn sequential_and_overlapping_background_saves() {
    use std::{fs, time::Instant};
    let (tx, rx) = mpsc::channel();
    let app = rune::AppSpec::without_init("Smoke", (1280., 800.), crate::ui::view)
        .with_state(Model::new(tx.clone(), Settings::default()))
        .windowless();
    let ui = app.handle();
    let dir = std::env::current_dir()
        .unwrap()
        .join(format!("target/hidden-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let output = dir.clone();
    let cmd = tx.clone();
    let (changes, indicators) = mpsc::channel();
    let tray = rune::Tray::new(
        rune::TraySpec::new(
            "local.synxclip.test",
            "Replay test",
            ReplayIndicator::Off.icon(),
        ),
        |_| {},
    )
    .unwrap();
    let worker = thread::spawn(move || {
        run_in(ui, rx, cmd, Settings::default(), output, false, |state| {
            state.update_tray(&tray);
            changes.send(state).unwrap();
        });
        assert_eq!(tray.host_shown(), Some(true));
    });
    tx.send(Command::TestPattern).unwrap();
    for i in 1..=2 {
        thread::sleep(Duration::from_secs(3));
        if i == 2 {
            let mut cfg = Settings {
                seconds: 15,
                ..Default::default()
            };
            cfg.select_save_mode(true);
            tx.send(Command::Bind(cfg.keys)).unwrap();
            tx.send(Command::Apply(cfg)).unwrap();
        }
        tx.send(Command::TestHotkey).unwrap();
        if i == 2 {
            tx.send(Command::TestHotkey).unwrap();
            tx.send(Command::TestHotkey).unwrap(); // bounded at one extra save
        }
        let start = Instant::now();
        while fs::read_dir(&dir)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.path().extension().is_some_and(|x| x == "mp4"))
            .count()
            < if i == 2 { 3 } else { 1 }
        {
            assert!(
                start.elapsed() < Duration::from_secs(6),
                "timeout waiting for save {i}"
            );
            thread::sleep(Duration::from_millis(50));
        }
    }
    tx.send(Command::Stop).unwrap();
    tx.send(Command::Quit).unwrap();
    worker.join().unwrap();
    let states: Vec<_> = indicators.into_iter().collect();
    use ReplayIndicator::{Buffering, Off, Starting};
    assert!(
        states == [Starting, Buffering, Off] || states == [Buffering, Off],
        "{states:?}"
    );
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 3);
    for file in fs::read_dir(dir).unwrap() {
        let file = file.unwrap().path();
        eprintln!("{}", file.display());
        assert!(
            std::process::Command::new("ffmpeg.exe")
                .args(["-v", "error", "-xerror", "-i"])
                .arg(file)
                .args([
                    "-fps_mode",
                    "passthrough",
                    "-enc_time_base",
                    "demux",
                    "-f",
                    "null",
                    "-"
                ])
                .status()
                .unwrap()
                .success()
        );
    }
}

/// Child process for the test below. Its window stays behind all others and
/// never takes focus.
#[test]
#[ignore = "started by a_game_missing_from_every_launcher_is_recorded"]
fn game_window() {
    use windows_sys::{
        Win32::{Graphics::Gdi::*, UI::WindowsAndMessaging::*},
        core::w,
    };
    let null = std::ptr::null_mut();
    unsafe {
        let hwnd = CreateWindowExW(
            WS_EX_NOACTIVATE,
            w!("STATIC"),
            w!("VALORANT  "),
            WS_POPUP,
            0,
            0,
            GetSystemMetrics(SM_CXSCREEN),
            GetSystemMetrics(SM_CYSCREEN),
            null,
            null,
            null,
            std::ptr::null(),
        );
        assert!(!hwnd.is_null());
        SetWindowPos(
            hwnd,
            HWND_BOTTOM,
            0,
            0,
            0,
            0,
            SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW,
        );
        for i in 0..900u32 {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, null, 0, 0, PM_REMOVE) != 0 {
                DispatchMessageW(&msg);
            }
            let (dc, brush) = (GetDC(hwnd), CreateSolidBrush(0x402000 + i % 200));
            let mut area = Default::default();
            GetClientRect(hwnd, &mut area);
            FillRect(dc, &area, brush);
            DeleteObject(brush);
            ReleaseDC(hwnd, dc);
            thread::sleep(Duration::from_millis(16));
        }
    }
}
#[test]
#[ignore = "Windows hardware encoder and desktop required"]
fn a_game_missing_from_every_launcher_is_recorded() {
    let dir = std::env::current_dir()
        .unwrap()
        .join(format!("target/unlisted-{}", std::process::id()));
    let game = dir.join("ShooterGame/Binaries/Win64/VALORANT-Win64-Shipping.exe");
    let output = dir.join("clips");
    std::fs::create_dir_all(game.parent().unwrap()).unwrap();
    std::fs::copy(std::env::current_exe().unwrap(), &game).unwrap();
    let mut child = std::process::Command::new(&game)
        .args(["engine::game_window", "--exact", "--ignored"])
        .spawn()
        .unwrap();

    let (tx, rx) = mpsc::channel();
    let app = rune::AppSpec::without_init("Smoke", (1280., 800.), crate::ui::view)
        .with_state(Model::new(tx.clone(), Settings::default()))
        .windowless();
    let (ui, cmd, clips) = (app.handle(), tx.clone(), output.clone());
    let (changes, indicators) = mpsc::channel();
    let worker = thread::spawn(move || {
        run_in(ui, rx, cmd, Settings::default(), clips, true, |state| {
            let _ = changes.send(state);
        })
    });
    let wait = |wanted| {
        while indicators.recv_timeout(Duration::from_secs(10)).unwrap() != wanted {}
    };
    wait(ReplayIndicator::Waiting);
    let mut only = Settings::default();
    only.set_game(game.clone(), true);
    let started = std::time::Instant::now();
    let hwnd = loop {
        if let Some((hwnd, _)) = windows::find(&only) {
            break hwnd;
        }
        assert!(started.elapsed() < Duration::from_secs(5), "no game window");
        thread::sleep(Duration::from_millis(50));
    };
    // The engine asks this about the foreground window, which a test must not
    // take from the user.
    let found = windows::covering_app(hwnd).unwrap();
    assert!(windows::same_path(&found, &game) && crate::catalog::is_game(&found));
    tx.send(Command::Detected(vec![found])).unwrap();
    wait(ReplayIndicator::Buffering);
    thread::sleep(Duration::from_secs(3));
    tx.send(Command::TestHotkey).unwrap();
    thread::sleep(Duration::from_secs(2));
    child.kill().unwrap();
    child.wait().unwrap();
    wait(ReplayIndicator::Waiting);
    tx.send(Command::Quit).unwrap();
    worker.join().unwrap();
    let files: Vec<_> = std::fs::read_dir(output).unwrap().flatten().collect();
    assert_eq!(files.len(), 1);
    let name = files[0].file_name().into_string().unwrap();
    assert!(name.starts_with("VALORANT - Replay-"), "{name}");
    eprintln!("{}", files[0].path().display());
}
