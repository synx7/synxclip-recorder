//! One H.264 access unit per callback (Annex B, no frame reordering), optional
//! raw stereo AAC-LC in one mixed track, or in split desktop and microphone
//! tracks. All streams use the same QPC clock in 100 ns units.
use std::{
    collections::VecDeque,
    fs::{self, File},
    io::{BufWriter, Write},
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
};

const SECOND: i64 = 10_000_000;
const VIDEO_HZ: u32 = 90_000;
const AUDIO_HZ: u32 = 48_000;
const MOVIE_HZ: u32 = 1_000;
const CHUNK: usize = 128;
const TRACKS: usize = 2;
const SPLIT_NAMES: [&str; TRACKS] = ["Desktop", "Microphone"];

// Encoded bytes shared by the ring and its snapshots. `live` counts each
// payload once, until the last owner drops it.
struct Payload {
    bytes: Box<[u8]>,
    live: Arc<AtomicUsize>,
}

impl std::ops::Deref for Payload {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        &self.bytes
    }
}

impl Drop for Payload {
    fn drop(&mut self) {
        self.live.fetch_sub(self.bytes.len(), Ordering::Relaxed);
    }
}

#[derive(Clone)]
struct Packet {
    data: Arc<Payload>,
    pts: i64,
    dur: i64,
    key: bool,
}

impl Packet {
    fn end(&self) -> i64 {
        self.pts.saturating_add(self.dur)
    }
}

// Packets in timestamp order. Sealed chunks are immutable, so a clone copies
// one reference per chunk and at most CHUNK descriptors from the open tail.
#[derive(Clone, Default)]
struct Chunks {
    sealed: VecDeque<Arc<Vec<Packet>>>,
    open: Vec<Packet>,
}

impl Chunks {
    fn front(&self) -> &[Packet] {
        match self.sealed.front() {
            Some(chunk) => chunk.as_slice(),
            None => &self.open,
        }
    }
    fn first(&self) -> Option<&Packet> {
        self.front().first()
    }
    fn last(&self) -> Option<&Packet> {
        self.open
            .last()
            .or_else(|| self.sealed.back().and_then(|chunk| chunk.last()))
    }
    fn is_empty(&self) -> bool {
        self.first().is_none()
    }
    fn clear(&mut self) {
        self.sealed.clear();
        self.open.clear();
    }

    // `boundary` starts a new chunk, so the previous one can be evicted alone.
    fn push(&mut self, packet: Packet, boundary: bool) {
        if !self.open.is_empty() && (boundary || self.open.len() >= CHUNK) {
            self.sealed
                .push_back(Arc::new(std::mem::take(&mut self.open)));
        }
        self.open.push(packet);
    }

    // Drops the oldest chunk and returns its payload size.
    fn pop_front(&mut self) -> usize {
        let size = self.front().iter().map(|p| p.data.len()).sum();
        if self.sealed.pop_front().is_none() {
            self.open.clear();
        }
        size
    }

    fn iter_from(&self, pts: i64) -> impl Iterator<Item = &Packet> {
        let skip = self
            .sealed
            .partition_point(|chunk| chunk.last().is_some_and(|p| p.pts < pts));
        self.sealed
            .range(skip..)
            .flat_map(|chunk| chunk.iter())
            .chain(self.open.iter())
            .skip_while(move |p| p.pts < pts)
    }
}

// Own the save's references and release each completed chunk without
// touching the recorder's copy or cloning individual packets.
#[derive(Default)]
struct PacketCursor {
    chunks: Chunks,
    index: usize,
}
impl PacketCursor {
    fn new(chunks: Chunks) -> Self {
        Self { chunks, index: 0 }
    }
    fn peek(&self) -> Option<&Packet> {
        self.chunks.front().get(self.index)
    }
    fn advance(&mut self) {
        self.index += 1;
        if self.index == self.chunks.front().len() {
            if self.chunks.sealed.pop_front().is_none() {
                self.chunks.open.clear();
            }
            self.index = 0;
        }
    }
}

pub struct Replay {
    video: Chunks,
    // Mixed audio uses only the first track.
    audio: [Chunks; TRACKS],
    split: bool,
    size: (u16, u16),
    max_span: i64,
    limit: usize,
    used: usize,
    live: Arc<AtomicUsize>,
}

pub struct Snapshot {
    video: Chunks,
    // Can hold packets outside the video span. Read it through `sound`.
    audio: [Chunks; TRACKS],
    split: bool,
    size: (u16, u16),
}

