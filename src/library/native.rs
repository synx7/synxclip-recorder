//! Native media operations run synchronously on the existing media workers.
use super::{Meta, STOP, STRIP};
use std::{
    ffi::c_void,
    os::windows::ffi::OsStrExt,
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
};
/// The Windows transcoder would drop every audio track after the first.
/// Matches `separate_audio` in media.cpp.
const SEPARATE_AUDIO: i32 = 0xA004_0001_u32 as i32;
unsafe extern "C" {
    fn clip_media(
        path: *const u16,
        output: *const u16,
        at: i64,
        span: i64,
        metadata: *mut i64,
        pixels: *mut u8,
        width: u32,
        height: u32,
        count: u32,
        ctx: *mut c_void,
        cancelled: extern "C" fn(*mut c_void) -> bool,
    ) -> i32;
}
extern "C" fn cancelled(ctx: *mut c_void) -> bool {
    STOP.load(Ordering::Acquire)
        || (!ctx.is_null() && !unsafe { &*ctx.cast::<AtomicBool>() }.load(Ordering::Acquire))
}
fn wide(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain([0]).collect()
}
pub(super) fn read(
    path: &Path,
    frame: Option<(u32, u32)>,
    at: f64,
    flag: Option<&AtomicBool>,
    export: Option<(&Path, f64)>,
) -> Result<(Meta, Vec<u8>), String> {
    if !path.is_absolute() || !path.is_file() {
        return Err("Clip is no longer available.".into());
    }
    let path = wide(path);
    let output = export.map(|(p, _)| wide(p));
    let (w, h) = frame.unwrap_or_default();
    let count = if frame == Some(STRIP) { 10 } else { 1 };
    let mut pixels = vec![0; (w * h * 4) as usize];
    let mut meta = [0i64; 5];
    let ctx = flag.map_or(std::ptr::null_mut(), |f| {
        std::ptr::from_ref(f).cast_mut().cast()
    });
    if cancelled(ctx) {
        return Err("Cancelled".into());
    }
    // No callback survives this call. The native side writes five metadata
    // values and exactly count adjacent tiles per row into the RGBA buffer.
    let hr = unsafe {
        clip_media(
            path.as_ptr(),
            output.as_ref().map_or(std::ptr::null(), |p| p.as_ptr()),
            (at * 1e7).round() as i64,
            (export.map_or(0., |(_, d)| d) * 1e7).round() as i64,
            meta.as_mut_ptr(),
            if pixels.is_empty() {
                std::ptr::null_mut()
            } else {
                pixels.as_mut_ptr()
            },
            w / count,
            h,
            count,
            ctx,
            cancelled,
        )
    };
    if hr == SEPARATE_AUDIO {
        return Err(
            "FFmpeg is required to trim separate audio tracks. Install FFmpeg, then retry. The original is unchanged."
                .into(),
        );
    }
    if hr != 0 {
        return Err(format!(
            "Windows media error 0x{:08X}. Check the clip or install FFmpeg.",
            hr as u32
        ));
    }
    let [duration, w, h, num, den] = meta;
    let fps = num as f64 / den.max(1) as f64;
    Ok((
        Meta {
            duration: duration as f64 / 1e7,
            description: format!("{w} × {h}  ·  {fps:.0} fps"),
        },
        pixels,
    ))
}
