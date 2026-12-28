# synxclip for Windows

Record game replays, save the last few seconds with a hotkey, and trim clips in the built-in player.

[Download synxclip.exe for Windows x64](https://github.com/synx7/synxclip-recorder/releases/latest/download/synxclip.exe) · [Release notes and checksums](https://github.com/synx7/synxclip-recorder/releases/latest)

Run the standalone executable directly. It is unsigned. Recording requires a compatible hardware H.264 encoder. For library thumbnails and trimming, make sure `ffmpeg.exe` and `ffprobe.exe` are on your PATH.

Local reconstruction of the replay recorder in Clip 1.0.1. The source in this folder is new Rust and C++ code. The original executable and its installer remain separate. This build has no updater, telemetry, or account integration. On first launch, synxclip registers itself to start at Windows sign-in for that user. Turn it off under Settings > App > Start with Windows.

## First use

1. Open synxclip.exe. The original Clip can keep running, but may own Alt+F10 or record the same game.
2. Open Games. synxclip suggests the first enabled game in the old Clip profile, if available. It also checks local Epic Games Launcher v2 and Steam libraries for recognized installations. Artwork comes from local launcher caches or game splash screens. Detected games have replay enabled by default. Switch off a game to keep it under Never record across restarts and scans. Pausing replay with the top-right status leaves individual game switches unchanged. Games are scanned at startup, including tray startup, and when opening Games. For other games, open their window and choose Add a game synxclip missed. Manually added games are also enabled by default. Only one window is recorded at a time. When it closes, synxclip checks for another enabled game. Turning off the game being recorded clears its unsaved replay.
3. The default save shortcut is Alt+F10. If it is taken, synxclip tries Ctrl+Shift+F10. The default replay toggle is Alt+F9. Settings → Keys shows conflicts. Select a shortcut and press a function key or a letter or digit with Ctrl or Alt. Esc cancels the edit. Clicking the replay strip or choosing Save clip in the tray also saves.
4. Saved clips appear in Moments and under %USERPROFILE%\Videos\synxclip by default. Existing ClipRune media folders and custom destinations stay in place. Play opens the Rune player. Click the picture or press Space to pause. Drag the seek bar, use the arrows to step, or press Escape to return. Playback starts muted when system output is being captured. Unmuting can put playback audio in your replay.
5. In Trim, drag the white handles to choose the range and click inside the filmstrip to seek. Play stops at the out point. Exact cut is on by default and re-encodes. Turning it off uses stream copy, which can retain earlier frames and audio up to a keyframe boundary. Save as new keeps the source unless recycling was enabled under Settings → Storage. Replace original requires confirmation and saves the previous file under Originals. On filesystems without hard links, replacement falls back to a separate file.
6. The top-right status starts or stops replay. Stopping clears unsaved history. By default closing the window keeps the recorder alive and releases UI resources. Settings → App also offers minimize to taskbar or quit. The taskbar minimize button is separate. Use Quit on the tray menu to exit.

## Controls and resource use

- A red dot on the Windows tray icon means replay is buffering video. It stays on during saves and when the window is closed to the tray. Hover over the icon to check whether replay is off, waiting for a game, starting or buffering. If Windows hides it, drag the icon from the overflow menu into the visible tray.
- Settings is one scrollable page. The fixed sidebar jumps to Capture, Replay, Audio, Keys, Games, Storage and App. Returning from another tab restores the scroll position. Launch with `--settings` to open it directly.
- Moments and Settings > Capture > Game only show a live view of the selected game, even with saved clips in the library. Select a saved clip to play or trim it, then use Back to live. Start replay to begin buffering. Previews while replay is off are enabled by default for selected games. They use Windows window capture without audio, encoding or replay history. Disable them under Settings > Games > Preview when replay is off. Previews stop when synxclip is minimized or closed to the tray. Samples are 640 x 360 at up to two updates per second. During replay, up to 34 small history tiles are collected while the interface is visible. There is no desktop preview.
- Capture defaults to Game only, native window size, 60 fps, 7.465 Mbps H.264 and the driver's speed setting. Choose a resolution rectangle, frame rate or quality row. Choose Custom and type a value followed by Enter for height or frame rate. The custom frame rate editor also exposes the optional speed control and the previous 12 and 16 Mbps choices. Resolution caps downscale on the GPU. Full desktop requires a separate manual start and captures the entire primary screen. There is no automatic desktop fallback.
- The Game audio control includes all system output, including other applications. Each audio channel has a gain slider from −60 dB (mute) to +6 dB. The mic defaults off. Audio uses the default devices. Check the selection before enabling automatic capture. A failed input stops the session.
- The default 30-second replay has a 44 MiB compressed packet budget. It discards whole keyframe groups, so saved duration may fall short by a keyframe interval, or more at the byte cap. One in-flight save can temporarily keep older packets alive. Saving holds the requested video boundary while delayed audio catches up.
- Replay length (5 to 300 seconds) and audio levels can change live. Settings warns if the expected size exceeds the 384 MiB limit. Source, enabled audio devices, resolution, frame rate and encoder changes stage until stop and restart. Save wanted footage before stopping.
- Start minimized applies on launching synxclip. Start with Windows uses one per-user Run entry. Keep the executable in a stable location. Opening another copy leaves a working startup path intact. If the original file was moved, launching it in its new location repairs the path. Explicitly disabling startup persists across updates. Diagnostics are local. Error reporting and support uploads are disabled. Settings are separate under %LOCALAPPDATA%\synxclip. If the new settings file is missing, synxclip reads the previous ClipRune profile.
- The editor and library use ffmpeg.exe and ffprobe.exe on PATH. The recorder itself writes MP4 directly. The library indexes the newest 500 local MP4 files. This is a replay build. The recording shortcut toggles replay. Continuous manual recording and remote support services are unavailable. Automatic game detection watches the enabled executable paths. When synxclip starts checks for that game at startup. When a game opens can wait for it.

## Rebuild and verify

Use Windows x64, MSVC 2022 or newer with C++ tools and Windows SDK 10.0.26100, stable Rust MSVC, Git and network access to the locked dependencies. The release was tested with Rust 1.100.1. From PowerShell in this folder run

```powershell
$env:RUSTUP_TOOLCHAIN = 'stable-x86_64-pc-windows-msvc'
cargo build --release --locked
cargo test --release --locked
cargo test --release --locked -- --include-ignored --test-threads=1
cargo run --release --example check_encoder -- target/sample.mp4 -1 5
.\target\release\synxclip.exe --check-lifecycle
```

The ignored tests require a hardware encoder, ffprobe and FFmpeg. They cover preview activation and suspension, both trim modes, decoded video and audio, and failed exports. The background save test posts a save message to the test process's own Windows queue twice with the UI closed and decodes both files. It uses generated frames and synthetic sound. The lifecycle check cycles open and closed windows twice with the recorder disabled. The sample writer refuses to overwrite an existing file.

## Verification scope

The local RTX 3070 accepted a D3D11 to NV12 hardware path through Media Foundation. No direct NVENC SDK backend is included. The speed control is optional because the tested values do not demonstrate a gameplay advantage. Tests covered synthetic audio and video, window capture of an owned test pattern, hide and restore, resize, keyframes, replay trimming and MP4 decoding. Live preview and a video-only 1080p replay were also checked in the Fortnite lobby. No Fortnite frame-time comparison, primary-display recording or live microphone test was run.

Games, live and empty Moments, and all seven Settings sections were measured against the installed Clip at 1280 × 800. The other visual references were the [Clip product page](https://yusatweaks.com/clip) and its [capture](https://yusatweaks.com/clip/capture.webp), [library](https://yusatweaks.com/clip/moments.webp), [games](https://yusatweaks.com/clip/games.webp) and [trim](https://yusatweaks.com/clip/trimmer.webp) views. The Capture diagram uses the plain gray game area shown by the installed version while there is no active game preview. The trimmer follows the published images with additional playback and backup controls. The Archivo font subsets came from the local executable. The synxclip title bar, tray and Windows icons use the supplied chrome S. The original transparent PNG and optional asset compiler are under assets/brand. All compiled assets are included. See assets for the Archivo and Rune licenses. This local build is unsigned. No publishing or distribution rights are assumed.
