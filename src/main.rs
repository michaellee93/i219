extern crate memmap2;
use birdtracker::birds::{BirdType, NaiveMessageParser};
use birdtracker::camera;
use std::io::Write;
use std::net::SocketAddr;
use std::net::UdpSocket;
use std::os::unix::io::AsRawFd;

const PTP_HEADER_LEN: usize = 34;
const PTP_HEADER: [u8; PTP_HEADER_LEN] = {
    let mut h = [0u8; PTP_HEADER_LEN];
    h[0] = 0x01;
    h[1] = 0x02;
    h
};

fn nanos_since_epoch() -> u64 {
    unsafe {
        let mut ts: libc::timespec = std::mem::zeroed();
        libc::clock_gettime(libc::CLOCK_REALTIME, &mut ts);
        (ts.tv_sec as u64) * 1_000_000_000 + ts.tv_nsec as u64
    }
}

fn configure_nic_timestamping(interface: &str) -> Result<(), std::io::Error> {
    const SIOCSHWTSTAMP: libc::c_ulong = 0x89B0;
    const HWTSTAMP_TX_ON: libc::c_int = 1;
    const HWTSTAMP_FILTER_ALL: libc::c_int = 1;

    #[repr(C)]
    struct hwtstamp_config {
        flags: libc::c_int,
        tx_type: libc::c_int,
        rx_filter: libc::c_int,
    }

    #[repr(C)]
    struct ifreq {
        ifr_name: [libc::c_char; libc::IF_NAMESIZE],
        ifr_data: *mut libc::c_void,
    }

    let mut config = hwtstamp_config {
        flags: 0,
        tx_type: HWTSTAMP_TX_ON,
        rx_filter: HWTSTAMP_FILTER_ALL,
    };

    let mut ifr = ifreq {
        ifr_name: [0; libc::IF_NAMESIZE],
        ifr_data: &mut config as *mut _ as *mut libc::c_void,
    };

    let ifname_bytes = interface.as_bytes();
    if ifname_bytes.len() >= libc::IF_NAMESIZE {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "Interface name too long",
        ));
    }
    for (i, &byte) in ifname_bytes.iter().enumerate() {
        ifr.ifr_name[i] = byte as libc::c_char;
    }

    let sock_fd = unsafe { libc::socket(libc::AF_INET, libc::SOCK_DGRAM, 0) };
    if sock_fd < 0 {
        return Err(std::io::Error::last_os_error());
    }

    let result = unsafe {
        let ret = libc::ioctl(sock_fd, SIOCSHWTSTAMP, &ifr);
        libc::close(sock_fd);
        ret
    };

    if result < 0 {
        return Err(std::io::Error::last_os_error());
    }

    Ok(())
}

fn enable_hardware_timestamping(socket: &UdpSocket) -> Result<(), std::io::Error> {
    let fd = socket.as_raw_fd();
    let flags = libc::SOF_TIMESTAMPING_RX_HARDWARE
        | libc::SOF_TIMESTAMPING_RAW_HARDWARE
        | libc::SOF_TIMESTAMPING_RX_SOFTWARE
        | libc::SOF_TIMESTAMPING_SOFTWARE
        | libc::SOF_TIMESTAMPING_TX_HARDWARE
        | libc::SOF_TIMESTAMPING_TX_SOFTWARE
        | libc::SOF_TIMESTAMPING_OPT_TX_SWHW
        | libc::SOF_TIMESTAMPING_OPT_ID
        | libc::SOF_TIMESTAMPING_OPT_TSONLY;

    //    let fd = socket.as_raw_fd();
    //    let flags = SOF_TIMESTAMPING_RX_HARDWARE
    //        | SOF_TIMESTAMPING_RAW_HARDWARE
    //        | SOF_TIMESTAMPING_RX_SOFTWARE
    //        | SOF_TIMESTAMPING_SOFTWARE
    //        | libc::SOF_TIMESTAMPING_TX_HARDWARE
    //        | libc::SOF_TIMESTAMPING_TX_SOFTWARE
    //        | libc::SOF_TIMESTAMPING_OPT_TX_SWHW
    //        | libc::SOF_TIMESTAMPING_OPT_ID
    //        | libc::SOF_TIMESTAMPING_OPT_TSONLY;

    unsafe {
        let ret = libc::setsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_TIMESTAMPING,
            &flags as *const _ as *const libc::c_void,
            std::mem::size_of_val(&flags) as libc::socklen_t,
        );

        if ret < 0 {
            return Err(std::io::Error::last_os_error());
        }
    }

    Ok(())
}

