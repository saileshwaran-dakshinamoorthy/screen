#[cfg(windows)]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    use remote_encode::X264;
    let path = std::env::current_exe()?.with_file_name("guide_x264.dll");
    let mut encoder = X264::open(&path, 2_500_000)?;
    let mut output = Vec::with_capacity(512 * 1024);
    let mut first = 0usize;
    let mut second = 0usize;
    let mut maximum = 0usize;
    let start = std::time::Instant::now();
    for index in 0..120 {
        if index == 60 {
            encoder.set_bitrate(1_000_000)?;
        }
        output.clear();
        let force = index == 0 || index == 37 || index == 60;
        let key = encoder.synthetic(index, force, &mut output)?;
        if force && (!key || !has_idr(&output)) {
            return Err("on-demand IDR output was not verified".into());
        }
        if index < 60 {
            first += output.len();
        } else {
            second += output.len();
        }
        maximum = maximum.max(output.len());
    }
    if second * 100 >= first * 75 {
        return Err("dynamic bitrate reduction did not reduce encoded bytes".into());
    }
    println!("libx264: 120 immediate packets, on-demand IDRs verified; bitrate bytes {first} -> {second}; max packet {maximum}; average {:.3} ms/frame.",start.elapsed().as_secs_f64()*1000.0/120.0);
    Ok(())
}
#[cfg(windows)]
fn has_idr(bytes: &[u8]) -> bool {
    bytes
        .windows(4)
        .any(|window| window[..3] == [0, 0, 1] && window[3] & 31 == 5)
}
#[cfg(not(windows))]
fn main() {
    eprintln!("Software encoder diagnostic requires Windows.");
    std::process::exit(1);
}
