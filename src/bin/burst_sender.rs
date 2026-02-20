use std::net::UdpSocket;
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
    let target = "10.0.0.1:6970";

    let num_packets: usize = std::env::args()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(10000);

    println!(
        "Sending {} packets as fast as possible to {}",
        num_packets, target
    );

    for i in 0..num_packets {
        let timestamp = nanos_since_midnight();

        let message = format!(
            "BIRD {} {:.2} {:.2} {} test_{}\n",
            timestamp,
            -33.8688,
            151.2093,
            if i % 2 == 0 { "PIGEON" } else { "SEAGULL" },
            i
        );

        socket.send_to(message.as_bytes(), target).unwrap();
    }

    println!("Sent {} packets", num_packets);
}