fn recv_without_timestamp(
    socket: &UdpSocket,
    buf: &mut [u8],
) -> Result<(usize, RxStamps), std::io::Error> {
    socket
        .recv(buf)
        .map(|x| (x, RxStamps { hw: None, sw: None }))
}

fn recv_with_timestamp(
    socket: &UdpSocket,
    buf: &mut [u8],
) -> Result<(usize, RxStamps), std::io::Error> {
    let fd = socket.as_raw_fd();

    let mut iov = libc::iovec {
        iov_base: buf.as_mut_ptr() as *mut libc::c_void,
        iov_len: buf.len(),
    };

    let mut control = [0u8; 1024];
    let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
    msg.msg_iov = &mut iov;
    msg.msg_iovlen = 1;
    msg.msg_control = control.as_mut_ptr() as *mut libc::c_void;
    msg.msg_controllen = control.len() as _;

    let bytes_received = unsafe {
        let ret = libc::recvmsg(fd, &mut msg, 0);
        if ret < 0 {
            return Err(std::io::Error::last_os_error());
        }
        ret as usize
    };

    let mut rx_stamp = RxStamps { hw: None, sw: None };

    // Parse control messages
    let mut cmsg = unsafe { libc::CMSG_FIRSTHDR(&msg) };
    while !cmsg.is_null() {
        unsafe {
            if (*cmsg).cmsg_level == libc::SOL_SOCKET && (*cmsg).cmsg_type == libc::SO_TIMESTAMPING
            {
                let ts_ptr = libc::CMSG_DATA(cmsg) as *const libc::timespec;
                let timestamps = std::slice::from_raw_parts(ts_ptr, 3);

                // try hardware timestamp first index 2
                let hw_ts = timestamps[2];
                if hw_ts.tv_sec != 0 || hw_ts.tv_nsec != 0 {
                    rx_stamp.hw =
                        Some((hw_ts.tv_sec as u64) * 1_000_000_000 + hw_ts.tv_nsec as u64);
                }

                // software timestamp index 0
                let sw_ts = timestamps[0];
                if sw_ts.tv_sec != 0 || sw_ts.tv_nsec != 0 {
                    rx_stamp.sw =
                        Some((sw_ts.tv_sec as u64) * 1_000_000_000 + sw_ts.tv_nsec as u64);
                }
            }
            cmsg = libc::CMSG_NXTHDR(&msg, cmsg);
        }
    }

    Ok((bytes_received, rx_stamp))
}

fn main() {
    let enable_ts = std::env::args().all(|x| x != "-nots");

    let interface = "enp0s31f6";

    if enable_ts {
        match configure_nic_timestamping(interface) {
            Ok(_) => eprintln!("NIC hardware timestamping configured"),
            Err(e) => eprintln!("Warning: Could not configure NIC timestamping: {}", e),
        }
    }

    let socket = UdpSocket::bind("10.0.0.1:6970").unwrap();
    //let socket = UdpSocket::bind("127.0.0.1:6970").unwrap();

    let dest: SocketAddr = "10.0.0.69:319".parse().unwrap();
    //let dest: SocketAddr = "127.0.0.1:8000".parse().unwrap();

    if enable_ts {
        match enable_hardware_timestamping(&socket) {
            Ok(_) => eprintln!("Socket timestamping enabled"),
            Err(e) => eprintln!("Warning: Could not enable socket timestamping: {}", e),
        }
    }

    let mut tx_buf = [0u8; 512];
    tx_buf[..PTP_HEADER_LEN].copy_from_slice(&PTP_HEADER);

    let IDLE: std::time::Duration = std::time::Duration::from_secs(if enable_ts { 3 } else { 8 });
    socket.set_read_timeout(Some(IDLE)).unwrap();
    let mut records: Vec<Record> = Vec::with_capacity(300_000);

    let recv_func = if enable_ts {
        recv_with_timestamp
    } else {
        recv_without_timestamp
    };

    let mut rx_buf = [0u8; 1024];
    'run: loop {
        match recv_func(&socket, &mut rx_buf) {
            Ok((amt, nic_timestamp)) => {
                let mut parser = NaiveMessageParser::new(&rx_buf[..amt]);
                let receipt_time_ns = nanos_since_epoch();

                while let Some(res) = parser.parse() {
                    let parse_time_ns = if enable_ts { nanos_since_epoch() } else { 0 };

                    match res {
                        Ok(msg) => {
                            if let BirdType::Unknown = msg.bird_type {
                                let rent = camera::Message {
                                    seq: msg.seq,
                                    timestamp: msg.timestamp,
                                    camera_id: 0,
                                    rent_seconds: 15 * 60,
                                };
                                let n = {
                                    let total = tx_buf.len();
                                    let mut cursor = &mut tx_buf[PTP_HEADER_LEN..];
                                    writeln!(cursor, "{rent}").unwrap();
                                    total - cursor.len()
                                };
                                tx_buf[2..4].copy_from_slice(&(n as u16).to_be_bytes());
                                socket.send_to(&tx_buf[..n], dest).unwrap();

                                if enable_ts {
                                    let action_time_ns = nanos_since_epoch();

                                    let (tx_sw, tx_hw) =
                                        tx_stamp(socket.as_raw_fd(), records.len() as u32);

                                    records.push(Record {
                                        seq: msg.seq,
                                        stamps: nic_timestamp,
                                        receipt: receipt_time_ns,
                                        parsed: parse_time_ns,
                                        sent: action_time_ns,
                                        tx_sw,
                                        tx_hw,
                                    });
                                }
                            }
                        }
                        Err(e) => eprintln!("Parse error: {:?}", e),
                    }
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                // read timeout: the sender has gone quiet
                if !enable_ts || !records.is_empty() {
                    break 'run;
                }
            }
            Err(e) => {
                eprintln!("recv error: {}", e);
            }
        }
    }

    dump(&records);
}

