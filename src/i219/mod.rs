pub mod phy;

use std::io;
use std::ptr::{addr_of, read_volatile};
use std::time::Duration;

use crate::protoc;

use crate::bar::BarMapping;
use crate::dma::{DmaBuffer, DmaRegion};
use crate::i219::phy::led;
use crate::vfio::VfioDevice;
use phy::Phy;

// TODO: move this somewhere more appropriate.
const PTP_EV_PORT: u16 = 319;

const PAYLOAD_OFFSET: usize = PTP_OFFSET + protoc::PTP_HEADER_LEN;
const PTP_OFFSET: usize = UDP_OFFSET + protoc::UDP_HEADER_LEN;
const UDP_OFFSET: usize = IPV4_OFFSET + protoc::IPV4_HEADER_LEN;
const IPV4_OFFSET: usize = protoc::ETH_HEADER_LEN;

// txd
mod txd {}

#[repr(C)]
#[derive(Debug)]
struct RxRing<const N: usize> {
    ring: DmaRegion<RxDescriptorExtended>,
    bufs: DmaRegion<[u8; 2048]>,
    next_to_clean: usize,
}

struct RxPacket<'a> {
    data: &'a [u8],
    hw_timestamped: bool,
}

impl<const N: usize> RxRing<N> {
    const SIZE_OK: () = assert!(N.is_power_of_two() && N >= 8);

    fn desc_mut(&mut self, i: usize) -> &mut RxDescriptorExtended {
        unsafe { &mut (*self.ring.ptr_of(i)) }
    }

    fn new(ring: DmaRegion<RxDescriptorExtended>, bufs: DmaRegion<[u8; 2048]>) -> Self {
        let () = Self::SIZE_OK;
        let mut rx = Self {
            ring,
            bufs,
            next_to_clean: 0,
        };
        for i in 0..N {
            let iova = rx.bufs.iova_of(i);
            rx.desc_mut(i).set_iova(iova);
        }
        rx
    }

    fn claim(&self) -> Option<RxPacket<'_>> {
        let upper =
            unsafe { read_volatile(addr_of!((*self.ring.ptr_of(self.next_to_clean)).upper)) };
        if upper & 1 == 0 {
            return None;
        }
        let length = (upper >> 32) as u16 as usize;
        std::sync::atomic::fence(std::sync::atomic::Ordering::Acquire);
        let buf = unsafe { &*self.bufs.ptr_of(self.next_to_clean) };
        Some(RxPacket {
            data: &buf[0..length],
            hw_timestamped: upper & (1 << 8) != 0,
        })
    }

    // returns the slot just released, which is safe to write to RDT
    fn release(&mut self) -> u32 {
        let released = self.next_to_clean;
        let iova = self.bufs.iova_of(released);
        self.desc_mut(released).set_iova(iova);
        self.next_to_clean = (released + 1) & (N - 1);
        released as u32
    }
}

#[repr(C)]
#[derive(Debug)]
struct TxRing<const N: usize> {
    ring: DmaRegion<TxDescriptorExtended>,
    bufs: DmaRegion<[u8; 2048]>,
    next_to_use: usize,
}

impl<const N: usize> TxRing<N> {
    const SIZE_OK: () = assert!(N.is_power_of_two() && N >= 8);

    fn desc_mut(&mut self, i: usize) -> &mut TxDescriptorExtended {
        unsafe { &mut (*self.ring.ptr_of(i)) }
    }

    fn new(ring: DmaRegion<TxDescriptorExtended>, bufs: DmaRegion<[u8; 2048]>) -> Self {
        let () = Self::SIZE_OK;
        let mut tx = Self {
            ring,
            bufs,
            next_to_use: 0,
        };
        for i in 0..N {
            let iova = tx.bufs.iova_of(i);
            let desc = tx.desc_mut(i);
            desc.set_iova(iova);
            desc.upper |= 1 << 32;
        }
        tx
    }

    fn reserve(&mut self) -> Option<&mut [u8; 2048]> {
        let after = (self.next_to_use + 1) & (N - 1);
        let upper = unsafe { read_volatile(addr_of!((*self.ring.ptr_of(after)).upper)) };
        if upper & (1 << 32) == 0 {
            return None;
        }
        std::sync::atomic::fence(std::sync::atomic::Ordering::Acquire);
        Some(unsafe { &mut *self.bufs.ptr_of(self.next_to_use) })
    }

