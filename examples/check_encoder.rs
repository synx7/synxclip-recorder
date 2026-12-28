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
    synxclip::capture::smoke(Path::new(path), speed, secs)
}
