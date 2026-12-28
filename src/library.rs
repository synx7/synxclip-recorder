//! Local Moments. Decode only visible tiles, on one worker, without maintaining a disk cache.
use crate::cache::{Cache, FileKey};
use crate::ui::{Model, display, timeline, txt};
use rune::{AppHandle, Color, Drag, El, Phase, Pixels, ScrollSpec, SurfaceFit, Tx, col, el, row};

use std::{
    fs,
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, SyncSender},
    },
    thread,
    time::{SystemTime, UNIX_EPOCH},
};

const WHITE: &str = "#ffffff";
const GREY: &str = "#999999";
const TILE: (u32, u32) = (320, 180);
const HERO: (u32, u32) = (1280, 720);
const STRIP: (u32, u32) = (1280, 72);
type Flag = Arc<AtomicBool>;

#[derive(Default)]
struct Clip {
    path: PathBuf,
    title: String,
    day: String,
    time: String,
    game: String,
    size: u64,
    modified: Option<SystemTime>,
    meta: Meta,
    thumb: Option<Pixels>,
    visible: Flag,
    cover: Option<Pixels>,
    cover_visible: Flag,
}

#[derive(Default, Clone)]
struct Meta {
    duration: f64,
    description: String,
}

#[derive(Default)]
struct Trim {
    start: f64,
    end: f64,
    confirm: bool,
    exact: bool,
    saving: bool,
    strip: Option<Pixels>,
}

#[derive(Default)]
pub struct Library {
    clips: Vec<Clip>,
    groups: Vec<Vec<usize>>,
    index: usize,
    generation: u64,
    poster: Option<Pixels>,
    trim: Option<Trim>,
    player: Option<rune::Player>,
    cursor: f64,
    playing: bool,
    dirty: bool,
    muted: bool,
    worker: Option<Worker>,
    cached: Arc<Mutex<MediaCache>>,
    ready: bool,
    active: Flag,
    request: Flag,
    note: String,
}

enum Job {
    Thumb(usize, PathBuf, Flag),
    Cover(usize, PathBuf, Flag),
    Poster(usize, PathBuf, Flag, f64),
    Strip(usize, PathBuf, Flag, f64),
}

// The channel is just a wakeup. Pending work is bounded by the visible tiles
// and covers (at most one per clip each), one selected poster and one strip.
struct Worker {
    pending: Arc<Mutex<std::collections::VecDeque<(u64, Job)>>>,
    wake: SyncSender<()>,
}
impl Worker {
    fn new() -> (Self, mpsc::Receiver<()>) {
        let (wake, recv) = mpsc::sync_channel(1);
        (
            Self {
                pending: Default::default(),
                wake,
            },
            recv,
        )
    }
    fn push(&self, generation: u64, job: Job) {
        let mut pending = self.pending.lock().unwrap();
        pending.retain(|(g, j)| {
            *g == generation
                && j.valid()
                && !matches!(
                    (&job, j),
                    (Job::Poster(..), Job::Poster(..)) | (Job::Strip(..), Job::Strip(..))
                )
        });
        if matches!(job, Job::Poster(..) | Job::Strip(..)) {
            pending.push_front((generation, job));
        } else {
            pending.push_back((generation, job));
        }
        // Full means another wakeup is already pending. The job stays queued.
        let _ = self.wake.try_send(());
    }
}
impl Job {
    fn valid(&self) -> bool {
        let (Self::Thumb(_, _, f)
        | Self::Cover(_, _, f)
        | Self::Poster(_, _, f, _)
        | Self::Strip(_, _, f, _)) = self;
        f.load(Ordering::Acquire)
    }
}

// 32 x 320x180 tiles plus one 1280x720 poster, at most 10.55 MiB of RGBA.
#[derive(Default)]
struct MediaCache {
    meta: Cache<Meta, 500>,
    tiles: Cache<Pixels, 32>,
    poster: Cache<Pixels, 1>,
}
fn decode(
    cache: &Mutex<MediaCache>,
    path: &Path,
    shape: (u32, u32),
    position: f64,
    flag: &Flag,
) -> (Option<Meta>, Option<Pixels>) {
    let key = FileKey::read(path);
    let meta = if shape == STRIP {
        None
    } else {
        let old = key.as_ref().and_then(|k| cache.lock().unwrap().meta.get(k));
        Some(old.unwrap_or_else(|| {
            let value = probe(path);
            if value.duration > 0.
                && let Some(k) = &key
            {
                cache.lock().unwrap().meta.insert(k.clone(), value.clone());
            }
            value
        }))
    };
    if !flag.load(Ordering::Acquire) {
        return (meta, None);
    }
    let initial = shape != STRIP && position == 0.;
    let at = if initial {
        meta.as_ref().map_or(0., |m| (m.duration * 0.25).min(1.))
    } else {
        position
    };
    // Failed probes must not poison the cache with a frame from the wrong time.
    let key = key.filter(|_| initial && meta.as_ref().is_some_and(|m| m.duration > 0.));
    if let Some(k) = &key {
        let mut cache = cache.lock().unwrap();
        let hit = if shape == TILE {
            cache.tiles.get(k)
        } else {
            cache.poster.get(k)
        };
        if hit.is_some() {
            return (meta, hit);
        }
    }
    let pixels = frame(path, shape, at).map(|data| Pixels::from_rgba(shape.0, shape.1, data));
    if let (Some(k), Some(px)) = (key, &pixels) {
        let mut cache = cache.lock().unwrap();
        if shape == TILE {
            cache.tiles.insert(k, px.clone())
        } else {
            cache.poster.insert(k, px.clone())
        }
    }
    (meta, pixels)
}

