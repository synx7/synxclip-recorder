//! One H.264 access unit per callback (Annex B, no frame reordering), optional
//! raw stereo AAC-LC. Both streams use the same QPC clock in 100 ns units.
use std::{
    collections::VecDeque,
    fs::{self, File},
    io::{BufWriter, Write},
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

const SECOND: i64 = 10_000_000;
const VIDEO_HZ: u32 = 90_000;
const AUDIO_HZ: u32 = 48_000;
const MOVIE_HZ: u32 = 1_000;

#[derive(Clone)]
struct Packet {
    data: Arc<[u8]>,
    pts: i64,
    dur: i64,
    key: bool,
}

impl Packet {
    fn end(&self) -> i64 {
        self.pts.saturating_add(self.dur)
    }
}

pub struct Replay {
    video: VecDeque<Packet>,
    audio: VecDeque<Packet>,
    size: (u16, u16),
    max_span: i64,
    limit: usize,
    used: usize,
}

pub struct Snapshot {
    video: Vec<Packet>,
    audio: Vec<Packet>,
    size: (u16, u16),
}

impl Replay {
    pub fn new(seconds: u32, byte_limit: usize) -> Self {
        Self {
            video: VecDeque::new(),
            audio: VecDeque::new(),
            size: (0, 0),
            max_span: i64::from(seconds) * SECOND,
            limit: byte_limit,
            used: 0,
        }
    }

    pub fn height(&self) -> u16 {
        self.size.1
    }
    pub fn bytes(&self) -> usize {
        self.used
    }

    pub fn set_limits(&mut self, seconds: u32, limit: usize) {
        self.max_span = i64::from(seconds) * SECOND;
        self.limit = limit;
        if !self.video.is_empty() {
            self.trim();
        }
    }

    pub fn seconds(&self) -> f64 {
        match (self.video.front(), self.video.back()) {
            (Some(start), Some(end)) => end.end().saturating_sub(start.pts) as f64 / SECOND as f64,
            _ => 0.0,
        }
    }

    fn reset(&mut self) {
        self.video.clear();
        self.audio.clear();
        self.used = 0;
    }

    pub fn video(&mut self, data: &[u8], pts: i64, dur: i64, key: bool, width: u32, height: u32) {
        if data.is_empty()
            || data.len() > self.limit
            || !(1..=65535).contains(&width)
            || !(1..=65535).contains(&height)
            || self.max_span == 0
        {
            self.reset();
            return;
        }
        let size = (width as u16, height as u16);
        if self.size != size
            || self
                .video
                .back()
                .is_some_and(|p| pts < p.pts || pts.saturating_sub(p.end()) > 10 * SECOND)
        {
            self.reset();
            self.size = size;
        }
        if (self.video.is_empty() && !key) || self.video.back().is_some_and(|p| pts == p.pts) {
            return;
        }
        // An encoder restart can change the AVC configuration at the same
        // resolution. A single avc1 sample entry cannot describe both streams.
        if key && let Some(first) = self.video.front() {
            let old = Avc::from_first(&first.data, size);
            let new = Avc::from_first(data, size);
            if !matches!((old, new), (Ok(a), Ok(b)) if a.sps == b.sps && a.pps == b.pps) {
                self.reset();
            }
        }
        self.video.push_back(Packet {
            data: Arc::from(data),
            pts,
            dur: dur.max(1),
            key,
        });
        self.used += data.len();
        self.trim();
    }

    pub fn audio(&mut self, data: &[u8], pts: i64, dur: i64) {
        if data.is_empty()
            || data.len() > self.limit
            || self.video.front().is_none_or(|v| pts < v.pts)
            // A stalled video feed must not accumulate unbounded future audio.
            || self.video.back().is_none_or(|v| pts.saturating_sub(v.end()) > 2 * SECOND)
            || self.audio.back().is_some_and(|p| pts <= p.pts)
        {
            return;
        }
        self.audio.push_back(Packet {
            data: Arc::from(data),
            pts,
            dur: dur.max(1),
            key: true,
        });
        self.used += data.len();
        self.trim();
    }

    // Only whole GOPs can be discarded. If even one GOP exceeds the cap,
    // wait for another independently decodable frame instead of saving garbage.
    fn trim(&mut self) {
        let newest = self.video.back().unwrap().end();
        let cutoff = newest.saturating_sub(self.max_span);
        while self
            .video
            .front()
            .is_some_and(|p| p.pts < cutoff || !p.key || self.used > self.limit)
        {
            self.used -= self.video.pop_front().unwrap().data.len();
            let Some(first) = self.video.front() else {
                self.reset();
                return;
            };
            while self.audio.front().is_some_and(|p| p.pts < first.pts) {
                self.used -= self.audio.pop_front().unwrap().data.len();
            }
        }
    }

    // Called under the recorder lock. Copy descriptors, never encoded payloads.
    pub fn snapshot(&self) -> Result<Snapshot, String> {
        let end = self
            .video
            .back()
            .ok_or("Waiting for a video keyframe")?
            .end();
        Ok(Snapshot {
            video: self.video.iter().cloned().collect(),
            audio: self
                .audio
                .iter()
                .take_while(|p| p.pts < end)
                .cloned()
                .collect(),
            size: self.size,
        })
    }

    // The AAC transform trails the video encoder. A save retains its original
    // video boundary and can append only the late packets from this session.
    pub fn finish_audio(&self, saved: &mut Snapshot) {
        let Some(video) = saved.video.last() else {
            return;
        };
        let first = saved.video[0].pts;
        let after = saved
            .audio
            .last()
            .map_or(first, |a| a.pts.saturating_add(1));
        let index = self.audio.partition_point(|a| a.pts < after);
        saved.audio.extend(
            self.audio
                .iter()
                .skip(index)
                .take_while(|a| a.pts < video.end())
                .cloned(),
        );
    }
}

type Io<T> = std::io::Result<T>;
fn invalid(message: &str) -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::InvalidData, message)
}

