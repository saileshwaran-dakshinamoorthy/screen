# Pipeline measurements

Measured on 12 December 2026 using Intel UHD Graphics / Intel Quick Sync H.264 MFT, a 1920×1080 desktop and eight logical CPUs. Each mode ran for 30 seconds. These are local capture/scale/encode measurements, without network, decoder, UI or audio costs. The desktop workload contained repeated frames; fresh-frame results are listed separately.

| Mode | Encoded / planned | Dropped | Throughput | Pipeline avg / p95 / p99 | Fresh-frame pipeline avg | CPU, entire machine | Peak sampled working set |
|---|---:|---:|---:|---|---:|---:|---:|
| 1080p60 | 1484 / 1800 | 316 | 49.43 fps | 17.281 / 35.719 / 74.053 ms | 22.470 ms | 1.87% | 111.49 MiB |
| 720p60 | 1698 / 1800 | 102 | 56.60 fps | 11.985 / 22.073 / 44.336 ms | 15.406 ms | 1.61% | 120.14 MiB |
| 720p30 fallback | 858 / 900 | 42 | 28.56 fps | 20.787 / 42.890 / 82.465 ms | 22.259 ms | 1.55% | 119.34 MiB |

| Mode | Capture avg / p95 / p99 | GPU scale + fence avg / p95 / p99 | Encode avg / p95 / p99 |
|---|---|---|---|
| 1080p60 | 0.250 / 0.737 / 2.240 ms | 5.815 / 19.408 / 62.159 ms | 14.613 / 28.227 / 50.082 ms |
| 720p60 | 0.197 / 0.432 / 1.624 ms | 4.192 / 11.238 / 34.401 ms | 10.112 / 17.751 / 28.216 ms |
| 720p30 | 0.588 / 2.342 / 6.295 ms | 6.840 / 18.713 / 52.117 ms | 14.536 / 28.383 / 48.939 ms |

The 60 fps modes exceeded the benchmark's 5% dropped-slot budget. The requested sub-10 ms pipeline, steady 60 fps and approximately 100 MB memory targets have not been met on this machine. The 720p30 fallback stayed within the 5% drop budget. CPU was below the target for this benchmark only. Further GPU synchronization, encoder scheduling and surface reuse work is required before making product performance claims.

The driver accepted CBR, low-latency attributes, zero B-frames, a one-frame VBV buffer, speed preset and one-second GOP. It rejected gradual intra-refresh. The installed FFmpeg does not include libx264, so the software fallback could not be exercised.

The encrypted UDP video loopback delivered 40/40 frames with 45 protected datagrams dropped. One run measured baseline p50/p95 of 5.53/7.97 ms and impaired p50/p95 of 22.77/35.63 ms with 12 ms injected one-way delay plus jitter. These measurements include this test's pacing and scheduling; they do not establish complete remote-desktop latency.

The local capture/encode/decode/presentation diagnostic completed 156 frames in its five-second check. The synthetic AEC3 fixture measured 16.79 dB echo reduction. WASAPI device validation captured 202 microphone, 201 speaker-reference and 199 process-excluded-system 10 ms blocks in two seconds. Real two-computer acoustic echo cancellation still needs validation.

The separate host and viewer executables also completed a manually approved 30-second loopback session, with 1,098 frames presented, successful process exits and empty error logs. That run used encrypted UDP video/control, disabled audio, and did not inject remote input. It verifies the application connection path on one PC; it does not establish internet traversal, two-computer behavior, 60 fps, acoustic echo performance or end-to-end latency.

## Callback and surface-pool rerun

After switching asynchronous MF events to callbacks and reusing GPU surfaces with tracked input-sample lifetimes, a second 30-second run per mode produced the following results. Raw output: `target/pipeline-benchmark-events.txt`. The desktop workload differed, so these runs do not isolate the effect of each change.

| Mode | Encoded / planned | Dropped | Throughput | Pipeline avg / p95 / p99 | Fresh-frame avg / p95 / p99 | CPU | Peak working set |
|---|---:|---:|---:|---|---|---:|---:|
| 1080p60 | 1788 / 1800 | 12 | 59.60 fps | 11.724 / 18.007 / 22.593 ms | 15.715 / 22.741 / 40.795 ms | 1.02% | 108.36 MiB |
| 720p60 | 1683 / 1800 | 117 | 56.08 fps | 9.775 / 23.562 / 51.944 ms | 12.375 / 23.700 / 27.023 ms | 1.09% | 112.10 MiB |

| Mode | Capture avg / p95 / p99 | GPU scale avg / p95 / p99 | Encode avg / p95 / p99 |
|---|---|---|---|
| 1080p60 | 0.063 / 0.126 / 0.222 ms | 3.054 / 4.411 / 5.606 ms | 11.380 / 17.704 / 20.636 ms |
| 720p60 | 0.130 / 0.287 / 0.852 ms | 3.560 / 6.834 / 8.178 ms | 9.396 / 22.754 / 51.890 ms |

The 1080p run passed the 5% drop budget; 720p did not. Neither run met the fresh-frame latency and memory targets. Most frames were repeated desktop frames (1627 at 1080p and 1569 at 720p).

A separate native libx264 diagnostic produced 120 immediate packets, verified requested IDR frames, and changed bitrate from 2.5 Mbps to 1 Mbps (625000 to 256250 bytes per 60-frame interval). Average synthetic frame generation plus encoding was 3.044 ms. This excludes GPU readback and is not a live capture performance claim.

The native software capture benchmark subsequently completed 899/900 frames at 720p30 (29.97 fps), with one dropped slot, 1.67% CPU across eight logical CPUs, and 73.00 MiB peak sampled working set. Capture-through-encode avg/p95/p99: 8.492/15.007/31.847 ms. Encode: 8.411/14.703/31.765 ms. Only six frames were fresh; their pipeline avg/p95/p99 was 14.450/17.028/17.028 ms. The mostly static workload does not establish moving-desktop performance or a sub-10 ms fresh-frame pipeline. The local software capture/decode/presentation diagnostic rendered 163 frames in five seconds.