#[derive(Clone, Copy)]
pub struct Cover<'a> {
    pub index: usize,
    pub generation: u64,
    pub image: Option<&'a Pixels>,
}
impl Library {
    pub fn game_summary(&self, name: &str) -> (String, Option<Cover<'_>>) {
        let mut clips = self
            .clips
            .iter()
            .enumerate()
            .filter(|(_, c)| c.game == name);
        let Some((i, first)) = clips.next() else {
            return ("No moments yet".into(), None);
        };
        let total = 1 + clips.count();
        (
            format!(
                "{total} {}  ·  {} {}",
                if total == 1 { "moment" } else { "moments" },
                first.day.to_lowercase(),
                first.time
            ),
            Some(Cover {
                index: i,
                generation: self.generation,
                image: first.cover.as_ref(),
            }),
        )
    }
    pub fn cover_visible(&mut self, i: usize, g: u64, on: bool) {
        if g != self.generation {
            return;
        }
        let Some(c) = self.clips.get_mut(i) else {
            return;
        };
        c.cover_visible.store(false, Ordering::Release);
        if !on {
            c.cover = None;
            return;
        }
        if let Some(w) = &self.worker {
            c.cover_visible = Arc::new(AtomicBool::new(true));
            w.push(
                self.generation,
                Job::Cover(i, c.path.clone(), c.cover_visible.clone()),
            );
        }
    }
    pub fn viewing(&self) -> bool {
        self.trimming() || self.player.is_some()
    }
    pub fn mute_for_capture(&mut self) {
        if let Some(p) = &self.player {
            p.set_muted(true);
            self.muted = true;
        }
    }
    pub fn pause(&mut self) {
        if let Some(p) = &self.player {
            p.pause();
        }
        self.playing = false;
    }
    pub fn leave(&mut self) {
        if let Some(player) = self.player.take() {
            player.pause();
        }
        self.playing = false;
        self.cursor = 0.;
    }
    fn close_view(&mut self, handle: Option<AppHandle<Model>>, dir: PathBuf) {
        if self.trim.as_ref().is_some_and(|t| t.saving) {
            return;
        }
        self.leave();
        self.trim = None;
        self.note.clear();
        if self.dirty
            && let Some(h) = handle
        {
            self.refresh(h, dir);
        }
    }
    fn open_player(&mut self, mute: bool) {
        if self.player.is_some() {
            return;
        }
        let Some(c) = self.clips.get(self.index) else {
            return;
        };
        let p = rune::Player::file(&c.path);
        self.muted = mute;
        p.set_muted(mute);
        p.preload();
        if self.cursor > 0. {
            p.seek(self.cursor);
        }
        self.player = Some(p);
    }
    fn bounds(&self) -> (f64, f64) {
        if let Some(t) = &self.trim {
            (t.start, t.end)
        } else {
            (
                0.,
                self.clips.get(self.index).map_or(0., |c| c.meta.duration),
            )
        }
    }
    fn toggle_player(&mut self, mute: bool) {
        if self.trim.as_ref().is_some_and(|t| t.saving) {
            return;
        }
        self.open_player(mute);
        let Some(p) = &self.player else { return };
        let (a, b) = self.bounds();
        if self.playing {
            p.pause();
            self.playing = false;
        } else {
            if self.cursor < a
                || self.cursor >= b - 0.002
                || matches!(p.state(), rune::PlayerState::Ended)
            {
                self.cursor = a;
                p.seek(a);
            }
            p.play();
            self.playing = true;
        }
    }
    fn scrub(&mut self, time: f64, fast: bool) {
        let Some(p) = &self.player else { return };
        self.playing = false;
        p.pause();
        let duration = self.clips[self.index].meta.duration;
        self.cursor = time.clamp(0., duration);
        let last = (duration - p.frame_duration().unwrap_or(1. / 60.) * 0.5).max(0.);
        let at = if self
            .trim
            .as_ref()
            .is_some_and(|t| (t.end - self.cursor).abs() < 0.00001)
        {
            (self.cursor - p.frame_duration().unwrap_or(1. / 60.) * 0.5).max(0.)
        } else {
            self.cursor.min(last)
        };
        if fast {
            p.seek_fast(at);
        } else {
            p.seek(at);
        }
    }
    pub fn tick(&mut self, tx: &mut Tx) -> bool {
        let Some(p) = &self.player else { return false };
        if let rune::PlayerState::Failed(_) = p.state() {
            self.leave();
            self.trim = None;
            self.note = "Player unavailable. Use Open to play externally.".into();
            return true;
        }
        if !self.playing {
            return false;
        }
        tx.wake_after(std::time::Duration::from_millis(16));
        if p.is_seeking() {
            return false;
        }
        let (a, b) = self.bounds();
        let now = p.time();
        if (b > 0. && now >= b) || matches!(p.state(), rune::PlayerState::Ended) {
            p.pause();
            self.playing = false;
            self.cursor = b;
            if self.trimming() {
                p.seek((b - p.frame_duration().unwrap_or(1. / 60.)).max(a));
            }
            return true;
        }
        if now >= a && (now - self.cursor).abs() >= 0.01 {
            self.cursor = now;
            return true;
        }
        false
    }
    pub fn populated(&self) -> bool {
        !self.clips.is_empty()
    }
    pub fn trimming(&self) -> bool {
        self.trim.is_some()
    }

    pub fn clear(&mut self) {
        self.request.store(false, Ordering::Release);
        self.leave();
        self.active.store(false, Ordering::Release);
        let generation = self.generation.wrapping_add(1);
        *self = Self {
            generation,
            ..Default::default()
        };
    }