    fn commit(&mut self, len: usize, extra_flags: u64) -> u32 {
        let slot = self.next_to_use;
        let iova = self.bufs.iova_of(slot);
        let desc = self.desc_mut(slot);
        desc.set_iova(iova);
        desc.upper = (reg::TXD_CMD_DEXT
            | reg::TXD_DTYP_D
            | reg::TXD_CMD_RS
            | reg::TXD_CMD_EOP
            | reg::TXD_CMD_IFCS) as u64
            | extra_flags
            | len as u64;
        self.next_to_use = (slot + 1) & (N - 1);
        self.next_to_use as u32
    }
}

#[repr(C)]
#[derive(Debug)]
struct RxDescriptorExtended {
    lower: u64,
    upper: u64,
}

impl RxDescriptorExtended {
    fn set_iova(&mut self, iova: u64) {
        self.upper = 0;
        self.lower = iova;
    }
}

#[repr(C)]
#[derive(Debug)]
struct TxDescriptorExtended {
    lower: u64,
    upper: u64,
}

impl TxDescriptorExtended {
    fn set_iova(&mut self, iova: u64) {
        self.lower = iova;
        self.upper = 0;
    }
}

///* Transmit Descriptor */
//struct e1000_tx_desc {
//	__le64 buffer_addr;      /* Address of the descriptor's data buffer */
//	union {
//		__le32 data;
//		struct {
//			__le16 length;    /* Data buffer length */
//			u8 cso;	/* Checksum offset */
//			u8 cmd;	/* Descriptor control */
//		} flags;
//	} lower;
//	union {
//		__le32 data;
//		struct {
//			u8 status;     /* Descriptor status */
//			u8 css;	/* Checksum start */
//			__le16 special;
//		} fields;
//	} upper;
//};

mod reg {
    // Tx Corrupted Data Register?
    pub const IOSFPC: Register = 0x00F28;
    pub const IOSFPC_TX_CORRUPT_FIX: u32 = 0x00010000; // SPT/KBL erratum, from e1000e
    pub const TARC0_CB_MULTIQ_3_REQ: u32 = 0x30000000;
    pub const TARC0_CB_MULTIQ_2_REQ: u32 = 0x20000000;

    ///* Transmit Descriptor bit definitions */
    pub const TXD_DTYP_D: u32 = 0x00100000; /* Data Descriptor */
    //#define E1000_TXD_POPTS_IXSM 0x01       /* Insert IP checksum */
    //#define E1000_TXD_POPTS_TXSM 0x02       /* Insert TCP/UDP checksum */
    //#define E1000_TXD_CMD_EOP    0x01000000 /* End of Packet */
    pub const TXD_CMD_EOP: u32 = 0x01000000;
    //#define E1000_TXD_CMD_IFCS   0x02000000 /* Insert FCS (Ethernet CRC) */
    //#define E1000_TXD_CMD_IC     0x04000000 /* Insert Checksum */
    pub const TXD_CMD_RS: u32 = 0x08000000; /* Report Status */
    //#define E1000_TXD_CMD_RPS    0x10000000 /* Report Packet Sent */
    pub const TXD_CMD_DEXT: u32 = 0x20000000; /* Descriptor extension (0 = legacy) */
    //#define E1000_TXD_CMD_VLE    0x40000000 /* Add VLAN tag */
    //#define E1000_TXD_CMD_IDE    0x80000000 /* Enable Tidv register */
    //#define E1000_TXD_STAT_DD    0x00000001 /* Descriptor Done */
    //#define E1000_TXD_STAT_EC    0x00000002 /* Excess Collisions */
    //#define E1000_TXD_STAT_LC    0x00000004 /* Late Collisions */
    //#define E1000_TXD_STAT_TU    0x00000008 /* Transmit underrun */
    //#define E1000_TXD_CMD_TCP    0x01000000 /* TCP packet */
    //#define E1000_TXD_CMD_IP     0x02000000 /* IP packet */
    //#define E1000_TXD_CMD_TSE    0x04000000 /* TCP Seg enable */
    //#define E1000_TXD_STAT_TC    0x00000004 /* Tx Underrun */
    pub const TXD_EXTCMD_TSTAMP: u32 = 0x00000010; /* IEEE1588 Timestamp packet */
    //
    ///* Transmit Control */
    //#define E1000_TCTL_EN     0x00000002    /* enable Tx */
    //#define E1000_TCTL_PSP    0x00000008    /* pad short packets */
    //#define E1000_TCTL_CT     0x00000ff0    /* collision threshold */
    //#define E1000_TCTL_COLD   0x003ff000    /* collision distance */
    //#define E1000_TCTL_RTLC   0x01000000    /* Re-transmit on late collision */
    //#define E1000_TCTL_MULR   0x10000000    /* Multiple request support */
    pub type Register = usize;

