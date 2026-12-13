# Guide Bot

Guide Bot contains a Rust Windows desktop workspace and a React / Node.js / MongoDB business portal. This is a development build; the complete production product is still in progress.

## Run a business session

Start the React / Node / MongoDB workspace using [WEB.md](WEB.md), onboard a business, and create its Viewer accounts. Build the Windows applications with Visual Studio C++ tools and Rust installed:

```powershell
cargo build --release -p remote-host -p remote-viewer
```

Build `guide_aec.dll` with `crates/audio/native/build.ps1` before using voice. Keep the DLL beside both applications. The MSI build script builds the applications, static native runtimes, audio DLL and notices together.

After installing the MSI, use **Open Guide Bot Viewer** or **Open Guide Bot Host** in the portal. The browser asks permission to open the installed app. Native sign-in requires your account password; activation links never contain passwords or media keys. You can also launch explicitly:

```powershell
.\target\release\remote-viewer.exe --business https://guide.example.com
.\target\release\remote-host.exe --business https://guide.example.com
```

Replace the example origin with your deployed portal origin. For same-PC development, use `http://127.0.0.1:5173` while Vite and the API are running. Other HTTP origins are refused.

The Viewer displays its permanent `VW-XXXXXXXX` ID and waits up to three minutes. A same-business host operator enters that ID in the Host sign-in window and explicitly approves screen/audio sharing, then chooses control or view-only permission. Sessions expire after 30 minutes or license expiry. The backend enforces account, device and simultaneous-session quotas. Device removal, account disablement and revocation close desktop sessions through a background entitlement check; the desktop fails closed if verification is stale for five seconds.

Candidate exchange, Noise keys and direct/STUN/TURN selection are automatic in business mode. Configure the backend's `STUN_SERVER`, `TURN_SERVER`, `TURN_SHARED_SECRET` and `TURN_REALM` for internet traversal. Relay credentials are temporary; the relay's shared secret stays on the server. `--local IP` selects a local interface explicitly if automatic route selection is unsuitable. See [AWS deployment](deploy/aws/README.md) for the web and coturn templates.

The default video mode is 720p60; add `--1080p` to request 1080p60. Closing, hiding or minimizing the host indicator ends sharing. Chat, accepted file offers with progress/resume, opt-in clipboard sync, voice/system playback levels and microphone mute are in the native session panels. The Viewer starts with microphone transmission muted. System audio remains disabled when process-excluded loopback is unavailable; the panels report that state. Add `--no-audio` to either app for video-only use.

Press F12 while the viewer video has focus to toggle timing details. Protected-content notices remain visible. Set `RUST_LOG=remote_host=trace,remote_viewer=trace` for per-frame stage logs. Keys and chat/file contents are excluded from those logs.

## Development diagnostics

Direct key-based pairing and environment-based disposable test credentials are excluded from production builds. Build both apps with the explicit development feature before running these diagnostics:

```powershell
cargo build --release -p remote-host -p remote-viewer --features remote-host/development-pairing,remote-viewer/development-pairing
.\scripts\test-local-pair.ps1
# Or test Node/MongoDB sign-in and pairing with disposable accounts:
.\scripts\test-business-pair.ps1
```

Both scripts disable audio on the same PC and require manual host approval. The business script starts a temporary MongoDB replica set and API, then removes its disposable credentials. The latest business-media test did not receive approval before expiry; its complete connection path remains unverified. The user subsequently chose to skip the interactive retry.

For manual direct development pairing, use `remote-host --serve 0.0.0.0:9800 --seconds 300` and `remote-viewer --connect HOST_IP:9800 --seconds 300`, then enter the host's private one-time key. Permit the host UDP port in Windows Firewall if needed.

## Verify

```powershell
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo run --release -p remote-encode --bin capture-encode-bench -- --seconds 30
.\target\release\remote-viewer.exe --self-test
.\target\release\audio-check.exe
.\target\release\audio-check.exe --devices
npm test
npm run build
npm run test:integration --workspace apps/api
```

The viewer diagnostic locally exercises capture, encode, hardware decode and flip-model presentation. `audio-check` uses a synthetic echo fixture; `--devices` briefly opens the actual capture/render endpoints. Neither diagnostic establishes that a complete two-computer session works.

See [WEB.md](WEB.md) for the portal and [deploy/aws/README.md](deploy/aws/README.md) for AWS deployment preparation. Build the development MSI with `installer/build.ps1`.

## Remaining production work

- Verify the implemented business desktop connection and browser activation flow end to end after host approval; verify STUN/TURN across real networks.
- Implement and validate a restricted service broker for UAC and lock-screen capture/input. The existing service supervises an unprivileged interactive helper.
- Validate the implemented live hardware/software fallback and requested CPU, RAM, latency and 60 fps targets on supported machines.
- Verify real host/viewer audio, acoustic echo cancellation, remote input, protected-content handling, clipboard, file transfer, disconnect cleanup, and approval behavior across two Windows computers.
- Supply a publisher certificate and HTTPS update feed, configure the implemented scheduler, and perform signed installer/update testing. The current MSI is unsigned.

Protected content is never bypassed. Desktop Duplication protected-content flags propagate to the viewer message. Arbitrary black pixels alone cannot reliably establish that a region is protected.

See [PERFORMANCE.md](PERFORMANCE.md) for the latest measured results and unmet performance targets.

The manually approved local host/viewer loopback test passed with 1,098 presented frames and clean exits. Audio and input injection were disabled or unexercised in that run.

The live host now tries 1080p60 (when requested), 720p60, 720p30 hardware encoding, then native libx264 at 720p30. It steps down after encoder failure or more than 5% processing-budget overruns across 120 frames. The viewer accepts resolution changes at keyframes. `--software` forces the installed software runtime for diagnostics.

Build the native software runtime with `crates/encode/native/build.ps1 -Source VERIFIED_FFMPEG_GPL_SHARED_SDK`, then run `target/release/software-encode-check.exe`, `remote-viewer.exe --self-test --software`, or `capture-encode-bench.exe --software --seconds 30`. The installer bundles that runtime. The GPL codec dependency requires a distribution licensing and corresponding-source review before publishing; see `crates/encode/native/README.md`.
