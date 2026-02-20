//! Runs on the T420. Sends BIRD sightings to the DUT and times each RENT reply
//! with hardware timestamps from the T420's own NIC (one clock, so no sync).
//!
//!   sudo ./sender [iface] [dut_addr] [count] [gap_us] [unknown_pct]
//!   sudo ./sender nic0 10.0.0.1:6970 260000 1000 50 > run.csv
//!
//! - The sighting's TX stamp comes back on the socket's error queue.
//! - The BCM5720 only stamps *received* PTP event packets, so the DUT dresses
//!   its RENT up as PTP (UDP :319 plus a 34-byte PTPv2 header) and we skip
//!   that header here.
//! - One sighting at a time: send, collect its TX stamp, wait for the reply
//!   (UNKNOWN only), then sleep out the rest of the gap.
//!
//! Raw CSV goes to stdout, the summary to stderr.

use birdtracker::camera;
use std::io;
use std::mem::{size_of, zeroed};
use std::net::{SocketAddr, UdpSocket};
use std::os::unix::io::{AsRawFd, RawFd};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const PTP_HEADER_LEN: usize = 34;
const REPLY_PORT: u16 = 319;
const REPLY_TIMEOUT: Duration = Duration::from_millis(20);
const TX_STAMP_TIMEOUT_MS: libc::c_int = 20;

const SIOCSHWTSTAMP: libc::c_ulong = 0x89B0;
const HWTSTAMP_TX_ON: libc::c_int = 1;
const HWTSTAMP_FILTER_PTP_V2_L4_EVENT: libc::c_int = 6;
const SO_EE_ORIGIN_TIMESTAMPING: u8 = 4;

const JUNK_BIRDS: [&str; 6] = ["SEAGULL", "PIGEON", "HAWK", "CROW", "KOOKABURRA", "ROSELLA"];

struct Args {
    iface: String,
    dut: SocketAddr,
    count: usize,
    gap: Duration,
    unknown_pct: u64,
}

struct Sighting {
    seq: u64,
    unknown: bool,
    bytes: Vec<u8>,
}

#[derive(Default)]
struct Sample {
    seq: u64,
    unknown: bool,
    tx_hw: Option<u64>,
    rx_hw: Option<u64>,
    rx_sw: Option<u64>,
}

fn main() {
    let args = parse_args();

    configure_nic(&args.iface).expect("SIOCSHWTSTAMP failed (root? right iface? ptp4l running?)");

    let tx = UdpSocket::bind("0.0.0.0:0").unwrap();
    set_timestamping(
        tx.as_raw_fd(),
        libc::SOF_TIMESTAMPING_TX_HARDWARE
            | libc::SOF_TIMESTAMPING_RAW_HARDWARE
            | libc::SOF_TIMESTAMPING_OPT_ID
            | libc::SOF_TIMESTAMPING_OPT_TSONLY,
    )
    .unwrap();

    let rx = UdpSocket::bind(("0.0.0.0", REPLY_PORT)).expect("bind :319 (root? ptp4l?)");
    set_timestamping(
        rx.as_raw_fd(),
        libc::SOF_TIMESTAMPING_RX_HARDWARE
            | libc::SOF_TIMESTAMPING_RAW_HARDWARE
            | libc::SOF_TIMESTAMPING_RX_SOFTWARE
            | libc::SOF_TIMESTAMPING_SOFTWARE,
    )
    .unwrap();
    rx.set_read_timeout(Some(REPLY_TIMEOUT)).unwrap();

    // Generate everything up front so the send loop does no formatting.
    let sightings = generate(args.count, args.unknown_pct);
    eprintln!(
        "sending {} sightings ({} UNKNOWN) to {} every {:?}",
        sightings.len(),
        sightings.iter().filter(|s| s.unknown).count(),
        args.dut,
        args.gap
    );

    let mut samples: Vec<Sample> = Vec::with_capacity(sightings.len());
    let mut stray_replies = 0usize;
    let mut stamp_id_mismatches = 0usize;
    let mut rx_buf = [0u8; 2048];

    let start = Instant::now();
    for (i, s) in sightings.iter().enumerate() {
        if let Some(wait) = (start + args.gap * i as u32).checked_duration_since(Instant::now()) {
            thread::sleep(wait);
        }

        let mut sample = Sample {
            seq: s.seq,
            unknown: s.unknown,
            ..Default::default()
        };

        tx.send_to(&s.bytes, args.dut).unwrap();

        // OPT_ID numbers every send on this socket from 0, so it should equal i.
        if let Some((id, ts)) = tx_stamp(tx.as_raw_fd()) {
            if id as usize == i {
                sample.tx_hw = Some(ts);
            } else {
                stamp_id_mismatches += 1;
            }
        }

        if s.unknown {
            let deadline = Instant::now() + REPLY_TIMEOUT;
            while Instant::now() < deadline {
                let Ok((n, hw, sw)) = recv_stamped(rx.as_raw_fd(), &mut rx_buf) else {
                    break; // timed out
                };
                match parse_rent(&rx_buf[..n]) {
                    Some(seq) if seq == s.seq => {
                        sample.rx_hw = hw;
                        sample.rx_sw = sw;
                        break;
                    }
                    _ => stray_replies += 1, // late reply for an earlier seq, or junk
                }
            }
        }

        samples.push(sample);
    }

    dump(&samples, stray_replies, stamp_id_mismatches);
}

