use crate::H264Config;
use remote_capture::{Desktop, Nv12Frame, Readback};
use std::{
    error::Error,
    ffi::OsString,
    io::{self, BufRead, BufReader, Write},
    os::windows::process::CommandExt,
    process::{Child, Command, Stdio},
    sync::mpsc::{self, Receiver, SyncSender},
    thread::{self, JoinHandle},
    time::Duration,
};
use windows::Win32::System::Threading::CREATE_NO_WINDOW;

type Result<T> = std::result::Result<T, Box<dyn Error>>;

/// Persistent libx264 subprocess for benchmarking. The framecrc muxer
/// acknowledges each encoded packet and reports its byte count.
pub struct SoftwareBenchmark<'a> {
    child: Child,
    readback: Readback<'a>,
    buffer: Option<Vec<u8>>,
    inputs: Option<SyncSender<Vec<u8>>>,
    returned: Receiver<io::Result<Vec<u8>>>,
    packets: Receiver<io::Result<usize>>,
    workers: Vec<JoinHandle<()>>,
}

impl<'a> SoftwareBenchmark<'a> {
    pub fn probe() -> Result<()> {
        let result = ffmpeg()
            .args(["-hide_banner", "-h", "encoder=libx264"])
            .output()?;
        if result.status.success()
            && String::from_utf8_lossy(&result.stdout).contains("Encoder libx264 ")
        {
            Ok(())
        } else {
            Err("FFmpeg does not provide libx264 (set REMOTE_DESKTOP_FFMPEG to a libx264-enabled build)".into())
        }
    }

    pub fn open(desktop: &'a Desktop, config: H264Config) -> Result<Self> {
        let readback = Readback::open(desktop, config.mode)?;
        let (width, height) = config.mode.dimensions();
        let fps = config.mode.fps().to_string();
        let bitrate = config.bitrate.to_string();
        let vbv = (config.bitrate / config.mode.fps()).to_string();
        let dimensions = format!("{width}x{height}");
        let mut options =
            String::from("nal-hrd=cbr:scenecut=0:intra-refresh=1:sync-lookahead=0:rc-lookahead=0");
        if let Some(bits) = config.slice_bits {
            options.push_str(&format!(":slice-max-size={}", (bits / 8).max(1)));
        }
        let mut child = ffmpeg()
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-nostdin",
                "-f",
                "rawvideo",
                "-pixel_format",
                "nv12",
                "-video_size",
                &dimensions,
                "-framerate",
                &fps,
                "-probesize",
                "32",
                "-analyzeduration",
                "0",
                "-i",
                "pipe:0",
                "-an",
                "-c:v",
                "libx264",
                "-preset",
                "ultrafast",
                "-tune",
                "zerolatency",
                "-pix_fmt",
                "nv12",
                "-profile:v",
                "baseline",
                "-bf",
                "0",
                "-g",
                &fps,
                "-b:v",
                &bitrate,
                "-minrate",
                &bitrate,
                "-maxrate",
                &bitrate,
                "-bufsize",
                &vbv,
                "-x264-params",
                &options,
                "-flush_packets",
                "1",
                "-f",
                "framecrc",
                "pipe:1",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        let mut stdin = child.stdin.take().expect("piped stdin");
        let stdout = child.stdout.take().expect("piped stdout");
        let (inputs, input_rx) = mpsc::sync_channel::<Vec<u8>>(1);
        let (returned_tx, returned) = mpsc::channel();
        let (packet_tx, packets) = mpsc::channel();
        let writer = thread::spawn(move || {
            while let Ok(frame) = input_rx.recv() {
                let result = stdin.write_all(&frame).map(|()| frame);
                let failed = result.is_err();
                if returned_tx.send(result).is_err() || failed {
                    break;
                }
            }
        });
        let reader = thread::spawn(move || {
            let mut stdout = BufReader::new(stdout);
            let mut line = String::new();
            loop {
                line.clear();
                match stdout.read_line(&mut line) {
                    Ok(0) => break,
                    Ok(_) if line.starts_with('#') => continue,
                    Ok(_) => {
                        let length = line
                            .split(',')
                            .nth(4)
                            .and_then(|field| field.trim().parse::<usize>().ok());
                        let result = length.filter(|&size| size != 0).ok_or_else(|| {
                            io::Error::new(io::ErrorKind::InvalidData, "invalid framecrc packet")
                        });
                        let failed = result.is_err();
                        if packet_tx.send(result).is_err() || failed {
                            break;
                        }
                    }
                    Err(error) => {
                        let _ = packet_tx.send(Err(error));
                        break;
                    }
                }
            }
        });
        Ok(Self {
            child,
            readback,
            buffer: Some(vec![0; (width * height * 3 / 2) as usize]),
            inputs: Some(inputs),
            returned,
            packets,
            workers: vec![writer, reader],
        })
    }

    pub fn encode(&mut self, frame: &Nv12Frame) -> Result<usize> {
        let mut input = self.buffer.take().ok_or("previous libx264 frame failed")?;
        self.readback.read_into(frame, &mut input)?;
        self.inputs.as_ref().expect("input sender").send(input)?;
        let timeout = Duration::from_secs(2);
        let packet = self.packets.recv_timeout(timeout)??;
        self.buffer = Some(self.returned.recv_timeout(timeout)??);
        Ok(packet)
    }

    pub fn process(&self) -> &Child {
        &self.child
    }
}

impl Drop for SoftwareBenchmark<'_> {
    fn drop(&mut self) {
        self.inputs.take();
        let _ = self.child.kill();
        let _ = self.child.wait();
        for worker in self.workers.drain(..) {
            let _ = worker.join();
        }
    }
}

fn ffmpeg() -> Command {
    let program =
        std::env::var_os("REMOTE_DESKTOP_FFMPEG").unwrap_or_else(|| OsString::from("ffmpeg"));
    let mut command = Command::new(program);
    command.creation_flags(CREATE_NO_WINDOW.0);
    command
}