fn start_code(bytes: &[u8]) -> Option<usize> {
    bytes.windows(3).position(|s| s == [0, 0, 1])
}
fn nals(mut bytes: &[u8]) -> impl Iterator<Item = &[u8]> {
    bytes = start_code(bytes).map_or(&[][..], |i| &bytes[i + 3..]);
    std::iter::from_fn(move || {
        while !bytes.is_empty() {
            let mut nal = if let Some(i) = start_code(bytes) {
                let nal = &bytes[..i];
                bytes = &bytes[i + 3..];
                nal
            } else {
                std::mem::take(&mut bytes)
            };
            while nal.last() == Some(&0) {
                nal = &nal[..nal.len() - 1];
            }
            if !nal.is_empty() {
                return Some(nal);
            }
        }
        None
    })
}

struct Avc<'a> {
    sps: &'a [u8],
    pps: &'a [u8],
    size: (u16, u16),
}

impl<'a> Avc<'a> {
    fn from_first(data: &'a [u8], size: (u16, u16)) -> Io<Self> {
        let find = |kind| nals(data).find(|n| n[0] & 31 == kind && n.len() <= 65535);
        let sps = find(7)
            .filter(|n| n.len() >= 4)
            .ok_or_else(|| invalid("Missing AVC SPS"))?;
        let pps = find(8).ok_or_else(|| invalid("Missing AVC PPS"))?;
        Ok(Self { sps, pps, size })
    }

    fn sample(&self, out: &mut impl Write, p: &Packet) -> Io<u32> {
        let mut size = 0u32;
        let mut has_slice = false;
        let mut idr = false;
        for nal in nals(&p.data) {
            match nal[0] & 31 {
                7 if nal == self.sps => continue,
                8 if nal == self.pps => continue,
                7 | 8 => return Err(invalid("AVC configuration changed within replay")),
                9 => continue,
                1 => has_slice = true,
                5 => {
                    has_slice = true;
                    idr = true;
                }
                _ => {}
            }
            let len = u32::try_from(nal.len()).map_err(|_| invalid("Large AVC unit"))?;
            size = size
                .checked_add(4)
                .and_then(|s| s.checked_add(len))
                .ok_or_else(|| invalid("Large AVC frame"))?;
            out.write_all(&len.to_be_bytes())?;
            out.write_all(nal)?;
        }
        if !has_slice || (p.key && !idr) {
            return Err(invalid("Missing AVC slice or IDR"));
        }
        Ok(size)
    }
}

// One interleaved chunk per access unit. 64-bit offsets avoid a 4 GiB file limit.
#[derive(Default)]
struct Track {
    samples: Vec<(u64, u32)>,
    sync: Vec<u32>,
    runs: Vec<(u32, u32)>,
    duration: u32,
    delay: u32,
    hz: u32,
}

