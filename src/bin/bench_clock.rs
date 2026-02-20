use std::time::Instant;

fn main() {
    let iterations = 1_000_000;

    // Benchmark CLOCK_REALTIME
    let start = Instant::now();
    for _ in 0..iterations {
        unsafe {
            let mut ts: libc::timespec = std::mem::zeroed();
            libc::clock_gettime(libc::CLOCK_REALTIME, &mut ts);
            std::hint::black_box((ts.tv_sec as u64) * 1_000_000_000 + ts.tv_nsec as u64);
        }
    }
    let realtime_duration = start.elapsed();

    // Get PHC clock ID
    let phc_clock_id = get_phc_clock_id("enp0s31f6").unwrap_or(libc::CLOCK_REALTIME);
    println!("Using clock_id: {}", phc_clock_id);

    // Benchmark PHC
    let start = Instant::now();
    for _ in 0..iterations {
        unsafe {
            let mut ts: libc::timespec = std::mem::zeroed();
            libc::clock_gettime(phc_clock_id, &mut ts);
            std::hint::black_box((ts.tv_sec as u64) * 1_000_000_000 + ts.tv_nsec as u64);
        }
    }
    let phc_duration = start.elapsed();

    println!("\nResults for {} iterations:", iterations);
    println!("CLOCK_REALTIME: {:?} ({:.1}ns per call)",
        realtime_duration,
        realtime_duration.as_nanos() as f64 / iterations as f64);
    println!("PHC:            {:?} ({:.1}ns per call)",
        phc_duration,
        phc_duration.as_nanos() as f64 / iterations as f64);
    println!("Overhead:       {:.1}ns per PHC call",
        (phc_duration.as_nanos() as f64 - realtime_duration.as_nanos() as f64) / iterations as f64);
}

fn get_phc_clock_id(interface: &str) -> Result<libc::clockid_t, std::io::Error> {
    use std::fs;
    use std::path::PathBuf;
    use std::os::unix::io::IntoRawFd;

    let ptp_path = PathBuf::from(format!("/sys/class/net/{}/device/ptp", interface));

    if let Ok(entries) = fs::read_dir(&ptp_path) {
        for entry in entries.flatten() {
            let ptp_name = entry.file_name();
            let ptp_device = format!("/dev/{}", ptp_name.to_string_lossy());

            let file = std::fs::File::open(&ptp_device)?;
            let fd = file.into_raw_fd();
            let clock_id = (!(fd as libc::clockid_t) << 3) | 3;

            return Ok(clock_id);
        }
    }

    Err(std::io::Error::new(
        std::io::ErrorKind::NotFound,
        "No PTP device found for interface",
    ))
}
