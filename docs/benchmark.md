# Replay buffer benchmark

[All six measurements (CSV)](replay-runs.csv) | [Back to synxclip](../README.md)

![Working set and CPU time per second for the two recorders](replay-buffer.svg)

Both recorders saved **60 FPS** in all three runs. In this 1080p window capture test, synxclip v0.1.12 used less CPU time and **56% less RAM** by median working set. Both apps started in the tray. Opening Moments can substantially increase memory use, even after the window closes. These are recorder measurements on one PC. We did not measure in-game FPS.

## Results by run

| Run | Recorder | Working set (MiB) | CPU (ms/s) | Saved FPS | Frames | Likely repeats | File length (s) |
| ---: | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | synxclip | 121.9 | 27.3 | 60.0 | 1686 | 0 | 28.100 |
| 2 | synxclip | 122.1 | 7.0 | 60.0 | 1728 | 0 | 28.800 |
| 3 | synxclip | 121.8 | 33.6 | 60.0 | 1728 | 0 | 28.800 |
| 4 | OBS Replay Buffer | 277.4 | 71.1 | 60.0 | 1731 | 42 | 28.885 |
| 5 | OBS Replay Buffer | 278.8 | 65.6 | 60.0 | 1725 | 43 | 28.757 |
| 6 | OBS Replay Buffer | 278.8 | 89.8 | 60.0 | 1731 | 48 | 28.885 |

CPU time varied from 7.0 to 33.6 ms/s for synxclip and 65.6 to 89.8 ms/s for OBS. The process CPU time counter advanced in 15.625 ms steps on this PC. Given that resolution and the variation between runs, the data support the direction of the difference but a precise percentage would be misleading. Memory varied by less than 2 MiB per app. We sampled while buffering, before saving. Both apps trim to keyframes, and the OBS file duration includes silent audio.

### What changed since the [55.9 FPS test](https://github.com/synx7/synxclip-recorder/blob/9361c6f/docs/benchmark.md)?

The old recorder sometimes found an empty capture queue on one tick and discarded an extra frame on the next. The new recorder allows early arrivals, keeps a second timely frame for the next tick and schedules output against a fixed clock. It can reuse a frame to cover short gaps. Long stalls, idle windows and encoder limits can still reduce the rate.

All six clips decoded successfully. Every synxclip video sample lasted exactly 1,500 ticks at 90,000 ticks per second. OBS video timestamps advanced by 16 or 17 milliseconds on a millisecond clock. We also checked motion separately from timestamps.

### Separate checks on the signed EXE

After the six runs we tested the final signed app with the same pattern. One 16.27-second clip averaged 17.7 FPS when the target window was hidden twice. The recorder holds the last image at low frequency while hidden. With the window visible throughout, a 20.75-second clip had 1,245 evenly timed frames at 60 FPS and one likely repeat. These short checks did not use the benchmark warm-up or sampling period and are excluded from the medians.

## How to read the numbers

- **Working set** is physical memory resident in the recorder process, including shared pages. A difference in working set does not equal the amount of RAM available to a game.
- **CPU time** is the change in user plus kernel processor time divided by elapsed wall time. One fully occupied logical processor consumes 1,000 ms/s. A change from 80 to 20 ms/s would save 60 ms of processor time per second.
- **Saved frame rate** is the video stream average reported by ffprobe. A constant-rate file can contain repeats. This number does not count distinct images or measure game FPS.
- **Private memory** in the CSV is private committed memory. It can include pages outside physical RAM. It should not be added to the working set.

The charts use the median of three run averages per app. Each percentage is 100 times the difference between OBS and synxclip divided by the OBS median, using unrounded values. Each bar starts at zero. Lower is better for resource costs, provided the output meets your needs.

## Test configuration

