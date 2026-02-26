use birdtracker::{bar, vfio};
use std::{thread, time::Duration};

fn main() {
    match vfio::VfioDevice::new("0000:00:1f.6") {
        Ok(vfio) => {
            let mut bar = vfio.map_bar(0).unwrap();
            let ral = bar.read32(0x5400);
            let rah = bar.read32(0x5404);
            print!("Mac: ");
            print_mac((rah as u64) << 32 | ral as u64);
            println!("CTRL {:#010x}", bar.read32(0));
            println!("STATUS {:#010x}", bar.read32(8));
            let mut phy = Phy::new(&mut bar);
            {
                let g = phy.lock().unwrap();
                println!("PHY ID1 {:06x}", g.read_hv(2, 2).unwrap());
                println!("PHY ID2 {:06x}", g.read_hv(2, 3).unwrap());
            }
            blink_led(&mut phy);
        }
        Err(e) => eprintln!("{:?}", e),
    }
}

fn print_mac(mac_addr: u64) {
    let mut i = 0;
    for b in mac_addr.to_le_bytes() {
        print!("{:02x}", b);
        i += 1;
        if i == 6 {
            break;
        }
        print!(":");
    }
    println!("");
}

const MDIC: usize = 0x20;
const MDIC_OP_READ: u32 = 0x08000000;
const MDIC_OP_WRITE: u32 = 0x04000000;
const MDIC_REG_MASK: u32 = 0x001F0000;
const MDIC_ERROR: u32 = 0x40000000;
const MDIC_READY: u32 = 0x10000000;

const EXTCNF_CTRL_SWFLAG: u32 = 0x20;
const EXTCNF_CTRL: usize = 0x00f00;

//#define E1000_MDIC_OP_WRITE  0x04000000
//#define E1000_MDIC_OP_READ   0x08000000
//#define E1000_MDIC_READY     0x10000000
//#define E1000_MDIC_ERROR     0x40000000

fn mdic_read(bar: &bar::BarMapping, phy_addr: u32, reg: u32) -> Result<u16, &'static str> {
    assert!(reg <= 0x1F && phy_addr <= 0x1F);
    bar.write32(MDIC, (reg << 16) | (phy_addr << 21) | MDIC_OP_READ);

    for _ in 0..100 {
        std::thread::sleep(Duration::from_micros(50));
        let mdic = bar.read32(MDIC);
        if mdic & MDIC_ERROR != 0 {
            return Err("PHY didn't answer");
        }
        if mdic & MDIC_READY != 0 {
            if field_get(MDIC_REG_MASK, mdic) != reg {
                return Err("MDIC completed for a different register");
            }
            return Ok(mdic as u16);
        }
    }

    Err("timed out")
}

const fn field_get(mask: u32, value: u32) -> u32 {
    (value & mask) >> mask.trailing_zeros()
}

fn mdic_write(
    bar: &bar::BarMapping,
    phy_addr: u32,
    reg: u32,
    data: u16,
) -> Result<(), &'static str> {
    assert!(reg <= 0x1F && phy_addr <= 0x1F);

    bar.write32(
        MDIC,
        (reg << 16) | (phy_addr << 21) | MDIC_OP_WRITE | data as u32,
    );

    for _ in 0..200 {
        std::thread::sleep(Duration::from_micros(50));
        let mdic = bar.read32(MDIC);
        if mdic & MDIC_ERROR != 0 {
            return Err("MDIC didn't answer");
        }
        if mdic & MDIC_READY != 0 {
            if field_get(MDIC_REG_MASK, mdic) != reg {
                return Err("MDIC completed for a different register");
            }
            return Ok(());
        }
    }

    Err("timed out")
}

fn acquire_swflag(bar: &bar::BarMapping) -> Result<(), &'static str> {
    for _ in 0..100 {
        let mut extcnf_ctrl = bar.read32(EXTCNF_CTRL);
        if extcnf_ctrl & EXTCNF_CTRL_SWFLAG == 0 {
            extcnf_ctrl |= EXTCNF_CTRL_SWFLAG;
            bar.write32(EXTCNF_CTRL, extcnf_ctrl);
            for _ in 0..1000 {
                extcnf_ctrl = bar.read32(EXTCNF_CTRL);
                if extcnf_ctrl & EXTCNF_CTRL_SWFLAG != 0 {
                    return Ok(());
                }

                std::thread::sleep(Duration::from_millis(1));
            }
            extcnf_ctrl &= !EXTCNF_CTRL_SWFLAG;
            bar.write32(EXTCNF_CTRL, extcnf_ctrl);
            return Err("failed to acquire semaphore");
        };
        std::thread::sleep(Duration::from_millis(1));
    }

    Err("timeout already locked")
}

fn release_swflag(bar: &bar::BarMapping) -> Result<(), &'static str> {
    let extcnf_ctrl = bar.read32(EXTCNF_CTRL);
    if extcnf_ctrl & EXTCNF_CTRL_SWFLAG != 0 {
        bar.write32(EXTCNF_CTRL, extcnf_ctrl & !EXTCNF_CTRL_SWFLAG);
        Ok(())
    } else {
        Err("unexpected release of swflag")
    }
}

