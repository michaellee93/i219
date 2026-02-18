use std::os::unix::io::AsRawFd;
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


#[derive(Clone, Copy)]
struct RxStamps { hw: Option<u64>, sw: Option<u64> }
use birdtracker::{birds::{BirdType, NaiveMessageParser}, camera};
use std::{io::Write, net::UdpSocket};
fn main() {
    configure_nic_timestamping("enp0s31f6").unwrap();
    let socket = UdpSocket::bind("10.0.0.1:6970").unwrap();
    enable_hardware_timestamping(&socket).unwrap();
    let mut rx_buf = [0u8; 1024];
    let mut tx_buf = [0u8; 512];
    loop {
        let (amt, stamps) = recv_with_timestamp(&socket, &mut rx_buf).unwrap();
        let receipt = nanos_since_epoch();
        let mut parser = NaiveMessageParser::new(&rx_buf[..amt]);
        while let Some(result) = parser.parse() {
            let parsed = nanos_since_epoch();
            if let Ok(msg) = result {
                if let BirdType::Unknown = msg.bird_type {
                    let rent = camera::Message { seq: msg.seq, timestamp: msg.timestamp, camera_id: 0, rent_seconds: 900 };
                    let mut cursor = &mut tx_buf[..];
                    writeln!(cursor, "{rent}").unwrap();
                    let n = 512 - cursor.len();
                    socket.send_to(&tx_buf[..n], "10.0.0.69:8000").unwrap();
                    let sent = nanos_since_epoch();
                    if let Some(hw) = stamps.hw { println!("nic_to_userspace: {}ns, receipt_to_parse: {}ns, parse_to_action: {}ns", receipt as i64 - hw as i64, parsed as i64 - receipt as i64, sent as i64 - parsed as i64); }
                }
            }
        }
    }
}
