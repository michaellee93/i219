use core::ops::Range;

type Field = Range<usize>;

pub use eth::HEADER_LEN as ETH_HEADER_LEN;
pub use ipv4::MIN_HEADER_LEN as IPV4_HEADER_LEN;
pub use ptp::HEADER_LEN as PTP_HEADER_LEN;
pub use udp::HEADER_LEN as UDP_HEADER_LEN;

mod eth {
    use super::Field;

    pub const DST: Field = 0..6;
    pub const SRC: Field = 6..12;
    pub const ETHTYPE: Field = 12..14;
    pub const HEADER_LEN: usize = 14;
}

mod ipv4 {
    use super::Field;

    pub const VER_IHL: usize = 0;
    pub const DSCP_ECN: usize = 1;
    pub const LENGTH: Field = 2..4;
    pub const ID: Field = 4..6;
    pub const FLAGS_FRAGOFF: Field = 6..8;
    pub const TTL: usize = 8;
    pub const PROTOCOL: usize = 9;
    pub const HEADER_CHECKSUM: Field = 10..12;
    pub const SRC_IP: Field = 12..16;
    pub const DST_IP: Field = 16..20;
    pub const MIN_HEADER_LEN: usize = 20;
}

mod udp {
    use super::Field;

    pub const SRC_PORT: Field = 0..2;
    pub const DST_PORT: Field = 2..4;
    pub const LENGTH: Field = 4..6;
    pub const CHECKSUM: Field = 6..8;
    pub const HEADER_LEN: usize = 8;
}

mod icmp {
    use super::Field;
    pub const TYPE: usize = 0;
    pub const CODE: usize = 1;
    pub const CHECKSUM: Field = 2..4;
    #[allow(dead_code)]
    pub const REST_OF_HEADER: Field = 4..8;
    pub const HEADER_LEN: usize = 8;
}

mod ptp {
    use super::Field;

    pub const TRANSMIT_SPECIFIC_MESSAGE_TYPE: usize = 0;
    pub const VERSION_PTP: usize = 1;
    pub const MESSAGE_LENGTH: Field = 2..4;
    pub const REST_OF_HEADER: Field = 4..34;
    pub const HEADER_LEN: usize = 34;
}

pub struct PtpHeader<T: AsRef<[u8]>> {
    buf: T,
}

impl<T: AsRef<[u8]> + AsMut<[u8]>> PtpHeader<T> {
    pub fn new_unchecked(buf: T) -> Self {
        Self { buf }
    }

    pub fn set_ts_message_type(&mut self, ts_mt: u8) {
        self.buf.as_mut()[ptp::TRANSMIT_SPECIFIC_MESSAGE_TYPE] = ts_mt;
    }

    pub fn set_version(&mut self, version: u8) {
        self.buf.as_mut()[ptp::VERSION_PTP] = version;
    }

    pub fn set_message_length(&mut self, length: u16) {
        self.buf.as_mut()[ptp::MESSAGE_LENGTH].copy_from_slice(&length.to_be_bytes());
    }

    pub fn clear_rest_of_header(&mut self) {
        self.buf.as_mut()[ptp::REST_OF_HEADER].copy_from_slice(&[0u8; 30]);
    }

    pub fn payload_mut(&mut self) -> &mut [u8] {
        &mut self.buf.as_mut()[ptp::HEADER_LEN..]
    }
}

#[derive(Debug)]
pub enum Error {
    Truncated,
    Malformed,
}

pub struct EthFrame<T: AsRef<[u8]>> {
    buf: T,
}

impl<T: AsRef<[u8]>> EthFrame<T> {
    pub fn new_checked(buf: T) -> Result<Self, Error> {
        if buf.as_ref().len() < eth::HEADER_LEN {
            return Err(Error::Truncated);
        }
        Ok(Self { buf })
    }

    pub fn dst(&self) -> [u8; 6] {
        self.buf.as_ref()[eth::DST].try_into().unwrap()
    }

    pub fn src(&self) -> [u8; 6] {
        self.buf.as_ref()[eth::SRC].try_into().unwrap()
    }

    pub fn eth_type(&self) -> u16 {
        u16::from_be_bytes(self.buf.as_ref()[eth::ETHTYPE].try_into().unwrap())
    }

    pub fn payload(&self) -> &[u8] {
        &self.buf.as_ref()[eth::HEADER_LEN..]
    }
}

