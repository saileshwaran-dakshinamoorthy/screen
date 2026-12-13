use remote_capture::{Desktop, Nv12Frame, Scaler, VideoMode};
use remote_encode::{H264Config, HardwareEncoder, MediaFoundation, SoftwareEncoder};
use std::{
    error::Error,
    os::windows::io::AsRawHandle,
    process::Child,
    time::{Duration, Instant},
};
use windows::Win32::{
    Foundation::{FILETIME, HANDLE},
    Media::MediaFoundation::MFSampleExtension_CleanPoint,
    System::{
        ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS},
        Threading::{GetCurrentProcess, GetProcessTimes},
    },
};

type Result<T> = std::result::Result<T, Box<dyn Error>>;
const HARDWARE_LADDER: [VideoMode; 3] = [VideoMode::FullHd60, VideoMode::Hd60, VideoMode::Hd30];
const SOFTWARE_MODE: VideoMode = VideoMode::Hd30;
const MAX_DROP_PERCENT: u64 = 5;

struct Args {
    probe: bool,
    auto: bool,
    software: bool,
    output: u32,
    seconds: u64,
    slice_bits: Option<u32>,
}

impl Args {
    fn parse() -> Result<Option<Self>> {
        let mut options = Self {
            probe: false,
            auto: false,
            software: false,
            output: 0,
            seconds: 30,
            slice_bits: None,
        };
        let mut args = std::env::args().skip(1);
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "--probe" => options.probe = true,
                "--auto" => options.auto = true,
                "--software" => options.software = true,
                "--output" => {
                    options.output = args.next().ok_or("missing output index")?.parse()?
                }
                "--seconds" => options.seconds = args.next().ok_or("missing duration")?.parse()?,
                "--slice-bits" => {
                    options.slice_bits = Some(args.next().ok_or("missing slice size")?.parse()?)
                }
                "--help" | "-h" => {
                    println!("capture-encode-bench [--probe | --auto] [--software] [--output INDEX] [--seconds 1..600] [--slice-bits BITS]");
                    println!("Default: benchmark 1080p60 and 720p60 for 30 seconds each. --auto stops at the first mode within the drop budget.");
                    return Ok(None);
                }
                _ => return Err(format!("unknown option {arg}").into()),
            }
        }
        if options.probe && options.auto {
            return Err("--probe and --auto are mutually exclusive".into());
        }
        if !(1..=600).contains(&options.seconds) || options.slice_bits == Some(0) {
            return Err("duration must be 1–600 seconds and slice size must be nonzero".into());
        }
        Ok(Some(options))
    }

    fn config(&self, mode: VideoMode) -> H264Config {
        H264Config {
            slice_bits: self.slice_bits,
            ..H264Config::for_mode(mode)
        }
    }
}

pub fn run() -> Result<()> {
    let Some(args) = Args::parse()? else {
        return Ok(());
    };
    if args.software {
        return if software_run(&args)? {
            Ok(())
        } else {
            Err("Software encoder exceeded the frame budget".into())
        };
    }
    let desktop = Desktop::open(args.output).map_err(|error| {
        format!(
            "DXGI duplication unavailable for output {}: {error}",
            args.output
        )
    })?;
    let adapter = desktop.description.Description;
    let name_end = adapter
        .iter()
        .position(|&c| c == 0)
        .unwrap_or(adapter.len());
    let (width, height) = desktop.source_size;
    println!(
        "GPU {} (output {}, desktop {}x{}).",
        String::from_utf16_lossy(&adapter[..name_end]),
        args.output,
        width,
        height
    );
    drop(desktop);

    let mf = MediaFoundation::start();
    let mut usable = false;
    for (index, mode) in HARDWARE_LADDER.into_iter().enumerate() {
        if !args.probe && usable && (args.auto || index >= 2) {
            break;
        }
        let result = match &mf {
            Ok(mf) => hardware(mf, &args, mode),
            Err(error) => Err(format!("Media Foundation initialization failed: {error}").into()),
        };
        match result {
            Ok(passed) => usable |= passed,
            Err(error) => println!("{mode} hardware unavailable: {error}."),
        }
    }
    if args.probe || !usable {
        match software_run(&args) {
            Ok(passed) => usable |= passed,
            Err(error) => println!("{SOFTWARE_MODE} libx264 unavailable: {error}."),
        }
    }
    if !usable {
        return Err(
            "No mode completed the requested probe or benchmark within its frame budget.".into(),
        );
    }
    Ok(())
}

