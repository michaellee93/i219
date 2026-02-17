use birdtracker::{birds::{BirdType, NaiveMessageParser}, camera};
use std::{io::Write, net::UdpSocket};
fn main() {
    let socket = UdpSocket::bind("0.0.0.0:6970").unwrap();
    let mut rx_buf = [0u8; 1024];
    let mut tx_buf = [0u8; 512];
    loop {
        let (amt, _) = socket.recv_from(&mut rx_buf).unwrap();
        let mut parser = NaiveMessageParser::new(&rx_buf[..amt]);
        while let Some(result) = parser.parse() {
            if let Ok(msg) = result {
                if let BirdType::Unknown = msg.bird_type {
                    let rent = camera::Message { seq: msg.seq, timestamp: msg.timestamp, camera_id: 0, rent_seconds: 900 };
                    let mut cursor = &mut tx_buf[..];
                    writeln!(cursor, "{rent}").unwrap();
                    let n = 512 - cursor.len();
                    socket.send_to(&tx_buf[..n], "127.0.0.1:8000").unwrap();
                }
            }
        }
    }
}
