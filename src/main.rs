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