    pub const RAH: Register = 0x5404;
    pub const RAL: Register = 0x5400;

    /// Rx descriptor base address low (low 32 bits)
    pub const RDBAL: Register = 0x2800;
    /// Rx descriptor base address high (high 32 bits)
    pub const RDBAH: Register = 0x2804;
    /// Rx descriptor length
    pub const RDLEN: Register = 0x2808;
    /// Rx descriptor head
    pub const RDH: Register = 0x2810;
    /// Rx descriptor tail
    pub const RDT: Register = 0x2818;

    pub const RCTL: Register = 0x00100;
    pub const RCTL_EN: u32 = 0x2;
    pub const RCTL_BAM: u32 = 0x8000;
    pub const RCTL_SECRC: u32 = 0x04000000;

    pub const RFCTL: Register = 0x05008; /* Receive Filter Control */
    pub const RFCTL_EXTEN: u32 = 0x00008000;

    pub const GPRC: usize = 0x04074; /* Good Packets Rx Count - R/clr */
    pub const BPRC: usize = 0x04078; /* Broadcast Packets Rx Count - R/clr */
    pub const MPRC: usize = 0x0407C; /* Multicast Packets Rx Count - R/clr */
    pub const MPC: usize = 0x04010; /* Missed Packet Count - R/clr */

    // timestamp
    pub const TIMINCA: Register = 0x0B608; /* Increment attributes register - RW */
    pub const INCPERIOD_24MHZ: u32 = 0x03;
    pub const INCVALUE_24MHZ: u32 = 0x7D;
    pub const INCVALUE_SHIFT_24MHZ: u32 = 0x0E;
    pub const INCVALUE_MASK: u32 = 0xFFFFFF;
    pub const INCPERIOD_SHIFT: u32 = 0x18;

    pub const TSYNCTXCTL: Register = 0xB614;
    pub const TSYNCTXCTL_ENABLED: u32 = 0x10;
    pub const TSYNCTXCTL_VALID: u32 = 0x01;

    // enable rx hw ts
    pub const TSYNCRXCTL: Register = 0xB620;
    pub const TSYNCRXCTL_ENABLED: u32 = 0x10;
    pub const TSYNCRXCTL_TYPE_MASK: u32 = 0xE;
    pub const TSYNCRXCTL_TYPE_ALL: u32 = 0x08;
    pub const ETH_P_1588: u32 = 0x88F7;

    pub const RXSTMPL: Register = 0x0B624; /* Rx timestamp Low - RO */
    pub const RXSTMPH: Register = 0x0B628; /* Rx timestamp High - RO */
    pub const RXMTRL: Register = 0xB634;
    pub const RXUDP: Register = 0xB638;

    // tx
    pub const TXSTMPL: Register = 0xB618;
    pub const TXSTMPH: Register = 0xB61C;

    // tx
    pub const TDBAL: Register = 0x03800;
    pub const TDBAH: Register = 0x03804;
    pub const TDLEN: Register = 0x03808;
    pub const TDH: Register = 0x03810;
    pub const TDT: Register = 0x03818;

    pub const TXDCTL_0: Register = 0x3828;
    pub const TXDCTL_1: Register = 0x3828 + 0x100;

    pub const TARC_0: Register = 0x3840;
    pub const TARC_1: Register = 0x3840 + 0x100;

    pub const TXD_CMD_IFCS: u32 = 0x02000000;

    // enable
    pub const TCTL: Register = 0x400;
    pub const TCTL_CT: u32 = 0xff0;
    pub const TCTL_PSP: u32 = 0x8;
    pub const TCTL_EN: u32 = 0x2;
    pub const CT_SHIFT: u32 = 4;
    pub const COLD_SHIFT: u32 = 12;
    pub const COLLISION_THRESHOLD: u32 = 15;
    pub const COLLISION_DISTANCE: u32 = 63;

