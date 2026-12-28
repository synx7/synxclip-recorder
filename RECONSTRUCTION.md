# Clip 1.0.1 reconstruction notes

The original installer and installed executable matched SHA-256 ac19d8c207af311c50b27962faefb17b3950baf593c70537fc82c4ee1b3313e4. The installation was left intact. The binary contains a reference to clip.pdb, no COFF symbols and no export directory. No matching debug database was located. Original Rust types, comments and implementation details remain unknown.

## Static evidence

- Rust dependency inspection ev_01c95c0dcd598b78ab715c371e570a18a1617888c989f867f17de2c9f77197b5 found no cargo-auditable metadata. Embedded crate paths mention egui, egui_glow and eframe 0.38.0. Log and module observations supported the OpenGL identification.
- PE resources ev_0cf2156122cb8ad0390fa661737f9dd93071d4c0f72c036e507f0bf64830c15a contain ten icon images, an icon group and version information. The previous build used those icons. The synxclip build includes its own logo for the tray, title bar, notifications, window and executable. The Archivo subsets were found separately as embedded TrueType data and identified from their name tables.
- Export inspection ev_03f05a71fa53f06bbf65d1b79aa41e723cb27d093a5bba5bddd1c2a719987991 found no exported API for reusing the original recorder. LLVM import inspection identified Windows event hooks, hotkey registration, D3D11 device creation, a DXGI device manager, Media Foundation sample allocation and MFT enumeration.

## Runtime evidence and design decisions

The original logs show a Fortnite window captured at 1920 × 1080 and 60 fps with NVIDIA H.264 Encoder MFT and peak-constrained VBR. The last selected bitrate was 7465 kbps. Automatic replay followed game activity. The logs show repeated-frame mode on minimize but do not establish its encoding rate. A fresh encoder instance reported a quality-speed value of 33 and accepted writes. These observations informed an independent implementation. The new build defaults to the driver's setting. It does not infer a better setting from synthetic footage.

The earlier full-size Rune window test, before the integrated player, ran without recording and with an empty library. It showed Direct3D modules and no OpenGL module. Windows reported about 43 MiB of dedicated GPU memory when open, zero after both closes, and 35.6 MiB private working set after the second close. These samples do not predict in-game performance.

## Differences from the reference

The navigation, title bar, typography, timeline and capture diagram were rebuilt from visual measurements. Some spacing, rendering and content vary. Settings uses a single Rune viewport with seven anchors. The installed app supplied the reference for the spacing, control positions and 40-pixel wheel step. Game audio records system output, automatic detection follows enabled executables one window at a time, and the recording hotkey toggles replay. The custom frame rate editor exposes extra encoder choices. The original support service is unavailable, so logs remain local. The Rune Windows player handles playback and scrubbing. FFmpeg and ffprobe handle static images, filmstrips and exports. Confirmed replacements preserve backups. Live previews sample the existing D3D11 game capture on demand. A separate configuration and media directory prevent changes to the old profile or library. No claim of full application parity is made.

## Media verification

Two local animated test windows were captured on Windows. The preview updated on Games, in Capture and in Moments. The test covered minimizing and restoring a source, switching to the next enabled executable after closing the first, saving to the correct group, playing, pausing, moving both trim handles, stopping at the selected out point, and closing and reopening Rune during playback. A confirmed replacement produced a backup matching the source SHA-256. The release suite checks decoded H.264 and AAC, an exact first frame, quick export, thumbnail coverage and failure cleanup. These checks do not establish Fortnite performance, microphone quality or pixel-identical rendering.

Running the installed Clip against a temporary profile caused it to register the test copy with Windows. The startup and uninstall paths were restored to the installed copy. Its log reported sending two diagnostic reports. The reconstructed Rune app has no reporting service.