    pub fn bytes(&self) -> u64 {
        self.clips.iter().map(|c| c.size).sum()
    }
    pub fn deferred(&self) -> bool {
        self.dirty && !self.viewing()
    }
    pub fn saved(&mut self, path: PathBuf, metadata: Option<fs::Metadata>, visible: bool) {
        if self.ready
            && visible
            && !self.viewing()
            && let Some(m) = metadata.filter(|m| m.is_file())
        {
            self.insert_saved(make_clip(
                m.modified().unwrap_or(UNIX_EPOCH),
                path,
                m.len(),
                &local_time(SystemTime::now()).0,
            ));
        } else {
            // Coalesce any number of saves while hidden, scanning or editing.
            self.dirty = true;
        }
    }
    fn insert_saved(&mut self, clip: Clip) {
        // Indices can shift. Rebind visibility callbacks and reject old replies.
        self.generation = self.generation.wrapping_add(1);
        for c in &mut self.clips {
            c.visible.store(false, Ordering::Release);
            c.cover_visible.store(false, Ordering::Release);
            c.thumb = None;
            c.cover = None;
        }
        self.clips.retain(|c| c.path != clip.path);
        let at = self.clips.partition_point(|c| c.modified > clip.modified);
        self.clips.insert(at, clip);
        self.clips.truncate(500);
        self.groups = group_by_day(&self.clips);
        self.select(0);
    }
    pub fn refresh(&mut self, handle: AppHandle<Model>, directory: PathBuf) {
        if self.viewing() {
            self.dirty = true;
            return;
        }
        let cached = self.cached.clone();
        self.clear();
        self.cached = cached.clone();
        let generation = self.generation;
        let active = self.active.clone();
        active.store(true, Ordering::Release);
        let (worker, recv) = Worker::new();
        let pending = worker.pending.clone();
        self.worker = Some(worker);
        thread::spawn(move || {
            let entries = scan(&directory);
            let groups = group_by_day(&entries);
            if !active.load(Ordering::Acquire) {
                return;
            }
            handle.update(move |m, _| {
                let l = &mut m.library;
                if l.generation != generation {
                    return;
                }
                l.ready = true;
                l.clips = entries;
                l.groups = groups;
                if l.populated() {
                    l.select(0);
                }
            });
            while recv.recv().is_ok() {
                loop {
                    let next = pending.lock().unwrap().pop_front();
                    let Some((generation, job)) = next else { break };
                    if !active.load(Ordering::Acquire) {
                        break;
                    }
                    let cover = matches!(&job, Job::Cover(..));
                    let (i, path, flag, shape, position) = match job {
                        Job::Cover(i, p, f) | Job::Thumb(i, p, f) => (i, p, f, TILE, 0.),
                        Job::Poster(i, p, f, t) => (i, p, f, HERO, t),
                        Job::Strip(i, p, f, d) => (i, p, f, STRIP, d),
                    };
                    if !flag.load(Ordering::Acquire) {
                        continue;
                    }
                    let (meta, pixels) = decode(&cached, &path, shape, position, &flag);
                    if !active.load(Ordering::Acquire) || !flag.load(Ordering::Acquire) {
                        continue;
                    }
                    handle.update(move |m, _| {
                        let l = &mut m.library;
                        if l.generation != generation || !flag.load(Ordering::Acquire) {
                            return;
                        }
                        let Some(c) = l.clips.get_mut(i) else {
                            return;
                        };
                        if let Some(meta) = meta
                            && meta.duration > 0.
                        {
                            if l.index == i && l.note.starts_with("Waiting for video") {
                                l.note.clear();
                            }
                            c.meta = meta;
                        }
                        if cover {
                            c.cover = pixels;
                        } else if shape == TILE {
                            c.thumb = pixels;
                        } else if l.index == i && shape == HERO {
                            if pixels.is_some() {
                                l.poster = pixels;
                            } else {
                                l.note = "Preview unavailable. Use Open to play externally.".into();
                            }
                        } else if l.index == i
                            && let Some(t) = &mut l.trim
                        {
                            t.strip = pixels;
                        }
                    });
                }
            }
        });
    }

    fn select(&mut self, i: usize) {
        if i >= self.clips.len() {
            return;
        }
        self.leave();
        self.index = i;
        self.poster = None;
        self.note.clear();
        self.trim = None;
        self.request.store(false, Ordering::Release);
    }

    pub fn ensure_poster(&mut self) {
        if self.clips.is_empty() || self.request.load(Ordering::Acquire) {
            return;
        }
        self.request = Arc::new(AtomicBool::new(true));
        if let Some(w) = &self.worker {
            let c = &self.clips[self.index];
            w.push(
                self.generation,
                Job::Poster(self.index, c.path.clone(), self.request.clone(), 0.),
            );
        }
    }

    fn visible(&mut self, i: usize, on: bool) {
        let Some(c) = self.clips.get_mut(i) else {
            return;
        };
        c.visible.store(false, Ordering::Release);
        if !on {
            c.thumb = None;
            return;
        }
        if let Some(w) = &self.worker {
            c.visible = Arc::new(AtomicBool::new(true));
            w.push(
                self.generation,
                Job::Thumb(i, c.path.clone(), c.visible.clone()),
            );
        }
    }

    fn begin_trim(&mut self, mute: bool) {
        let Some(c) = self.clips.get(self.index) else {
            return;
        };
        let end = c.meta.duration;
        if end <= 0. {
            self.note = "Waiting for video duration from ffprobe.".into();
            return;
        }
        self.ensure_poster();
        let c = &self.clips[self.index];
        self.note.clear();
        self.trim = Some(Trim {
            // A stream copy can retain invisible frames back to the last IDR.
            // Re-encode by default so the saved range matches the preview.
            exact: true,
            end,
            ..Default::default()
        });
        if let Some(w) = &self.worker {
            w.push(
                self.generation,
                Job::Strip(self.index, c.path.clone(), self.request.clone(), end),
            );
        }
        self.open_player(mute);
        self.scrub(0., false);
    }
}

pub fn local_time(time: SystemTime) -> (String, String) {
    // The Windows CRT resolves local DST for the file's date.
    #[repr(C)]
    #[derive(Default)]
    struct Tm {
        sec: i32,
        min: i32,
        hour: i32,
        day: i32,
        month: i32,
        year: i32,
        weekday: i32,
        yearday: i32,
        dst: i32,
    }
    unsafe extern "C" {
        fn _localtime64_s(out: *mut Tm, t: *const i64) -> i32;
    }
    let mut tm = Tm::default();
    let seconds = time
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64;
    // SAFETY: both pointers are live, and Tm uses MSVC's nine-int layout.
    if unsafe { _localtime64_s(&mut tm, &seconds) } != 0 {
        return ("Unknown date".into(), String::new());
    }
    let month = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ][tm.month as usize];
    (
        format!("{} {month} {}", tm.day, tm.year + 1900),
        format!("{:02}:{:02}", tm.hour, tm.min),
    )
}

fn scan(dir: &Path) -> Vec<Clip> {
    let today = local_time(SystemTime::now()).0;
    let mut files = Vec::new();
    let Ok(items) = fs::read_dir(dir) else {
        return vec![];
    };
    for entry in items.flatten() {
        let path = entry.path();
        if !path
            .extension()
            .is_some_and(|s| s.eq_ignore_ascii_case("mp4"))
        {
            continue;
        }
        let Ok(meta) = entry.metadata() else { continue };
        if !meta.is_file() || meta.is_symlink() {
            continue;
        }
        files.push((meta.modified().unwrap_or(UNIX_EPOCH), path, meta.len()));
    }
    files.sort_unstable_by_key(|file| std::cmp::Reverse(file.0));
    files
        .into_iter()
        .take(500)
        .map(|(date, path, size)| make_clip(date, path, size, &today))
        .collect()
}

