# synxclip for Windows

Save the last 30 seconds of gameplay with **Alt+F10**. Pick a game once, leave synxclip in the tray, then watch and trim your replays in Moments.

**[Download synxclip Setup for Windows x64](https://github.com/synx7/synxclip-recorder/releases/latest/download/synxclip-Setup.exe)** &nbsp; / &nbsp; [Standalone EXE](https://github.com/synx7/synxclip-recorder/releases/latest/download/synxclip.exe) &nbsp; / &nbsp; [Release notes and checksums](https://github.com/synx7/synxclip-recorder/releases/latest)

## 58% less RAM than OBS Replay Buffer in our 1080p test

With a 30-second replay running in the tray, synxclip used **116.1 MiB** of RAM versus **278.0 MiB** for OBS. That's a **161.9 MiB** difference in working set. synxclip also used **72% less CPU time** on our test PC.

![Two bar charts comparing synxclip and OBS Replay Buffer. Working set was 116.1 vs 278.0 MiB. CPU time was 21.1 vs 75.7 milliseconds per second.](docs/replay-buffer.svg)

**The tradeoff** was saved frame rate. Both targeted 60 fps. The median frame rate across saved files was **55.9 fps** in synxclip and **60.0 fps** in OBS. This test measures recorder overhead. It cannot tell you how many FPS you will get in a game or how fast a clip saves.

We ran each app three times on an i9-14900KS and RTX 3070 with a moving test pattern, hardware H.264 and a 12 Mbps target. We used an isolated synxclip v0.1.10 build and OBS Studio 33.0.1 with preview disabled. Neither captured live audio. OBS encoded a silent AAC track.

[See all six runs and test settings](docs/benchmark.md) &nbsp; / &nbsp; [Download the measurements](docs/replay-runs.csv)

### Why choose synxclip for game replays?

- **Automatic game detection.** Enable a game once. Replay starts when its window appears and stops when the game closes. The red tray badge tells you when footage is buffering.
- **A small background workload.** The GPU handles video scaling and H.264 encoding. The replay buffer keeps compressed packets in memory. In the tray, synxclip skips live previews and thumbnail rendering.
- **One key from gameplay to a saved clip.** Keep Alt+F10 or choose a single function key. A second press can save another moment while the first file is still writing.
- **Review and trim in one place.** Open Moments, pick a clip, and set your in and out points. Quick cuts copy the encoded video. Exact cuts re-encode for frame precision.

For streaming, multiple scenes, webcam overlays or audio mixing, [OBS Studio](https://obsproject.com/) offers more control. The comparison above covers replay buffering with one window.

## Install in three steps

Run **synxclip-Setup.exe**. It installs for your Windows account, adds a Start menu shortcut and registers under **Settings > Apps > Installed apps**. Existing profiles keep their settings and skip the wizard.

1. Choose **Game only** or **Full desktop**. Desktop recording requires a manual start.
2. Pick the resolution and frame rate. The default is native at 60 fps.
3. Choose Windows startup and close behavior, then select **Start synxclip**.

<details>
<summary>Preview the first setup screen</summary>

![synxclip setup with Game only selected and a diagram of what appears in the replay](docs/setup.png)

</details>

The [standalone EXE](https://github.com/synx7/synxclip-recorder/releases/latest/download/synxclip.exe) runs in place. Both downloads use the same signed executable. Keep the setup filename to install it. To uninstall, quit from the tray and use Installed apps. Your clips, settings and separate downloads stay on disk.

Official builds from v0.1.9 use a self-signed Windows certificate. Windows may show an unknown-publisher warning. You do not need to install or trust a certificate. Recording requires a compatible hardware H.264 encoder. For library thumbnails and trimming, make sure `ffmpeg.exe` and `ffprobe.exe` are on your PATH.

synxclip is an independent Rust and C++ implementation of the Clip 1.0.1 replay workflow. It has no telemetry or account requirement. Optional updates use Windows HTTPS to download public GitHub releases.

## Game capture border

Under **Settings > Games**, turn on **Hide game capture border** to request a borderless game preview and replay at the next capture session. This setting defaults to off. Windows may ask for permission. If the request is unsupported or denied, recording continues with the normal border. Another application capturing the same window can still require the border. The red replay tray badge and full desktop capture indicator are unchanged.

## First use

1. Open synxclip. The original Clip can keep running, but may own Alt+F10 or record the same game.
2. Open Games. synxclip suggests the first enabled game in the old Clip profile, if available. It also checks local Epic Games Launcher v2 and Steam libraries for recognized installations. Artwork comes from local launcher caches or game splash screens. Detected games have replay enabled by default. Switch off a game to keep it under Never record across restarts and scans. Pausing replay with the top-right status leaves individual game switches unchanged. Games are scanned at startup, including tray startup, and when opening Games. For other games, open their window and choose Add a game synxclip missed. Manually added games are also enabled by default. Only one window is recorded at a time. When it closes, synxclip checks for another enabled game. Turning off the game being recorded clears its unsaved replay.
3. Under **Settings → Keys → Save replay**, choose **Key combination** (default Alt+F10) or **Single key** (default F10). Click the displayed shortcut and press a new one. Use F1–F24 alone in single-key mode. For a combination, use Ctrl or Alt with a letter, digit or function key, or Shift with a function key. Esc cancels editing. Each mode remembers its shortcut. Only the selected mode is active. Windows shortcuts apply even outside the game, and Settings shows conflicts. If Alt+F10 is taken, synxclip tries Ctrl+Shift+F10. Alt+F9 starts or stops replay by default. Clicking the replay strip or choosing Save clip in the tray also saves.
4. Saved clips appear in Moments and under %USERPROFILE%\Videos\synxclip by default. Existing ClipRune media folders and custom destinations stay in place. Play opens the Rune player. Click the picture or press Space to pause. Drag the seek bar, use the arrows to step, or press Escape to return. Playback starts muted when system output is being captured. Unmuting can put playback audio in your replay.
5. In Trim, drag the white handles to choose the range and click inside the filmstrip to seek. Play stops at the out point. Exact cut is on by default and re-encodes. Turning it off uses stream copy, which can retain earlier frames and audio up to a keyframe boundary. Save as new keeps the source unless recycling was enabled under Settings → Storage. Replace original requires confirmation and saves the previous file under Originals. On filesystems without hard links, replacement falls back to a separate file.
6. The top-right status starts or stops replay. Stopping clears unsaved history. By default closing the window keeps the recorder alive and releases UI resources. Settings → App also offers minimize to taskbar or quit. The taskbar minimize button is separate. Use Quit on the tray menu to exit.

## Controls and resource use

- A red dot on the Windows tray icon means replay is buffering video. It stays on during saves and when the window is closed to the tray. Hover over the icon to check whether replay is off, waiting for a game, starting or buffering. If Windows hides it, drag the icon from the overflow menu into the visible tray.
- Settings is one scrollable page. The fixed sidebar jumps to Capture, Replay, Audio, Keys, Games, Storage and App. Returning from another tab restores the scroll position. Launch with `--settings` to open it directly.
- Moments and Settings > Capture > Game only show a live view of the selected game, even with saved clips in the library. Select a saved clip to play or trim it, then use Back to live. Start replay to begin buffering. Previews while replay is off are enabled by default for selected games. They use Windows window capture without audio, encoding or replay history. Disable them under Settings > Games > Preview when replay is off. Previews pause when synxclip is minimized, closed to the tray, playing a clip, trimming or showing a page without a visible preview. Closing to the tray also clears the thumbnail and artwork caches. Live Moments previews are 640 x 360 at up to 30 fps. Settings and game covers remain capped at two updates per second. During replay, Moments collects up to 18 filtered history tiles while visible. The strip follows elapsed time and respects reduced motion. There is no desktop preview.
- Capture defaults to Game only, native window size, 60 fps, 7.465 Mbps H.264 and the driver's speed setting. Choose a resolution rectangle, frame rate or quality row. Choose Custom and type a value followed by Enter for height or frame rate. The custom frame rate editor also exposes the optional speed control and the previous 12 and 16 Mbps choices. Resolution caps downscale on the GPU. Full desktop requires a separate manual start and captures the entire primary screen. There is no automatic desktop fallback.
- The Game audio control includes all system output, including other applications. Each audio channel has a gain slider from −60 dB (mute) to +6 dB. The mic defaults off. Audio uses the default devices. Check the selection before enabling automatic capture. If an audio device disconnects, synxclip retries it while video keeps buffering.
- The default 30-second replay has a 44 MiB compressed packet budget. It discards whole keyframe groups, so saved duration may fall short by a keyframe interval, or more at the byte cap. One in-flight save can temporarily keep older packets alive. Saving holds the requested video boundary while delayed audio catches up.
- Replay length (5 to 300 seconds) and audio levels can change live. Settings warns if the expected size exceeds the 384 MiB limit. Source, enabled audio devices, resolution, frame rate and encoder changes stage until stop and restart. Save wanted footage before stopping.
- Start minimized controls manual launches. Start with Windows uses one per-user Run entry with `--startup` to skip loading the window, Moments and artwork at sign-in. Keep the executable in a stable location. Opening another copy leaves a working startup path intact. If the original file was moved, launching it in its new location repairs the path. Explicitly disabling startup persists across updates. Diagnostics are local. Error reporting and support uploads are disabled. Settings are separate under %LOCALAPPDATA%\synxclip. If the new settings file is missing, synxclip reads the previous ClipRune profile.
- The editor and library use ffmpeg.exe and ffprobe.exe on PATH. The recorder itself writes MP4 directly. The library displays the newest 500 local MP4 files, building cards near the viewport. Storage counts all local MP4 files in the selected folder and lists Originals backups separately. Closing to the tray lets a trim finish. Quitting cancels unfinished rendering and cleans up its temporary file. Visible saves update the index incrementally. While editing or minimized, saves are picked up when you return. In-memory caches reuse metadata, thumbnails and launcher covers until the files change. Selected previews and trim strips get priority over tile requests. This is a replay build. The recording shortcut toggles replay. Continuous manual recording and remote support services are unavailable. Automatic game detection watches the enabled executable paths. Foreground changes trigger a check immediately. A four-second fallback catches games opened in the background, with one-second checks if Windows could not install the foreground hook. When synxclip starts checks for that game at startup. When a game opens can wait for it.

## Replay behavior

Saved automatic game paths start while launcher discovery runs in the background. Pausing replay or disabling a game still takes priority. If an audio input disconnects, synxclip retries it while video keeps buffering. Missing inputs contribute silence. The live strip pauses on stalled previews.

The replay duration is a maximum. Buffer warm-up, memory limits and available keyframes can shorten a clip. A second save during a write snapshots the buffer at that keypress. Up to two snapshots share the compressed packets with the replay buffer. Further requests show a busy message until a slot opens.

## Automatic updates

Starting with v0.1.6, **Settings > App > Automatic updates** is on by default. The first check runs 15 seconds after launch, including tray startup. Further checks run every six hours, with a retry after one hour on failure. Rate-limited checks respect GitHub retry timing and add a short random delay. **Check now** checks and installs even with the switch off. The status below the switch shows the result.

Starting with v0.1.8, synxclip checks public releases over HTTPS using WinHTTP. No GitHub account, token or CLI is needed. If GitHub is unreachable or rate limited, recording continues and automatic checks retry later. The older v0.1.6 and v0.1.7 updaters require a working GitHub CLI sign-in to fetch this release. If you do not have that, [download the latest EXE](https://github.com/synx7/synxclip-recorder/releases/latest/download/synxclip.exe) once. Save your replay before you quit and replace the old copy.

The updater checks the [latest stable release](https://docs.github.com/en/rest/releases/releases#get-the-latest-release) in GitHub repository 1515679954. The tag and Windows file version must match. Downloads must match the [asset size and SHA-256 digest](https://docs.github.com/en/rest/releases/assets#get-a-release-asset) from GitHub and the synxclip product name. Starting with v0.1.9, the updater also requires a detached RSA-3072 PKCS#1 v1.5 signature over the SHA-256 digest of the final executable. It verifies the signature using Windows CNG and the public key embedded in the installed app. A missing or invalid signature stops the update. The first upgrade from v0.1.8 still uses that version's existing GitHub digest and version checks.

To publish a compatible build, build with `cargo build --release --locked` and run `./scripts/sign-release.ps1 -Thumbprint <certificate-thumbprint> -OutDir target/signed` in PowerShell with the matching Windows signing key. Publish `synxclip-Setup.exe`, `synxclip.exe`, `synxclip.exe.sig` and `synxclip.exe.sha256` together under the matching version tag. The private key stays in the signing account. Plan any public key change through an update signed by the current key. Losing access to it would require users to reinstall manually.

A verified update replaces the EXE on disk. The current replay continues until you quit. Save any wanted footage before quitting, then reopen the app or let it start at the next sign-in. Closing the window to the tray leaves the current version running. When started from the default per-user installation or Desktop, the updater also refreshes the other copy if both files were identical. A portable launch updates just that copy. The previous executable is kept in `%LOCALAPPDATA%\synxclip\updates\previous.exe.bak` or beside the EXE if Windows cannot move the backup.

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

The optional GitHub upgrade test uses public HTTPS and runs only when SYNXCLIP_TEST_OLD_EXE points to a trusted older local synxclip build. It starts a disposable copy in lifecycle test mode and verifies the download, replacement, second copy and backup. The ignored media tests require a hardware encoder, ffprobe and FFmpeg. They cover preview activation and suspension, both trim modes, decoded video and audio, and failed exports. The background save test posts a save message to the test process's own Windows queue twice with the UI closed and decodes both files. It uses generated frames and synthetic sound. The lifecycle check cycles open and closed windows twice with the recorder disabled. The sample writer refuses to overwrite an existing file.

## Verification scope

The local RTX 3070 accepted a D3D11 to NV12 hardware path through Media Foundation. No direct NVENC SDK backend is included. The speed control is optional because the tested values do not demonstrate a gameplay advantage. Tests covered synthetic audio and video, window capture of an owned test pattern, hide and restore, resize, keyframes, replay trimming and MP4 decoding. Live preview and a video-only 1080p replay were also checked in the Fortnite lobby. No Fortnite frame-time comparison, primary-display recording or live microphone test was run.

Games, live and empty Moments, and all seven Settings sections were measured against the installed Clip at 1280 × 800. The other visual references were the [Clip product page](https://yusatweaks.com/clip) and its [capture](https://yusatweaks.com/clip/capture.webp), [library](https://yusatweaks.com/clip/moments.webp), [games](https://yusatweaks.com/clip/games.webp) and [trim](https://yusatweaks.com/clip/trimmer.webp) views. The Capture diagram uses the plain gray game area shown by the installed version while there is no active game preview. The trimmer follows the published images with additional playback and backup controls. The Archivo font subsets came from the local executable. The synxclip title bar, tray and Windows icons use the supplied chrome S. The original transparent PNG and optional asset compiler are under assets/brand. All compiled assets are included. See assets for the Archivo and Rune licenses. Local Cargo builds are unsigned by default. No publishing or distribution rights are assumed.