    pub const STATUS: Register = 0x08;
    pub const STATUS_LU: u32 = 0x2;

    pub const SYSTIML: Register = 0x0B600; /* System time register Low - RO */
    pub const SYSTIMH: Register = 0x0B604; /* System time register High - RO */

    pub const CONTROL: Register = 0x00;
}

pub struct I219<const RX_RING_SIZE: usize, const TX_RING_SIZE: usize> {
    bar0: BarMapping,
    dma: DmaBuffer,
    vfio: VfioDevice,
    rx_ring: RxRing<RX_RING_SIZE>,
    tx_ring: TxRing<TX_RING_SIZE>,
    udp_endpoint: UdpEndpoint,

    // timestamps
    timestamping: bool,
    pub measurements: Vec<(Option<u64>, u64, u64, Option<u64>)>,
    waiting_tx: Option<usize>,

    pub tx_dropped: usize,

}

pub struct UdpEndpoint {
    pub remote_mac: [u8; 6],
    pub remote_ip: std::net::Ipv4Addr,
    pub remote_port: u16,
    pub local_ip: std::net::Ipv4Addr,
    pub local_port: u16,
}

impl<const RX_RING_SIZE: usize, const TX_RING_SIZE: usize> I219<RX_RING_SIZE, TX_RING_SIZE> {
    const RX_BATCH_SIZE: u32 = 32;
    const BATCH_OK: () = assert!(
        RX_RING_SIZE >= Self::RX_BATCH_SIZE as usize && Self::RX_BATCH_SIZE.is_power_of_two()
    );

    pub fn new(
        vfio: VfioDevice,
        udp_endpoint: UdpEndpoint,
        timestamping: bool,
    ) -> Result<Self, DriverError> {
        let () = Self::BATCH_OK;

        let bar0 = vfio.map_bar(0).map_err(|_| DriverError::BarMapFail(0))?;

        vfio.enable_device()
            .map_err(|_| DriverError::CouldntEnable)?;
        vfio.enable_bus_mastering()
            .map_err(|_| DriverError::BusMasterFailed)?;

        let mut dma = DmaBuffer::new().map_err(|e| {
            eprintln!("{:?}", e);
            DriverError::DmaFailed
        })?;

        vfio.map_dma_buffer(&dma).map_err(|e| {
            eprintln!("{:?}", e);
            DriverError::DmaFailed
        })?;

        let rx_ring = Self::create_rx_ring(&mut dma)?;
        Self::setup_rx_ring(&bar0, &rx_ring);

        let tx_ring = Self::create_tx_ring(&mut dma)?;
        Self::setup_tx_ring(&bar0, &tx_ring);

        let driver = Self {
            vfio,
            bar0,
            dma,
            rx_ring,
            tx_ring,
            udp_endpoint,

            timestamping,
            measurements: if timestamping {
                Vec::with_capacity(300_000)
            } else {
                Vec::new()
            },
            waiting_tx: None,
            tx_dropped: 0,
        };

        driver.initialise_tx_headers::<TX_RING_SIZE>();

        if driver.timestamping {
            driver.configure_hw_timestamp()?;
        }

        Ok(driver)
    }

    fn setup_tx_ring<const N: usize>(bar0: &BarMapping, tx_ring: &TxRing<N>) {
        let tx_iova = tx_ring.ring.iova();
        bar0.write32(reg::TDBAL, tx_iova as u32);
        bar0.write32(reg::TDBAH, (tx_iova >> 32) as u32);
        bar0.write32(reg::TDLEN, 16 * N as u32);
        bar0.write32(reg::TDH, 0);
        bar0.write32(reg::TDT, 0);
    }

    fn create_tx_ring<const N: usize>(dma: &mut DmaBuffer) -> Result<TxRing<N>, DriverError> {
        let ring: crate::dma::DmaRegion<TxDescriptorExtended> =
            dma.alloc_aligned(N, 4096).map_err(|e| {
                eprintln!("{:?}", e);
                DriverError::DmaFailed
            })?;

        let bufs: crate::dma::DmaRegion<[u8; 2048]> = dma.alloc(N).unwrap();

        Ok(TxRing::new(ring, bufs))
    }

