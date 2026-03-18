use std::{
    io::Write,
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

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let enable_ts = args.iter().any(|x| x == "-ts");
    let bench = args.iter().any(|x| x == "-bench");
    if enable_ts {
        println!("enabled timestamping");
    }

    let res = vfio::VfioDevice::new("0000:00:1f.6");
    match res {
        Ok(vfio) => {
            let ep = i219::UdpEndpoint {
                //remote_mac: [0x1c, 0x1b, 0x0d, 0x97, 0x31, 0x75], // alx
                //remote_mac: [0xF8, 0xBC, 0x12, 0x4C, 0x2F, 0xDE], // t420 nic0
                remote_mac: [0xF8, 0xBC, 0x12, 0x4C, 0x2F, 0xE0], // t420 nic1
                remote_ip: std::net::Ipv4Addr::new(10, 0, 0, 69),
                remote_port: 319,
                local_ip: std::net::Ipv4Addr::new(10, 0, 0, 1),
                local_port: 6970,
            };

            let mut driver: i219::I219<256, 256> = i219::I219::new(vfio, ep, enable_ts).unwrap();
            driver.start().unwrap();

            if bench {
                driver.bench_mmio_reads(100_000);
                return;
            }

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
                    } else if last_good_packet.elapsed() > Duration::from_secs(5) {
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
                        }
                    }
                });
                if exit {
                    break;
                }
            }

            if enable_ts {
                let n = driver.measurements.len();
                let rx_missed = driver.measurements.iter().filter(|m| m.0.is_none()).count();
                let tx_missed = driver.measurements.iter().filter(|m| m.3.is_none()).count();
                println!("rx ts missed {rx_missed}/{n}");
                println!("tx ts missed {tx_missed}/{n}");

                // one row per packet, so a missed stamp can't shift the others
                for (rx_hw, rx_sw, tx_sw, tx_hw) in driver.measurements.iter().take(5) {
                    println!("\trx: sw/{rx_sw} hw/{rx_hw:?}");
                    println!("\ttx: sw/{tx_sw} hw/{tx_hw:?}");
                }

                // per-interval percentiles, in ns; a row only counts when both its stamps exist.
                // checked_sub drops any out-of-order pair instead of wrapping to a huge u64.
                let m = &driver.measurements;
                let mut wire_to_driver: Vec<u64> = m
                    .iter()
                    .filter_map(|(rx_hw, rx_sw, _, _)| rx_sw.checked_sub((*rx_hw)?))
                    .collect();
                let mut turnaround: Vec<u64> = m
                    .iter()
                    .filter_map(|(_, rx_sw, tx_sw, _)| tx_sw.checked_sub(*rx_sw))
                    .collect();
                let mut doorbell_to_wire: Vec<u64> = m
                    .iter()
                    .filter_map(|(_, _, tx_sw, tx_hw)| (*tx_hw)?.checked_sub(*tx_sw))
                    .collect();

                for (name, data) in [
                    ("wire -> driver", &mut wire_to_driver),
                    ("turnaround", &mut turnaround),
                    ("doorbell -> wire", &mut doorbell_to_wire),
                ] {
                    if data.is_empty() {
                        println!("{name}: no samples");
                        continue;
                    }
                    let n = data.len();
                    println!("{name} (n={n}): {:?}", LatencyStats::new(data));
                }

                let mut turnaround_outliers: Vec<(u64, u64)> = m
                    .iter()
                    .filter_map(|(_, rx_sw, tx_sw, _)| {
                        ((tx_sw - rx_sw) > 200_000).then_some((*rx_sw, *tx_sw))
                    })
                    .collect();

                println!("Outliers:");
                for outlier in turnaround_outliers {
                    println!(
                        "turnaround: {:016x}\trx_sw: {:016x}\ttx_sw: {:016x}",
                        //"turnaround: {}\trx_sw: {}\ttx_sw: {}",
                        (outlier.1 - outlier.0) << 14,
                        //(outlier.1 as i64 - outlier.0 as i64) << 14,
                        outlier.0 << 14,
                        outlier.1 << 14
                    );
                }
            }
        }
        Err(e) => eprintln!("{:?}", e),
    }
}
