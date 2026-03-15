use std::net::UdpSocket;
use std::thread;
use std::time::Duration;
use std::time::SystemTime;

fn nanos_since_midnight() -> u64 {
    let now = SystemTime::now();
    let duration_since_epoch = now.duration_since(std::time::UNIX_EPOCH).unwrap();
    let secs_since_epoch = duration_since_epoch.as_secs();
    let secs_today = secs_since_epoch % 86400;
    (secs_today * 1_000_000_000) + duration_since_epoch.subsec_nanos() as u64
}

fn main() {
    let socket = UdpSocket::bind("10.0.0.2:0").unwrap();
    let target = "10.0.0.8:8888";

    println!("Sending packets to {}", target);
    println!("Press Ctrl+C to stop\n");

    let mut count = 0u64;
    loop {
        let timestamp = nanos_since_midnight();

        // Format: BIRD <timestamp> <lat> <lon> <birdtype> <comment>
        let message = format!(
            "BIRD {} {:.2} {:.2} {} flying around\n",
            timestamp,
            -33.8688 + (count as f32 * 0.001), // Sydney latitude + offset
            151.2093 + (count as f32 * 0.001), // Sydney longitude + offset
            if count % 2 == 0 { "PIGEON" } else { "SEAGULL" }
        );

        socket.send_to(message.as_bytes(), target).unwrap();
        count += 1;

        // Adjust this for different send rates
        // 1ms = 1000 packets/sec
        // 100us = 10000 packets/sec
        // 10us = 100000 packets/sec
        thread::sleep(Duration::from_micros(1000)); // 1ms = 1000 pps
    }
}