impl<'a> EthFrame<&'a [u8]> {
    pub fn into_payload(self) -> &'a [u8] {
        &self.buf[eth::HEADER_LEN..]
    }
}

impl<T: AsRef<[u8]> + AsMut<[u8]>> EthFrame<T> {
    pub fn new_unchecked(buf: T) -> Self {
        Self { buf }
    }

    pub fn set_dst(&mut self, dst: [u8; 6]) {
        self.buf.as_mut()[eth::DST].copy_from_slice(&dst);
    }

    pub fn set_src(&mut self, src: [u8; 6]) {
        self.buf.as_mut()[eth::SRC].copy_from_slice(&src);
    }

    pub fn set_eth_type(&mut self, ethtype: u16) {
        self.buf.as_mut()[eth::ETHTYPE].copy_from_slice(&ethtype.to_be_bytes());
    }

    pub fn payload_mut(&mut self) -> &mut [u8] {
        &mut self.buf.as_mut()[eth::HEADER_LEN..]
    }
}

pub struct Ipv4Frame<T: AsRef<[u8]>> {
    buf: T,
}

impl<T: AsRef<[u8]>> Ipv4Frame<T> {
    pub fn new_checked(buf: T) -> Result<Self, Error> {
        let b = buf.as_ref();
        if b.len() < ipv4::MIN_HEADER_LEN {
            return Err(Error::Truncated);
        }
        let s = Self { buf };
        if s.version() != 4 {
            return Err(Error::Malformed); // should fix this
        }
        let hl = s.header_len() as usize;
        let total = s.total_len() as usize;
        if hl < ipv4::MIN_HEADER_LEN || total < hl || s.buf.as_ref().len() < total {
            return Err(Error::Malformed);
        }
        Ok(s)
    }

    pub fn version(&self) -> u8 {
        self.buf.as_ref()[ipv4::VER_IHL] >> 4
    }
    pub fn header_len(&self) -> u8 {
        (self.buf.as_ref()[ipv4::VER_IHL] & 0xF) * 4
    }
    pub fn total_len(&self) -> u16 {
        u16::from_be_bytes(self.buf.as_ref()[ipv4::LENGTH].try_into().unwrap())
    }
    pub fn protocol(&self) -> u8 {
        self.buf.as_ref()[ipv4::PROTOCOL]
    }

    pub fn src_ip(&self) -> [u8; 4] {
        self.buf.as_ref()[ipv4::SRC_IP].try_into().unwrap()
    }
    pub fn dst_ip(&self) -> [u8; 4] {
        self.buf.as_ref()[ipv4::DST_IP].try_into().unwrap()
    }

    pub fn payload(&self) -> &[u8] {
        let hl = self.header_len() as usize;
        let len = self.total_len() as usize;
        &self.buf.as_ref()[hl..len]
    }
}

impl<'a> Ipv4Frame<&'a [u8]> {
    pub fn into_payload(self) -> &'a [u8] {
        let hl = self.header_len() as usize;
        let len = self.total_len() as usize;
        &self.buf[hl..len]
    }
}

impl<T: AsRef<[u8]> + AsMut<[u8]>> Ipv4Frame<T> {
    pub fn new_unchecked(buf: T) -> Self {
        Self { buf }
    }

    // version and IHL share a byte, so each setter preserves the other nibble
    pub fn set_version(&mut self, version: u8) {
        let b = &mut self.buf.as_mut()[ipv4::VER_IHL];
        *b = (*b & 0x0F) | (version << 4);
    }

    // takes bytes (like header_len()), stored as 32-bit words
    pub fn set_header_len(&mut self, len: u8) {
        let b = &mut self.buf.as_mut()[ipv4::VER_IHL];
        *b = (*b & 0xF0) | ((len / 4) & 0x0F);
    }

    pub fn set_dscp_ecn(&mut self, v: u8) {
        self.buf.as_mut()[ipv4::DSCP_ECN] = v;
    }

    pub fn set_total_len(&mut self, len: u16) {
        self.buf.as_mut()[ipv4::LENGTH].copy_from_slice(&len.to_be_bytes());
    }

    pub fn set_id(&mut self, id: u16) {
        self.buf.as_mut()[ipv4::ID].copy_from_slice(&id.to_be_bytes());
    }

    pub fn set_flags_fragoff(&mut self, v: u16) {
        self.buf.as_mut()[ipv4::FLAGS_FRAGOFF].copy_from_slice(&v.to_be_bytes());
    }