enum Encoder<'a> {
    Hardware(HardwareEncoder<'a>),
    Software(SoftwareEncoder<'a>, Vec<u8>),
}

impl Encoder<'_> {
    fn encode(&mut self, frame: &Nv12Frame) -> Result<usize> {
        match self {
            Self::Hardware(encoder) => {
                let sample = encoder.encode(frame)?;
                // SAFETY: encode returned a live owned sample.
                Ok(unsafe { sample.GetTotalLength()? } as usize)
            }
            Self::Software(encoder, output) => {
                output.clear();
                encoder.encode_into(frame, output, 512 * 1024)?;
                Ok(output.len())
            }
        }
    }

    fn child(&self) -> Option<&Child> {
        match self {
            Self::Hardware(_) => None,
            Self::Software(_, _) => None,
        }
    }
}

fn hardware(mf: &MediaFoundation, args: &Args, mode: VideoMode) -> Result<bool> {
    let desktop = Desktop::open(args.output)?;
    let mut scaler = Scaler::open(&desktop, mode)?;
    let devices = mf.hardware_encoders(&desktop)?;
    if devices.is_empty() {
        return Err("no hardware H.264 encoder registered on the DXGI adapter".into());
    }
    let frame = first_frame(&desktop, &mut scaler)?;
    for device in &devices {
        let hardware = match HardwareEncoder::open(device, &desktop, args.config(mode)) {
            Ok(hardware) => hardware,
            Err(error) => {
                println!("{mode} / {} rejected configuration: {error}.", device.name);
                continue;
            }
        };
        let settings = hardware
            .accepted_settings
            .iter()
            .map(|&(name, accepted)| {
                format!("{name}={}", if accepted { "accepted" } else { "rejected" })
            })
            .collect::<Vec<_>>()
            .join(", ");
        let mut encoder = Encoder::Hardware(hardware);
        match encoder.encode(&frame) {
            Ok(bytes) => println!(
                "{mode} / {} encoded its first GPU frame ({bytes} bytes). {settings}.",
                device.name
            ),
            Err(error) => {
                println!(
                    "{mode} / {} failed its first GPU frame: {error}. {settings}.",
                    device.name
                );
                continue;
            }
        }
        if args.probe {
            if let Encoder::Hardware(hardware) = &mut encoder {
                probe_keyframe(hardware, &frame);
            }
            return Ok(true);
        }
        return benchmark(
            args.seconds,
            mode,
            &desktop,
            &mut scaler,
            &mut encoder,
            frame,
        );
    }
    Err("all matching Media Foundation transforms failed".into())
}

fn probe_keyframe(encoder: &mut HardwareEncoder<'_>, frame: &Nv12Frame) {
    let result = encoder
        .request_keyframe()
        .and_then(|()| encoder.encode(frame));
    match result {
        Ok(sample) => {
            // SAFETY: The encoded sample owns a live attributes interface.
            let clean_point = unsafe { sample.GetUINT32(&MFSampleExtension_CleanPoint) };
            if clean_point == Ok(1) {
                println!("On-demand keyframe: encoder marked the output as a clean point.");
            } else {
                println!("On-demand keyframe: request accepted, clean point not confirmed.");
            }
        }
        Err(error) => println!("On-demand keyframe unavailable: {error}."),
    }
}

fn software_run(args: &Args) -> Result<bool> {
    let mode = SOFTWARE_MODE;
    let desktop = Desktop::open(args.output)?;
    let mut scaler = Scaler::open(&desktop, mode)?;
    let frame = first_frame(&desktop, &mut scaler)?;
    let mut encoder = Encoder::Software(
        SoftwareEncoder::open(&desktop, args.config(mode).bitrate)?,
        Vec::with_capacity(512 * 1024),
    );
    let bytes = encoder.encode(&frame)?;
    println!("{mode} / libx264 encoded its first GPU-readback frame ({bytes} bytes).");
    if args.probe {
        return Ok(true);
    }
    benchmark(
        args.seconds,
        mode,
        &desktop,
        &mut scaler,
        &mut encoder,
        frame,
    )
}

