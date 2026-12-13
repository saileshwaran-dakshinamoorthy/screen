#[cfg(windows)]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    if std::env::args().any(|argument| argument == "--devices") {
        return devices();
    }
    use remote_audio::{aec::Aec3, MonoFrame, FRAME_SAMPLES};
    use std::collections::VecDeque;
    let dll = std::env::current_exe()?.with_file_name("guide_aec.dll");
    let mut aec = Aec3::open(&dll)?;
    let mut random = 0x12345678u32;
    let mut delayed: VecDeque<MonoFrame> = std::iter::repeat_n([0.0; FRAME_SAMPLES], 3).collect();
    let (mut before, mut after) = (0.0_f64, 0.0_f64);
    for index in 0..700 {
        let reference = std::array::from_fn(|_| {
            random ^= random << 13;
            random ^= random >> 17;
            random ^= random << 5;
            ((random as f64 / u32::MAX as f64) as f32 - 0.5) * 0.3
        });
        delayed.push_back(reference);
        let mut echo = delayed
            .pop_front()
            .expect("delayed reference")
            .map(|sample| sample * 0.4);
        let energy: f64 = echo.iter().map(|&sample| f64::from(sample).powi(2)).sum();
        let mut speaker_reference = reference;
        aec.analyze_speakers(&mut speaker_reference)?;
        aec.process_microphone(&mut echo, 30)?;
        if index >= 500 {
            before += energy;
            after += echo
                .iter()
                .map(|&sample| f64::from(sample).powi(2))
                .sum::<f64>();
        }
    }
    let reduction = 10.0 * (before / after.max(1e-20)).log10();
    println!("AEC3 synthetic 30 ms echo fixture: {reduction:.2} dB echo reduction.");
    if reduction < 10.0 {
        return Err("AEC3 echo reduction was below 10 dB".into());
    }
    Ok(())
}

#[cfg(windows)]
fn devices() -> Result<(), Box<dyn std::error::Error>> {
    use remote_audio::{
        wasapi::{Capture, Render},
        FRAME_SAMPLES,
    };
    use std::time::{Duration, Instant};
    use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};
    // SAFETY: This diagnostic balances COM initialization after audio objects drop.
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
    }
    let result = (|| {
        let mut microphone = Capture::microphone()?;
        let mut reference = Capture::speaker_reference()?;
        let mut system = Capture::system_excluding_self()?;
        let mut render = Render::open()?;
        let (mut microphones, mut references, mut systems) = (0, 0, 0);
        let start = Instant::now();
        let mut next_render = Instant::now();
        while start.elapsed() < Duration::from_secs(2) {
            while microphone.read_frame()?.is_some() {
                microphones += 1;
            }
            while reference.read_frame()?.is_some() {
                references += 1;
            }
            while system.read_frame()?.is_some() {
                systems += 1;
            }
            if Instant::now() >= next_render {
                render.write_frame(&[0.0; FRAME_SAMPLES])?;
                next_render += Duration::from_millis(10);
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        println!("WASAPI 10 ms blocks: microphone={microphones}, complete speaker reference={references}, process-excluded system={systems}.");
        if microphones == 0 || references == 0 {
            return Err("WASAPI produced no microphone or reference frames".into());
        }
        Ok::<_, Box<dyn std::error::Error>>(())
    })();
    // SAFETY: All interfaces in the diagnostic closure have been dropped.
    unsafe {
        CoUninitialize();
    }
    result
}

#[cfg(not(windows))]
fn main() {
    eprintln!("audio-check requires Windows.");
    std::process::exit(1);
}