    fn initialise_tx_headers<const N: usize>(&self) {
        // build the packet
        for i in 0..N {
            let b = unsafe { &mut *self.tx_ring.bufs.ptr_of(i) };
            let mut eth = protoc::EthFrame::new_unchecked(b);
            eth.set_src(self.get_mac());
            eth.set_dst(self.udp_endpoint.remote_mac);
            eth.set_eth_type(0x0800);
            let mut ip = protoc::Ipv4Frame::new_unchecked(eth.payload_mut());
            ip.set_header_len(20);
            ip.set_total_len(1500);
            ip.set_dst_ip(self.udp_endpoint.remote_ip.octets());
            ip.set_src_ip(self.udp_endpoint.local_ip.octets());
            ip.set_protocol(17);
            ip.set_version(4);
            ip.set_ttl(64);

            let mut udp = protoc::UdpFrame::new_unchecked(ip.payload_mut());
            udp.set_length(1480);
            udp.set_dst_port(self.udp_endpoint.remote_port);
            udp.set_src_port(self.udp_endpoint.local_port);

            let mut ptp = protoc::PtpHeader::new_unchecked(udp.payload_mut());
            ptp.clear_rest_of_header();
            ptp.set_ts_message_type(1);
            ptp.set_version(2);
            ptp.set_message_length(1446);
        }
    }

    fn setup_rx_ring<const N: usize>(bar0: &BarMapping, rx_ring: &RxRing<N>) {
        let rx_iova = rx_ring.ring.iova();
        bar0.write32(reg::RDBAL, rx_iova as u32);
        bar0.write32(reg::RDBAH, (rx_iova >> 32) as u32);
        bar0.write32(reg::RDLEN, 16 * N as u32);
        bar0.write32(reg::RDH, 0);
        std::sync::atomic::fence(std::sync::atomic::Ordering::Release);
        bar0.write32(reg::RDT, (N - 1) as u32);
    }

    fn create_rx_ring<const N: usize>(dma: &mut DmaBuffer) -> Result<RxRing<N>, DriverError> {
        let rings: crate::dma::DmaRegion<RxDescriptorExtended> = dma
            .alloc_aligned(N, 4096)
            .map_err(|_| DriverError::DmaFailed)?;
        let bufs: crate::dma::DmaRegion<[u8; 2048]> = dma.alloc(N).unwrap();

        Ok(RxRing::new(rings, bufs))
    }

    pub fn get_mac(&self) -> [u8; 6] {
        let mut output = [0u8; 6];
        let mac_addr: u64 =
            (self.bar0.read32(reg::RAH) as u64) << 32 | self.bar0.read32(reg::RAL) as u64;
        output.copy_from_slice(&mac_addr.to_le_bytes()[0..6]);
        output
    }

    fn bring_up_link(&mut self) -> Result<(), DriverError> {
        {
            let mut phy = self.get_phy();
            let g = phy.lock().unwrap();
            let oem = g.read_hv(1, 0, 25).unwrap();
            g.write_hv(
                1,
                0,
                25,
                (oem & !(phy::reg::HV_OEM_BITS_LPLU | phy::reg::HV_OEM_BITS_GBE_DIS))
                    | phy::reg::HV_OEM_BITS_RESTART_AN,
            )
            .unwrap();
        }

        for _ in 0..50 {
            if self.bar0.read32(reg::STATUS) & reg::STATUS_LU != 0 {
                return Ok(());
            }

            std::thread::sleep(Duration::from_millis(100));
        }
        Err(DriverError::Timeout)
    }

    fn dump_link(&mut self) {
        {
            let mut phy = self.get_phy();
            let g = phy.lock().unwrap();
            let oem = g.read_hv(1, 0, 25).unwrap();
            eprintln!("OEM: {:04x}", oem);
            let bmcr = g.read_hv(2, 0, 0).unwrap();
            g.write_hv(2, 0, 0, 1 << 15 | bmcr).unwrap();

            std::thread::sleep(Duration::from_secs(5));

            let bmsr = g.read_hv(2, 0, 1).unwrap();
            eprintln!("BMCR: {:04x}", bmcr);
            eprintln!("BMSR: {:04x}", bmsr);
            let bmsr = g.read_hv(2, 0, 1).unwrap();
            eprintln!("BMSR: {:04x}", bmsr);

            let oem = g.read_hv(1, 0, 25).unwrap();
            eprintln!("OEM: {:04x}", oem);

            let autoneg = g.read_hv(2, 0, 4).unwrap();
            eprintln!("AUTONEG: {:04x}", autoneg);
            let linkpa = g.read_hv(2, 0, 5).unwrap();
            eprintln!("LINKPA: {:04x}", linkpa);
            let baset_ctrl = g.read_hv(2, 0, 9).unwrap();
            eprintln!("1000baset ctrl: {:04x}", baset_ctrl);
            let baset_status = g.read_hv(2, 0, 10).unwrap();
            eprintln!("1000baset status: {:04x}", baset_status);

            eprintln!("DAHH {:04x}", g.read_hv(1, 776, 19).unwrap());
        }
        println!("STATUS {:#04b}", self.bar0.read32(0x8) & 0xC0);
        println!("STATUS {:#010x}", self.bar0.read32(0x8));
    }