fn first_frame(desktop: &Desktop, scaler: &mut Scaler<'_>) -> Result<Nv12Frame> {
    let frame = desktop
        .acquire(1000)?
        .ok_or("DXGI supplied no initial desktop frame in one second")?;
    Ok(scaler.scale(&frame)?)
}

struct Timings {
    capture: Vec<Duration>,
    scale: Vec<Duration>,
    encode: Vec<Duration>,
    total: Vec<Duration>,
    fresh: Vec<Duration>,
}

impl Timings {
    fn new(planned: usize) -> Self {
        Self {
            capture: Vec::with_capacity(planned),
            scale: Vec::with_capacity(planned),
            encode: Vec::with_capacity(planned),
            total: Vec::with_capacity(planned),
            fresh: Vec::with_capacity(planned),
        }
    }
}

fn benchmark(
    seconds: u64,
    mode: VideoMode,
    desktop: &Desktop,
    scaler: &mut Scaler<'_>,
    encoder: &mut Encoder<'_>,
    mut cached: Nv12Frame,
) -> Result<bool> {
    println!("Benchmarking {mode} for {seconds} seconds.");
    let fps = u64::from(mode.fps());
    let planned = seconds * fps;
    let mut time = Timings::new(planned as usize);
    let mut slot = 0;
    let mut dropped = 0;
    let mut repeated = 0;
    let mut masked = 0;
    let mut bytes = 0;
    let mut error = None;
    let baseline = process_usage(encoder.child())?;
    let mut peak_working_set = baseline.memory;
    let mut next_memory_sample = Duration::from_millis(200);
    let start = Instant::now();
    while slot < planned {
        let due = start + Duration::from_nanos(slot * 1_000_000_000 / fps);
        if let Some(wait) = due.checked_duration_since(Instant::now()) {
            std::thread::sleep(wait);
        }
        let elapsed = start.elapsed();
        let current = slot_at(elapsed, fps).clamp(slot, planned);
        dropped += current - slot;
        slot = current;
        if slot == planned {
            break;
        }
        slot += 1;
        let frame_start = Instant::now();
        let capture = desktop.acquire(0);
        let fresh = matches!(&capture, Ok(Some(_)));
        time.capture.push(frame_start.elapsed());
        match capture {
            Ok(Some(frame)) => {
                let scale_start = Instant::now();
                let nv12 = scaler.scale(&frame);
                time.scale.push(scale_start.elapsed());
                match nv12 {
                    Ok(frame) => cached = frame,
                    Err(failure) => {
                        error = Some(failure.to_string());
                        dropped += 1;
                        break;
                    }
                }
            }
            Ok(None) => repeated += 1,
            Err(failure) => {
                error = Some(failure.to_string());
                dropped += 1;
                break;
            }
        }
        if cached.protected {
            masked += 1;
        }
        let encode_start = Instant::now();
        let encoded = encoder.encode(&cached);
        time.encode.push(encode_start.elapsed());
        match encoded {
            Ok(length) => bytes += length,
            Err(failure) => {
                error = Some(failure.to_string());
                dropped += 1;
                break;
            }
        }
        let duration = frame_start.elapsed();
        time.total.push(duration);
        if fresh {
            time.fresh.push(duration);
        }
        if elapsed >= next_memory_sample {
            peak_working_set = peak_working_set.max(process_usage(encoder.child())?.memory);
            next_memory_sample = elapsed + Duration::from_millis(200);
        }
    }
    if error.is_none() {
        let end = start + Duration::from_secs(seconds);
        if let Some(wait) = end.checked_duration_since(Instant::now()) {
            std::thread::sleep(wait);
        }
    }
    let elapsed = start.elapsed().as_secs_f64();
    let end = process_usage(encoder.child())?;
    peak_working_set = peak_working_set.max(end.memory);
    let cpu_seconds = end.cpu.saturating_sub(baseline.cpu) as f64 / 10_000_000.0;
    let logical_cpus = std::thread::available_parallelism()?.get() as f64;
    println!("Frames: {} encoded, {dropped} dropped, {} unmeasured, {repeated} repeats, {masked} protected-mask flags. H.264 bytes: {bytes}.",
        time.total.len(), planned - slot);
    println!("Duration {elapsed:.2} s, throughput {:.2} fps, CPU {:.2}% of {logical_cpus:.0} logical CPUs, RAM at end {:.2} MiB, RAM peak sampled {:.2} MiB.",
        time.total.len() as f64 / elapsed, 100.0 * cpu_seconds / (elapsed * logical_cpus),
        end.memory as f64 / 1_048_576.0, peak_working_set as f64 / 1_048_576.0);
    print_stage("Capture", &mut time.capture);
    print_stage("GPU scale + fence", &mut time.scale);
    print_stage("Encode", &mut time.encode);
    print_stage("Capture through encode", &mut time.total);
    print_stage("Capture through encode, fresh frames only", &mut time.fresh);
    if let Some(error) = error {
        println!("Run ended early: {error}.");
        return Ok(false);
    }
    let passed = dropped * 100 <= planned * MAX_DROP_PERCENT;
    if !passed {
        println!("Exceeded the {MAX_DROP_PERCENT}% drop budget.");
    }
    Ok(passed)
}