fn make_clip(date: SystemTime, path: PathBuf, size: u64, today: &str) -> Clip {
    let (mut day, time) = local_time(date);
    if day == today {
        day = "Today".into();
    }
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    let (prefix, stamp) = stem
        .split_once(" - Replay-")
        .unwrap_or(("", stem.strip_prefix("Replay-").unwrap_or("")));
    let trimmed = stamp.contains(" - trim ");
    let title = if stamp
        .split(" - trim ")
        .next()
        .is_some_and(|n| n.parse::<u64>().is_ok())
    {
        format!(
            "{} {time}{}",
            if prefix.is_empty() { "Replay" } else { prefix },
            if trimmed { " · Trim" } else { "" }
        )
    } else {
        stem.to_string()
    };
    Clip {
        game: prefix.to_string(),
        path,
        title,
        day,
        time,
        size,
        modified: Some(date),
        ..Default::default()
    }
}

// Keep display order based on the newest file in each group. Rebuild only
// after changing the library, never on a frame tick or thumbnail update.
fn group_by_day(clips: &[Clip]) -> Vec<Vec<usize>> {
    let mut groups = Vec::<Vec<usize>>::new();
    let mut indices = std::collections::HashMap::new();
    for (i, c) in clips.iter().enumerate() {
        let group = *indices.entry((&c.day, &c.game)).or_insert_with(|| {
            groups.push(Vec::new());
            groups.len() - 1
        });
        groups[group].push(i);
    }
    groups
}

fn helper(name: &str) -> Command {
    let mut cmd = Command::new(name);
    cmd.creation_flags(0x08000000)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .args([
            "-v",
            "error",
            "-protocol_whitelist",
            "file,pipe",
            "-f",
            "mov",
        ]);
    cmd
}

fn probe(path: &Path) -> Meta {
    let Ok(out) = helper("ffprobe.exe")
        .args([
            "-select_streams",
            "v:0",
            "-show_entries",
            "format=duration:stream=width,height,avg_frame_rate",
            "-of",
            "json",
        ])
        .arg(path)
        .output()
    else {
        return Meta::default();
    };
    let Ok(v) = serde_json::from_slice::<serde_json::Value>(&out.stdout) else {
        return Meta::default();
    };
    let s = &v["streams"][0];
    let fps = s["avg_frame_rate"]
        .as_str()
        .and_then(|x| x.split_once('/'))
        .and_then(|(a, b)| Some(a.parse::<f64>().ok()? / b.parse::<f64>().ok()?.max(1.)))
        .unwrap_or(0.);
    if !s["width"].is_number() || !s["height"].is_number() {
        return Meta::default();
    }
    let duration = v["format"]["duration"]
        .as_str()
        .and_then(|t| t.parse::<f64>().ok())
        .filter(|t| t.is_finite() && *t > 0.)
        .unwrap_or(0.);
    Meta {
        duration,
        description: format!("{} × {}  ·  {fps:.0} fps", s["width"], s["height"]),
    }
}

fn frame(path: &Path, (w, h): (u32, u32), position: f64) -> Option<Vec<u8>> {
    let mut cmd = helper("ffmpeg.exe");
    cmd.args(["-threads", "1"]);
    let filter = if (w, h) == STRIP {
        if position > 20. {
            // Avoid decoding thousands of inter frames just to draw ten
            // small samples. The handle preview still seeks precisely.
            cmd.args(["-skip_frame", "nokey"]);
        }
        format!(
            "fps={:.8}:start_time=0:round=up,scale=128:72:force_original_aspect_ratio=increase,crop=128:72,tpad=stop_mode=clone:stop=10,tile=10x1",
            10. / position.max(0.01)
        )
    } else {
        cmd.arg("-ss").arg(format!("{position:.3}"));
        format!("scale={w}:{h}:force_original_aspect_ratio=increase,crop={w}:{h}")
    };
    let out = cmd
        .arg("-i")
        .arg(path)
        .args([
            "-map",
            "0:v:0",
            "-an",
            "-filter_threads",
            "1",
            "-vf",
            &filter,
            "-frames:v",
            "1",
            "-pix_fmt",
            "rgba",
            "-f",
            "rawvideo",
            "pipe:1",
        ])
        .output()
        .ok()?;
    (out.status.success() && out.stdout.len() == (w * h * 4) as usize).then_some(out.stdout)
}

fn play(m: &mut Model) {
    m.library
        .toggle_player(m.status.active && m.applied.audio & 1 != 0)
}
fn back(m: &mut Model) {
    m.library
        .close_view(m.handle.clone(), m.applied.directory())
}
pub fn key(m: &mut Model, key: &rune::Key) -> bool {
    if !m.library.viewing() {
        return false;
    }
    match key {
        rune::Key::Escape => back(m),
        rune::Key::Text(x) if x == " " => play(m),
        rune::Key::Left | rune::Key::Right => {
            let dt = m
                .library
                .player
                .as_ref()
                .and_then(|p| p.frame_duration())
                .unwrap_or(1. / 60.);
            m.library.scrub(
                m.library.cursor + if *key == rune::Key::Left { -dt } else { dt },
                false,
            );
        }
        _ => return false,
    }
    true
}
fn external(m: &mut Model) {
    let l = &mut m.library;
    if let Some(c) = l.clips.get(l.index)
        && let Err(e) = Command::new("explorer.exe").arg(&c.path).spawn()
    {
        l.note = e.to_string();
    }
}

fn export(path: &Path, start: f64, duration: f64, exact: bool) -> Result<PathBuf, String> {
    if !start.is_finite() || !duration.is_finite() || start < 0. || duration <= 0. {
        return Err("Invalid trim range.".into());
    }
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    let base = if stem.contains(" - Replay-") {
        stem.split(" - trim ").next().unwrap_or(&stem)
    } else {
        &stem
    };
    let dst = path.with_file_name(format!("{base} - trim {stamp}.mp4"));
    let tmp = path.with_file_name(format!(".trim-{}-{stamp}.partial", std::process::id()));
    let file = fs::File::create_new(&tmp).map_err(|e| e.to_string())?;
    drop(file);
    let mut cmd = helper("ffmpeg.exe");
    cmd.args([
        "-y",
        "-xerror",
        "-threads",
        "2",
        "-ss",
        &format!("{start:.4}"),
        "-i",
    ])
    .arg(path)
    .args([
        "-t",
        &format!("{duration:.4}"),
        "-map",
        "0:v:0",
        "-map",
        "0:a:0?",
    ]);
    if exact {
        cmd.args([
            "-fps_mode",
            "passthrough",
            "-enc_time_base:v",
            "demux",
            "-c:v",
            "libx264",
            "-preset",
            "veryfast",
            "-crf",
            "17",
            "-threads",
            "2",
            "-c:a",
            "aac",
            "-b:a",
            "160k",
        ]);
    } else {
        cmd.args(["-c", "copy"]);
    }
    let result = cmd
        .args(["-f", "mp4"])
        .arg(&tmp)
        .status()
        .map_err(|e| e.to_string())
        .and_then(|s| {
            let actual = probe(&tmp).duration;
            if s.success()
                && actual > 0.
                && (actual - duration).abs() <= 0.15
                && frame(&tmp, TILE, 0.).is_some()
            {
                Ok(())
            } else {
                Err("Trim failed validation. Try Exact cut. The original is unchanged.".into())
            }
        })
        .and_then(|()| crate::windows::publish(&tmp, &dst).map_err(|e| e.to_string()))
        .map(|()| dst);
    let _ = fs::remove_file(tmp);
    result
}