    pub fn start(&mut self) -> Result<(), DriverError> {
        self.bring_up_link()?;
        self.enable_rx();
        self.enable_tx();
        //self.dump_link();
        Ok(())
    }

    fn enable_tx(&mut self) {
        // tx dc 0 and 1
        let txdctl_0 = self.bar0.read32(reg::TXDCTL_0);
        self.bar0.write32(reg::TXDCTL_0, txdctl_0 | 1 << 22);

        let txdctl_1 = self.bar0.read32(reg::TXDCTL_1);
        self.bar0.write32(reg::TXDCTL_1, txdctl_1 | 1 << 22);

        // tarc 0 and 1
        let tarc_0 = self.bar0.read32(reg::TARC_0);
        let tarc_0 = (tarc_0 | 1 << 23 | 1 << 24 | 1 << 26 | 1 << 27) & !reg::TARC0_CB_MULTIQ_3_REQ
            | reg::TARC0_CB_MULTIQ_2_REQ;
        self.bar0.write32(reg::TARC_0, tarc_0);

        let tarc_1 = self.bar0.read32(reg::TARC_1);
        self.bar0
            .write32(reg::TARC_1, tarc_1 | 1 << 24 | 1 << 26 | 1 << 30 | 1 << 28);

        let iosfpc = self.bar0.read32(reg::IOSFPC);
        self.bar0
            .write32(reg::IOSFPC, iosfpc | reg::IOSFPC_TX_CORRUPT_FIX);

        // enable
        let mut tctl = self.bar0.read32(reg::TCTL);
        tctl &= !reg::TCTL_CT;
        tctl |= reg::TCTL_PSP
            | reg::TCTL_EN
            | (reg::COLLISION_DISTANCE << reg::COLD_SHIFT)
            | (reg::COLLISION_THRESHOLD << reg::CT_SHIFT);
        self.bar0.write32(reg::TCTL, tctl);
        println!("{:08x}", self.bar0.read32(reg::TCTL));
    }

    fn enable_rx(&mut self) {
        let rfctl = self.bar0.read32(reg::RFCTL);
        self.bar0.write32(reg::RFCTL, rfctl | reg::RFCTL_EXTEN);

        let rctl = self.bar0.read32(reg::RCTL);
        self.bar0.write32(
            reg::RCTL,
            rctl | reg::RCTL_EN | reg::RCTL_BAM | reg::RCTL_SECRC,
        );
        println!("{:08x}", self.bar0.read32(reg::RCTL));
    }

