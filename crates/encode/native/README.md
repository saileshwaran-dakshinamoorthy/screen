# Native software encoder

`build.ps1 -Source PATH` accepts an FFmpeg GPL shared SDK with matching headers, libx264, avcodec 63 and avutil 61. It builds a small /MT C ABI wrapper and copies the shared runtime beside the release executables. The Rust loader verifies ABI and library majors before use. This fallback uses 720p30 NV12, one thread, ultrafast/zerolatency, zero B-frames, CBR with a one-frame VBV, intra-refresh and on-demand IDR.

Development SDK verified on 12 December 2026:

- Build: FFmpeg n9.1-34-g0cad0744d7-20261212.
- Asset: https://github.com/FFmpeg-Builds/FFmpeg-Builds/releases/download/latest/ffmpeg-n9.1-latest-win64-gpl-shared-9.1.zip
- SHA-256: `ce3de37050debaaa819550f2bea4d7c695e2a8fc6ec12eb3b114580e8ad1308d`.
- Build scripts, dependency source definitions and patches: https://github.com/FFmpeg-Builds/FFmpeg-Builds
- FFmpeg source: https://git.ffmpeg.org/ffmpeg.git (revision 0cad0744d7).
- x264 source: https://code.videolan.org/videolan/x264

The `latest` URL is mutable. Verify the exact hash above before using this development archive; do not substitute an unverified future download. This is a development dependency record, not a complete corresponding-source archive. Before distributing the GPL-linked application, establish compatible application licensing and provide the exact corresponding source, dependency revisions, patches and build instructions required by the chosen licenses. Bundling the GPL text or linking to upstream alone does not complete those obligations. The current installer remains an unsigned development artifact.

`software-encode-check` verifies one immediate packet per input frame, forced IDR NAL units and runtime bitrate changes. `remote-viewer --self-test --software` exercises local GPU capture/readback, software encoding and D3D11 hardware decode/presentation without opening a remote-control session.