fn parse_args() -> Args {
    let a: Vec<String> = std::env::args().collect();
    let get = |i: usize, default: &str| a.get(i).cloned().unwrap_or_else(|| default.to_string());
    Args {
        iface: get(1, "nic0"),
        dut: get(2, "10.0.0.1:6970").parse().expect("dut_addr"),
        count: get(3, "10000").parse().expect("count"),
        gap: Duration::from_micros(get(4, "1000").parse().expect("gap_us")),
        unknown_pct: get(5, "50").parse().expect("unknown_pct"),
    }
}

/// Fixed-width fields where it's cheap, so frame sizes barely vary between
/// messages (8 ns per byte at 1 Gb/s ends up in the RTT).
fn generate(count: usize, unknown_pct: u64) -> Vec<Sighting> {
    let mut rng = XorShift(nanos_since_midnight() | 1);
    let ts = nanos_since_midnight();
    (0..count as u64)
        .map(|seq| {
            let unknown = rng.next() % 100 < unknown_pct;
            let bird = if unknown {
                "UNKNOWN"
            } else {
                JUNK_BIRDS[(rng.next() % JUNK_BIRDS.len() as u64) as usize]
            };
            let lat = (rng.next() % 180_000) as f64 / 1000.0 - 90.0;
            let lon = (rng.next() % 360_000) as f64 / 1000.0 - 180.0;
            let text = format!(
                "BIRD {seq:010} {ts:015} {lat:+08.3} {lon:+08.3} {bird} spotted near the camera grid\n"
            );
            Sighting {
                seq,
                unknown,
                bytes: text.into_bytes(),
            }
        })
        .collect()
}

/// Skip the fake PTP header, then pull the seq out of the RENT text.
fn parse_rent(pkt: &[u8]) -> Option<u64> {
    let text = pkt.get(PTP_HEADER_LEN..)?;
    match camera::NaiveMessageParser::new(text).parse() {
        Some(Ok(rent)) => Some(rent.seq),
        _ => None,
    }
}