    fn get_phy(&mut self) -> Phy<'_> {
        Phy::new(&mut self.bar0)
    }

    pub fn get_stats(&mut self) -> (u32, u32, u32, u32) {
        (
            self.bar0.read32(reg::GPRC),
            self.bar0.read32(reg::MPC),
            self.bar0.read32(reg::MPRC),
            self.bar0.read32(reg::BPRC),
        )
    }

    pub fn blink_led(&mut self) {
        let mut phy = self.get_phy();
        led::blink_led(&mut phy);
    }

    pub fn bench_mmio_reads(&self, n: u32) {
        //for (name, r) in [("STATUS", reg::STATUS), ("SYSTIML", reg::SYSTIML)] {
        for (name, r) in [
            ("STATUS", reg::STATUS),
            ("RCTL", reg::RCTL),
            ("TIMINCA", reg::TIMINCA),
            ("SYSTIML", reg::SYSTIML),
            ("SYSTIMH", reg::SYSTIMH),
            ("RXSTMPL", reg::RXSTMPL),
            ("RXSTMPH", reg::RXSTMPH),
            ("TXSTMPL", reg::TXSTMPL),
            ("TXSTMPH", reg::TXSTMPH),
        ] {
            let start = std::time::Instant::now();
            for _ in 0..n {
                self.bar0.read32(r);
            }
            let ns = start.elapsed().as_nanos() as f64 / n as f64;
            println!("{name}: {ns:.0} ns per read ({n} reads)");
        }
    }

    fn get_systime(&self) -> u64 {
        let systiml = self.bar0.read32(reg::SYSTIML);
        let systimh = self.bar0.read32(reg::SYSTIMH) as u64;

        if systiml >= u32::MAX - reg::INCVALUE_MASK {
            let systiml2 = self.bar0.read32(reg::SYSTIML);

            if systiml as u64 | systimh << 32 > systimh << 32 | systiml2 as u64 {
                return (self.bar0.read32(reg::SYSTIMH) as u64) << 32 | systiml2 as u64;
            }
        }
        systiml as u64 | systimh << 32
    }

    #[inline]
    fn get_timestamp(&self, tt: TimestampType) -> u64 {
        let raw = match tt {
            TimestampType::SystemClock => self.get_systime(),
            //TimestampType::SystemClock => {
            //    self.bar0.read32(reg::SYSTIML) as u64
            //        | (self.bar0.read32(reg::SYSTIMH) as u64) << 32
            //}
            TimestampType::Rx => {
                self.bar0.read32(reg::RXSTMPL) as u64
                    | (self.bar0.read32(reg::RXSTMPH) as u64) << 32
            }
            TimestampType::Tx => {
                self.bar0.read32(reg::TXSTMPL) as u64
                    | (self.bar0.read32(reg::TXSTMPH) as u64) << 32
            }
        };
        raw >> reg::INCVALUE_SHIFT_24MHZ
    }

    pub fn poll<F: FnMut(&[u8], &mut TxBuf<'_>)>(&mut self, mut f: F) {
        let Some(pkt) = self.rx_ring.claim() else {
            // collect the TX timestamp if one is pending
            if let Some(i) = self.waiting_tx {
                if self.bar0.read32(reg::TSYNCTXCTL) & reg::TSYNCTXCTL_VALID != 0 {
                    self.measurements[i].3 = Some(self.get_timestamp(TimestampType::Tx));
                    self.waiting_tx = None;
                }
            }
            return;
        };

        let mut measurement = (None, 0, 0, None);
        if self.timestamping {
            if pkt.hw_timestamped {
                measurement.0 = Some(self.get_timestamp(TimestampType::Rx));
            }
            measurement.1 = self.get_timestamp(TimestampType::SystemClock);
        }

        'pkt: {
            let Some(rx_data) = parse_udp(pkt.data, self.udp_endpoint.local_port) else {
                break 'pkt;
            };

            // only take a TX slot once we know the packet is for us
            let Some(buf) = self.tx_ring.reserve() else {
                self.tx_dropped += 1;
                break 'pkt;
            };

            let mut tx_buf = TxBuf::new(&mut buf[PAYLOAD_OFFSET..protoc::ETH_HEADER_LEN + 1500]);
            f(rx_data, &mut tx_buf);
            let written = tx_buf.len();
            if written == 0 {
                break 'pkt;
            }

            let mut ptp = protoc::PtpHeader::new_unchecked(&mut buf[PTP_OFFSET..]);
            ptp.set_message_length((protoc::PTP_HEADER_LEN + written) as u16);
            let mut udp = protoc::UdpFrame::new_unchecked(&mut buf[UDP_OFFSET..]);
            udp.set_length((protoc::PTP_HEADER_LEN + protoc::UDP_HEADER_LEN + written) as u16);
            let mut ip = protoc::Ipv4Frame::new_unchecked(&mut buf[IPV4_OFFSET..]);
            ip.set_total_len((PAYLOAD_OFFSET - IPV4_OFFSET + written) as u16);
            ip.set_header_checksum();

            let mut flags = 0;
            if self.timestamping && self.waiting_tx.is_none() {
                self.waiting_tx = Some(self.measurements.len());
                flags |= (reg::TXD_EXTCMD_TSTAMP as u64) << 32;
            }

            let tail = self.tx_ring.commit(PAYLOAD_OFFSET + written, flags);
            std::sync::atomic::fence(std::sync::atomic::Ordering::Release);
            self.bar0.write32(reg::TDT, tail);

            if self.timestamping {
                measurement.2 = self.get_timestamp(TimestampType::SystemClock);
                self.measurements.push(measurement);
            }
        }

        let tail = self.rx_ring.release();
        if tail & (Self::RX_BATCH_SIZE - 1) == 0 {
            std::sync::atomic::fence(std::sync::atomic::Ordering::Release);
            self.bar0.write32(reg::RDT, tail);
        }
    }

    fn configure_hw_timestamp(&self) -> Result<(), DriverError> {
        let base_timinca = (reg::INCPERIOD_24MHZ << reg::INCPERIOD_SHIFT)
            | ((reg::INCVALUE_24MHZ << reg::INCVALUE_SHIFT_24MHZ) & reg::INCVALUE_MASK);
        self.bar0.write32(reg::TIMINCA, base_timinca);

        // enable tx ts
        let regval = self.bar0.read32(reg::TSYNCTXCTL);
        self.bar0
            .write32(reg::TSYNCTXCTL, regval | reg::TSYNCTXCTL_ENABLED);
        // do the check
        if self.bar0.read32(reg::TSYNCTXCTL) & (reg::TSYNCTXCTL_ENABLED) == 0 {
            return Err(DriverError::HwTimestampFailed);
        }

        // enable rx hw ts
        let mut regval = self.bar0.read32(reg::TSYNCRXCTL);
        regval &= !(reg::TSYNCRXCTL_ENABLED | reg::TSYNCRXCTL_TYPE_MASK);
        regval |= reg::TSYNCRXCTL_ENABLED | reg::TSYNCRXCTL_TYPE_ALL;
        self.bar0.write32(reg::TSYNCRXCTL, regval);
        // do the check
        if self.bar0.read32(reg::TSYNCRXCTL) & (reg::TSYNCRXCTL_ENABLED | reg::TSYNCRXCTL_TYPE_MASK)
            != (regval & (reg::TSYNCRXCTL_ENABLED | reg::TSYNCRXCTL_TYPE_MASK))
        {
            return Err(DriverError::HwTimestampFailed);
        }

        // This
        self.bar0.write32(reg::RXMTRL, reg::ETH_P_1588); // tells nic to look for PTP 0x88F7

        // is l4
        self.bar0.write32(reg::RXUDP, PTP_EV_PORT.to_be() as u32); // might not be need UDP319 for PTP

        // flush??
        self.bar0.read32(reg::STATUS);

        // clear valid
        self.bar0.read32(reg::RXSTMPH);
        self.bar0.read32(reg::TXSTMPH);

        Ok(())
    }
}