    pub fn set_ttl(&mut self, ttl: u8) {
        self.buf.as_mut()[ipv4::TTL] = ttl;
    }

    pub fn set_protocol(&mut self, protocol: u8) {
        self.buf.as_mut()[ipv4::PROTOCOL] = protocol;
    }

    pub fn set_header_checksum(&mut self) {
        self.buf.as_mut()[ipv4::HEADER_CHECKSUM].fill(0);
        let sum = checksum(&self.buf.as_ref()[0..(self.header_len() as usize)]);
        self.buf.as_mut()[ipv4::HEADER_CHECKSUM].copy_from_slice(&sum.to_be_bytes());
    }

    pub fn set_src_ip(&mut self, ip: [u8; 4]) {
        self.buf.as_mut()[ipv4::SRC_IP].copy_from_slice(&ip);
    }

    pub fn set_dst_ip(&mut self, ip: [u8; 4]) {
        self.buf.as_mut()[ipv4::DST_IP].copy_from_slice(&ip);
    }

    pub fn payload_mut(&mut self) -> &mut [u8] {
        let hl = self.header_len() as usize;
        let len = self.total_len() as usize;
        &mut self.buf.as_mut()[hl..len]
    }
}

pub struct UdpFrame<T: AsRef<[u8]>> {
    buf: T,
}

impl<T: AsRef<[u8]>> UdpFrame<T> {
    pub fn new_checked(buf: T) -> Result<Self, Error> {
        if buf.as_ref().len() < udp::HEADER_LEN {
            return Err(Error::Truncated);
        }
        let u = Self { buf };
        let l = u.length() as usize;
        if l < udp::HEADER_LEN || l > u.buf.as_ref().len() {
            return Err(Error::Truncated);
        }
        Ok(u)
    }

    pub fn src_port(&self) -> u16 {
        u16::from_be_bytes(self.buf.as_ref()[udp::SRC_PORT].try_into().unwrap())
    }

    pub fn dst_port(&self) -> u16 {
        u16::from_be_bytes(self.buf.as_ref()[udp::DST_PORT].try_into().unwrap())
    }

    pub fn length(&self) -> u16 {
        u16::from_be_bytes(self.buf.as_ref()[udp::LENGTH].try_into().unwrap())
    }

    pub fn payload(&self) -> &[u8] {
        &self.buf.as_ref()[udp::HEADER_LEN..(self.length() as usize)]
    }
}

impl<'a> UdpFrame<&'a [u8]> {
    pub fn into_payload(self) -> &'a [u8] {
        let len = self.length() as usize;
        &self.buf[udp::HEADER_LEN..len]
    }
}

impl<T: AsRef<[u8]> + AsMut<[u8]>> UdpFrame<T> {
    pub fn new_unchecked(buf: T) -> Self {
        Self { buf }
    }

    pub fn set_src_port(&mut self, port: u16) {
        self.buf.as_mut()[udp::SRC_PORT].copy_from_slice(&port.to_be_bytes());
    }

    pub fn set_dst_port(&mut self, port: u16) {
        self.buf.as_mut()[udp::DST_PORT].copy_from_slice(&port.to_be_bytes());
    }

    pub fn set_length(&mut self, len: u16) {
        self.buf.as_mut()[udp::LENGTH].copy_from_slice(&len.to_be_bytes());
    }

    // 0 = no checksum, which IPv4 allows for UDP
    pub fn set_checksum(&mut self, sum: u16) {
        self.buf.as_mut()[udp::CHECKSUM].copy_from_slice(&sum.to_be_bytes());
    }

    pub fn payload_mut(&mut self) -> &mut [u8] {
        let len = self.length() as usize;
        &mut self.buf.as_mut()[udp::HEADER_LEN..len]
    }
}

pub struct IcmpFrame<T: AsRef<[u8]>> {
    buf: T,
}

impl<T: AsRef<[u8]>> IcmpFrame<T> {
    pub fn new_checked(buf: T) -> Result<Self, Error> {
        if buf.as_ref().len() < icmp::HEADER_LEN {
            return Err(Error::Truncated);
        }
        Ok(Self { buf })
    }

    pub fn icmp_type(&self) -> u8 {
        self.buf.as_ref()[icmp::TYPE]
    }

    pub fn code(&self) -> u8 {
        self.buf.as_ref()[icmp::CODE]
    }

    pub fn checksum(&self) -> u16 {
        u16::from_be_bytes(self.buf.as_ref()[icmp::CHECKSUM].try_into().unwrap())
    }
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
