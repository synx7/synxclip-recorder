# Replay buffer benchmark

[All six measurements (CSV)](replay-runs.csv) | [Back to synxclip](../README.md)

![Working set and CPU time per second for the two recorders](replay-buffer.svg)

We wanted to know how much memory and processor time each recorder used while waiting for a save. Each process buffered a moving 1920 x 1080 test window for 36 seconds before sampling began. The save happened **after** measurement.

## Results by run

| Run | Recorder | Working set (MiB) | CPU (ms/s) | Saved fps | Duration (s) |
| ---: | --- | ---: | ---: | ---: | ---: |
| 1 | OBS | 278.6 | 75.7 | 60.0 | 28.65 |
| 2 | synxclip | 116.2 | 21.1 | 55.9 | 29.15 |
| 3 | synxclip | 115.5 | 49.2 | 55.3 | 29.05 |
| 4 | OBS | 276.2 | 68.0 | 60.0 | 28.78 |
| 5 | OBS | 278.0 | 79.7 | 60.0 | 28.89 |
| 6 | synxclip | 116.1 | 12.5 | 56.7 | 29.04 |

The working sets varied by less than 3 MiB within each app. CPU time varied more, especially for synxclip. Its 12.5 to 49.2 ms/s range makes the median CPU saving a less stable estimate than the memory difference. All six clips decoded successfully and showed motion between samples taken one second apart.

## How to read the numbers

- **Working set** is physical memory resident in the recorder process, including shared pages. A difference in working set does not equal the amount of RAM available to a game.
- **CPU time** is the change in user plus kernel processor time divided by elapsed wall time. One fully occupied logical processor consumes 1,000 ms/s. A change from 80 to 20 ms/s would save 60 ms of processor time per second.
- **Saved frame rate** is the video stream average reported by ffprobe. A constant-rate file can contain repeats. This number does not count distinct images or measure game FPS.
- **Private memory** in the CSV is private committed memory. It can include pages outside physical RAM. It should not be added to the working set.

The charts use the median of three run averages per app. Each percentage is 100 times the difference between OBS and synxclip divided by the OBS median, using unrounded values. Each bar starts at zero. Lower is better for resource costs, provided the output meets your needs.

## Test configuration

| Setting | synxclip | OBS Studio Replay Buffer |
| --- | --- | --- |
| Version | [v0.1.10](https://github.com/synx7/synxclip-recorder/tree/v0.1.10), isolated release build | 33.0.1 x64, portable profile |
| Source | Game only, test window selected | One Window Capture source using WGC |
| Interface | Started in tray | Started in tray, preview disabled |
| Replay | 30 seconds | 30 seconds, 512 MB limit |
| Video | Hardware H.264 via Media Foundation | NVENC H.264, P1, ultra-low latency, single pass |
| Rate control | 12 Mbps target, requests 18 Mbps peak VBR, driver-default speed | 12 Mbps VBR, 18 Mbps peak, 2 s keyframes, B-frames, look-ahead and adaptive quantization off |
| Output | MP4, video only | MKV, silent AAC track at 160 kbps |
| Audio inputs | None | None |

The PC ran Windows build 26300 on an Intel Core i9-14900KS with 24 logical processors available and a GeForce RTX 3070. The video workload came from FFplay with the Direct3D 11 renderer. The same test window ran continuously through the sequence, positioned with one pixel on screen. Its animation was at different phases during each run. Both recorders used Windows Graphics Capture. The test excluded the CPU and memory of FFplay, helper processes, the desktop compositor and GPU drivers outside the recorder processes.

## Repeat the test

1. Use a separate profile with no audio devices, one window source and the settings above. Run only one active capture at a time. The synxclip measurement build used a separate instance name, skipped startup registration and the secondary game scan, and wrote a status marker when buffering began. The recorder and encoder logic were unchanged. The installed recorder remained idle. Other desktop activity, including builds, continued during parts of the test.
2. Start the pattern below in PowerShell. Select its window in each recorder. Keep the window unminimized and verify motion in each output. A fully offscreen window or another renderer can produce black frames. Initial setup checks with cropped or black video were excluded before the six-run series.

```powershell
$env:SDL_RENDER_DRIVER = 'direct3d11'
ffplay -an -noborder -window_title SynxMotion -x 1920 -y 1080 -f lavfi 'testsrc2=size=1920x1080:rate=60,rotate=0.25*t:fillcolor=darkblue'
```

3. Start fresh recorder processes in the order OBS, synxclip, synxclip, OBS, OBS, synxclip. Wait 36 seconds after each launch, check that buffering is active, then sample the main process once per second for 20 seconds. Average the working set and private bytes separately. Compute CPU time from the two endpoints. The measurements used Python psutil on Windows.
4. Trigger Save Replay after each interval. Inspect the video stream and verify that the pattern moves. Compare the median of each group of three run averages. Keep the actual output rates alongside the cost comparison.

```powershell
ffprobe -v error -show_entries stream=codec_name,width,height,avg_frame_rate:format=duration,size -of json <saved-file>
```

## Limitations

This is one synthetic workload on one PC. The two apps used different encoder controls, containers and audio tracks. The saved frame rates also differed, so the results do not establish equal work per frame or equivalent visual quality. They do not measure save latency, GPU load, frame times in a game or the effect of using OBS Game Capture instead of Window Capture. For a gameplay comparison, measure the same in-game replay with each recorder and without capture, including 1% lows and frame-time spikes.