fn ticks(time: i64, hz: u32) -> Io<u32> {
    let v = (i128::from(time) * i128::from(hz) + i128::from(SECOND / 2)) / i128::from(SECOND);
    u32::try_from(v).map_err(|_| invalid("Track duration out of range"))
}

impl Track {
    fn new(packets: &[Packet], hz: u32, origin: i64) -> Io<Self> {
        let mut t = Self {
            hz,
            ..Self::default()
        };
        let Some(first) = packets.first() else {
            return Ok(t);
        };
        t.delay = ticks(first.pts.saturating_sub(origin), MOVIE_HZ)?;
        for (i, p) in packets.iter().enumerate() {
            if hz == VIDEO_HZ && p.key {
                t.sync.push(i as u32 + 1);
            }
            let end = packets.get(i + 1).map_or_else(|| p.end(), |n| n.pts);
            // Convert absolute timestamps before subtracting. A rounded 60 Hz
            // or AAC sample duration must not accumulate drift over the replay.
            let stop = ticks(end.saturating_sub(first.pts), hz)?;
            let dt = stop.saturating_sub(t.duration).max(1);
            t.duration = t
                .duration
                .checked_add(dt)
                .ok_or_else(|| invalid("Replay too long"))?;
            match t.runs.last_mut() {
                Some((count, last)) if *last == dt => *count += 1,
                _ => t.runs.push((1, dt)),
            }
        }
        Ok(t)
    }
    fn movie_span(&self) -> u32 {
        (u64::from(self.duration) * u64::from(MOVIE_HZ)).div_ceil(u64::from(self.hz)) as u32
    }
    fn end(&self) -> u32 {
        self.delay + self.movie_span()
    }
}

// Only metadata is assembled here. Media bytes stream straight into the file.
#[derive(Default)]
struct Boxes(Vec<u8>);
impl Boxes {
    fn atom(&mut self, kind: &[u8; 4], body: impl FnOnce(&mut Self)) {
        let start = self.0.len();
        self.u32(0);
        self.raw(kind);
        body(self);
        let len = (self.0.len() - start) as u32;
        self.0[start..start + 4].copy_from_slice(&len.to_be_bytes());
    }
    fn raw(&mut self, v: &[u8]) {
        self.0.extend_from_slice(v)
    }
    fn u16(&mut self, v: u16) {
        self.raw(&v.to_be_bytes())
    }
    fn u32(&mut self, v: u32) {
        self.raw(&v.to_be_bytes())
    }
    fn matrix(&mut self) {
        for v in [65536, 0, 0, 0, 65536, 0, 0, 0, 0x40000000] {
            self.u32(v);
        }
    }
    fn avc(&mut self, avc: &Avc<'_>) {
        self.atom(b"avc1", |b| {
            b.raw(&[0; 6]);
            b.u16(1);
            b.raw(&[0; 16]);
            b.u16(avc.size.0);
            b.u16(avc.size.1);
            b.u32(72 << 16);
            b.u32(72 << 16);
            b.u32(0);
            b.u16(1);
            b.raw(&[0; 32]);
            b.u16(24);
            b.u16(65535);
            b.atom(b"avcC", |b| {
                b.raw(&[1]);
                b.raw(&avc.sps[1..4]);
                b.raw(&[255, 225]);
                b.u16(avc.sps.len() as u16);
                b.raw(avc.sps);
                b.raw(&[1]);
                b.u16(avc.pps.len() as u16);
                b.raw(avc.pps);
            });
        })
    }
    fn aac(&mut self) {
        self.atom(b"mp4a", |b| {
            b.raw(&[0; 6]);
            b.u16(1);
            b.raw(&[0; 8]);
            b.u16(2);
            b.u16(16);
            b.u32(0);
            b.u32(AUDIO_HZ << 16);
            b.atom(b"esds", |b| {
                b.u32(0);
                b.raw(&[3, 25, 0, 2, 0, 4, 17, 0x40, 0x15, 0, 0x20, 0]);
                b.u32(0);
                b.u32(0);
                // MPEG-4 AAC-LC AudioSpecificConfig, 48 kHz stereo; predefined SL.
                b.raw(&[5, 2, 0x11, 0x90, 6, 1, 2]);
            });
        })
    }
    fn tables(&mut self, t: &Track, avc: Option<&Avc<'_>>) {
        self.atom(b"stsd", |b| {
            b.u32(0);
            b.u32(1);
            match avc {
                Some(a) => b.avc(a),
                None => b.aac(),
            }
        });
        self.atom(b"stts", |b| {
            b.u32(0);
            b.u32(t.runs.len() as u32);
            for &(n, d) in &t.runs {
                b.u32(n);
                b.u32(d);
            }
        });
        if avc.is_some() {
            self.atom(b"stss", |b| {
                b.u32(0);
                b.u32(t.sync.len() as u32);
                for &i in &t.sync {
                    b.u32(i);
                }
            });
        }
        self.atom(b"stsc", |b| {
            b.u32(0);
            for _ in 0..4 {
                b.u32(1);
            }
        });
        self.atom(b"stsz", |b| {
            b.u32(0);
            b.u32(0);
            b.u32(t.samples.len() as u32);
            for &(_, size) in &t.samples {
                b.u32(size);
            }
        });
        self.atom(b"co64", |b| {
            b.u32(0);
            b.u32(t.samples.len() as u32);
            for &(offset, _) in &t.samples {
                b.raw(&offset.to_be_bytes());
            }
        });
    }