// Keep a recoverable original even when Replace was explicitly requested.
// Never overwrite an unrelated file if the source changed during the export.
fn replace(original: &Path, rendered: &Path) -> std::io::Result<PathBuf> {
    let dir = original.with_file_name("Originals");
    fs::create_dir_all(&dir)?;
    let backup = dir.join(rendered.file_name().unwrap());
    fs::hard_link(original, &backup)?;
    fs::rename(rendered, original)?;
    Ok(backup)
}
fn save(m: &mut Model, replace_original: bool) {
    let Some(handle) = m.handle.clone() else {
        return;
    };
    let l = &mut m.library;
    let Some(t) = &mut l.trim else { return };
    if t.saving {
        return;
    }
    let path = l.clips[l.index].path.clone();
    let modified = l.clips[l.index].modified;
    let size = l.clips[l.index].size;
    let recycle = m.applied.recycle && !replace_original;
    let (a, d, exact, g) = (t.start, t.end - t.start, t.exact, l.generation);
    t.confirm = false;
    t.saving = true;
    let cursor = l.cursor;
    l.leave();
    l.cursor = cursor;
    l.note.clear();
    thread::spawn(move || {
        let result = export(&path, a, d, exact);
        let mut message = String::new();
        if let Ok(rendered) = &result
            && (replace_original || recycle)
        {
            let unchanged = fs::symlink_metadata(&path).is_ok_and(|f| {
                f.is_file()
                    && f.len() == size
                    && modified.is_some()
                    && f.modified().ok() == modified
            });
            if !unchanged {
                message = "Source changed. Saved the trim separately.".into();
            } else if replace_original {
                message = if replace(&path, rendered).is_ok() {
                    "Replaced. Backup saved in Originals."
                } else {
                    "Could not replace. Saved the trim separately."
                }
                .into();
            } else if !crate::windows::recycle(&path) {
                message = "Trim saved. Could not recycle the original.".into();
            }
        }
        let ui = handle.clone();
        handle.update(move |m, _| {
            let l = &mut m.library;
            if l.generation != g {
                return;
            }
            match result {
                Ok(_) => {
                    l.leave();
                    l.trim = None;
                    l.refresh(ui, m.applied.directory());
                    if !message.is_empty() {
                        m.toast(message);
                    }
                }
                Err(e) => {
                    l.note = e;
                    if let Some(t) = &mut l.trim {
                        t.saving = false;
                        t.confirm = false;
                    }
                    l.open_player(l.muted);
                }
            }
        });
    });
}

fn clock(t: f64, precise: bool) -> String {
    let n = if precise {
        (t * 100.).round() as u64
    } else {
        t.round() as u64 * 100
    };
    let text = format!("{}:{:02}", n / 6000, n / 100 % 60);
    if precise {
        format!("{text}.{:02}", n % 100)
    } else {
        text
    }
}

pub(crate) fn button(
    key: &'static str,
    label: &str,
    w: f32,
    primary: bool,
    f: impl Fn(&mut Model) + 'static,
) -> El {
    row()
        .key(key)
        .size(w, 56.)
        .center()
        .radius(28.)
        .role("button")
        .label(label.to_owned())
        .focusable(true)
        .fill(if primary {
            Color::WHITE
        } else {
            Color::TRANSPARENT
        })
        .hover(if primary {
            Color::WHITE.alpha(0.86)
        } else {
            Color::WHITE.alpha(0.13)
        })
        .child(txt(
            label,
            if primary { 16. } else { 14. },
            if primary { "#080808" } else { WHITE },
        ))
        .on_press(move |m: &mut Model, _: &mut Tx| f(m))
}

fn backdrop(l: &Library, c: &Clip, w: f32, h: f32, editing: bool) -> El {
    let mut image = el().absolute(0., 0.).size(w, h).fill(Color::BLACK);
    if let Some(p) = &l.player {
        image = image.video(p, SurfaceFit::Fill);
    } else if let Some(px) = l.poster.as_ref().or(c.thumb.as_ref()) {
        image = image.pixels_fit(px, SurfaceFit::Fill);
    }
    let mid = if editing { 0.0 } else { 0.47 };
    image.child(el().size(w, h).absolute(0., 0.).linear_gradient(
        std::f32::consts::PI,
        [
            (0., Color::BLACK.alpha(0.96)),
            (0.20, Color::BLACK.alpha(mid)),
            (0.50, Color::BLACK.alpha(mid)),
            (0.81, Color::BLACK.alpha(0.85)),
            (1., Color::BLACK),
        ],
    ))
}

fn tile(c: &Clip, i: usize, g: u64) -> El {
    let mut photo = el()
        .size(260., 146.)
        .radius(8.)
        .fill(Color::WHITE.alpha(0.07));
    if let Some(px) = &c.thumb {
        photo = photo.pixels_fit(px, SurfaceFit::Fill);
    }
    if c.meta.duration > 0. {
        photo = photo
            .child(
                el().size(260., 42.)
                    .absolute(0., 104.)
                    .gradient(Color::BLACK.alpha(0.), Color::BLACK.alpha(0.72))
                    .clip_rounded(8.),
            )
            .child(txt(&clock(c.meta.duration, false), 12., WHITE).absolute(221., 122.));
    }
    col()
        .key(format!("clip-{g}-{i}"))
        .size(260., 180.)
        .gap(7.)
        .role("button")
        .label(c.title.clone())
        .focusable(true)
        .on_press(move |m: &mut Model| {
            m.show_clip = true;
            m.library.select(i)
        })
        .on_visible(move |m: &mut Model, on, _| {
            if m.library.generation == g {
                m.library.visible(i, on)
            }
        })
        .child(photo)
        .child(txt(&c.title, 13., WHITE).w(259.).truncate())
}

