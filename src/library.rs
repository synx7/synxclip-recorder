//! Local Moments. Decode only visible tiles, on one worker, without maintaining a disk cache.
mod native;
use crate::cache::{Cache, FileKey};
use crate::ui::{Model, display, timeline, txt};
use rune::{AppHandle, Color, Drag, El, Phase, Pixels, ScrollSpec, SurfaceFit, Tx, col, el, row};

use std::{
    fs,
    io::{self, Read},
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, SyncSender},
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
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
impl Clip {
    fn cancel(&self) {
        self.visible.store(false, Ordering::Release);
        self.cover_visible.store(false, Ordering::Release);
    }
    fn same_file(&self, other: &Self) -> bool {
        self.path == other.path && self.modified == other.modified && self.size == other.size
    }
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
    strip_request: Option<Request>,
    /// What this save does to the source, fixed when the export starts.
    committed: Option<Source>,
}

/// Cancels its decode when dropped, however the owner goes away.
struct Request(Flag);
impl Request {
    fn new() -> Self {
        Self(Arc::new(AtomicBool::new(true)))
    }
}
impl Drop for Request {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

/// What happens to the original clip once a trim is saved.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Source {
    Keep,
    Recycle,
    Backup,
}
impl Source {
    fn new(replace: bool, recycle: bool) -> Self {
        match (replace, recycle) {
            (true, _) => Self::Backup,
            (_, true) => Self::Recycle,
            _ => Self::Keep,
        }
    }
    fn label(self) -> &'static str {
        match self {
            Self::Keep => "Original stays in place",
            Self::Recycle => "Original goes to the Recycle Bin",
            Self::Backup => "Original is kept in Originals",
        }
    }
}
impl Trim {
    fn source(&self, recycle: bool) -> Source {
        self.committed
            .unwrap_or_else(|| Source::new(self.confirm, recycle))
    }
}

#[derive(Default)]
enum Delete {
    #[default]
    Idle,
    Confirm(FileKey),
    Moving,
}