fn slot_at(elapsed: Duration, fps: u64) -> u64 {
    (elapsed.as_nanos() * u128::from(fps) / 1_000_000_000) as u64
}

fn print_stage(label: &str, samples: &mut [Duration]) {
    if samples.is_empty() {
        println!("{label}: no samples");
        return;
    }
    samples.sort_unstable();
    let millis = |value: Duration| value.as_secs_f64() * 1000.0;
    let sum: f64 = samples.iter().copied().map(millis).sum();
    let (p95, p99) = (percentile(samples, 95), percentile(samples, 99));
    println!(
        "{label}: avg {:.3} ms, p95 {:.3} ms, p99 {:.3} ms (n={})",
        sum / samples.len() as f64,
        millis(p95),
        millis(p99),
        samples.len()
    );
}

fn percentile(sorted: &[Duration], percent: usize) -> Duration {
    sorted[(sorted.len() * percent).div_ceil(100) - 1]
}

struct Usage {
    cpu: u64,
    memory: usize,
}

fn process_usage(child: Option<&Child>) -> Result<Usage> {
    // SAFETY: GetCurrentProcess returns a pseudo-handle valid for the current process.
    let mut usage = usage_for(unsafe { GetCurrentProcess() })?;
    if let Some(child) = child {
        let child = usage_for(HANDLE(child.as_raw_handle()))?;
        usage.cpu += child.cpu;
        usage.memory += child.memory;
    }
    Ok(usage)
}

fn usage_for(handle: HANDLE) -> windows::core::Result<Usage> {
    let mut creation = FILETIME::default();
    let mut exit = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    let size = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
    let mut memory = PROCESS_MEMORY_COUNTERS {
        cb: size,
        ..Default::default()
    };
    // SAFETY: Handles come from the current process or a live owned Child.
    // Every output is writable and the memory counter size matches its layout.
    unsafe {
        GetProcessTimes(handle, &mut creation, &mut exit, &mut kernel, &mut user)?;
        GetProcessMemoryInfo(handle, &mut memory, size)?;
    }
    let ticks =
        |value: FILETIME| (u64::from(value.dwHighDateTime) << 32) | u64::from(value.dwLowDateTime);
    Ok(Usage {
        cpu: ticks(kernel) + ticks(user),
        memory: memory.WorkingSetSize,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slot_index_stays_on_60_hz_grid() {
        assert_eq!(slot_at(Duration::from_millis(16), 60), 0);
        assert_eq!(slot_at(Duration::from_millis(50), 60), 3);
        assert_eq!(slot_at(Duration::from_secs(30), 60), 1800);
    }

    #[test]
    fn percentiles_use_nearest_rank() {
        let samples: Vec<_> = (1..=100).map(Duration::from_millis).collect();
        assert_eq!(percentile(&samples, 95), Duration::from_millis(95));
        assert_eq!(percentile(&samples, 99), Duration::from_millis(99));
        assert_eq!(percentile(&samples[..1], 99), Duration::from_millis(1));
    }
}