fn tx_stamp(fd: std::os::unix::io::RawFd, expected: u32) -> (Option<u64>, Option<u64>) {
    let (mut sw, mut hw) = (None, None);
    loop {
        if sw.is_some() && hw.is_some() {
            return (sw, hw);
        }
        let mut pfd = libc::pollfd {
            fd,
            events: 0,
            revents: 0,
        };
        // POLLERR is always reported
        if unsafe { libc::poll(&mut pfd, 1, 20) } <= 0 {
            return (sw, hw);
        }

        let mut data = [0u8; 64];
        let mut control = [0u8; 512];
        let mut iov = libc::iovec {
            iov_base: data.as_mut_ptr() as *mut libc::c_void,
            iov_len: data.len(),
        };
        let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
        msg.msg_iov = &mut iov;
        msg.msg_iovlen = 1;
        msg.msg_control = control.as_mut_ptr() as *mut libc::c_void;
        msg.msg_controllen = control.len() as _;

        if unsafe { libc::recvmsg(fd, &mut msg, libc::MSG_ERRQUEUE | libc::MSG_DONTWAIT) } < 0 {
            return (sw, hw);
        }

        let (mut stamp_sw, mut stamp_hw, mut id) = (None, None, None);
        unsafe {
            let mut cmsg = libc::CMSG_FIRSTHDR(&msg);
            while !cmsg.is_null() {
                let c = &*cmsg;
                if c.cmsg_level == libc::SOL_SOCKET && c.cmsg_type == libc::SO_TIMESTAMPING {
                    let ts = std::slice::from_raw_parts(
                        libc::CMSG_DATA(cmsg) as *const libc::timespec,
                        3,
                    );
                    let t = ts[0];
                    if t.tv_sec != 0 || t.tv_nsec != 0 {
                        stamp_sw = Some(t.tv_sec as u64 * 1_000_000_000 + t.tv_nsec as u64);
                    }
                    let t = ts[2];
                    if t.tv_sec != 0 || t.tv_nsec != 0 {
                        stamp_hw = Some(t.tv_sec as u64 * 1_000_000_000 + t.tv_nsec as u64);
                    }
                } else if c.cmsg_level == libc::SOL_IP && c.cmsg_type == libc::IP_RECVERR {
                    let ee = &*(libc::CMSG_DATA(cmsg) as *const libc::sock_extended_err);
                    if ee.ee_errno == libc::ENOMSG as u32 && ee.ee_origin == 4 {
                        id = Some(ee.ee_data);
                    }
                }
                cmsg = libc::CMSG_NXTHDR(&msg, cmsg);
            }
        }

        match id {
            Some(i) if i == expected => {
                sw = sw.or(stamp_sw);
                hw = hw.or(stamp_hw);
            }
            Some(i) if i < expected => continue, // a late stamp for an earlier send
            _ => return (sw, hw),
        }
    }
}

struct Record {
    seq: u64,
    stamps: RxStamps,
    receipt: u64,
    parsed: u64,
    sent: u64,
    tx_sw: Option<u64>,
    tx_hw: Option<u64>,
}

