use std::io;
use std::os::fd::AsRawFd;
pub mod phy;

use std::ptr::{addr_of, read_volatile};
use std::time::Duration;

use crate::bar::BarMapping;
use crate::dma::{DmaBuffer, DmaRegion};
use crate::i219::phy::led;
use crate::vfio::VfioDevice;
use phy::Phy;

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

    pub const STATUS: Register = 0x08;
    pub const STATUS_LU: u32 = 0x2;

    pub const CONTROL: Register = 0x00;
}

pub struct I219<const RX_RING_SIZE: usize> {
    bar0: BarMapping,
    dma: DmaBuffer,
    vfio: VfioDevice,
    rx_ring: RxRing<RX_RING_SIZE>,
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
        };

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

    pub fn start(&mut self) -> Result<(), DriverError> {
        self.bring_up_link()?;
        self.enable_rx();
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

    pub fn poll<F: FnMut(&[u8])>(&mut self, mut f: F) {
        if let Some(data) = self.rx_ring.claim() {
            f(data);

            let tail = self.rx_ring.release();

            if tail & (Self::RX_BATCH_SIZE - 1) == 0 {
                std::sync::atomic::fence(std::sync::atomic::Ordering::Release);
                self.bar0.write32(reg::RDT, tail as u32);
            }
        }
    }
}

#[derive(Debug)]
pub enum DriverError {
    BarMapFail(u32),
    BusMasterFailed,
    Timeout,
    DmaFailed,
    CouldntEnable,
}