impl Replay {
    pub fn new(seconds: u32, byte_limit: usize) -> Self {
        Self {
            video: Chunks::default(),
            audio: Default::default(),
            split: false,
            size: (0, 0),
            max_span: i64::from(seconds) * SECOND,
            limit: byte_limit,
            used: 0,
            live: Arc::default(),
        }
    }

    pub fn height(&self) -> u16 {
        self.size.1
    }
    pub fn bytes(&self) -> usize {
        self.used
    }
    /// Encoded bytes still in memory: the ring plus packets that only
    /// unfinished snapshots keep alive. Shared packets count once.
    pub fn retained_bytes(&self) -> usize {
        self.live.load(Ordering::Relaxed)
    }

    pub fn set_limits(&mut self, seconds: u32, limit: usize) {
        self.max_span = i64::from(seconds) * SECOND;
        self.limit = limit;
        if !self.video.is_empty() {
            self.trim();
        }
    }

    pub fn seconds(&self) -> f64 {
        match (self.video.first(), self.video.last()) {
            (Some(start), Some(end)) => end.end().saturating_sub(start.pts) as f64 / SECOND as f64,
            _ => 0.0,
        }
    }

    fn reset(&mut self) {
        self.video.clear();
        self.audio.iter_mut().for_each(Chunks::clear);
        self.used = 0;
    }

    fn packet(&self, data: &[u8], pts: i64, dur: i64, key: bool) -> Packet {
        self.live.fetch_add(data.len(), Ordering::Relaxed);
        Packet {
            data: Arc::new(Payload {
                bytes: data.into(),
                live: self.live.clone(),
            }),
            pts,
            dur: dur.max(1),
            key,
        }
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
                .last()
                .is_some_and(|p| pts < p.pts || pts.saturating_sub(p.end()) > 10 * SECOND)
        {
            self.reset();
            self.size = size;
        }
        if (self.video.is_empty() && !key) || self.video.last().is_some_and(|p| pts == p.pts) {
            return;
        }
        // An encoder restart can change the AVC configuration at the same
        // resolution. A single avc1 sample entry cannot describe both streams.
        if key && let Some(first) = self.video.first() {
            let old = Avc::from_first(&first.data, size);
            let new = Avc::from_first(data, size);
            if !matches!((old, new), (Ok(a), Ok(b)) if a.sps == b.sps && a.pps == b.pps) {
                self.reset();
            }
        }
        let packet = self.packet(data, pts, dur, key);
        self.video.push(packet, key);
        self.used += data.len();
        self.trim();
    }

    /// Mixed AAC cannot be separated after encoding. Preserve the video and
    /// let the next audio track start at its own timestamp.
    pub(crate) fn discard_audio(&mut self) {
        for index in 0..TRACKS {
            self.discard_track(index);
        }
    }

    pub(crate) fn discard_track(&mut self, index: usize) {
        let Some(track) = self.audio.get_mut(index) else {
            return;
        };
        while !track.is_empty() {
            self.used -= track.pop_front();
        }
    }

    /// Mixed and split packets cannot share a track, so a change drops the
    /// buffered audio. The caller must reject late output of the old encoders.
    pub(crate) fn set_split(&mut self, split: bool) {
        if self.split != split {
            self.discard_audio();
            self.split = split;
        }
    }

    pub fn audio(&mut self, data: &[u8], pts: i64, dur: i64) {
        self.audio_track(0, data, pts, dur);
    }

    /// Split audio: 0 is the desktop and 1 is the microphone. Mixed audio
    /// accepts only 0.
    pub(crate) fn audio_track(&mut self, index: usize, data: &[u8], pts: i64, dur: i64) {
        let tracks = if self.split { TRACKS } else { 1 };
        if index >= tracks
            || data.is_empty()
            || data.len() > self.limit
            || self.video.first().is_none_or(|v| pts < v.pts)
            // A stalled video feed must not accumulate unbounded future audio.
            || self.video.last().is_none_or(|v| pts.saturating_sub(v.end()) > 2 * SECOND)
            || self.audio[index].last().is_some_and(|p| pts <= p.pts)
        {
            return;
        }
        let packet = self.packet(data, pts, dur, true);
        self.audio[index].push(packet, false);
        self.used += data.len();
        self.trim();
    }