pub fn moments(s: &Model, w: f32, h: f32) -> El {
    let l = &s.library;
    let Some(c) = l.clips.get(l.index) else {
        return el().size(w, h);
    };
    if let Some(t) = &l.trim {
        return editor(l, c, t, w, h);
    }
    if let Some(p) = &l.player {
        return viewer(l, p, c, w, h);
    }
    let mut info = format!("{} {}", c.day, c.time);
    if !c.game.is_empty() {
        info.push_str(&format!("  ·  {}", c.game));
    }
    if c.meta.duration > 0. {
        info.push_str(&format!("  ·  {}", clock(c.meta.duration, false)));
    }
    if !l.note.is_empty() {
        info.push_str(&format!("  ·  {}", l.note));
    }
    let mut list = col()
        .key(format!("moments-shelf-{}", l.generation))
        .absolute(0., 486.)
        .size(w, (h - 486.).max(60.))
        .scroll(ScrollSpec::default())
        .gap(24.)
        .py(12.);
    for (j, ids) in l.groups.iter().enumerate() {
        let first = &l.clips[ids[0]];
        let (day, game) = (&first.day, &first.game);
        let mut title = row().h(20.).center_y().gap(6.).child(txt(day, 14., WHITE));
        if !game.is_empty() {
            title = title.child(txt(&format!("·  {game}"), 14., GREY));
        }
        let mut strip = row()
            .key(format!("group-{}-{j}", l.generation))
            .size(w, 180.)
            .scroll_x()
            .gap(16.)
            .px(40.);
        for &i in ids {
            strip = strip.child(tile(&l.clips[i], i, l.generation));
        }
        list = list.child(
            col()
                .w(w)
                .h(216.)
                .gap(16.)
                .child(row().px(40.).child(title))
                .child(strip),
        );
    }
    if !s.show_clip && s.live.is_some() {
        return el()
            .size(w, h)
            .fill(Color::BLACK)
            .child(crate::ui::live_image(s, w))
            .child(timeline(s, w))
            .child(list);
    }
    el().size(w, h)
        .fill(Color::BLACK)
        .child(backdrop(l, c, w, 466., false))
        .child(
            display(&c.title, 70., WHITE)
                .absolute(40., 278.)
                .w((w - 270.).max(160.))
                .truncate(),
        )
        .child(
            txt(&info, 14., GREY)
                .absolute(40., 366.)
                .w((w - 260.).max(160.))
                .truncate(),
        )
        .child(
            button("clip-trim", "Trim", 66., false, |m| {
                m.library
                    .begin_trim(m.status.active && m.applied.audio & 1 != 0)
            })
            .absolute(w - 194., 329.),
        )
        .child(
            button(
                "clip-play",
                if l.note.is_empty() { "Play" } else { "Open" },
                88.,
                true,
                if l.note.is_empty() { play } else { external },
            )
            .absolute(w - 128., 329.),
        )
        .child(if s.can_return_to_live() {
            button("return-live", "Back to live", 120., false, |m| {
                m.show_clip = false
            })
            .absolute(w - 172., 62.)
        } else {
            el().absolute(0., 0.)
        })
        .child(timeline(s, w))
        .child(list)
}