fn dump(records: &[Record]) {
    let opt = |v: Option<u64>| v.map(|x| x.to_string()).unwrap_or_default();
    println!("seq,hw,sw,receipt,parsed,sent,tx_sw,tx_hw");
    for r in records {
        println!(
            "{},{},{},{},{},{},{},{}",
            r.seq,
            opt(r.stamps.hw),
            opt(r.stamps.sw),
            r.receipt,
            r.parsed,
            r.sent,
            opt(r.tx_sw),
            opt(r.tx_hw)
        );
    }

    eprintln!(
        "{} replies, {} with a hw stamp, {} with a sw stamp",
        records.len(),
        records.iter().filter(|r| r.stamps.hw.is_some()).count(),
        records.iter().filter(|r| r.stamps.sw.is_some()).count()
    );

    let d = |a: u64, b: u64| b as i64 - a as i64;
    summary(
        "hw -> sw (NIC to kernel)",
        records
            .iter()
            .filter_map(|r| Some(d(r.stamps.hw?, r.stamps.sw?))),
    );
    summary(
        "sw -> receipt (kernel to us)",
        records
            .iter()
            .filter_map(|r| Some(d(r.stamps.sw?, r.receipt))),
    );
    summary(
        "hw -> receipt (nic_to_userspace)",
        records
            .iter()
            .filter_map(|r| Some(d(r.stamps.hw?, r.receipt))),
    );
    summary(
        "receipt -> parsed",
        records.iter().map(|r| d(r.receipt, r.parsed)),
    );
    summary(
        "parsed -> sent",
        records.iter().map(|r| d(r.parsed, r.sent)),
    );
    summary(
        "hw -> sent (total)",
        records.iter().filter_map(|r| Some(d(r.stamps.hw?, r.sent))),
    );
    eprintln!(
        "{} with a tx sw stamp, {} with a tx hw stamp",
        records.iter().filter(|r| r.tx_sw.is_some()).count(),
        records.iter().filter(|r| r.tx_hw.is_some()).count()
    );
    summary(
        "parsed -> tx_sw (syscall to doorbell)",
        records.iter().filter_map(|r| Some(d(r.parsed, r.tx_sw?))),
    );
    summary(
        "tx_sw -> sent (doorbell to syscall return)",
        records.iter().filter_map(|r| Some(d(r.tx_sw?, r.sent))),
    );
    summary(
        "tx_sw -> tx_hw (true doorbell to wire)",
        records.iter().filter_map(|r| Some(d(r.tx_sw?, r.tx_hw?))),
    );
    summary(
        "sent -> tx_hw (syscall return to wire)",
        records.iter().filter_map(|r| Some(d(r.sent, r.tx_hw?))),
    );
    summary(
        "hw -> tx_hw (DUT wire to wire)",
        records
            .iter()
            .filter_map(|r| Some(d(r.stamps.hw?, r.tx_hw?))),
    );
}

fn summary(name: &str, values: impl Iterator<Item = i64>) {
    let mut v: Vec<i64> = values.collect();
    if v.is_empty() {
        eprintln!("{name}: no data");
        return;
    }
    v.sort_unstable();
    let p = |q: f64| v[((v.len() - 1) as f64 * q).round() as usize];
    eprintln!(
        "{name}: min {} / median {} / p99 {} / p99.9 {} / max {} ns",
        v[0],
        p(0.5),
        p(0.99),
        p(0.999),
        v[v.len() - 1]
    );
}

#[derive(Clone, Copy)]
struct RxStamps {
    hw: Option<u64>,
    sw: Option<u64>,
}

mod phc {
    fn get_phc_clock_id(interface: &str) -> Result<libc::clockid_t, std::io::Error> {
        use std::fs;
        use std::path::PathBuf;

        let ptp_path = PathBuf::from(format!("/sys/class/net/{}/device/ptp", interface));

        if let Ok(entries) = fs::read_dir(&ptp_path) {
            for entry in entries.flatten() {
                let ptp_name = entry.file_name();
                let ptp_device = format!("/dev/{}", ptp_name.to_string_lossy());

                // Open the PTP device and get its clock ID
                use std::os::unix::io::IntoRawFd;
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

    fn nanos_since_epoch_phc(clock_id: libc::clockid_t) -> u64 {
        unsafe {
            let mut ts: libc::timespec = std::mem::zeroed();
            libc::clock_gettime(clock_id, &mut ts);
            (ts.tv_sec as u64) * 1_000_000_000 + ts.tv_nsec as u64
        }
    }
}