    // Only whole GOPs can be discarded. If even one GOP exceeds the cap,
    // wait for another independently decodable frame instead of saving garbage.
    // Every keyframe starts a chunk, so evicting whole chunks is exact.
    fn trim(&mut self) {
        let newest = self.video.last().unwrap().end();
        let cutoff = newest.saturating_sub(self.max_span);
        while self
            .video
            .first()
            .is_some_and(|p| p.pts < cutoff || !p.key || self.used > self.limit)
        {
            self.used -= self.video.pop_front();
            let Some(start) = self.video.first().map(|p| p.pts) else {
                self.reset();
                return;
            };
            // Audio chunks do not align with GOPs. A chunk that straddles the
            // new start stays, and stays counted, until all of it is too old.
            for track in &mut self.audio {
                while track.front().last().is_some_and(|p| p.pts < start) {
                    self.used -= track.pop_front();
                }
            }
        }
    }

    // Called under the recorder lock. Copies chunk references and three
    // short tails. The save worker walks the packets later, without the lock.
    // When the writer is stalled, the previous snapshot can keep a full
    // ring's worth of old packets alive. Check before taking another owner.
    pub(crate) fn snapshot_for_save(&self, queued: bool) -> Result<Snapshot, String> {
        if queued && self.retained_bytes() > self.limit {
            return Err("Replay memory limit reached. Wait for the first save.".into());
        }
        self.snapshot()
    }

    pub fn snapshot(&self) -> Result<Snapshot, String> {
        if self.video.is_empty() {
            return Err("Waiting for a video keyframe".into());
        }
        Ok(Snapshot {
            video: self.video.clone(),
            audio: self.audio.clone(),
            split: self.split,
            size: self.size,
        })
    }