fn mute(l: &Library) -> El {
    button(
        "mute",
        if l.muted { "Unmute" } else { "Mute" },
        80.,
        false,
        |m| {
            let l = &mut m.library;
            if let Some(p) = &l.player {
                l.muted = !l.muted;
                p.set_muted(l.muted);
            }
        },
    )
}
fn viewer(l: &Library, p: &rune::Player, c: &Clip, w: f32, h: f32) -> El {
    let duration = c.meta.duration.max(0.001);
    let pos = (l.cursor / duration).clamp(0., 1.) as f32 * (w - 80.);
    el().size(w, h)
        .fill(Color::BLACK)
        .child(
            el().key("movie")
                .absolute(0., 46.)
                .size(w, h - 158.)
                .video(p, SurfaceFit::Fit)
                .on_press(play),
        )
        .child(
            el().key("seek")
                .absolute(40., h - 113.)
                .size(w - 80., 28.)
                .role("slider")
                .label("Seek")
                .child(
                    el().size(w - 80., 4.)
                        .absolute(0., 12.)
                        .fill(Color::WHITE.alpha(0.22)),
                )
                .child(el().size(pos, 4.).absolute(0., 12.).fill(Color::WHITE))
                .child(
                    el().size(12., 12.)
                        .absolute(pos - 6., 8.)
                        .radius(6.)
                        .fill(Color::WHITE),
                )
                .on_drag(move |m: &mut Model, d: &mut Drag, tx| {
                    m.library.scrub(
                        f64::from(d.x / d.w) * duration,
                        !matches!(d.phase, Phase::Up),
                    );
                    tx.instant();
                }),
        )
        .child(
            button(
                "pause",
                if l.playing { "Pause" } else { "Play" },
                90.,
                true,
                play,
            )
            .absolute(40., h - 76.),
        )
        .child(
            txt(
                &format!("{}  /  {}", clock(l.cursor, true), clock(duration, true)),
                14.,
                WHITE,
            )
            .absolute(150., h - 56.),
        )
        .child(
            txt(&c.title, 16., GREY)
                .w(w - 660.)
                .truncate()
                .absolute(322., h - 57.),
        )
        .child(mute(l).absolute(w - 300., h - 76.))
        .child(
            button("edit", "Trim", 80., false, |m| {
                m.library
                    .begin_trim(m.status.active && m.applied.audio & 1 != 0)
            })
            .absolute(w - 208., h - 76.),
        )
        .child(button("back", "Done", 88., false, back).absolute(w - 128., h - 76.))
}
fn editor(l: &Library, c: &Clip, t: &Trim, w: f32, h: f32) -> El {
    let duration = c.meta.duration;
    let left = 40.;
    let width = (w - 2. * left).max(1.);
    let x = |at: f64| left + (at / duration) as f32 * width;
    let a = x(t.start);
    let b = x(t.end);
    let span = t.end - t.start;
    let bytes = c.size as f64 * span / duration / 1_000_000.;
    let estimate = if bytes < 1. {
        format!("{:.0} KB", bytes * 1000.)
    } else {
        format!("{bytes:.0} MB")
    };
    let y = h - 119.;
    let mut strip = el()
        .absolute(left, y)
        .size(width, 72.)
        .radius(5.)
        .fill(Color::WHITE.alpha(0.14));
    if let Some(px) = &t.strip {
        strip = strip.pixels_fit(px, SurfaceFit::Stretch);
    }
    let mut track = el()
        .key("trim-range")
        .size(width, 100.)
        .absolute(left, y - 14.)
        .role("slider")
        .label("Drag a handle to trim or click the filmstrip to seek".to_string())
        .on_drag(move |m: &mut Model, d: &mut Drag, tx| {
            let l = &mut m.library;
            let Some(t) = &mut l.trim else {
                return;
            };
            if t.saving {
                return;
            }
            let point = (f64::from(d.x / d.w) * duration).clamp(0., duration);
            let min = duration.min(0.1);
            if matches!(d.phase, Phase::Down) {
                let da = (point - t.start).abs();
                let db = (point - t.end).abs();
                let margin = 14. * duration / f64::from(d.w);
                d.data = if da.min(db) > margin {
                    0.
                } else if da < db {
                    -1.
                } else {
                    1.
                };
                d.data_xy = [t.start as f32, t.end as f32];
            }
            t.confirm = false;
            let at = if d.data < 0. {
                t.start = point.min((t.end - min).max(0.));
                t.start
            } else if d.data > 0. {
                t.end = point.max((t.start + min).min(duration));
                t.end
            } else {
                point
            };
            if d.cancelled {
                t.start = d.data_xy[0] as f64;
                t.end = d.data_xy[1] as f64;
            }
            l.scrub(at, !matches!(d.phase, Phase::Up));
            tx.instant();
        });
    track = track
        .child(
            el().absolute(0., 14.)
                .size(a - left, 72.)
                .fill(Color::BLACK.alpha(0.75)),
        )
        .child(
            el().absolute(b - left, 14.)
                .size((left + width - b).max(0.), 72.)
                .fill(Color::BLACK.alpha(0.75)),
        )
        .child(
            el().absolute(a - left, 14.)
                .size(b - a, 72.)
                .border(2., Color::WHITE),
        );
    for x in [a, b] {
        track = track.child(
            el().absolute(x - left - 4., 5.)
                .size(8., 90.)
                .radius(4.)
                .fill(Color::WHITE)
                .child(el().absolute(3., 35.).size(2., 20.).fill(Color::BLACK)),
        );
    }
    track = track.child(
        el().absolute(x(l.cursor) - left - 1., 10.)
            .size(2., 80.)
            .fill(Color::WHITE),
    );
    let mut details = format!("{} {}  ·  {}", c.day, c.time, c.meta.description);
    if !c.game.is_empty() {
        details = format!("{}  ·  {details}", c.game);
    }
    let mut root = el()
        .size(w, h)
        .fill(Color::BLACK)
        .child(backdrop(l, c, w, y, true))
        .child(
            row()
                .absolute(40., y - 181.)
                .h(26.)
                .gap(12.)
                .center_y()
                .child(txt(&c.title, 18., WHITE).truncate())
                .child(txt(&details, 14., GREY).truncate())
                .w((w - 446.).max(120.)),
        )
        .child(
            button(
                "trim-play",
                &format!(
                    "{}   {}  /  {}",
                    if l.playing { "Ⅱ" } else { "▶" },
                    clock(l.cursor, true),
                    clock(duration, true)
                ),
                186.,
                false,
                play,
            )
            .absolute(w - 219., y - 197.),
        )
        .child(mute(l).absolute(w - 304., y - 197.))
        .child(
            row()
                .absolute(40., y - 147.)
                .h(94.)
                .center_y()
                .gap(20.)
                .child(display(
                    &clock(span, true),
                    if w < 1050. { 43. } else { 66. },
                    WHITE,
                ))
                .child(txt(&format!("kept  ·  about {estimate}"), 14., GREY)),
        )
        .child(
            button(
                "trim-exact",
                if t.exact {
                    "●   Exact cut"
                } else {
                    "○   Exact cut"
                },
                116.,
                false,
                |m| {
                    if let Some(t) = &mut m.library.trim
                        && !t.saving
                    {
                        t.exact = !t.exact;
                        t.confirm = false;
                    }
                },
            )
            .absolute(w - 472., y - 120.),
        )
        .child(
            button(
                "trim-replace",
                if t.confirm {
                    "Confirm replace"
                } else {
                    "Replace original"
                },
                138.,
                false,
                |m| {
                    if let Some(t) = &mut m.library.trim
                        && !t.saving
                    {
                        if t.confirm {
                            save(m, true);
                        } else {
                            t.confirm = true;
                        }
                    }
                },
            )
            .absolute(w - 343., y - 120.),
        )
        .child(button("trim-cancel", "Cancel", 76., false, back).absolute(w - 390., y - 197.))
        .child(
            button(
                "trim-save",
                if t.saving { "Saving…" } else { "Save as new" },
                146.,
                true,
                |m| save(m, false),
            )
            .absolute(w - 186., y - 120.),
        )
        .child(strip)
        .child(track);
    if !l.note.is_empty() || t.confirm || (!t.exact && t.start > 0.) {
        root = root.child(
            txt(
                if t.confirm {
                    "Replace this clip and keep a backup in Originals?"
                } else if l.note.is_empty() {
                    "Quick cut can include earlier frames. Choose Exact cut to remove them."
                } else {
                    &l.note
                },
                14.,
                WHITE,
            )
            .absolute(40., y - 212.),
        );
    }
    let start_label = (a - 40.).max(6.).min(w - 181.);
    let end_label = (b - 40.).min(w - 86.).max(start_label + 94.);
    for (pos, time) in [(start_label, t.start), (end_label, t.end)] {
        root = root.child(display(&clock(time, true), 18., WHITE).absolute(pos, y - 41.));
    }
    let spacing = if duration > 160. {
        (duration / 8.).ceil()
    } else if duration <= 20. {
        5.
    } else if duration <= 70. {
        10.
    } else {
        20.
    };
    for k in 0..=(duration / spacing).min(9.) as usize {
        let t = k as f64 * spacing;
        root = root.child(txt(&clock(t, false), 12., "#666666").absolute(x(t), y + 88.));
    }
    root
}