    fn track(&mut self, t: &Track, avc: Option<&Avc<'_>>) {
        let video = avc.is_some();
        let (width, height) = avc.map_or((0, 0), |a| a.size);
        self.atom(b"trak", |b| {
            b.atom(b"tkhd", |b| {
                b.u32(7);
                b.raw(&[0; 8]);
                b.u32(if video { 1 } else { 2 });
                b.u32(0);
                b.u32(t.end());
                b.raw(&[0; 12]);
                b.u16(if video { 0 } else { 256 });
                b.u16(0);
                b.matrix();
                b.u32(u32::from(width) << 16);
                b.u32(u32::from(height) << 16);
            });
            if t.delay > 0 {
                b.atom(b"edts", |b| {
                    b.atom(b"elst", |b| {
                        b.u32(0);
                        b.u32(2);
                        b.u32(t.delay);
                        b.u32(u32::MAX);
                        b.u32(65536);
                        b.u32(t.movie_span());
                        b.u32(0);
                        b.u32(65536);
                    })
                });
            }
            b.atom(b"mdia", |b| {
                b.atom(b"mdhd", |b| {
                    b.raw(&[0; 12]);
                    b.u32(t.hz);
                    b.u32(t.duration);
                    b.u16(0x55c4);
                    b.u16(0);
                });
                b.atom(b"hdlr", |b| {
                    b.raw(&[0; 8]);
                    b.raw(if video { b"vide" } else { b"soun" });
                    b.raw(&[0; 13]);
                });
                b.atom(b"minf", |b| {
                    if video {
                        b.atom(b"vmhd", |b| {
                            b.u32(1);
                            b.raw(&[0; 8]);
                        });
                    } else {
                        b.atom(b"smhd", |b| b.raw(&[0; 8]));
                    }
                    b.atom(b"dinf", |b| {
                        b.atom(b"dref", |b| {
                            b.u32(0);
                            b.u32(1);
                            b.atom(b"url ", |b| b.u32(1));
                        })
                    });
                    b.atom(b"stbl", |b| b.tables(t, avc));
                });
            });
        });
    }
}

