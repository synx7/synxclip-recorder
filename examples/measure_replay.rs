//! Synthetic encoded-packet benchmark. No encoder or game required.
use std::time::Instant;
use synxclip::{replay::Replay, settings::Settings};
fn main() {
    let key = [
        0, 0, 0, 1, 0x67, 66, 0, 31, 0, 0, 1, 0x68, 192, 0, 0, 1, 0x65, 1,
    ];
    for (kbps, seconds, fps) in [(7465, 30, 60), (37325, 300, 60), (7465, 300, 240)] {
        let cfg = Settings {
            kbps,
            seconds,
            fps,
            ..Default::default()
        };
        let mut r = Replay::new(seconds, cfg.cap());
        let mut data = vec![42u8; cfg.expected_bytes() / seconds as usize / fps as usize];
        for n in 0..(seconds + 5) as i64 * fps as i64 {
            let idr = n % (2 * fps as i64) == 0;
            data[..key.len()].copy_from_slice(&key);
            if !idr {
                data[4] = 0x41;
            }
            r.video(
                &data,
                n * 10000000 / fps as i64,
                10000000 / fps as i64,
                idr,
                1920,
                1080,
            );
        }
        let mut lat = vec![];
        for _ in 0..101 {
            let start = Instant::now();
            let s = r.snapshot().unwrap();
            lat.push(start.elapsed().as_nanos());
            std::hint::black_box(&s);
        }
        lat.sort();
        println!(
            "kbps={kbps} fps={fps} requested={seconds} retained={:.4} bytes={} snapshot_ns_p50={} p95={}",
            r.seconds(),
            r.bytes(),
            lat[50],
            lat[95]
        );
    }
}