enum TimestampType {
    SystemClock,
    Rx,
    Tx,
}

#[derive(Debug)]
pub enum DriverError {
    BarMapFail(u32),
    BusMasterFailed,
    Timeout,
    DmaFailed,
    CouldntEnable,
    HwTimestampFailed,
}

pub struct TxBuf<'a> {
    buf: &'a mut [u8],
    length: usize,
}

impl<'a> TxBuf<'a> {
    fn new(buf: &'a mut [u8]) -> Self {
        Self { buf, length: 0 }
    }

    pub fn len(&self) -> usize {
        self.length
    }

    pub fn truncate(&mut self, idx: usize) {
        self.length = self.length.min(idx);
    }
}

impl<'a> io::Write for TxBuf<'a> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.buf.len() - self.length < buf.len() {
            return Err(std::io::ErrorKind::WriteZero.into());
        }

        self.buf[self.length..self.length + buf.len()].copy_from_slice(buf);
        self.length += buf.len();
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn parse_udp<'a>(data: &'a [u8], udp_port: u16) -> Option<&'a [u8]> {
    let Ok(eth) = protoc::EthFrame::new_checked(data) else {
        return None;
    };
    if eth.eth_type() != 0x0800 {
        return None;
    }
    let Ok(ip) = protoc::Ipv4Frame::new_checked(eth.into_payload()) else {
        return None;
    };
    if ip.protocol() != 17 {
        return None;
    }
    let Ok(udp) = protoc::UdpFrame::new_checked(ip.into_payload()) else {
        return None;
    };
    if udp.dst_port() != udp_port {
        return None;
    }
    Some(udp.into_payload())
}