impl Snapshot {
    pub fn video_end(&self) -> i64 {
        self.video.last().map_or(0, Packet::end)
    }
    fn mux(&self, file: File) -> Io<()> {
        use std::io::{Seek, SeekFrom};
        let first = &self.video[0];
        let avc = Avc::from_first(&first.data, self.size)?;
        let mut v = Track::new(&self.video, VIDEO_HZ, first.pts)?;
        let mut a = Track::new(&self.audio, AUDIO_HZ, first.pts)?;
        let mut out = BufWriter::with_capacity(256 * 1024, file);
        let mut header = Boxes::default();
        header.atom(b"ftyp", |b| {
            b.raw(b"isom");
            b.u32(512);
            b.raw(b"isomiso2avc1mp41");
        });
        out.write_all(&header.0)?;
        let mdat = header.0.len() as u64;
        out.write_all(&1u32.to_be_bytes())?;
        out.write_all(b"mdat")?;
        out.write_all(&[0; 8])?;
        let mut pos = mdat + 16;
        let mut frames = self.video.iter().peekable();
        let mut samples = self.audio.iter().peekable();
        while frames.peek().is_some() || samples.peek().is_some() {
            if frames
                .peek()
                .is_some_and(|p| samples.peek().is_none_or(|q| p.pts <= q.pts))
            {
                let size = avc.sample(&mut out, frames.next().unwrap())?;
                v.samples.push((pos, size));
                pos += u64::from(size);
            } else {
                let sample = samples.next().unwrap();
                let size =
                    u32::try_from(sample.data.len()).map_err(|_| invalid("Large AAC sample"))?;
                out.write_all(&sample.data)?;
                a.samples.push((pos, size));
                pos += u64::from(size);
            }
        }
        let mut meta = Boxes::default();
        meta.atom(b"moov", |b| {
            b.atom(b"mvhd", |b| {
                b.raw(&[0; 12]);
                b.u32(MOVIE_HZ);
                b.u32(v.end().max(a.end()));
                b.u32(65536);
                b.u16(256);
                b.raw(&[0; 10]);
                b.matrix();
                b.raw(&[0; 24]);
                b.u32(3);
            });
            b.track(&v, Some(&avc));
            if !a.samples.is_empty() {
                b.track(&a, None);
            }
        });
        out.write_all(&meta.0)?;
        out.seek(SeekFrom::Start(mdat + 8))?;
        out.write_all(&(pos - mdat).to_be_bytes())?;
        out.flush()?;
        out.get_ref().sync_all()
    }

    pub fn write_mp4(&self, path: &Path) -> Result<(), String> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let tmp = path.with_file_name(format!(
            ".clip-{}-{}.tmp",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let file = File::create_new(&tmp).map_err(|e| e.to_string())?;
        let result = self.mux(file).and_then(|_| publish(&tmp, path));
        if result.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        result.map_err(|e| e.to_string())
    }
}

// Atomic, same-directory publication. std::fs::rename overwrites existing files.
#[cfg(windows)]
fn publish(from: &Path, to: &Path) -> Io<()> {
    use std::os::windows::ffi::OsStrExt;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn MoveFileW(from: *const u16, to: *const u16) -> i32;
    }
    let wide = |p: &Path| p.as_os_str().encode_wide().chain([0]).collect::<Vec<_>>();
    let src = wide(from);
    let dst = wide(to);
    if dst[..dst.len() - 1].contains(&0) {
        return Err(invalid("Invalid output path"));
    }
    // SAFETY: NUL-terminated UTF-16 paths stay alive until MoveFileW returns.
    if unsafe { MoveFileW(src.as_ptr(), dst.as_ptr()) } == 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(not(windows))]
fn publish(from: &Path, to: &Path) -> Io<()> {
    fs::hard_link(from, to)?;
    fs::remove_file(from)
}

#[cfg(test)]
mod tests {
    use super::*;
    const KEY: &[u8] = &[
        0, 0, 0, 1, 0x67, 66, 0, 31, 0, 0, 1, 0x68, 192, 0, 0, 1, 0x65, 1,
    ];
    const DELTA: &[u8] = &[0, 0, 1, 0x41, 1];
    fn push(r: &mut Replay, n: i64, key: bool) {
        r.video(
            if key { KEY } else { DELTA },
            n * SECOND,
            SECOND,
            key,
            640,
            480,
        );
    }

    #[test]
    fn bounded_and_shared() {
        let mut r = Replay::new(3, 256);
        push(&mut r, 0, false);
        assert!(r.snapshot().is_err());
        push(&mut r, 1, true);
        r.audio(&[1, 2], SECOND, 100);
        push(&mut r, 2, false);
        let s = r.snapshot().unwrap();
        assert!(Arc::ptr_eq(&s.video[0].data, &r.video[0].data));
        push(&mut r, 3, true);
        push(&mut r, 4, false);
        assert_eq!(r.seconds(), 2.0);
        assert!(r.audio.is_empty());
        assert_eq!(s.audio.len(), 1);
        assert_eq!(r.bytes(), KEY.len() + DELTA.len());
        assert_eq!(r.video.front().unwrap().pts, 3 * SECOND);
    }