#[cfg(test)]
mod tests {
    use super::*;
    fn dir(suffix: &str) -> PathBuf {
        let d = std::env::current_dir()
            .unwrap()
            .join("target")
            .join(format!(
                "media-{suffix}-{}-{}",
                std::process::id(),
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
        fs::create_dir(&d).unwrap();
        d
    }
    #[test]
    fn navigation_prioritizes_latest_requests_and_discards_stale_indices() {
        let (worker, _rx) = Worker::new();
        let live = Arc::new(AtomicBool::new(true));
        for i in 0..64 {
            worker.push(4, Job::Thumb(i, PathBuf::new(), live.clone()));
        }
        let old = Arc::new(AtomicBool::new(true));
        worker.push(4, Job::Poster(2, PathBuf::new(), old.clone(), 0.));
        old.store(false, Ordering::Release);
        worker.push(4, Job::Poster(1, PathBuf::new(), live.clone(), 0.));
        worker.push(4, Job::Strip(1, PathBuf::new(), live.clone(), 12.));
        {
            let queue = worker.pending.lock().unwrap();
            assert_eq!(queue.len(), 66);
            assert!(matches!(queue[0].1, Job::Strip(1, ..)));
            assert!(matches!(queue[1].1, Job::Poster(1, ..)));
        }
        worker.push(5, Job::Thumb(0, PathBuf::new(), live));
        assert_eq!(worker.pending.lock().unwrap().len(), 1);
    }
    #[test]
    fn incremental_saves_keep_index_bounded_and_defer_hidden_work() {
        let mut l = Library {
            ready: true,
            ..Default::default()
        };
        for i in 0..501 {
            let date = UNIX_EPOCH + std::time::Duration::from_secs(i);
            l.insert_saved(make_clip(
                date,
                format!("Test - Replay-{i}.mp4").into(),
                i,
                "",
            ));
        }
        assert_eq!(l.clips.len(), 500);
        assert_eq!(l.clips[0].size, 500);
        assert_eq!(l.clips.last().unwrap().size, 1);
        assert_eq!(l.groups.iter().map(Vec::len).sum::<usize>(), 500);
        assert!(!l.request.load(Ordering::Acquire));
        let g = l.generation;
        l.saved("hidden.mp4".into(), None, false);
        assert!(l.deferred());
        assert_eq!(l.generation, g);
        l.clear();
        assert!(!l.deferred());
    }
    #[test]
    fn replace_preserves_source_and_never_clobbers_backup() {
        let d = dir("backup");
        let src = d.join("Game - Replay-111.mp4");
        let dst = d.join("Game - Replay-111 - trim 222.mp4");
        fs::write(&src, b"original").unwrap();
        fs::write(&dst, b"edited").unwrap();
        assert!(crate::windows::publish(&dst, &src).is_err());
        let clips = scan(&d);
        assert!(
            clips
                .iter()
                .any(|c| c.title.ends_with("· Trim") && !c.title.contains("222"))
        );
        let backup = replace(&src, &dst).unwrap();
        assert_eq!(fs::read(&src).unwrap(), b"edited");
        assert_eq!(fs::read(&backup).unwrap(), b"original");
        fs::write(&dst, b"collision").unwrap();
        assert!(replace(&src, &dst).is_err());
        assert_eq!(fs::read(&src).unwrap(), b"edited");
        assert_eq!(fs::read(&backup).unwrap(), b"original");
    }
    #[test]
    #[ignore = "requires local FFmpeg and ffprobe"]
    fn media_roundtrip_and_failed_export() {
        let d = dir("av");
        let src = d.join("Outpost - Replay-999.mp4");
        assert!(
            Command::new("ffmpeg.exe")
                .creation_flags(0x08000000)
                .args([
                    "-v",
                    "error",
                    "-f",
                    "lavfi",
                    "-i",
                    "testsrc2=size=480x270:rate=30",
                    "-f",
                    "lavfi",
                    "-i",
                    "sine=frequency=440:sample_rate=48000",
                    "-t",
                    "22",
                    "-g",
                    "60",
                    "-bf",
                    "0",
                    "-c:v",
                    "libx264",
                    "-preset",
                    "ultrafast",
                    "-threads",
                    "2",
                    "-c:a",
                    "aac",
                    "-n"
                ])
                .arg(&src)
                .status()
                .unwrap()
                .success()
        );
        let original = fs::read(&src).unwrap();
        let cache = Mutex::new(MediaCache::default());
        let visible = Arc::new(AtomicBool::new(true));
        let start = std::time::Instant::now();
        let (info, image) = decode(&cache, &src, TILE, 0., &visible);
        let cold = start.elapsed();
        let id = image.unwrap().id();
        assert!(info.unwrap().duration > 21.);
        let start = std::time::Instant::now();
        for _ in 0..100 {
            let (info, image) = decode(&cache, &src, TILE, 0., &visible);
            assert_eq!(image.unwrap().id(), id);
            assert!(info.unwrap().duration > 21.);
        }
        eprintln!("thumbnail cold {cold:?}, 100 hits {:?}", start.elapsed());
        let poster = decode(&cache, &src, HERO, 0., &visible).1.unwrap().id();
        assert_ne!(poster, id);
        assert_eq!(
            decode(&cache, &src, HERO, 0., &visible).1.unwrap().id(),
            poster
        );
        let strip = frame(&src, STRIP, 22.).unwrap();
        for i in 0..10 {
            assert!(strip.as_chunks::<{ 1280 * 4 }>().0.iter().any(|row| {
                row[512 * i..512 * (i + 1)]
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .any(|px| px[0] > 100)
            }));
        }
        for exact in [true, false] {
            let dst = export(&src, 3.21, 4.6, exact).unwrap();
            assert!((probe(&dst).duration - 4.6).abs() < 0.05);
            assert!(
                helper("ffmpeg.exe")
                    .args(["-xerror", "-i"])
                    .arg(&dst)
                    .args([
                        "-map",
                        "0:v:0",
                        "-map",
                        "0:a:0",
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
            if exact {
                let got = frame(&dst, TILE, 0.).unwrap();
                let expected = frame(&src, TILE, 3.21).unwrap();
                let error = got
                    .iter()
                    .zip(&expected)
                    .map(|(x, y)| x.abs_diff(*y) as usize)
                    .sum::<usize>() as f64
                    / got.len() as f64;
                assert!(error < 4., "first frame mean error {error}");
            }
        }
        assert!(export(&src, 30., 4., true).is_err());
        assert_eq!(fs::read(&src).unwrap(), original);
        assert!(
            fs::read_dir(d)
                .unwrap()
                .all(|e| e.unwrap().path().extension().unwrap() == "mp4")
        );
    }
}