fn dump(samples: &[Sample], stray_replies: usize, stamp_id_mismatches: usize) {
    let opt = |v: Option<u64>| v.map(|x| x.to_string()).unwrap_or_default();
    println!("seq,unknown,tx_hw,rx_hw,rx_sw");
    for s in samples {
        println!(
            "{},{},{},{},{}",
            s.seq,
            s.unknown as u8,
            opt(s.tx_hw),
            opt(s.rx_hw),
            opt(s.rx_sw)
        );
    }

    let unknown: Vec<&Sample> = samples.iter().filter(|s| s.unknown).collect();
    let count = |f: fn(&Sample) -> bool| unknown.iter().filter(|s| f(s)).count();
    eprintln!("sent:                 {}", samples.len());
    eprintln!("tx hw stamps:         {}", samples.iter().filter(|s| s.tx_hw.is_some()).count());
    eprintln!("tx stamp id mismatch: {stamp_id_mismatches}");
    eprintln!("UNKNOWN sent:         {}", unknown.len());
    eprintln!("replies matched:      {}", count(|s| s.rx_hw.is_some() || s.rx_sw.is_some()));
    eprintln!("  with rx hw stamp:   {}", count(|s| s.rx_hw.is_some()));
    eprintln!("  sw stamp only:      {}", count(|s| s.rx_hw.is_none() && s.rx_sw.is_some()));
    eprintln!("no reply in {REPLY_TIMEOUT:?}:  {}", count(|s| s.rx_hw.is_none() && s.rx_sw.is_none()));
    eprintln!("stray/late replies:   {stray_replies}");

    let mut rtt: Vec<i64> = unknown
        .iter()
        .filter_map(|s| Some(s.rx_hw? as i64 - s.tx_hw? as i64))
        .collect();
    if rtt.is_empty() {
        eprintln!("\nno hw-to-hw RTTs. If replies arrived with sw stamps only, the PTP disguise isn't being stamped.");
        return;
    }
    rtt.sort_unstable();
    let p = |q: f64| rtt[((rtt.len() - 1) as f64 * q).round() as usize];
    eprintln!(
        "\nRTT (hw tx -> hw rx, n={}): min {} / median {} / p99 {} / p99.9 {} / max {} ns, over 1 ms: {}",
        rtt.len(),
        rtt[0],
        p(0.5),
        p(0.99),
        p(0.999),
        rtt[rtt.len() - 1],
        rtt.iter().filter(|&&v| v > 1_000_000).count()
    );
}

// ---- timestamping plumbing ------------------------------------------------

/// Turn on TX stamping for every packet and RX stamping for PTPv2 L4 events.
fn configure_nic(iface: &str) -> io::Result<()> {
    #[repr(C)]
    struct HwtstampConfig {
        flags: libc::c_int,
        tx_type: libc::c_int,
        rx_filter: libc::c_int,
    }
    #[repr(C)]
    struct Ifreq {
        ifr_name: [libc::c_char; libc::IF_NAMESIZE],
        ifr_data: *mut libc::c_void,
        _pad: [u8; 16], // struct ifreq is 40 bytes; the kernel copies all of it
    }

    let mut config = HwtstampConfig {
        flags: 0,
        tx_type: HWTSTAMP_TX_ON,
        rx_filter: HWTSTAMP_FILTER_PTP_V2_L4_EVENT,
    };
    let mut ifr = Ifreq {
        ifr_name: [0; libc::IF_NAMESIZE],
        ifr_data: &mut config as *mut _ as *mut libc::c_void,
        _pad: [0; 16],
    };
    if iface.len() >= libc::IF_NAMESIZE {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "iface name too long"));
    }
    for (dst, &b) in ifr.ifr_name.iter_mut().zip(iface.as_bytes()) {
        *dst = b as libc::c_char;
    }

    unsafe {
        let fd = libc::socket(libc::AF_INET, libc::SOCK_DGRAM, 0);
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let ret = libc::ioctl(fd, SIOCSHWTSTAMP as _, &mut ifr);
        let err = io::Error::last_os_error();
        libc::close(fd);
        if ret < 0 {
            return Err(err);
        }
    }
    // The driver writes back what it actually enabled.
    eprintln!(
        "{iface}: tx_type {} rx_filter {} (asked for {HWTSTAMP_TX_ON}, {HWTSTAMP_FILTER_PTP_V2_L4_EVENT})",
        config.tx_type, config.rx_filter
    );
    Ok(())
}

fn set_timestamping(fd: RawFd, flags: libc::c_uint) -> io::Result<()> {
    let ret = unsafe {
        libc::setsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_TIMESTAMPING,
            &flags as *const _ as *const libc::c_void,
            size_of::<libc::c_uint>() as libc::socklen_t,
        )
    };
    if ret < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