    // The AAC transform trails the video encoder. A save retains its original
    // video boundary and can append only the late packets from this session.
    // A layout change gives the tracks a new meaning, so nothing is appended.
    pub fn finish_audio(&self, saved: &mut Snapshot) {
        if self.split != saved.split {
            return;
        }
        let (start, end) = (saved.video_start(), saved.video_end());
        for (track, late) in saved.audio.iter_mut().zip(&self.audio) {
            let after = track
                .last()
                .map_or(i64::MIN, |a| a.pts.saturating_add(1))
                .max(start);
            for packet in late.iter_from(after).take_while(|a| a.pts < end) {
                track.push(packet.clone(), false);
            }
        }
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
    // Set by `mux`: 1 is video, 2 is the first nonempty audio track.
    id: u32,
    group: u16,
    name: &'static str,
}

fn ticks(time: i64, hz: u32) -> Io<u32> {
    let v = (i128::from(time) * i128::from(hz) + i128::from(SECOND / 2)) / i128::from(SECOND);
    u32::try_from(v).map_err(|_| invalid("Track duration out of range"))
}

impl Track {
    fn new<'a>(packets: impl Iterator<Item = &'a Packet>, hz: u32, origin: i64) -> Io<Self> {
        let mut packets = packets.peekable();
        let mut t = Self {
            hz,
            ..Self::default()
        };
        let Some(first) = packets.peek().copied() else {
            return Ok(t);
        };
        t.delay = ticks(first.pts.saturating_sub(origin), MOVIE_HZ)?;
        let mut number = 0;
        while let Some(p) = packets.next() {
            number += 1;
            if hz == VIDEO_HZ && p.key {
                t.sync.push(number);
            }
            let end = packets.peek().map_or_else(|| p.end(), |n| n.pts);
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
                // Only the first audio track is enabled, so it is the default.
                b.u32(if t.id <= 2 { 7 } else { 6 });
                b.raw(&[0; 8]);
                b.u32(t.id);
                b.u32(0);
                b.u32(t.end());
                b.raw(&[0; 10]);
                b.u16(t.group);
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
                    b.raw(&[0; 12]);
                    b.raw(t.name.as_bytes());
                    b.raw(&[0]);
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
    fn video_start(&self) -> i64 {
        self.video.first().map_or(0, |p| p.pts)
    }
    fn frames(&self) -> impl Iterator<Item = &Packet> {
        self.video.iter_from(i64::MIN)
    }
    fn sound(&self, index: usize) -> impl Iterator<Item = &Packet> {
        let end = self.video_end();
        self.audio[index]
            .iter_from(self.video_start())
            .take_while(move |p| p.pts < end)
    }
    #[cfg(test)]
    pub(crate) fn audio_packets(&self) -> usize {
        (0..TRACKS).map(|index| self.sound(index).count()).sum()
    }
    fn mux(self, file: File) -> Io<()> {
        use std::io::{Seek, SeekFrom};
        let first = self.video.first().ok_or_else(|| invalid("Empty replay"))?;
        let config = first.data.clone();
        let avc = Avc::from_first(&config, self.size)?;
        let mut v = Track::new(self.frames(), VIDEO_HZ, first.pts)?;
        v.id = 1;
        let mut a = [
            Track::new(self.sound(0), AUDIO_HZ, first.pts)?,
            Track::new(self.sound(1), AUDIO_HZ, first.pts)?,
        ];
        if self.split {
            for (track, name) in a.iter_mut().zip(SPLIT_NAMES) {
                track.name = name;
                // Alternates: a player plays one of them at a time.
                track.group = 1;
            }
        }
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
        let (start, end) = (self.video_start(), self.video_end());
        let mut frames = PacketCursor::new(self.video);
        let mut samples = self.audio.map(PacketCursor::new);
        for cursor in &mut samples {
            while cursor.peek().is_some_and(|p| p.pts < start) {
                cursor.advance();
            }
        }
        loop {
            let sound = samples
                .iter()
                .enumerate()
                .filter_map(|(index, cursor)| Some((index, cursor.peek()?)))
                .filter(|(_, p)| p.pts < end)
                .min_by_key(|(_, p)| p.pts);
            if let Some(frame) = frames
                .peek()
                .filter(|p| sound.is_none_or(|(_, q)| p.pts <= q.pts))
            {
                let size = avc.sample(&mut out, frame)?;
                v.samples.push((pos, size));
                pos += u64::from(size);
                frames.advance();
            } else if let Some((index, sample)) = sound {
                let size =
                    u32::try_from(sample.data.len()).map_err(|_| invalid("Large AAC sample"))?;
                out.write_all(&sample.data)?;
                a[index].samples.push((pos, size));
                pos += u64::from(size);
                samples[index].advance();
            } else {
                break;
            }
        }
        drop((frames, samples));
        let mut next_id = 2;
        for track in a.iter_mut().filter(|t| !t.samples.is_empty()) {
            track.id = next_id;
            next_id += 1;
        }
        let duration = a.iter().map(Track::end).fold(v.end(), u32::max);
        let mut meta = Boxes::default();
        meta.atom(b"moov", |b| {
            b.atom(b"mvhd", |b| {
                b.raw(&[0; 12]);
                b.u32(MOVIE_HZ);
                b.u32(duration);
                b.u32(65536);
                b.u16(256);
                b.raw(&[0; 10]);
                b.matrix();
                b.raw(&[0; 24]);
                b.u32(next_id);
            });
            b.track(&v, Some(&avc));
            for track in a.iter().filter(|t| !t.samples.is_empty()) {
                b.track(track, None);
            }
        });
        drop(config);
        out.write_all(&meta.0)?;
        out.seek(SeekFrom::Start(mdat + 8))?;
        out.write_all(&(pos - mdat).to_be_bytes())?;
        out.flush()?;
        out.get_ref().sync_all()
    }

    pub fn write_mp4(self, path: &Path) -> Result<(), String> {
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
    fn stalled_save_cannot_pin_another_full_ring() {
        let mut r = Replay::new(30, KEY.len());
        push(&mut r, 0, true);
        let stalled = r.snapshot_for_save(false).unwrap();
        assert!(r.snapshot_for_save(true).is_ok());
        push(&mut r, 1, true);
        assert!(r.snapshot_for_save(true).is_err());
        for n in 2..40 {
            push(&mut r, n, true);
            assert!(r.retained_bytes() <= 2 * r.limit);
        }
        drop(stalled);
        assert!(r.snapshot_for_save(true).is_ok());
    }

    #[test]
    fn writer_releases_evicted_chunks_while_writing() {
        let mut r = Replay::new(30, 4096);
        for n in 0..4 {
            push(&mut r, n, n % 2 == 0);
        }
        let mut cursor = PacketCursor::new(r.snapshot().unwrap().video);
        r.reset();
        let chunk = KEY.len() + DELTA.len();
        for left in [2, 1, 1, 0] {
            cursor.advance();
            assert_eq!(r.retained_bytes(), chunk * left);
        }
        assert!(cursor.peek().is_none());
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
        assert!(Arc::ptr_eq(
            &s.video.first().unwrap().data,
            &r.video.first().unwrap().data
        ));
        push(&mut r, 3, true);
        push(&mut r, 4, false);
        assert_eq!(r.seconds(), 2.0);
        assert!(r.audio[0].is_empty());
        assert_eq!(s.audio_packets(), 1);
        assert_eq!(r.bytes(), KEY.len() + DELTA.len());
        assert_eq!(r.video.first().unwrap().pts, 3 * SECOND);
        // The evicted GOP and its audio stay counted until the save ends.
        assert_eq!(r.retained_bytes(), 2 * r.bytes() + 2);
        drop(s);
        assert_eq!(r.retained_bytes(), r.bytes());
        r.reset();
        assert_eq!(r.retained_bytes(), 0);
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
        assert_eq!(saved.frames().count(), 1);
        let audio: Vec<&[u8]> = saved.sound(0).map(|p| &p.data[..]).collect();
        assert_eq!(audio, [&[1u8][..], &[2u8][..]]);
    }

    #[test]
    fn long_high_rate_snapshot_copies_chunk_references() {
        let mut r = Replay::new(300, 1 << 20);
        let stamp = |i: i64| i * SECOND / 240;
        for i in 0..75_000 {
            let key = i % 480 == 0;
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
        // 149 whole GOPs of four chunks, then a quarter of the next GOP.
        assert_eq!(saved.video.sealed.len(), 149 * 4);
        assert_eq!(saved.video.open.len(), 120);
        assert!(
            saved
                .video
                .sealed
                .iter()
                .zip(&r.video.sealed)
                .all(|(a, b)| Arc::ptr_eq(a, b))
        );
        assert_eq!(r.retained_bytes(), r.bytes());
        // Later capture must not change what was saved.
        for i in 75_000..75_300 {
            r.video(DELTA, stamp(i), 1, false, 1920, 1080);
        }
        assert!(saved.frames().map(|p| p.pts).eq((3_360..75_000).map(stamp)));
        let track = Track::new(saved.frames(), VIDEO_HZ, stamp(3_360)).unwrap();
        assert_eq!(track.runs, [(71_640, VIDEO_HZ / 240)]);
        assert_eq!(track.sync.len(), 150);
        assert_eq!(track.sync[1], 481);
    }

    #[test]
    fn audio_chunks_are_cut_to_the_saved_video_span() {
        let mut r = Replay::new(4, 1 << 20);
        let step = SECOND / 50;
        push(&mut r, 0, true);
        for second in 0..10 {
            push(&mut r, second + 1, true);
            for i in second * 50..(second + 1) * 50 {
                r.audio(&[1], i * step, step);
            }
        }
        // Video covers 7 s to 11 s. Audio has reached 10 s so far.
        let mut saved = r.snapshot().unwrap();
        assert!(r.audio[0].first().unwrap().pts < 7 * SECOND);
        assert_eq!(saved.sound(0).next().unwrap().pts, 7 * SECOND);
        assert_eq!(saved.audio_packets(), 150);
        push(&mut r, 11, true);
        for i in 500..600 {
            r.audio(&[1], i * step, step);
        }
        r.finish_audio(&mut saved);
        r.finish_audio(&mut saved);
        assert!(
            saved
                .sound(0)
                .map(|p| p.pts)
                .eq((350..550).map(|i| i * step))
        );
        let track = Track::new(saved.sound(0), AUDIO_HZ, saved.video_start()).unwrap();
        assert_eq!(track.delay, 0);
        assert_eq!(track.duration, 4 * AUDIO_HZ);
        drop(saved);
        assert_eq!(r.retained_bytes(), r.bytes());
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
        assert_eq!(r.snapshot().unwrap().frames().count(), 1);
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
        assert_eq!(saved.video_start(), stamp(121));
        let track = Track::new(saved.frames(), VIDEO_HZ, stamp(121)).unwrap();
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
        let v = Track::new(s.frames(), VIDEO_HZ, 0).unwrap();
        let a = Track::new(s.sound(0), AUDIO_HZ, 0).unwrap();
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

    fn u32_at(data: &[u8], at: usize) -> u32 {
        u32::from_be_bytes(data[at..at + 4].try_into().unwrap())
    }

    // Bodies of every `kind` box, also inside the container boxes.
    fn boxes<'a>(mut data: &'a [u8], kind: &[u8; 4]) -> Vec<&'a [u8]> {
        let mut found = Vec::new();
        while !data.is_empty() {
            let (head, len) = match u32_at(data, 0) as usize {
                1 => (
                    16,
                    u64::from_be_bytes(data[8..16].try_into().unwrap()) as usize,
                ),
                len => (8, len),
            };
            let (name, body) = (&data[4..8], &data[head..len]);
            if name == kind {
                found.push(body);
            } else if [b"moov", b"trak", b"edts", b"mdia", b"minf", b"stbl"]
                .iter()
                .any(|c| c.as_slice() == name)
            {
                found.extend(boxes(body, kind));
            }
            data = &data[len..];
        }
        found
    }

    struct Parsed {
        id: u32,
        flags: u32,
        group: u16,
        name: String,
        // Leading empty edit in milliseconds.
        delay: u32,
        samples: Vec<(usize, Vec<u8>)>,
    }

    // Writes a snapshot, then reads the next track ID and every track back.
    fn muxed(saved: Snapshot, name: &str) -> (u32, Vec<Parsed>) {
        let path = std::env::temp_dir().join(format!("clip-{name}-{}.mp4", std::process::id()));
        saved.write_mp4(&path).unwrap();
        let file = fs::read(&path).unwrap();
        fs::remove_file(&path).unwrap();
        let tracks = boxes(&file, b"trak")
            .into_iter()
            .map(|trak| {
                let one = |kind| boxes(trak, kind)[0];
                let (tkhd, hdlr) = (one(b"tkhd"), one(b"hdlr"));
                let (co64, stsz) = (one(b"co64"), one(b"stsz"));
                let samples = (0..u32_at(co64, 4) as usize).map(|i| {
                    let at = u32_at(co64, 12 + i * 8) as usize;
                    let size = u32_at(stsz, 12 + i * 4) as usize;
                    (at, file[at..at + size].to_vec())
                });
                Parsed {
                    id: u32_at(tkhd, 12),
                    flags: u32_at(tkhd, 0),
                    group: u32_at(tkhd, 32) as u16,
                    name: String::from_utf8(hdlr[24..hdlr.len() - 1].to_vec()).unwrap(),
                    delay: boxes(trak, b"elst").first().map_or(0, |e| u32_at(e, 8)),
                    samples: samples.collect(),
                }
            })
            .collect();
        (u32_at(boxes(&file, b"mvhd")[0], 96), tracks)
    }

    #[test]
    fn split_tracks_are_named_timed_and_interleaved() {
        let mut r = Replay::new(30, 4096);
        r.set_split(true);
        push(&mut r, 0, true);
        push(&mut r, 1, false);
        r.audio_track(1, &[20], SECOND / 4, SECOND);
        r.audio_track(1, &[21, 21], 5 * SECOND / 4, SECOND / 2);
        r.audio_track(0, &[10], 0, SECOND);
        r.audio_track(0, &[11], SECOND, SECOND);
        r.audio_track(TRACKS, &[99], SECOND, SECOND);
        let saved = r.snapshot().unwrap();
        assert_eq!(saved.audio_packets(), 4);
        let (next, tracks) = muxed(saved, "split");
        assert_eq!(next, 4);
        let heads: Vec<_> = tracks
            .iter()
            .map(|t| (t.id, t.flags, t.group, t.name.as_str(), t.delay))
            .collect();
        assert_eq!(
            heads,
            [
                (1, 7, 0, "", 0),
                (2, 7, 1, "Desktop", 0),
                (3, 6, 1, "Microphone", 250),
            ]
        );
        let media = |t: &Parsed| t.samples.iter().map(|s| s.1.clone()).collect::<Vec<_>>();
        assert_eq!(media(&tracks[1]), [vec![10], vec![11]]);
        assert_eq!(media(&tracks[2]), [vec![20], vec![21, 21]]);
        let mut order: Vec<_> = tracks
            .iter()
            .flat_map(|t| t.samples.iter().map(|s| (s.0, t.id)))
            .collect();
        order.sort();
        assert!(order.iter().map(|o| o.1).eq([1, 2, 3, 1, 2, 3]));
    }

    #[test]
    fn microphone_alone_is_the_default_track() {
        let mut r = Replay::new(30, 4096);
        r.set_split(true);
        push(&mut r, 0, true);
        r.audio_track(1, &[1], 0, SECOND);
        let (next, tracks) = muxed(r.snapshot().unwrap(), "microphone");
        assert_eq!((next, tracks.len()), (3, 2));
        assert_eq!((tracks[1].id, tracks[1].flags), (2, 7));
        assert_eq!(tracks[1].name, "Microphone");
    }

    #[test]
    fn mixed_audio_stays_one_unnamed_track() {
        let mut r = Replay::new(30, 4096);
        push(&mut r, 0, true);
        r.audio(&[1], 0, SECOND);
        r.audio_track(1, &[2], 0, SECOND);
        assert_eq!(r.bytes(), KEY.len() + 1);
        let (next, tracks) = muxed(r.snapshot().unwrap(), "mixed");
        assert_eq!((next, tracks.len()), (3, 2));
        let sound = &tracks[1];
        assert_eq!((sound.id, sound.flags, sound.group), (2, 7, 0));
        assert_eq!(sound.name, "");
    }

    #[test]
    fn layout_change_drops_audio_and_keeps_video() {
        let mut r = Replay::new(30, 4096);
        push(&mut r, 0, true);
        r.audio(&[1], 0, SECOND / 2);
        r.set_split(false);
        let mut saved = r.snapshot().unwrap();
        assert_eq!(saved.audio_packets(), 1);
        r.set_split(true);
        assert_eq!((r.bytes(), r.seconds()), (KEY.len(), 1.));
        // The saved mixed track must not receive desktop-only packets.
        r.audio_track(0, &[2], SECOND / 2, SECOND / 2);
        r.audio_track(1, &[3], SECOND / 2, SECOND / 2);
        r.finish_audio(&mut saved);
        assert_eq!(saved.audio_packets(), 1);
        r.discard_track(1);
        r.discard_track(TRACKS);
        let left = r.snapshot().unwrap();
        assert_eq!((left.sound(0).count(), left.sound(1).count()), (1, 0));
        r.audio_track(1, &[4], SECOND / 2, SECOND / 2);
        r.discard_audio();
        assert_eq!((r.bytes(), r.seconds()), (KEY.len(), 1.));
        drop((saved, left));
        assert_eq!(r.retained_bytes(), r.bytes());
    }

    #[test]
    fn late_audio_finishes_each_split_track() {
        let mut r = Replay::new(30, 4096);
        r.set_split(true);
        push(&mut r, 0, true);
        r.audio_track(0, &[1], 0, SECOND / 2);
        let mut saved = r.snapshot().unwrap();
        push(&mut r, 1, false);
        r.audio_track(0, &[2], SECOND / 2, SECOND / 2);
        r.audio_track(0, &[3], SECOND, SECOND / 2);
        r.audio_track(1, &[4], SECOND / 4, SECOND / 2);
        r.audio_track(1, &[5], SECOND, SECOND / 2);
        r.finish_audio(&mut saved);
        r.finish_audio(&mut saved);
        let bytes = |i| saved.sound(i).map(|p| p.data[0]).collect::<Vec<_>>();
        assert_eq!(bytes(0), [1, 2]);
        assert_eq!(bytes(1), [4]);
    }

    #[test]
    fn split_tracks_share_the_memory_cap() {
        let limit = 2 * (KEY.len() + 200);
        let mut r = Replay::new(30, limit);
        r.set_split(true);
        for n in 0..200 {
            push(&mut r, n, true);
            for half in 0..2 {
                let pts = n * SECOND + half * SECOND / 2;
                r.audio_track(0, &[1; 50], pts, SECOND / 2);
                r.audio_track(1, &[2; 50], pts, SECOND / 2);
                assert!(r.bytes() <= limit);
                assert_eq!(r.retained_bytes(), r.bytes());
            }
        }
        let held: usize = std::iter::once(&r.video)
            .chain(&r.audio)
            .flat_map(|track| track.iter_from(i64::MIN))
            .map(|p| p.data.len())
            .sum();
        assert_eq!(r.bytes(), held);
    }

    #[test]
    fn stopped_microphone_leaves_the_ring() {
        let mut r = Replay::new(3, 4096);
        r.set_split(true);
        push(&mut r, 0, true);
        r.audio_track(1, &[2; 50], 0, SECOND);
        for n in 1..10 {
            push(&mut r, n, true);
            r.audio_track(0, &[1], n * SECOND, SECOND);
        }
        assert!(r.audio[1].is_empty());
        assert!(!r.audio[0].is_empty());
    }
}
