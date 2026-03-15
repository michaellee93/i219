use std::{
    io::Write,
    thread,
    time::{Duration, Instant},
};

use birdtracker::{
    birds, camera,
    i219::{self, UdpEndpoint},
    vfio,
};

#[derive(Debug)]
pub struct LatencyStats {
    min: u64,
    max: u64,
    median: u64,
    two_nines: u64,
    three_nines: u64,
}

impl LatencyStats {
    fn new(data: &mut Vec<u64>) -> Self {
        data.sort_unstable();
        let mut min = u64::MAX;
        let mut max = 0;
        for ts in data.iter() {
            if *ts < min {
                min = *ts
            }

            if *ts > max {
                max = *ts
            }
        }

        let median = if data.len() % 2 == 1 {
            data[(data.len() - 1) / 2]
        } else {
            let idx = data.len() / 2;
            (data[idx] + data[idx - 1]) / 2
        };

        let two_nines = data[data.len() * 99 / 100];
        let three_nines = data[data.len() * 999 / 1000];

        Self {
            min,
            max,
            median,
            two_nines,
            three_nines,
        }
    }
}

#[repr(u8)]
enum Ipv4Protocol {
    ICMP = 1,
    IGMP = 2,
    TCP = 6,
    UDP = 17,
    ENCAP = 41,
    OSPF = 89,
    SCTP = 132,
}

struct EthHeader {
    dst_mac: [u8; 6],
    src_mac: [u8; 6],
    eth_type: u16,
}

fn checksum(data: &[u8]) -> u16 {
    let mut sum = 0u32;
    for chunk in data.chunks(2) {
        sum += u16::from_be_bytes([chunk[0], (*chunk.get(1).unwrap_or(&0))]) as u32;
    }

    while sum >> 16 != 0 {
        sum = (sum & 0xFFFF) + (sum >> 16);
    }

    !(sum as u16)
}

fn main() {
    let res = vfio::VfioDevice::new("0000:00:1f.6");
    match res {
        Ok(vfio) => {
            let ep = i219::UdpEndpoint {
                remote_mac: [0x1c, 0x1b, 0x0d, 0x97, 0x31, 0x75], // alx
                //remote_mac: [0xF8, 0xBC, 0x12, 0x4C, 0x2F, 0xDE], // t420
                remote_ip: std::net::Ipv4Addr::new(10, 0, 0, 69),
                remote_port: 319,
                local_ip: std::net::Ipv4Addr::new(10, 0, 0, 1),
                local_port: 6970,
            };

            let mut driver: i219::I219<256, 256> = i219::I219::new(vfio, ep).unwrap();
            driver.start().unwrap();

            // driver.blink_led();

            let mut spins: u32 = 0;
            let mut last_packs = 0;
            let mut packs = 0;
            // let max = 260_000;
            //let mut stats = Vec::with_capacity(max);
            //
            let mut last_good_packet = Instant::now();

            let mut exit = false;
            loop {
                spins = spins.wrapping_add(1);
                if spins & 0xF_FFFF == 0 {
                    if last_packs != packs {
                        last_packs = packs;
                        last_good_packet = Instant::now();
                    } else if last_good_packet.elapsed() > Duration::from_secs(45) {
                        break;
                    }
                }

                driver.poll(|packet, out| {
                    packs += 1;

                    let mut parser = birds::NaiveMessageParser::new(packet);
                    while let Some(Ok(msg)) = parser.parse() {
                        if let birds::BirdType::Unknown = msg.bird_type {
                            let rent = camera::Message {
                                seq: msg.seq,
                                timestamp: msg.timestamp,
                                camera_id: 0,
                                rent_seconds: 15 * 60,
                            };
                            let length = out.len();
                            match writeln!(out, "{rent}") {
                                Ok(_) => continue,
                                Err(e) => {
                                    out.truncate(length);
                                    eprintln!("{:?}", e);
                                    exit = true;
                                    break;
                                }
                            }
                            //                            total += {
                            //                                let mut cursor = &mut out[total..];
                            //                                let before = cursor.len();
                            //                                .unwrap();
                            //                                before - cursor.len()
                            //                            };
                        }
                    }

                    //                    for i in 0..(packet.len() - 1) {
                    //                        out[i] = packet[packet.len() - 2 - i];
                    //                    }
                    //                    out[packet.len() - 1] = b'\n';
                    //                    out[0..packet.len()]
                    //                        .copy_from_slice(packet.iter().rev().collect::<Vec<u8>>().as_ref());
                    //                    let eth = protoc::EthFrame::new_checked(packet).unwrap();
                    //                    if eth.eth_type() != 0x0800 {
                    //                        return 0;
                    //                    }
                    //                    let ipp = protoc::Ipv4Frame::new_checked(eth.payload()).unwrap();
                    //                    if ipp.protocol() == 17 {
                    //                        let u = protoc::UdpFrame::new_checked(ipp.payload()).unwrap();
                    //                        println!("src {:?}, dst {:?}", u.src_port(), u.dst_port());
                    //
                    //                        return 0;
                    //                    }
                    //                    if ipp.protocol() != 1 {
                    //                        return 0;
                    //                    }

                    //                    if !packet[0..6].iter().all(|x| *x == 0xFF)
                    //                        || packet[34] != 8
                    //                        || packet[23] != Ipv4Protocol::ICMP as u8
                    //                        || (packet[14] & 0xF0) >> 4 != 4
                    //                    {
                    //                        return 0;
                    //                    }
                    //
                    //                    out[0..packet.len()].copy_from_slice(packet);
                    //
                    //                    // swap macs
                    //                    out[0..6].copy_from_slice(&packet[6..12]);
                    //                    out[6..12].copy_from_slice(mac.as_slice());
                    //
                    //                    // swap ips
                    //                    out[26..30].copy_from_slice(&ip);
                    //                    out[30..34].copy_from_slice(&packet[26..30]); // fine
                    //                    out[24..26].copy_from_slice(&0u16.to_be_bytes());
                    //                    //checksum
                    //                    let cs = checksum(&out[14..34]).to_be_bytes();
                    //                    out[24..26].copy_from_slice(cs.as_slice());
                    //
                    //                    let length = u16::from_be_bytes([packet[16], packet[17]]) - 20;
                    //
                    //                    out[36] = 0;
                    //                    out[37] = 0;
                    //
                    //                    // set icmp to 0
                    //                    out[34] = 0;
                    //
                    //                    let imcp_cs = checksum(&out[34..34 + length as usize]).to_be_bytes();
                    //                    out[36..38].copy_from_slice(&imcp_cs);
                    //
                    //                    if let Some(m) = meta {
                    //                        stats.push((m.hardware_ts, m.enter_driver_ts));
                    //                    }
                    //
                    //                    return packet.len();
                });
                if exit {
                    break;
                }
                // if packs >= max {
                //                    let (ls, latency) = driver.get_latency();
                //                    let outliers: Vec<&(u64, u64)> = latency
                //                        .iter()
                //                        .filter(|(sys, rx)| sys - rx > 200_000)
                //                        .collect();
                //
                //                    for outlier in outliers {
                //                        println!(
                //                            "TS: {:x}\tSYS {}\tRX {}",
                //                            (outlier.0 - outlier.1) << 14,
                //                            outlier.0,
                //                            outlier.1
                //                        );
                //                    }
                //
                //                    println!("{:?}", ls);
                //    break;
                //}
                //std::thread::sleep(Duration::from_secs(1));
            }
        }
        Err(e) => eprintln!("{:?}", e),
    }
}