fn test_and_set_bit(bar: &bar::BarMapping, bit: u8, reg: usize) -> u32 {
    assert!(bit <= 32);
    let v = bar.read32(reg);
    bar.write32(reg, v | (1 << bit));
    v
}

fn get_phy_addr_for_hv_page(page: u32) -> u32 {
    if page >= 768 {
        1
    } else {
        2
    }
}

struct Phy<'a> {
    bar: &'a mut bar::BarMapping,
}

impl<'a> Phy<'a> {
    fn new(bar: &'a mut bar::BarMapping) -> Self {
        Self { bar }
    }

    fn lock(&mut self) -> Result<SwFlagGuard<'_>, &'static str> {
        Ok(SwFlagGuard::new(&mut self.bar)?)
    }
}

struct SwFlagGuard<'p> {
    bar: &'p mut bar::BarMapping,
}

impl<'p> SwFlagGuard<'p> {
    fn new(bar: &'p mut bar::BarMapping) -> Result<Self, &'static str> {
        acquire_swflag(bar)?;
        Ok(Self { bar })
    }

    fn write_hv(&self, phy_addr: u32, reg: u32, data: u16) -> Result<(), &'static str> {
        mdic_write(self.bar, phy_addr, reg, data)
    }

    fn read_hv(&self, phy_addr: u32, reg: u32) -> Result<u16, &'static str> {
        mdic_read(self.bar, phy_addr, reg)
    }
}

impl Drop for SwFlagGuard<'_> {
    fn drop(&mut self) {
        if let Err(e) = release_swflag(self.bar) {
            eprintln!("Failed to release swflag: {}", e);
        }
    }
}

fn blink_led(phy: &mut Phy<'_>) {
    let off = LedSetting {
        mode: LedMode::LinkUp,
        invert: false,
        blink: false,
    };
    let on = LedSetting {
        mode: LedMode::LinkUp,
        invert: true,
        blink: false,
    };

    let cfgs = vec![
        LedConfig::new(on, off, off),
        LedConfig::new(off, on, off),
        LedConfig::new(on, off, on),
    ];

    for i in 0..40 {
        let cfg = if i % 2 == 1 {
            &LedConfig::new(off, off, off)
        } else {
            &cfgs[(i % 6) / 2]
        };

        {
            let g = phy.lock().unwrap();
            g.write_hv(1, 0x1F, 0).unwrap();
            g.write_hv(1, 30, cfg.pack()).unwrap();
        }
        thread::sleep(Duration::from_millis(500));
    }
}

struct LedConfig {
    led0: LedSetting,
    led1: LedSetting,
    led2: LedSetting,
    fast_blink: bool,
}

impl LedConfig {
    fn new(led0: LedSetting, led1: LedSetting, led2: LedSetting) -> Self {
        Self {
            fast_blink: false,
            led0,
            led1,
            led2,
        }
    }

    fn fast_blink(self) -> Self {
        Self {
            fast_blink: true,
            ..self
        }
    }

    fn pack(&self) -> u16 {
        let base: u16 = if self.fast_blink { 0x8000 } else { 0x0 };
        base | (u16::from(&self.led2) << 10) | (u16::from(&self.led1) << 5) | u16::from(&self.led0)
    }
}

impl Default for LedConfig {
    fn default() -> Self {
        Self {
            led0: LedSetting {
                mode: LedMode::LinkActivity,
                invert: false,
                blink: true,
            },
            led1: LedSetting {
                mode: LedMode::Link1000,
                invert: false,
                blink: false,
            },
            led2: LedSetting {
                mode: LedMode::Link100,
                invert: false,
                blink: false,
            },
            fast_blink: Default::default(),
        }
    }
}

#[derive(Copy, Clone)]
struct LedSetting {
    mode: LedMode,
    invert: bool,
    blink: bool,
}
impl LedSetting {
    fn new(mode: LedMode) -> Self {
        Self {
            mode,
            invert: false,
            blink: false,
        }
    }

    fn invert(self) -> Self {
        Self {
            invert: !self.invert,
            blink: false,
            ..self
        }
    }

    fn blink(self) -> Self {
        Self {
            invert: false,
            blink: true,
            ..self
        }
    }
}

impl From<&LedSetting> for u16 {
    fn from(value: &LedSetting) -> Self {
        let blink = if value.blink { 0b10000 } else { 0 };
        let invert = if value.invert { 0b1000 } else { 0 };
        blink | invert | (value.mode as u16)
    }
}

#[repr(u16)]
#[derive(Copy, Clone)]
enum LedMode {
    Link1000 = 0b111,
    Link100 = 0b110,
    Link10 = 0b101,
    LinkActivity = 0b100,
    Activity = 0b011,
    LinkUp = 0b010,
    Link100_1000 = 0b001,
    Link10_1000 = 0b000,
}