| Setting | synxclip | OBS Studio Replay Buffer |
| --- | --- | --- |
| Version | [v0.1.12](https://github.com/synx7/synxclip-recorder/tree/v0.1.12), isolated release build | 33.0.1 x64, portable profile |
| Source | Game only, test window selected | One Window Capture source using WGC |
| Interface | Started in tray | Started in tray, preview disabled |
| Replay | 30 seconds | 30 seconds, 512 MB limit |
| Video | Hardware H.264 via Media Foundation | NVENC H.264, P1, ultra-low latency, single pass |
| Rate control | 12 Mbps target, requests 18 Mbps peak VBR, driver-default speed | 12 Mbps VBR, 18 Mbps peak, 2 s keyframes, B-frames, look-ahead and adaptive quantization off |
| Output | MP4, video only | MKV, silent AAC track at 160 kbps |
| Audio inputs | None | None |

The PC ran Windows build 26300 on an Intel Core i9-14900KS with 24 logical processors available and a GeForce RTX 3070. The video workload came from FFplay with the Direct3D 11 renderer. FFplay ran continuously for each three-run group with one pixel of window width on screen. We restarted the pattern between groups. The animation phase varied. Both recorders used Windows Graphics Capture. The test excluded the CPU and memory of FFplay, helper processes, the desktop compositor and GPU drivers outside the recorder processes.

## Repeat the test

1. Use a separate profile with no audio devices, one window source and the settings above. Run only one active capture at a time. The synxclip measurement build used the v0.1.12 capture code, a separate instance name and a modified test harness. It skipped startup registration and the secondary game scan, wrote the hotkey thread ID and marked the start of buffering. We measured before the ordinary-key UI changes, using a key combination. The native video code matches the release.
2. Start the pattern below in PowerShell. Select its window in each recorder. Keep the window unminimized and verify motion in each output. A fully offscreen window or another renderer can produce black frames. The moving pattern must fill the frame.

```powershell
$env:SDL_RENDER_DRIVER = 'direct3d11'
ffplay -an -noborder -window_title SynxMotion -x 1920 -y 1080 -f lavfi 'testsrc2=size=1920x1080:rate=60,rotate=0.25*t:fillcolor=darkblue'
```

3. Start fresh recorder processes in the order shown above. Wait 36 seconds from buffering start for synxclip or process launch for OBS. Verify buffering is active, then sample the main process once per second for 20 seconds. Average the working set and private bytes separately. Compute CPU time from the two endpoints. The measurements used Python psutil on Windows.
4. Trigger Save Replay after each interval. Set $file to the saved video path. Inspect the video stream and verify that the pattern moves. Compare the median of each group of three run averages. Keep the actual output rates alongside the cost comparison.

```powershell
ffprobe -v error -show_entries stream=codec_name,width,height,avg_frame_rate:format=duration,size -of json $file
```

5. Check packet timestamps with ffprobe and compare decoded frames with FFmpeg. Use the same filter for both files.

~~~powershell
ffprobe -v error -select_streams v -show_entries packet=pts,duration -of csv=p=0 $file
ffmpeg -v error -xerror -i $file -vf 'scale=320:180:flags=area,signalstats,metadata=print:key=lavfi.signalstats.YDIF:file=-' -an -f null -
~~~

Skip the first YDIF value because it has no preceding frame. Count a likely repeat when the mean absolute luma change is below 0.1 on an 8-bit scale. This is a heuristic for this continuously moving pattern. Compression can mask repeats and low motion can look like a repeat. These counts cannot establish how many distinct frames a game produced.

## Limitations

This is one synthetic workload on one PC. The two apps used different encoder controls, containers and audio tracks. Runs were grouped by app, so background load or temperature changes could favor either app. Equal saved FPS does not establish equivalent visual quality. The tests did not measure save latency, GPU load, frame times in a game or the effect of using OBS Game Capture instead of Window Capture. For a gameplay comparison, measure the same in-game replay with each recorder and without capture, including 1% lows and frame-time spikes.
