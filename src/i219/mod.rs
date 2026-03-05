pub mod phy;

use core::time;
use std::io;
use std::os::fd::AsRawFd;
use std::ptr::{addr_of, read_volatile};
use std::time::Duration;

use crate::bar::BarMapping;
use crate::dma::{DmaBuffer, DmaRegion};
use crate::i219::phy::led;
use crate::i219::reg::{
    Register, INCPERIOD_24MHZ, INCPERIOD_SHIFT, INCVALUE_24MHZ, INCVALUE_MASK, INCVALUE_SHIFT_24MHZ,
};
use crate::vfio::VfioDevice;
use phy::Phy;

// TODO: move this somewhere more appropriate.
const PTP_EV_PORT: u16 = 319;

#[repr(C)]
#[derive(Debug)]
struct RxRing<const N: usize> {
    ring: DmaRegion<RxDescriptorExtended>,
    bufs: DmaRegion<[u8; 2048]>,
    next_to_clean: usize,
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

    fn claim(&mut self) -> Option<&[u8]> {
        let upper =
            unsafe { read_volatile(addr_of!((*self.ring.ptr_of(self.next_to_clean)).upper)) };
        if upper & 1 == 0 {
            None
        } else {
            let length = (upper >> 32) as u16;
            std::sync::atomic::fence(std::sync::atomic::Ordering::Acquire);
            Some(unsafe {
                &(*self.bufs.ptr_of(self.next_to_clean)).as_slice()[0..(length as usize)]
            })
        }
    }
    fn release(&mut self) -> u32 {
        let released = self.next_to_clean;
        let iova = self.bufs.iova_of(self.next_to_clean);
        self.desc_mut(self.next_to_clean).set_iova(iova);
        self.next_to_clean = (self.next_to_clean + 1) & (N - 1);
        released as u32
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

mod reg {
    pub type Register = usize;

    pub const RAH: Register = 0x5404;
    pub const RAL: Register = 0x5400;

    pub const RDBAL: Register = 0x2800;
    pub const RDBAH: Register = 0x2804;
    pub const RDLEN: Register = 0x2808;
    pub const RDH: Register = 0x2810;
    pub const RDT: Register = 0x2818;

    pub const RCTL: Register = 0x00100;
    pub const RCTL_EN: u32 = 0x2;
    pub const RCTL_BAM: u32 = 0x8000;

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
    pub const TXSTMPH: Register = 0xB61C;

    pub const STATUS: Register = 0x08;
    pub const STATUS_LU: u32 = 0x2;

    pub const SYSTIML: Register = 0x0B600; /* System time register Low - RO */
    pub const SYSTIMH: Register = 0x0B604; /* System time register High - RO */

    pub const CONTROL: Register = 0x00;
}

pub struct I219<const RX_RING_SIZE: usize> {
    bar0: BarMapping,
    dma: DmaBuffer,
    vfio: VfioDevice,
    rx_ring: RxRing<RX_RING_SIZE>,

    // remove this
    //stats: Vec<u64>,
    stats: Vec<(u64, u64)>,
}

impl<const RX_RING_SIZE: usize> I219<RX_RING_SIZE> {
    const RX_BATCH_SIZE: u32 = 32;
    const BATCH_OK: () = assert!(
        RX_RING_SIZE >= Self::RX_BATCH_SIZE as usize && Self::RX_BATCH_SIZE.is_power_of_two()
    );

    pub fn new(vfio: VfioDevice) -> Result<Self, DriverError> {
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

        let driver = Self {
            vfio,
            bar0,
            dma,
            rx_ring,
            // remove this
            stats: Vec::with_capacity(1 << 17),
        };

        driver.configure_hw_timestamp()?;

        Ok(driver)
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

            g.write_hv(1, 0, 25, 0).unwrap();

            g.write_hv(2, 0, 0, 1 << 15 | bmcr).unwrap();

            std::thread::sleep(Duration::from_secs(5));

            let bmsr = g.read_hv(2, 0, 1).unwrap();
            eprintln!("BMCR: {:04x}", bmcr);
            eprintln!("BMSR: {:04x}", bmsr);
            let bmsr = g.read_hv(2, 0, 1).unwrap();
            eprintln!("BMSR: {:04x}", bmsr);

            let phy_control = g.read_hv(2, 0, 23).unwrap();
            eprintln!("PHY CONTROL: {:04x}", phy_control);
        }

        let x = unsafe { libc::ioctl(self.vfio.device.as_raw_fd(), 0x3B6F) };
        if x < 0 {
            eprintln!("THE RESULT OF THE {}", io::Error::last_os_error());
        }
        {
            let mut phy = self.get_phy();
            let g = phy.lock().unwrap();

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
        println!("BAR PHY CONTROL {:#08x}", self.bar0.read32(0xF10));
        println!("STATUS {:#04b}", self.bar0.read32(0x8) & 0xC0);
        println!("STATUS {:#010x}", self.bar0.read32(0x8));
    }

    pub fn get_latency(&self) -> (LatencyStats, &Vec<(u64, u64)>) {
        //pub fn get_latency(&mut self) -> LatencyStats {
        (
            LatencyStats::new(&mut self.stats.iter().map(|(a, b)| a - b).collect()),
            &self.stats,
        )
    }

    pub fn start(&mut self) -> Result<(), DriverError> {
        //        self.dump_link();
        self.bring_up_link()?;
        self.enable_rx();
        //       self.dump_link();
        Ok(())
    }

    fn enable_rx(&mut self) {
        let rfctl = self.bar0.read32(reg::RFCTL);
        self.bar0.write32(reg::RFCTL, rfctl | reg::RFCTL_EXTEN);

        let rctl = self.bar0.read32(reg::RCTL);
        self.bar0
            .write32(reg::RCTL, rctl | reg::RCTL_EN | reg::RCTL_BAM);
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

    fn get_systime(&mut self) -> u64 {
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

    fn get_timestamp(&mut self, tt: TimestampType) -> u64 {
        let raw = match tt {
            TimestampType::SystemClock => self.get_systime(),
            TimestampType::Rx => {
                self.bar0.read32(reg::RXSTMPL) as u64
                    | (self.bar0.read32(reg::RXSTMPH) as u64) << 32
            }
            TimestampType::Tx => todo!(),
        };
        raw >> INCVALUE_SHIFT_24MHZ
    }

    pub fn poll<F: FnMut(&[u8])>(&mut self, mut f: F) {
        //let next = self.rx_ring.next_to_clean;
        //let desc = self.rx_ring.ring.ptr_of(next);

        if let Some(data) = self.rx_ring.claim() {
            f(data);

            let tail = self.rx_ring.release();

            if tail & (Self::RX_BATCH_SIZE - 1) == 0 {
                std::sync::atomic::fence(std::sync::atomic::Ordering::Release);
                self.bar0.write32(reg::RDT, tail as u32);
            }
        }

        // nic could be touching this
        //let upper = unsafe { read_volatile(addr_of!((*desc).upper)) };
        //let dd = upper & 1 != 0;
        //if dd {
        //    if upper & (1 << 8) != 0 {
        //        let now = self.get_timestamp(TimestampType::SystemClock);
        //        let rxts = self.get_timestamp(TimestampType::Rx);
        //        // let ts = self.get_timestamp(TimestampType::SystemClock)
        //        //     - self.get_timestamp(TimestampType::Rx);
        //        // self.stats.push(ts);
        //        self.stats.push((now, rxts));
        //    }

        //    let length = (upper >> 32) as u16;
        //    std::sync::atomic::fence(std::sync::atomic::Ordering::Acquire);

        //    let array = unsafe { *self.rx_ring.bufs.ptr_of(next) };
        //    let data = &array[0..(length as usize)];

        //    f(data);

        //    // cleanup
        //    //let iova = self.rx_ring.bufs.iova_of(next);
        //    //self.rx_ring.desc_mut(next).set_iova(iova);
        //    //self.rx_ring.next_to_clean = (next + 1) & (256 - 1);
        //    let next = self.rx_ring.release();

        //    if next & (32 - 1) == 0 {
        //        std::sync::atomic::fence(std::sync::atomic::Ordering::Release);
        //        self.bar0.write32(reg::RDT, next as u32);
        //    }
        //}
    }

    fn configure_hw_timestamp(&self) -> Result<(), DriverError> {
        let base_timinca = (reg::INCPERIOD_24MHZ << reg::INCPERIOD_SHIFT)
            | ((reg::INCVALUE_24MHZ << reg::INCVALUE_SHIFT_24MHZ) & reg::INCVALUE_MASK);
        self.bar0.write32(reg::TIMINCA, base_timinca);

        // enable tx ts
        //let mut regval = self.bar0.read32(reg::TSYNCTXCTL);
        //regval &= !(reg::TSYNCTXCTL_ENABLED | reg::TSYNCTXCTL_TYPE_MASK);
        //regval |= reg::TSYNCTXCTL_TYPE_ALL;
        //self.bar0.write32(reg::TSYNCTXCTL, regval);
        //// do the check
        //if self.bar0.read32(reg::TSYNCTXCTL) & (reg::TSYNCTXCTL_ENABLED | reg::TSYNCTXCTL_TYPE_MASK)
        //    != (regval & (reg::TSYNCTXCTL_ENABLED | reg::TSYNCTXCTL_TYPE_MASK))
        //{
        //    return Err(DriverError::HwTimestampFailed);
        //}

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
        self.bar0.write32(reg::RXMTRL, reg::ETH_P_1588);

        // is l4
        self.bar0.write32(reg::RXUDP, PTP_EV_PORT.to_be() as u32);

        // flush??
        self.bar0.read32(reg::STATUS);

        // clear valid
        self.bar0.read32(reg::RXSTMPH);
        self.bar0.read32(reg::TXSTMPH);

        // temp delete
        std::thread::sleep(Duration::from_secs(1));

        let sysl = self.bar0.read32(reg::SYSTIML) as u64;
        let sysh = self.bar0.read32(reg::SYSTIMH) as u64;
        let first = sysh << 32 | sysl;

        std::thread::sleep(Duration::from_secs(1));

        let sysl = self.bar0.read32(reg::SYSTIML) as u64;
        let sysh = self.bar0.read32(reg::SYSTIMH) as u64;
        let second = sysh << 32 | sysl;
        println!("First: {}", first);
        println!("Second: {}", second);
        println!("Delta: {}", (second - first) >> INCVALUE_SHIFT_24MHZ);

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
