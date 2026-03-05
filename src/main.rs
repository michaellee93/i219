use std::{thread, time::Duration};

mod bar;
mod dma;
mod i219;
mod vfio;

fn main() {
    let res = vfio::VfioDevice::new("0000:00:1f.6");
    match res {
        Ok(vfio) => {
            let mut driver: i219::I219<256> = i219::I219::new(vfio).unwrap();
            driver.start().unwrap();
            // driver.blink_led();

            //let st = driver.get_stats();
            //println!("{:?}", st);
            //thread::sleep(Duration::from_mins(1));
            //let st = driver.get_stats();
            //println!("{:?}", st);

            let mut packs = 0;
            let max = 1 << 13;
            loop {
                driver.poll(|packet| {
                    println!("{:?}", packet);
                    packs += 1;
                });
                //std::thread::sleep(Duration::from_secs(1));
            }
        }
        Err(e) => eprintln!("{:?}", e),
    }
}