#[derive(Default)]
pub struct Library {
    clips: Vec<Clip>,
    total_bytes: u64,
    backup_bytes: u64,
    revision: u64,
    groups: Vec<Vec<usize>>,
    index: usize,
    generation: u64,
    poster: Option<Pixels>,
    trim: Option<Trim>,
    pending_trim: Option<Request>,
    delete: Delete,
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
    Inspect(PathBuf, Flag),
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
        if matches!(job, Job::Inspect(..) | Job::Poster(..) | Job::Strip(..)) {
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
        let (Self::Inspect(_, f)
        | Self::Thumb(_, _, f)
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
            let value = probe_with(path, Some(flag));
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
    let pixels = frame_with(path, shape, at, Some(flag))
        .map(|data| Pixels::from_rgba(shape.0, shape.1, data));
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

/// Identifies one revision of one clip. Unlike an index, it survives new saves.
#[derive(Clone, PartialEq, Debug)]
pub struct CoverId {
    path: PathBuf,
    modified: Option<SystemTime>,
    size: u64,
    generation: u64,
}
pub struct Cover<'a> {
    pub id: CoverId,
    pub image: Option<&'a Pixels>,
}
impl Library {
    pub fn game_summary(&self, name: &str) -> (String, Option<Cover<'_>>) {
        let mut clips = self.clips.iter().filter(|c| c.game == name);
        let Some(first) = clips.next() else {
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
                id: CoverId {
                    path: first.path.clone(),
                    modified: first.modified,
                    size: first.size,
                    generation: self.generation,
                },
                image: first.cover.as_ref(),
            }),
        )
    }
    pub fn cover_visible(&mut self, id: &CoverId, on: bool) {
        if id.generation != self.generation {
            return;
        }
        let Some((i, c)) = self
            .clips
            .iter_mut()
            .enumerate()
            .find(|(_, c)| c.path == id.path && c.modified == id.modified && c.size == id.size)
        else {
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
        self.trimming() || self.player.is_some() || !matches!(self.delete, Delete::Idle)
    }
    pub fn mute_for_capture(&mut self) {
        if let Some(p) = &self.player {
            p.set_muted(true);
            self.muted = true;
        }
    }
    pub fn pause(&mut self) {
        self.cancel_delete();
        if self.pending_trim.take().is_some() {
            self.note.clear();
        }
        if let Some(p) = &self.player {
            p.pause();
        }
        self.playing = false;
    }
    pub fn leave(&mut self) {
        self.cancel_delete();
        self.pending_trim = None;
        if let Some(player) = self.player.take() {
            player.pause();
        }
        self.playing = false;
        self.cursor = 0.;
    }
    fn cancel_delete(&mut self) {
        if matches!(self.delete, Delete::Confirm(_)) {
            self.delete = Delete::Idle;
        }
    }
    fn ask_delete(&mut self) {
        if self.trimming() || !matches!(self.delete, Delete::Idle) {
            return;
        }
        let Some(c) = self.clips.get(self.index) else {
            return;
        };
        let Some(modified) = c.modified else { return };
        let key = FileKey {
            path: c.path.clone(),
            size: c.size,
            modified,
        };
        self.pause();
        self.delete = Delete::Confirm(key);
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
            self.note = if self.trimming() {
                "Playback unavailable. You can still trim and save."
            } else {
                "Player unavailable. Use Open to play externally."
            }
            .into();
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
        self.clips.iter().for_each(Clip::cancel);
        let generation = self.generation.wrapping_add(1);
        *self = Self {
            generation,
            ..Default::default()
        };
    }

    pub fn bytes(&self) -> u64 {
        self.total_bytes
    }
    pub fn backups(&self) -> u64 {
        self.backup_bytes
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
        // A repeated notification must not drop images that are already shown.
        if self.clips.iter().any(|c| c.same_file(&clip)) {
            return;
        }
        let selected = self.clips.get(self.index).map(|c| c.path.clone());
        self.total_bytes = self.total_bytes.saturating_add(clip.size);
        if let Some(i) = self.clips.iter().position(|c| c.path == clip.path) {
            let replaced = self.clips.remove(i);
            replaced.cancel();
            self.total_bytes = self.total_bytes.saturating_sub(replaced.size);
        }
        let at = self.clips.partition_point(|c| c.modified > clip.modified);
        self.clips.insert(at, clip);
        self.clips.iter().skip(500).for_each(Clip::cancel);
        self.clips.truncate(500);
        self.groups = group_by_day(&self.clips);
        self.revision = self.revision.wrapping_add(1);
        if let Some(i) = selected.and_then(|path| self.clips.iter().position(|c| c.path == path)) {
            self.index = i;
        } else {
            self.select(0);
        }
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
            let (entries, total, backups) = scan(&directory);
            let groups = group_by_day(&entries);
            if !active.load(Ordering::Acquire) {
                return;
            }
            handle.update(move |m, _| {
                let l = &mut m.library;
                if l.generation != generation {
                    return;
                }
                l.total_bytes = total;
                l.backup_bytes = backups;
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
                    if let Job::Inspect(path, flag) = job {
                        if flag.load(Ordering::Acquire) {
                            let info = probe_with(&path, Some(&flag));
                            handle.update(move |m, _| {
                                let mute = m.status.active && m.applied.audio & 1 != 0;
                                if m.library.generation == generation {
                                    m.library.finish_inspection(&path, &flag, info, mute);
                                }
                            });
                        }
                        continue;
                    }
                    let cover = matches!(&job, Job::Cover(..));
                    let (i, path, flag, shape, position) = match job {
                        Job::Inspect(..) => unreachable!(),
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
                        // Saves can shift indices while a worker is decoding.
                        let i = if l.clips.get(i).is_some_and(|c| c.path == path) {
                            i
                        } else if let Some(index) = l.clips.iter().position(|c| c.path == path) {
                            index
                        } else {
                            return;
                        };
                        l.revision = l.revision.wrapping_add(1);
                        let Some(c) = l.clips.get_mut(i) else {
                            return;
                        };
                        if let Some(meta) = meta
                            && meta.duration > 0.
                        {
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
                                if l.note.is_empty() && l.trim.is_none() {
                                    l.note =
                                        "Preview unavailable. Use Open to play externally.".into();
                                }
                            }
                        } else if l.index == i
                            && let Some(t) = &mut l.trim
                        {
                            t.strip_request = None;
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
            self.revision = self.revision.wrapping_add(1);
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

    fn finish_inspection(&mut self, path: &Path, flag: &Flag, info: Meta, mute: bool) {
        if !self
            .pending_trim
            .as_ref()
            .is_some_and(|r| Arc::ptr_eq(&r.0, flag))
            || !self.clips.get(self.index).is_some_and(|c| c.path == path)
        {
            return;
        }
        self.pending_trim = None;
        let clip = &mut self.clips[self.index];
        if info.duration > 0. {
            clip.meta = info;
        }
        if clip.meta.duration > 0. {
            self.begin_trim(mute);
        } else {
            self.note =
                "Can't read video duration. Check the file or install FFmpeg, then retry Trim."
                    .into();
        }
    }
    fn begin_trim(&mut self, mute: bool) {
        let Some(c) = self.clips.get(self.index) else {
            return;
        };
        let end = c.meta.duration;
        if end <= 0. {
            // The tile may be off-screen, cancelled or already failed.
            // A click must own its own high-priority request and complete
            // automatically, without a second click or a visible thumbnail.
            if self.pending_trim.is_none() {
                if let Some(worker) = &self.worker {
                    let request = Request::new();
                    worker.push(
                        self.generation,
                        Job::Inspect(c.path.clone(), request.0.clone()),
                    );
                    self.pending_trim = Some(request);
                    self.note = "Reading clip duration...".into();
                } else {
                    self.note = "Clip library unavailable. Reopen Moments and retry Trim.".into();
                }
            }
            return;
        }
        self.pending_trim = None;
        self.ensure_poster();
        let c = &self.clips[self.index];
        self.note.clear();
        // The strip has its own lifetime. The poster outlives the editor.
        let request = Request::new();
        let flag = request.0.clone();
        self.trim = Some(Trim {
            // A stream copy can retain invisible frames back to the last IDR.
            // Re-encode by default so the saved range matches the preview.
            exact: true,
            end,
            strip_request: Some(request),
            ..Default::default()
        });
        if let Some(w) = &self.worker {
            w.push(
                self.generation,
                Job::Strip(self.index, c.path.clone(), flag, end),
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

fn media_files(dir: &Path) -> impl Iterator<Item = (SystemTime, PathBuf, u64)> {
    fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            if !path.extension()?.eq_ignore_ascii_case("mp4") {
                return None;
            }
            let m = entry.metadata().ok()?;
            (m.is_file() && !m.is_symlink())
                .then(|| (m.modified().unwrap_or(UNIX_EPOCH), path, m.len()))
        })
}

fn scan(dir: &Path) -> (Vec<Clip>, u64, u64) {
    use std::{cmp::Reverse, collections::BinaryHeap};
    let today = local_time(SystemTime::now()).0;
    let mut newest = BinaryHeap::with_capacity(501);
    let mut total = 0u64;
    for file in media_files(dir) {
        total = total.saturating_add(file.2);
        newest.push(Reverse(file));
        if newest.len() > 500 {
            newest.pop();
        }
    }
    let backups =
        media_files(&dir.join("Originals")).fold(0u64, |sum, (_, _, n)| sum.saturating_add(n));
    let clips = newest
        .into_sorted_vec()
        .into_iter()
        .map(|Reverse((date, path, size))| make_clip(date, path, size, &today))
        .collect();
    (clips, total, backups)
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
    // A login-started app may have inherited PATH before WinGet updated it.
    let mut cmd = std::env::var_os("LOCALAPPDATA")
        .map(|dir| PathBuf::from(dir).join("Microsoft/WinGet/Links").join(name))
        .filter(|path| path.is_file())
        .map_or_else(|| Command::new(name), Command::new);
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

static STOP: AtomicBool = AtomicBool::new(false);
static HELPERS: std::sync::RwLock<()> = std::sync::RwLock::new(());
static EXPORTS: Mutex<Vec<thread::JoinHandle<()>>> = Mutex::new(Vec::new());

pub fn shutdown() {
    STOP.store(true, Ordering::Release);
    // Let in-progress publication finish and remove uncommitted trim files.
    for worker in EXPORTS.lock().unwrap().drain(..) {
        let _ = worker.join();
    }
    drop(HELPERS.write().unwrap());
}

fn run_media(
    cmd: &mut Command,
    limit: usize,
    timeout: Duration,
    flag: Option<&AtomicBool>,
) -> io::Result<Vec<u8>> {
    let _active = HELPERS.read().unwrap();
    let cancelled =
        || STOP.load(Ordering::Acquire) || flag.is_some_and(|f| !f.load(Ordering::Acquire));
    if cancelled() {
        return Err(io::ErrorKind::Interrupted.into());
    }
    let mut child = cmd
        .stdout(if limit == 0 {
            Stdio::null()
        } else {
            Stdio::piped()
        })
        .spawn()?;
    // Drain the pipe concurrently so a full video frame cannot block the child.
    let reader = child.stdout.take().map(|pipe| {
        thread::spawn(move || {
            let mut bytes = Vec::with_capacity(limit.min(4 << 20));
            pipe.take(limit as u64 + 1)
                .read_to_end(&mut bytes)
                .map(|_| bytes)
        })
    });
    let start = Instant::now();
    let status = loop {
        if cancelled() {
            break Err(io::ErrorKind::Interrupted.into());
        }
        if start.elapsed() >= timeout {
            break Err(io::ErrorKind::TimedOut.into());
        }
        match child.try_wait() {
            Ok(Some(s)) => break Ok(s),
            Err(e) => break Err(e),
            Ok(None) => thread::sleep(Duration::from_millis(if limit == 0 { 80 } else { 10 })),
        }
    };
    if status.is_err() {
        let _ = child.kill();
        let _ = child.wait();
    }
    let bytes = reader.map_or(Ok(Vec::new()), |r| {
        r.join()
            .unwrap_or_else(|_| Err(io::Error::other("Media reader failed")))
    });
    if !status?.success() {
        return Err(io::Error::other("Media helper failed"));
    }
    let bytes = bytes?;
    if bytes.len() > limit {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(bytes)
}

fn probe(path: &Path) -> Meta {
    probe_with(path, None)
}
fn probe_with(path: &Path, flag: Option<&AtomicBool>) -> Meta {
    let meta = ffprobe(path, flag);
    if meta.duration > 0. {
        return meta;
    }
    native::read(path, None, 0., flag, None)
        .map(|r| r.0)
        .unwrap_or_default()
}
fn ffprobe(path: &Path, flag: Option<&AtomicBool>) -> Meta {
    let Ok(out) = run_media(
        helper("ffprobe.exe")
            .args([
                "-select_streams",
                "v:0",
                "-show_entries",
                "format=duration:stream=width,height,avg_frame_rate",
                "-of",
                "json",
            ])
            .arg(path),
        65536,
        Duration::from_secs(5),
        flag,
    ) else {
        return Meta::default();
    };
    let Ok(v) = serde_json::from_slice::<serde_json::Value>(&out) else {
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

fn frame(path: &Path, shape: (u32, u32), position: f64) -> Option<Vec<u8>> {
    frame_with(path, shape, position, None)
}
fn frame_with(
    path: &Path,
    (w, h): (u32, u32),
    position: f64,
    flag: Option<&AtomicBool>,
) -> Option<Vec<u8>> {
    let shape = (w, h);
    ffmpeg_frame(path, shape, position, flag).or_else(|| {
        native::read(path, Some(shape), position, flag, None)
            .ok()
            .map(|r| r.1)
    })
}
fn ffmpeg_frame(
    path: &Path,
    (w, h): (u32, u32),
    position: f64,
    flag: Option<&AtomicBool>,
) -> Option<Vec<u8>> {
    let mut cmd = helper("ffmpeg.exe");
    cmd.args(["-threads", "1"]);
    let filter = if (w, h) == STRIP {
        if position > 20. {
            // Avoid decoding thousands of inter frames just to draw ten
            // small samples. The handle preview still seeks precisely.
            cmd.args(["-skip_frame", "nokey", "-discard:v", "nokey"]);
        }
        format!(
            "fps={:.8}:start_time=0:round=up,scale=128:72:force_original_aspect_ratio=increase,crop=128:72,tpad=stop_mode=clone:stop=10,tile=10x1",
            10. / position.max(0.01)
        )
    } else {
        cmd.arg("-ss").arg(format!("{position:.3}"));
        format!("scale={w}:{h}:force_original_aspect_ratio=increase,crop={w}:{h}")
    };
    let limit = (w * h * 4) as usize;
    let out = run_media(
        cmd.arg("-i").arg(path).args([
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
        ]),
        limit,
        Duration::from_secs(if (w, h) == STRIP { 30 } else { 10 }),
        flag,
    )
    .ok()?;
    (out.len() == limit).then_some(out)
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
    if !matches!(m.library.delete, Delete::Idle) {
        if matches!(key, rune::Key::Escape) {
            m.library.cancel_delete();
            return true;
        }
        return false;
    }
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

fn recycle_clip(key: &FileKey, directory: &Path) -> Result<(), &'static str> {
    let path = &key.path;
    if path.parent() != Some(directory)
        || !path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("mp4"))
        || !fs::symlink_metadata(path).is_ok_and(|f| {
            f.is_file()
                && !f.is_symlink()
                && f.len() == key.size
                && f.modified().ok() == Some(key.modified)
        })
    {
        return Err("Clip changed or moved. Select it again.");
    }
    wait_until_free(path);
    if !crate::windows::recycle(path) || !matches!(path.try_exists(), Ok(false)) {
        return Err("Couldn't move the clip to the Recycle Bin. Close other players and retry.");
    }
    Ok(())
}

/// The player closes its file on another thread shortly after it is dropped.
/// False when another program still holds the file.
fn wait_until_free(path: &Path) -> bool {
    use std::os::windows::fs::OpenOptionsExt;
    const DELETE: u32 = 0x10000;
    for _ in 0..20 {
        // Share everything, so this check never blocks another program.
        let file = fs::OpenOptions::new()
            .access_mode(DELETE)
            .share_mode(7)
            .open(path);
        if file.is_ok() {
            return true;
        }
        thread::sleep(Duration::from_millis(100));
    }
    false
}

fn confirm_delete(m: &mut Model) {
    let Some(handle) = m.handle.clone() else {
        return;
    };
    let l = &mut m.library;
    let Delete::Confirm(key) = &l.delete else {
        return;
    };
    let key = key.clone();
    let dir = m.applied.directory();
    let generation = l.generation;
    l.delete = Delete::Moving;
    l.leave();
    l.request.store(false, Ordering::Release);
    l.clips[l.index].cancel();
    let mut jobs = EXPORTS.lock().unwrap();
    jobs.retain(|job| !job.is_finished());
    jobs.push(thread::spawn(move || {
        let result = recycle_clip(&key, &dir);
        let ui = handle.clone();
        handle.update(move |m, _| {
            let l = &mut m.library;
            if l.generation == generation {
                l.delete = Delete::Idle;
                l.refresh(ui, m.applied.directory());
            } else if result.is_ok()
                && dir == m.applied.directory()
                && l.active.load(Ordering::Acquire)
            {
                l.refresh(ui, dir);
            }
            m.toast(
                result
                    .err()
                    .unwrap_or("Clip moved to the Recycle Bin.")
                    .into(),
            );
        });
    }));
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
        "0:a?",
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
    let result = run_media(
        cmd.args(["-f", "mp4"]).arg(&tmp),
        0,
        Duration::from_secs(1200),
        None,
    )
    .map(|_| ())
    .or_else(|e| {
        if matches!(
            e.kind(),
            io::ErrorKind::Interrupted | io::ErrorKind::TimedOut
        ) {
            return Err(e.to_string());
        }
        // Render into the same exclusive temporary file. No change to the
        // original is allowed until validation and publication have succeeded.
        // Windows rejects separate audio tracks instead of dropping any.
        native::read(path, None, start, None, Some((&tmp, duration))).map(|_| ())
    })
    .and_then(|_| {
        let actual = probe(&tmp).duration;
        if actual > 0. && (actual - duration).abs() <= 0.15 && frame(&tmp, TILE, 0.).is_some() {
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
    if !wait_until_free(original) {
        return Err(io::Error::other("The original is open in another program"));
    }
    fs::create_dir_all(&dir)?;
    let backup = dir.join(rendered.file_name().unwrap());
    fs::hard_link(original, &backup)?;
    if let Err(e) = fs::rename(rendered, original) {
        // The original is untouched. Drop the extra link to it.
        let _ = fs::remove_file(&backup);
        return Err(e);
    }
    Ok(backup)
}
const REPLACED: &str = "Replaced. Backup saved in Originals.";
/// Removes unfinished files that a crash or power loss left behind.
pub fn remove_unfinished(dir: &Path) {
    let day = Duration::from_secs(86_400);
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let ours = (name.starts_with(".clip-") && name.ends_with(".tmp"))
            || (name.starts_with(".trim-") && name.ends_with(".partial"));
        if ours
            && entry.metadata().is_ok_and(|f| {
                f.is_file()
                    && f.modified()
                        .is_ok_and(|t| t.elapsed().is_ok_and(|age| age > day))
            })
        {
            let _ = fs::remove_file(entry.path());
        }
    }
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
    let source = Source::new(replace_original, m.applied.recycle);
    let recycle = source == Source::Recycle;
    let (a, d, exact, g) = (t.start, t.end - t.start, t.exact, l.generation);
    t.confirm = false;
    t.committed = Some(source);
    t.saving = true;
    let cursor = l.cursor;
    l.leave();
    l.cursor = cursor;
    l.note.clear();
    let mut jobs = EXPORTS.lock().unwrap();
    jobs.retain(|job| !job.is_finished());
    jobs.push(thread::spawn(move || {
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
                    REPLACED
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
                // The window was closed meanwhile. Show problems on return.
                match &result {
                    Err(e) => m.message = format!("Trim failed. {e}"),
                    Ok(_) if !message.is_empty() && message != REPLACED => m.message = message,
                    Ok(_) => {}
                }
                if l.active.load(Ordering::Acquire)
                    && result.is_ok()
                    && path.parent() == Some(m.applied.directory().as_path())
                {
                    l.refresh(ui, m.applied.directory());
                }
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
                        t.committed = None;
                    }
                    l.open_player(l.muted);
                }
            }
        });
    }));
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

fn tile(c: &Clip, g: u64) -> El {
    let click = c.path.clone();
    let visible = c.path.clone();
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
        .size(260., 180.)
        .gap(7.)
        .role("button")
        .label(c.title.clone())
        .focusable(true)
        .on_press(move |m: &mut Model| {
            if let Some(i) = m.library.clips.iter().position(|c| c.path == click) {
                m.show_clip = true;
                m.library.select(i);
            }
        })
        .on_visible(move |m: &mut Model, on, _| {
            if m.library.generation == g
                && let Some(i) = m.library.clips.iter().position(|c| c.path == visible)
            {
                m.library.visible(i, on)
            }
        })
        .child(photo)
        .child(txt(&c.title, 13., WHITE).w(259.).truncate())
}

fn group_key(l: &Library, j: usize) -> String {
    let first = &l.clips[l.groups[j][0]];
    format!("{}-{}-{}", l.generation, first.day, first.game)
}
fn shelf(l: &Library, j: usize, w: f32) -> El {
    let ids = &l.groups[j];
    let first = &l.clips[ids[0]];
    let mut title = row()
        .h(20.)
        .center_y()
        .gap(6.)
        .child(txt(&first.day, 14., WHITE));
    if !first.game.is_empty() {
        title = title.child(txt(&format!("\u{b7}  {}", first.game), 14., GREY));
    }
    let key = group_key(l, j);
    let strip = row()
        .key(format!("strip-{key}"))
        .size(w, 180.)
        .scroll_x()
        .px(40.)
        .child(
            row()
                .key(format!("cards-{key}"))
                .h(180.)
                .gap(16.)
                .virtual_cols(
                    ids.len(),
                    260.,
                    move |m: &Model, k| {
                        let l = &m.library;
                        l.clips[l.groups[j][k]].path.to_string_lossy()
                    },
                    move |m: &Model, k| {
                        let l = &m.library;
                        tile(&l.clips[l.groups[j][k]], l.generation)
                    },
                )
                .virtual_rows_version((l.generation, l.revision, j))
                // In viewports, not points.
                .virtual_overscan(0.25, 0.08),
        );
    col()
        .w(w)
        .h(216.)
        .gap(16.)
        .child(row().px(40.).child(title))
        .child(strip)
}

fn delete_button() -> El {
    button("clip-delete", "Delete", 82., false, |m| {
        m.library.ask_delete()
    })
    .hover(rune::hex("#912e37").unwrap())
}

fn delete_prompt(l: &Library, c: &Clip, w: f32, h: f32) -> El {
    let mut panel = col()
        .absolute((w - 480.) * 0.5, (h - 200.) * 0.5)
        .size(480., 200.)
        .gap(16.)
        .px(28.)
        .py(28.)
        .radius(18.)
        .fill(rune::hex("#171717").unwrap())
        .child(display("Move clip to Recycle Bin?", 22., WHITE))
        .child(
            txt(
                &c.path.file_name().unwrap_or_default().to_string_lossy(),
                15.,
                GREY,
            )
            .w(424.)
            .truncate(),
        );
    if matches!(l.delete, Delete::Moving) {
        panel = panel.child(txt("Moving clip…", 14., GREY));
    } else {
        panel = panel.child(
            row()
                .absolute(160., 116.)
                .size(292., 56.)
                .gap(8.)
                .child(button("cancel-delete", "Cancel", 94., false, |m| {
                    m.library.cancel_delete()
                }))
                .child(
                    button(
                        "confirm-delete",
                        "Move to Recycle Bin",
                        190.,
                        false,
                        confirm_delete,
                    )
                    .fill(rune::hex("#a32b37").unwrap())
                    .hover(rune::hex("#bc3442").unwrap()),
                ),
        );
    }
    el().size(w, h)
        .fill(Color::BLACK)
        .child(backdrop(l, c, w, h, false))
        .child(
            el().absolute(0., 0.)
                .size(w, h)
                .fill(Color::BLACK.alpha(0.55)),
        )
        .child(panel)
}

pub fn moments(s: &Model, w: f32, h: f32) -> El {
    let l = &s.library;
    let Some(c) = l.clips.get(l.index) else {
        return el().size(w, h);
    };
    if !matches!(l.delete, Delete::Idle) {
        return delete_prompt(l, c, w, h);
    }
    if let Some(t) = &l.trim {
        return editor(l, c, t, s.applied.recycle, w, h);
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
    let version = (l.generation, l.revision, w.to_bits());
    let list = col()
        .key("moments-shelf")
        .absolute(0., 486.)
        .size(w, (h - 486.).max(60.))
        .scroll(ScrollSpec::default())
        .py(12.)
        .child(
            col()
                .key("moment-groups")
                .w(w)
                .gap(24.)
                .virtual_rows(
                    l.groups.len(),
                    216.,
                    |m: &Model, j| group_key(&m.library, j).into(),
                    move |m: &Model, j| shelf(&m.library, j, w),
                )
                .virtual_rows_version(version)
                .virtual_overscan(0.7, 0.25),
        );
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
                .w((w - 352.).max(160.))
                .truncate(),
        )
        .child(
            txt(&info, 14., GREY)
                .absolute(40., 366.)
                .w((w - 342.).max(160.))
                .truncate(),
        )
        .child(delete_button().absolute(w - 276., 329.))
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
                .w((w - 742.).max(0.))
                .truncate()
                .absolute(322., h - 57.),
        )
        .child(delete_button().absolute(w - 382., h - 76.))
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
fn editor(l: &Library, c: &Clip, t: &Trim, recycle: bool, w: f32, h: f32) -> El {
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
                .child(
                    col()
                        .gap(5.)
                        .child(txt(&format!("kept  ·  about {estimate}"), 14., GREY))
                        .child(txt(t.source(recycle).label(), 13., WHITE)),
                ),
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
    fn only_old_unfinished_files_are_removed() {
        let dir = dir("unfinished");
        let old = SystemTime::now() - Duration::from_secs(2 * 86_400);
        for (name, aged) in [
            (".clip-1-2.tmp", true),
            (".trim-1-2.partial", true),
            (".clip-3-4.tmp", false),
            ("Game - Replay-1.mp4", true),
            ("notes.tmp", true),
        ] {
            let file = fs::File::create(dir.join(name)).unwrap();
            if aged {
                file.set_modified(old).unwrap();
            }
        }
        remove_unfinished(&dir);
        let mut left: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        left.sort();
        assert_eq!(left, [".clip-3-4.tmp", "Game - Replay-1.mp4", "notes.tmp"]);
        fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn a_failed_replace_leaves_no_backup() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = dir("replace-locked");
        let (original, rendered) = (dir.join("a.mp4"), dir.join("a - trim 1.mp4"));
        fs::write(&original, b"original").unwrap();
        fs::write(&rendered, b"trim").unwrap();
        // Read and write sharing only, like many video players.
        let lock = fs::OpenOptions::new()
            .read(true)
            .share_mode(3)
            .open(&original)
            .unwrap();
        assert!(replace(&original, &rendered).is_err());
        assert!(!dir.join("Originals").exists());
        drop(lock);
        let backup = replace(&original, &rendered).unwrap();
        assert_eq!(fs::read(&original).unwrap(), b"trim");
        assert_eq!(fs::read(backup).unwrap(), b"original");
        fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn moments_delete_requires_confirmation_and_targets_selected_clip() {
        let dir = dir("delete-ui");
        for name in ["one.mp4", "two.mp4"] {
            fs::write(dir.join(name), b"demo").unwrap();
        }
        let mut m = Model::new(mpsc::channel().0, Default::default());
        let l = &mut m.library;
        (l.clips, l.total_bytes, l.backup_bytes) = scan(&dir);
        let selected = l.clips[1].path.clone();
        l.ready = true;
        l.groups = group_by_day(&l.clips);
        let mut rt = rune::Runtime::new(
            m,
            crate::ui::view,
            (940., 626.),
            rune::Env {
                system_dark: true,
                scale: 1.,
            },
        );
        fn click(rt: &mut rune::Runtime<Model>, name: &str) {
            for _ in 0..4 {
                rt.frame(1. / 60.);
            }
            let (x, y) = rt.find(name).unwrap_or_else(|| panic!("missing {name}"));
            let y = y.min(590.);
            rt.pointer_down(x, y);
            rt.pointer_up(x, y);
            rt.frame(1. / 60.);
        }
        click(&mut rt, &selected.to_string_lossy());
        assert_eq!(rt.state.library.index, 1);
        click(&mut rt, "clip-delete");
        assert!(matches!(&rt.state.library.delete, Delete::Confirm(k) if k.path == selected));
        assert!(rt.state.library.viewing());
        rt.frame(1. / 60.);
        assert!(rt.find("confirm-delete").is_some());
        click(&mut rt, "cancel-delete");
        assert!(!rt.state.library.viewing());
        click(&mut rt, "clip-delete");
        assert!(key(&mut rt.state, &rune::Key::Escape));
        assert!(!rt.state.library.viewing());
        assert_eq!(scan(&dir).0.len(), 2);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn recycle_rejects_replaced_or_unrelated_files() {
        let dir = dir("delete-check");
        let path = dir.join("clip.mp4");
        fs::write(&path, b"old").unwrap();
        let key = FileKey::read(&path).unwrap();
        assert!(recycle_clip(&key, &dir.join("other")).is_err());
        fs::write(&path, b"replacement").unwrap();
        assert!(recycle_clip(&key, &dir).is_err());
        assert_eq!(fs::read(path).unwrap(), b"replacement");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    #[ignore = "Windows Recycle Bin on a local disk required"]
    fn recycle_moves_only_the_requested_test_clip() {
        let dir = dir("recycle");
        let path = dir.join(format!("synxclip-recycle-test-{}.mp4", std::process::id()));
        fs::write(&path, b"disposable test").unwrap();
        fs::write(dir.join("keep.mp4"), b"keep").unwrap();
        recycle_clip(&FileKey::read(&path).unwrap(), &dir).unwrap();
        let (clips, bytes, _) = scan(&dir);
        assert_eq!(clips.len(), 1);
        assert_eq!(clips[0].path, dir.join("keep.mp4"));
        assert_eq!(bytes, 4);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn large_shelf_only_mounts_nearby_cards() {
        let mut m = Model::new(mpsc::channel().0, Default::default());
        let l = &mut m.library;
        l.clips = (0..500)
            .map(|i| Clip {
                path: PathBuf::from(format!("{i}.mp4")),
                ..Default::default()
            })
            .collect();
        l.ready = true;
        l.groups = group_by_day(&l.clips);
        let mut rt = rune::Runtime::new(
            m,
            crate::ui::view,
            (1280., 800.),
            rune::Env {
                system_dark: true,
                scale: 1.,
            },
        );
        for _ in 0..4 {
            rt.frame(1. / 60.);
        }
        assert!(rt.find("0.mp4").is_some());
        assert!(rt.find("499.mp4").is_none());
        rt.state.library.select(2);
        rt.state.library.insert_saved(Clip {
            path: PathBuf::from("new.mp4"),
            ..Default::default()
        });
        let l = &rt.state.library;
        assert_eq!(l.clips[l.index].path, Path::new("2.mp4"));
        rt.update(|_, _| {});
        for _ in 0..4 {
            rt.frame(1. / 60.);
        }
        assert!(rt.find("new.mp4").is_some());
        rt.update(|_, tx| tx.scroll_into_view("450.mp4"));
        for _ in 0..20 {
            rt.frame(1. / 60.);
        }
        assert!(rt.find("450.mp4").is_some());
        assert!(rt.find("new.mp4").is_none());
    }
    #[test]
    fn a_full_library_mounts_a_few_cards() {
        let mut m = Model::new(mpsc::channel().0, Default::default());
        let l = &mut m.library;
        l.clips = (0..500)
            .map(|i| Clip {
                path: PathBuf::from(format!("{i}.mp4")),
                day: format!("Day {}", i / 25),
                ..Default::default()
            })
            .collect();
        l.ready = true;
        l.groups = group_by_day(&l.clips);
        assert_eq!(l.groups.len(), 20);
        let mut rt = rune::Runtime::new(
            m,
            crate::ui::view,
            (1280., 800.),
            rune::Env {
                system_dark: true,
                scale: 1.,
            },
        );
        for _ in 0..60 {
            rt.frame(1. / 60.);
        }
        let start = std::time::Instant::now();
        for _ in 0..100 {
            rt.update(|_, _| {});
            rt.frame(1. / 60.);
        }
        let mounted = (0..500)
            .filter(|i| rt.find(&format!("{i}.mp4")).is_some())
            .count();
        eprintln!("{mounted} cards, {:?} per update", start.elapsed() / 100);
        assert!((5..=40).contains(&mounted), "{mounted} cards mounted");
    }
    #[test]
    fn helpers_timeout_and_cancel() {
        for cancel in [true, false] {
            let flag = Arc::new(AtomicBool::new(true));
            let f = flag.clone();
            let t = thread::spawn(move || {
                thread::sleep(Duration::from_millis(80));
                f.store(!cancel, Ordering::Release);
            });
            let mut cmd = Command::new("ping.exe");
            cmd.creation_flags(0x08000000)
                .args(["-n", "8", "127.0.0.1"]);
            let result = run_media(&mut cmd, 4096, Duration::from_millis(400), Some(&flag));
            t.join().unwrap();
            assert_eq!(
                result.unwrap_err().kind(),
                if cancel {
                    io::ErrorKind::Interrupted
                } else {
                    io::ErrorKind::TimedOut
                }
            );
        }
    }
    #[test]
    fn totals_include_clips_beyond_shelf_and_separate_originals() {
        let dir = dir("many");
        fs::create_dir_all(dir.join("Originals")).unwrap();
        for n in 0..505 {
            fs::write(dir.join(format!("{n}.mp4")), b"12").unwrap();
        }
        fs::write(dir.join("Originals/backup.mp4"), b"1234").unwrap();
        let (clips, total, backups) = scan(&dir);
        assert_eq!((clips.len(), total, backups), (500, 1010, 4));
        fs::remove_dir_all(dir).unwrap();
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
    fn clip(game: &str, n: u64) -> Clip {
        make_clip(
            UNIX_EPOCH + Duration::from_secs(n),
            format!("{game} - Replay-{n}.mp4").into(),
            n,
            "",
        )
    }
    #[test]
    fn covers_follow_their_clip_when_saves_shift_indices() {
        let (worker, _rx) = Worker::new();
        let mut l = Library {
            ready: true,
            worker: Some(worker),
            ..Default::default()
        };
        l.insert_saved(clip("A", 1));
        l.insert_saved(clip("B", 2));
        let id = |l: &Library, game| l.game_summary(game).1.unwrap().id;
        let (a, b) = (id(&l, "A"), id(&l, "B"));
        l.cover_visible(&a, true);
        l.cover_visible(&b, true);
        let old = l.clips.iter().find(|c| c.game == "B").unwrap();
        let old = old.cover_visible.clone();

        // B gets a new cover. A keeps its identity although its index moved.
        l.insert_saved(clip("B", 3));
        assert_eq!(id(&l, "A"), a);
        assert_ne!(id(&l, "B"), b);
        l.cover_visible(&b, false);
        l.cover_visible(&id(&l, "B"), true);
        assert!(!old.load(Ordering::Acquire));
        let live: Vec<_> = l
            .clips
            .iter()
            .filter(|c| c.cover_visible.load(Ordering::Acquire))
            .map(|c| (c.game.as_str(), c.size))
            .collect();
        assert_eq!(live, [("B", 3), ("A", 1)]);

        // A repeated notification keeps the image. A changed file does not.
        let px = Pixels::from_rgba(1, 1, vec![255; 4]);
        l.clips[0].cover = Some(px);
        let before = id(&l, "B");
        l.insert_saved(clip("B", 3));
        assert!(l.clips[0].cover.is_some());
        let shown = l.clips[0].cover_visible.clone();
        l.insert_saved(Clip {
            size: 9,
            ..clip("B", 3)
        });
        assert!(l.clips[0].cover.is_none() && !shown.load(Ordering::Acquire));
        assert_ne!(id(&l, "B"), before);
        assert_eq!(l.total_bytes, 1 + 2 + 9);

        let stale = id(&l, "A");
        l.generation += 1;
        l.cover_visible(&stale, false);
        let a = l.clips.iter().find(|c| c.game == "A").unwrap();
        assert!(a.cover_visible.load(Ordering::Acquire));
    }
    #[test]
    fn trim_requests_duration_once_and_allows_retry_on_failure() {
        let (worker, _rx) = Worker::new();
        let mut l = Library {
            clips: vec![clip("A", 1), clip("B", 2)],
            worker: Some(worker),
            ..Default::default()
        };
        l.begin_trim(false);
        l.begin_trim(false);
        let flag = l.pending_trim.as_ref().unwrap().0.clone();
        let path = l.clips[0].path.clone();
        assert_eq!(l.worker.as_ref().unwrap().pending.lock().unwrap().len(), 1);
        l.finish_inspection(&path, &flag, Meta::default(), false);
        assert!(l.note.contains("retry") && l.pending_trim.is_none());
        l.begin_trim(false);
        let second = l.pending_trim.as_ref().unwrap().0.clone();
        l.select(1);
        assert!(!second.load(Ordering::Acquire));
        l.finish_inspection(
            &path,
            &second,
            Meta {
                duration: 20.,
                ..Default::default()
            },
            false,
        );
        assert!(!l.trimming() && l.clips[1].meta.duration == 0.);
    }
    #[test]
    fn strip_decoding_stops_whenever_the_trim_ends() {
        type End = fn(&mut Library);
        let ends: [(&str, End); 5] = [
            ("cancel", |l| l.close_view(None, PathBuf::new())),
            ("select", |l| l.select(1)),
            ("window closed", Library::clear),
            ("player failed or saved", |l| l.trim = None),
            ("trimmed again", |l| {
                l.trim = Some(Trim {
                    strip_request: Some(Request::new()),
                    ..Default::default()
                })
            }),
        ];
        for (name, end) in ends {
            let request = Request::new();
            let strip = request.0.clone();
            let mut l = Library {
                clips: vec![clip("A", 2), clip("A", 1)],
                trim: Some(Trim {
                    strip_request: Some(request),
                    ..Default::default()
                }),
                ..Default::default()
            };
            assert!(strip.load(Ordering::Acquire));
            end(&mut l);
            assert!(!strip.load(Ordering::Acquire), "{name}");
        }
    }
    #[test]
    fn trim_states_what_happens_to_the_original() {
        let mut t = Trim::default();
        assert_eq!(t.source(false), Source::Keep);
        assert_eq!(t.source(true), Source::Recycle);
        t.confirm = true;
        assert_eq!(t.source(true), Source::Backup);
        // Editing the preference during an export must not change the label.
        t.confirm = false;
        t.committed = Some(Source::Keep);
        assert_eq!(t.source(true), Source::Keep);
    }
    #[test]
    fn replace_preserves_source_and_never_clobbers_backup() {
        let d = dir("backup");
        let src = d.join("Game - Replay-111.mp4");
        let dst = d.join("Game - Replay-111 - trim 222.mp4");
        fs::write(&src, b"original").unwrap();
        fs::write(&dst, b"edited").unwrap();
        assert!(crate::windows::publish(&dst, &src).is_err());
        let (clips, _, _) = scan(&d);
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
    /// Repeats the current test in a child process with neither the user's PATH
    /// nor WinGet aliases. The child finds `folder` in SYNXCLIP_NO_MEDIA_TOOLS.
    fn rerun_without_helpers(folder: &Path) {
        let status = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                std::thread::current().name().unwrap(),
                "--ignored",
                "--nocapture",
            ])
            .env("SYNXCLIP_NO_MEDIA_TOOLS", folder)
            .env("LOCALAPPDATA", folder)
            .env("PATH", folder)
            .status()
            .unwrap();
        assert!(status.success());
    }
    fn audio_tracks(path: &Path) -> Vec<String> {
        let out = run_media(
            helper("ffprobe.exe")
                .args([
                    "-select_streams",
                    "a",
                    "-show_entries",
                    "stream=codec_name:stream_tags=handler_name",
                    "-of",
                    "csv=p=0",
                ])
                .arg(path),
            65536,
            Duration::from_secs(5),
            None,
        )
        .unwrap();
        let text = String::from_utf8(out).unwrap();
        text.lines().map(str::to_owned).collect()
    }
    #[test]
    #[ignore = "Windows hardware encoder, ffmpeg and ffprobe required"]
    fn trims_synxclip_split_recording_without_losing_either_track() {
        let d = dir("split-recording");
        let src = d.join("game.mp4");
        let cfg = synxclip::settings::Settings {
            audio: 3,
            separate_audio: true,
            ..Default::default()
        };
        let mut session = synxclip::capture::Session::start(0, &cfg);
        thread::sleep(Duration::from_secs(5));
        assert!(session.stop());
        session.snapshot().unwrap().write_mp4(&src).unwrap();
        let expected = ["aac,Desktop", "aac,Microphone"];
        assert_eq!(audio_tracks(&src), expected);
        for exact in [true, false] {
            let dst = export(&src, 1., 2., exact).unwrap();
            assert_eq!(audio_tracks(&dst), expected);
            assert!(
                Command::new("ffmpeg.exe")
                    .creation_flags(0x08000000)
                    .args(["-v", "error", "-xerror", "-i"])
                    .arg(&dst)
                    .args(["-map", "0:a", "-f", "null", "-"])
                    .status()
                    .unwrap()
                    .success()
            );
        }
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    #[ignore = "requires local FFmpeg and ffprobe"]
    fn trims_keep_separate_audio_tracks_or_refuse() {
        if let Some(folder) = std::env::var_os("SYNXCLIP_NO_MEDIA_TOOLS") {
            let folder = PathBuf::from(folder);
            for name in ["dual.mp4", "disabled.mp4"] {
                let src = folder.join(name);
                assert_eq!(ffprobe(&src, None).duration, 0.);
                for exact in [true, false] {
                    let error = export(&src, 0.5, 1., exact).unwrap_err();
                    assert!(error.contains("FFmpeg is required"), "{name}: {error}");
                }
            }
            let single = export(&folder.join("single.mp4"), 1., 2., true).unwrap();
            fs::rename(single, folder.join("single-out.mp4")).unwrap();
            return;
        }
        let d = dir("tracks");
        let (single, dual) = (d.join("single.mp4"), d.join("dual.mp4"));
        // FFmpeg clears the enabled flag of a track without this disposition.
        let disabled = d.join("disabled.mp4");
        for (path, tracks, second) in [(&single, 1, ""), (&dual, 2, "default"), (&disabled, 2, "0")]
        {
            let mut cmd = Command::new("ffmpeg.exe");
            cmd.creation_flags(0x08000000).args(["-v", "error"]);
            for input in [
                "testsrc2=size=480x270:rate=30",
                "sine=frequency=440:sample_rate=48000",
                "sine=frequency=880:sample_rate=48000",
            ] {
                cmd.args(["-f", "lavfi", "-i", input]);
            }
            for input in 0..=tracks {
                cmd.args(["-map", &input.to_string()]);
            }
            cmd.args(["-metadata:s:a:0", "handler_name=Desktop"]);
            if tracks == 2 {
                cmd.args(["-metadata:s:a:1", "handler_name=Microphone"]);
                cmd.args(["-disposition:a:0", "default", "-disposition:a:1", second]);
            }
            let status = cmd
                .args(["-t", "6", "-g", "30", "-bf", "0", "-c:v", "libx264"])
                .args(["-preset", "ultrafast", "-pix_fmt", "yuv420p", "-c:a", "aac"])
                .arg(path)
                .status()
                .unwrap();
            assert!(status.success());
        }
        let original = fs::read(&dual).unwrap();
        let names = ["aac,Desktop", "aac,Microphone"];
        assert_eq!(audio_tracks(&dual), names);
        for exact in [true, false] {
            let dst = export(&dual, 1., 3., exact).unwrap();
            assert_eq!(audio_tracks(&dst), names, "exact {exact}");
            fs::remove_file(dst).unwrap();
            let dst = export(&single, 1., 3., exact).unwrap();
            assert_eq!(audio_tracks(&dst), names[..1], "exact {exact}");
            fs::remove_file(dst).unwrap();
        }
        rerun_without_helpers(&d);
        assert_eq!(audio_tracks(&d.join("single-out.mp4")).len(), 1);
        assert_eq!(fs::read(&dual).unwrap(), original);
        // Windows media components can create their own LOCALAPPDATA
        // subdirectories. Refused trims must leave no extra media or temp files.
        let files = fs::read_dir(&d)
            .unwrap()
            .map(Result::unwrap)
            .filter(|entry| entry.file_type().unwrap().is_file())
            .map(|entry| entry.file_name())
            .collect::<std::collections::BTreeSet<_>>();
        assert_eq!(
            files,
            ["disabled.mp4", "dual.mp4", "single.mp4", "single-out.mp4"]
                .map(std::ffi::OsString::from)
                .into_iter()
                .collect()
        );
        fs::remove_dir_all(d).unwrap();
    }
    #[test]
    #[ignore = "requires a synthetic replay in SYNXCLIP_TRIM_TEST"]
    fn windows_trim_without_helpers() {
        if std::env::var_os("SYNXCLIP_NO_MEDIA_TOOLS").is_none() {
            return rerun_without_helpers(&dir("standalone"));
        }
        let d = dir("native");
        let src = d.join("Fortnite - Replay-123.mp4");
        fs::copy(
            std::env::var_os("SYNXCLIP_TRIM_TEST").expect("synthetic replay path"),
            &src,
        )
        .unwrap();
        let original = fs::read(&src).unwrap();
        assert_eq!(ffprobe(&src, None).duration, 0.);
        let info = probe(&src);
        let thumb = frame(&src, TILE, 1.).unwrap();
        eprintln!("Windows duration {} {}", info.duration, info.description);
        assert!(info.duration > 6. && thumb.len() == 320 * 180 * 4);
        let strip = frame(&src, STRIP, info.duration).unwrap();
        assert_eq!(strip.len(), 1280 * 72 * 4);
        let dst = export(&src, 1.25, 3.5, true).unwrap();
        let actual = probe(&dst);
        eprintln!(
            "Windows saved duration {} {}",
            actual.duration, actual.description
        );
        assert!((actual.duration - 3.5).abs() < 0.15);
        assert_eq!(fs::read(&src).unwrap(), original);
        let (worker, _rx) = Worker::new();
        let mut l = Library {
            clips: vec![Clip {
                path: src.clone(),
                ..Default::default()
            }],
            worker: Some(worker),
            ..Default::default()
        };
        l.begin_trim(true);
        let flag = l.pending_trim.as_ref().unwrap().0.clone();
        let end = info.duration;
        l.finish_inspection(&src, &flag, info, true);
        assert!(l.trimming() && l.trim.as_ref().unwrap().end == end && l.pending_trim.is_none());
        l.close_view(None, PathBuf::new());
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
