use birdtracker::{i219, vfio};

fn main() {
    match vfio::VfioDevice::new("0000:00:1f.6") {
        Ok(vfio) => {
            let mut driver: i219::I219<256> = i219::I219::new(vfio).unwrap();
            driver.start().unwrap();
            loop {
                driver.poll(|packet| println!("{:?}", packet));
            }
        }
        Err(e) => eprintln!("{:?}", e),
    }
}
