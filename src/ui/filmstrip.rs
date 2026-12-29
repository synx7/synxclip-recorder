use rune::{El, Pixels, SurfaceFit, Tx, el};
use std::{
    cell::Cell,
    collections::VecDeque,
    time::{Duration, Instant},
};

// One tile covers ~71 x 40 points in a default window. A fixed grid keeps
// each tile associated with its original time interval through resizes.
const TILES: usize = 17;
const FRAME: Duration = Duration::from_micros(16_667);
pub(super) const PRESS: rune::Curve =
    rune::Curve::tween(0.16, rune::Easing::cubic(0.23, 1., 0.32, 1.));

#[derive(Default)]
pub(super) struct Filmstrip {
    tiles: VecDeque<(Instant, Pixels)>,
    last_tick: Option<Instant>,
    last_frame: Option<Instant>,
    pub reduce_motion: Cell<bool>,
}

fn period(seconds: u32) -> Duration {
    Duration::from_secs_f64(seconds as f64 / TILES as f64)
}

fn next_slot(last: Instant, now: Instant, span: Duration) -> Option<Instant> {
    let elapsed = now.duration_since(last);
    if elapsed < span {
        return None;
    }
    // Ignore ordinary frame jitter, but never invent history for hidden time.
    Some(if elapsed >= span * 2 {
        now
    } else {
        last + span
    })
}

fn left(age: Duration, span: Duration, track: f32, reduced: bool) -> f32 {
    let slots = age.as_secs_f64() / span.as_secs_f64();
    let position = if reduced { slots.floor() + 1. } else { slots };
    track * (1. - (position / TILES as f64) as f32)
}

// Area filtering avoids aliasing fine detail when reducing 640 x 360 to 80 x 45.
fn thumbnail(rgba: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(80 * 45 * 4);
    for band in rgba.as_chunks::<{ 640 * 4 * 8 }>().0 {
        for x in 0..80 {
            let mut sum = [0u16; 3];
            for row in band.as_chunks::<{ 640 * 4 }>().0 {
                for pixel in row[x * 32..][..32].as_chunks::<4>().0 {
                    for i in 0..3 {
                        sum[i] += pixel[i] as u16;
                    }
                }
            }
            out.extend(sum.map(|v| ((v + 32) / 64) as u8));
            out.push(255);
        }
    }
    out
}

impl Filmstrip {
    pub fn clear(&mut self) {
        self.tiles.clear();
        self.last_tick = None;
        self.last_frame = None;
    }
    pub fn sample(&mut self, now: Instant, seconds: u32, rgba: &[u8]) {
        self.last_frame = Some(now);
        let start = match self.tiles.back() {
            None => now,
            Some((last, _)) => {
                let Some(t) = next_slot(*last, now, period(seconds)) else {
                    return;
                };
                t
            }
        };
        self.tiles
            .push_back((start, Pixels::from_rgba(80, 45, thumbnail(rgba))));
        if self.tiles.len() > TILES + 1 {
            self.tiles.pop_front();
        }
    }
    pub fn tick(&mut self, tx: &mut Tx) -> bool {
        if self
            .last_frame
            .is_none_or(|t| t.elapsed() >= Duration::from_millis(500))
            || self.reduce_motion.get()
        {
            return false;
        }
        let now = Instant::now();
        if let Some(last) = self.last_tick
            && now.duration_since(last) < FRAME
        {
            tx.wake_after(FRAME - now.duration_since(last));
            return false;
        }
        self.last_tick = Some(now);
        tx.wake_after(FRAME);
        true
    }
    pub fn view(&self, track: f32, seconds: u32) -> El {
        let mut strip = el().absolute(0., 4.).size(track, 40.).clip_rounded(6.);
        let Some(last) = self.last_frame else {
            return strip;
        };
        let now = Instant::now().min(last + Duration::from_millis(500));
        let width = track / TILES as f32;
        for (start, px) in &self.tiles {
            let x = left(
                now.duration_since(*start),
                period(seconds),
                track,
                self.reduce_motion.get(),
            );
            // Translate a fixed image behind the viewport. Resizing either
            // end tile on every tick changes its crop and causes shimmering.
            if x + width > 0. && x < track {
                strip = strip.child(
                    el().absolute(x, 0.)
                        .size(width - 1., 40.)
                        .pixels_fit(px, SurfaceFit::Fill),
                );
            }
        }
        strip
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn sample_jitter_does_not_accumulate_and_hidden_time_is_skipped() {
        let t = Instant::now();
        let span = period(30);
        assert!(next_slot(t, t + span / 2, span).is_none());
        assert_eq!(
            next_slot(t, t + span + Duration::from_millis(32), span),
            Some(t + span)
        );
        assert_eq!(next_slot(t, t + span * 4, span), Some(t + span * 4));
    }
    #[test]
    fn smooth_motion_is_clock_based_and_reduced_motion_stays_still() {
        let span = period(30);
        let x = |time, reduced| left(time, span, 1200., reduced);
        assert!((x(Duration::ZERO, false) - x(FRAME, false) - 0.6667).abs() < 0.001);
        assert!((x(span, false) - x(span * 2, false) - 1200. / 17.).abs() < 0.001);
        assert_eq!(x(Duration::ZERO, true), x(span / 2, true));
    }
    #[test]
    fn fine_lines_are_averaged() {
        let mut rows = vec![0; 640 * 4 * 8];
        for px in rows.as_chunks_mut::<8>().0 {
            px[..4].copy_from_slice(&[255, 16, 0, 255]);
        }
        assert_eq!(thumbnail(&rows), [128, 8, 0, 255].repeat(80));
    }
}