    #[test]
    fn late_audio_never_includes_the_next_scene() {
        let mut r = Replay::new(30, 2048);
        push(&mut r, 0, true);
        r.audio(&[1], 0, SECOND / 2);
        let mut saved = r.snapshot().unwrap();
        push(&mut r, 1, false);
        r.audio(&[2], SECOND / 2, SECOND / 2);
        r.audio(&[3], SECOND, SECOND / 2);
        r.finish_audio(&mut saved);
        r.finish_audio(&mut saved);
        assert_eq!(saved.video.len(), 1);
        assert_eq!(saved.audio.len(), 2);
        assert_eq!(&*saved.audio[1].data, &[2]);
    }

    #[test]
    fn over_budget_drops_undecodable_tail() {
        let mut r = Replay::new(30, KEY.len() + 1);
        push(&mut r, 0, true);
        push(&mut r, 1, false);
        push(&mut r, 2, false);
        assert_eq!(r.bytes(), 0);
        push(&mut r, 3, true);
        assert_eq!(r.seconds(), 1.);
    }

    #[test]
    fn new_encoder_configuration_starts_a_decodable_replay() {
        let mut r = Replay::new(30, 256);
        push(&mut r, 0, true);
        let mut changed = KEY.to_vec();
        changed[7] = 40;
        r.video(&changed, SECOND, SECOND, true, 640, 480);
        assert_eq!(r.seconds(), 1.);
        r.audio(&[7], 10 * SECOND, 213333);
        assert_eq!(r.bytes(), changed.len());
        assert_eq!(r.snapshot().unwrap().video.len(), 1);
    }

    #[test]
    fn discontinuity_and_resize_need_keyframes() {
        let mut r = Replay::new(30, 256);
        push(&mut r, 1, true);
        push(&mut r, 16, false);
        assert!(r.snapshot().is_err());
        push(&mut r, 18, true);
        push(&mut r, 17, false);
        assert!(r.snapshot().is_err());
        push(&mut r, 19, true);
        r.video(DELTA, 20 * SECOND, SECOND, false, 1280, 720);
        assert!(r.snapshot().is_err());
    }

    #[test]
    fn paced_video_keeps_exact_frame_intervals_after_keyframe_trim() {
        let mut r = Replay::new(30, 1 << 20);
        // The native clock is in 100 ns units. Start on a non-zero phase,
        // then roll past a full buffer and remap to the MP4 video timescale.
        let stamp = |i: i64| (i * SECOND + 30) / 60;
        for i in 1..=1920 {
            let key = i % 120 == 1;
            r.video(
                if key { KEY } else { DELTA },
                stamp(i),
                stamp(i + 1) - stamp(i),
                key,
                1920,
                1080,
            );
        }
        let saved = r.snapshot().unwrap();
        assert_eq!(saved.video[0].pts, stamp(121));
        let track = Track::new(&saved.video, VIDEO_HZ, saved.video[0].pts).unwrap();
        assert_eq!(track.runs, [(1800, VIDEO_HZ / 60)]);
        assert_eq!(track.duration, 30 * VIDEO_HZ);
    }

    #[test]
    fn timestamps_and_variable_frame_duration() {
        let mut r = Replay::new(30, 256);
        push(&mut r, 0, true);
        push(&mut r, 3, false);
        r.audio(&[7], SECOND / 4, 213333);
        let s = r.snapshot().unwrap();
        let v = Track::new(&s.video, VIDEO_HZ, 0).unwrap();
        let a = Track::new(&s.audio, AUDIO_HZ, 0).unwrap();
        assert_eq!(v.runs, [(1, 270000), (1, 90000)]);
        assert_eq!(a.delay, 250);
        assert_eq!(a.duration, 1024);
    }

    #[test]
    fn publication_never_overwrites_or_leaves_partial_files() {
        let dir = std::env::temp_dir().join(format!("clip-mux-test-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let path = dir.join("fixture.mp4");
        let mut r = Replay::new(30, 256);
        r.video(DELTA, 0, 1, true, 2, 2);
        assert!(r.snapshot().unwrap().write_mp4(&path).is_err());
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
        r.reset();
        push(&mut r, 1, true);
        fs::write(&path, b"keep").unwrap();
        assert!(r.snapshot().unwrap().write_mp4(&path).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"keep");
        fs::remove_file(&path).unwrap();
        fs::remove_dir(&dir).unwrap();
    }
}