/// Wait for the TX timestamp of the last send on the error queue.
/// Returns (OPT_ID counter, raw hardware stamp).
fn tx_stamp(fd: RawFd) -> Option<(u32, u64)> {
    let mut pfd = libc::pollfd { fd, events: 0, revents: 0 }; // POLLERR is always reported
    if unsafe { libc::poll(&mut pfd, 1, TX_STAMP_TIMEOUT_MS) } <= 0 {
        return None;
    }

    let mut data = [0u8; 64];
    let mut control = [0u8; 512];
    let mut iov = libc::iovec {
        iov_base: data.as_mut_ptr() as *mut libc::c_void,
        iov_len: data.len(),
    };
    let mut msg: libc::msghdr = unsafe { zeroed() };
    msg.msg_iov = &mut iov;
    msg.msg_iovlen = 1;
    msg.msg_control = control.as_mut_ptr() as *mut libc::c_void;
    msg.msg_controllen = control.len() as _;

    if unsafe { libc::recvmsg(fd, &mut msg, libc::MSG_ERRQUEUE | libc::MSG_DONTWAIT) } < 0 {
        return None;
    }

    let mut stamp = None;
    let mut id = None;
    unsafe {
        let mut cmsg = libc::CMSG_FIRSTHDR(&msg);
        while !cmsg.is_null() {
            let c = &*cmsg;
            if c.cmsg_level == libc::SOL_SOCKET && c.cmsg_type == libc::SO_TIMESTAMPING {
                let ts = std::slice::from_raw_parts(libc::CMSG_DATA(cmsg) as *const libc::timespec, 3);
                stamp = ns(ts[2]);
            } else if c.cmsg_level == libc::SOL_IP && c.cmsg_type == libc::IP_RECVERR {
                let ee = &*(libc::CMSG_DATA(cmsg) as *const libc::sock_extended_err);
                if ee.ee_errno == libc::ENOMSG as u32 && ee.ee_origin == SO_EE_ORIGIN_TIMESTAMPING {
                    id = Some(ee.ee_data);
                }
            }
            cmsg = libc::CMSG_NXTHDR(&msg, cmsg);
        }
    }
    Some((id?, stamp?))
}

/// recvmsg with RX timestamps. Errors (including the read timeout) bubble up.
fn recv_stamped(fd: RawFd, buf: &mut [u8]) -> io::Result<(usize, Option<u64>, Option<u64>)> {
    let mut control = [0u8; 512];
    let mut iov = libc::iovec {
        iov_base: buf.as_mut_ptr() as *mut libc::c_void,
        iov_len: buf.len(),
    };
    let mut msg: libc::msghdr = unsafe { zeroed() };
    msg.msg_iov = &mut iov;
    msg.msg_iovlen = 1;
    msg.msg_control = control.as_mut_ptr() as *mut libc::c_void;
    msg.msg_controllen = control.len() as _;

    let n = unsafe { libc::recvmsg(fd, &mut msg, 0) };
    if n < 0 {
        return Err(io::Error::last_os_error());
    }

    let (mut hw, mut sw) = (None, None);
    unsafe {
        let mut cmsg = libc::CMSG_FIRSTHDR(&msg);
        while !cmsg.is_null() {
            let c = &*cmsg;
            if c.cmsg_level == libc::SOL_SOCKET && c.cmsg_type == libc::SO_TIMESTAMPING {
                let ts = std::slice::from_raw_parts(libc::CMSG_DATA(cmsg) as *const libc::timespec, 3);
                sw = ns(ts[0]);
                hw = ns(ts[2]);
            }
            cmsg = libc::CMSG_NXTHDR(&msg, cmsg);
        }
    }
    Ok((n as usize, hw, sw))
}

fn ns(ts: libc::timespec) -> Option<u64> {
    if ts.tv_sec == 0 && ts.tv_nsec == 0 {
        None
    } else {
        Some(ts.tv_sec as u64 * 1_000_000_000 + ts.tv_nsec as u64)
    }
}

fn nanos_since_midnight() -> u64 {
    let d = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    (d.as_secs() % 86_400) * 1_000_000_000 + d.subsec_nanos() as u64
}

struct XorShift(u64);
impl XorShift {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}
