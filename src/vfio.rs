use crate::bar::BarMapping;
use crate::dma::DmaBuffer;
use std::ffi::CString;
use std::fs::File;
use std::fs::OpenOptions;
use std::os::fd::OwnedFd;
use std::os::fd::{AsRawFd, FromRawFd, RawFd};

const PCI_COMMAND_MASTER: u16 = 1 << 2;
const PCI_COMMAND_MEMORY: u16 = 1 << 1;

pub struct VfioDevice {
    device: OwnedFd,
    // never read, but the group must stay open while we use the device
    #[allow(dead_code)]
    group: File,
    container: File,
}

impl VfioDevice {
    pub fn new(device_id: &str) -> Result<Self, VfioError> {
        let container = Self::create_vfio_container()?;
        let group = Self::setup_group(container.as_raw_fd(), device_id)?;
        let device = Self::get_device(device_id, group.as_raw_fd())?;
        Ok(Self {
            container,
            group,
            device,
        })
    }

    fn create_vfio_container() -> Result<File, VfioError> {
        let f = OpenOptions::new()
            .read(true)
            .write(true)
            .open("/dev/vfio/vfio")?;

        let api_version = unsafe { libc::ioctl(f.as_raw_fd(), VFIO_GET_API_VERSION) };
        if api_version < 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        if api_version != VFIO_API_VERSION {
            return Err(VfioError::APIVersionMismatch);
        }

        let has_type1 =
            unsafe { libc::ioctl(f.as_raw_fd(), VFIO_CHECK_EXTENSION, VFIO_TYPE1_IOMMU) };
        if has_type1 < 0 {
            return Err(std::io::Error::last_os_error().into());
        }

        if has_type1 == 1 {
            Ok(f)
        } else {
            Err(VfioError::IOMMUNotSupported)
        }
    }

    fn iommu_group(device_id: &str) -> std::io::Result<std::path::PathBuf> {
        let link = std::fs::read_link(format!("/sys/bus/pci/devices/{}/iommu_group", device_id))?;
        let group = link.file_name().expect("iommu_group link has a name");
        Ok(std::path::Path::new("/dev/vfio").join(group))
    }

    fn get_device(device_id: &str, group: RawFd) -> std::io::Result<OwnedFd> {
        let device_name = CString::new(device_id)?;
        let fd = unsafe { libc::ioctl(group, VFIO_GROUP_GET_DEVICE_FD, device_name.as_ptr()) };
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        let fd = unsafe { OwnedFd::from_raw_fd(fd) };
        Ok(fd)
    }

    fn get_region_info(&self, index: u32) -> Result<VfioRegionInfo, VfioError> {
        let mut region = VfioRegionInfo {
            argsz: std::mem::size_of::<VfioRegionInfo>() as u32,
            flags: 0,
            index,
            cap_offset: 0,
            size: 0,
            offset: 0,
        };

        let ret = unsafe {
            libc::ioctl(
                self.device.as_raw_fd(),
                VFIO_DEVICE_GET_REGION_INFO,
                &mut region as *mut VfioRegionInfo,
            )
        };

        if ret < 0 {
            return Err(std::io::Error::last_os_error().into());
        }

        Ok(region)
    }

    fn config_read16(&self, offset: u64) -> Result<u16, VfioError> {
        let mut buf = [0u8; 2];
        let ret = unsafe {
            libc::pread(
                self.device.as_raw_fd(),
                buf.as_mut_ptr() as *mut libc::c_void,
                2,
                offset as i64,
            )
        };
        if ret != 2 || ret < 0 {
            return Err(VfioError::IOError(std::io::Error::last_os_error()));
        }

        Ok(u16::from_le_bytes(buf))
    }

    fn config_write16(&self, offset: u64, data: u16) -> Result<(), VfioError> {
        let ret = unsafe {
            libc::pwrite(
                self.device.as_raw_fd(),
                data.to_le_bytes().as_mut_ptr() as *mut libc::c_void,
                2,
                offset as i64,
            )
        };
        if ret != 2 || ret < 0 {
            return Err(VfioError::IOError(std::io::Error::last_os_error()));
        }

        Ok(())
    }
    pub fn enable_device(&self) -> Result<(), VfioError> {
        let region_info = self.get_region_info(7)?;
        let cmd = self.config_read16(region_info.offset + 0x04)?;
        self.config_write16(region_info.offset + 0x04, cmd | PCI_COMMAND_MEMORY)?;
        Ok(())
    }

    pub fn enable_bus_mastering(&self) -> Result<(), VfioError> {
        let region_info = self.get_region_info(7)?;
        let cmd = self.config_read16(region_info.offset + 0x04)?;
        self.config_write16(region_info.offset + 0x04, cmd | PCI_COMMAND_MASTER)?;
        Ok(())
    }

    pub fn map_bar(&self, index: u32) -> Result<BarMapping, VfioError> {
        let region_info = self.get_region_info(index)?;
        if region_info.flags & VFIO_REGION_INFO_FLAG_MMAP == 0 {
            return Err(VfioError::CannotMmapBarRegion);
        }

        let ptr = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                region_info.size as libc::size_t,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                self.device.as_raw_fd(),
                region_info.offset as libc::off_t,
            )
        };

        if ptr == libc::MAP_FAILED {
            return Err(VfioError::CannotMmapBarRegion);
        }

        Ok(BarMapping {
            ptr: ptr as *mut u8,
            size: region_info.size as usize,
        })
    }

    fn setup_group(container_fd: RawFd, device_id: &str) -> Result<File, VfioError> {
        let group = Self::iommu_group(device_id)?;

        let groupf = OpenOptions::new().read(true).write(true).open(group)?;
        let mut status = VfioGroupStatus {
            argsz: std::mem::size_of::<VfioGroupStatus>() as u32,
            flags: 0,
        };

        let ret = unsafe {
            libc::ioctl(
                groupf.as_raw_fd(),
                VFIO_GROUP_GET_STATUS,
                &mut status as *mut VfioGroupStatus,
            )
        };
        if ret < 0 {
            return Err(std::io::Error::last_os_error().into());
        }

        if status.flags & VFIO_GROUP_FLAGS_VIABLE == 0 {
            return Err(VfioError::GroupNotViable);
        }

        let ret =
            unsafe { libc::ioctl(groupf.as_raw_fd(), VFIO_GROUP_SET_CONTAINER, &container_fd) };
        if ret < 0 {
            return Err(std::io::Error::last_os_error().into());
        }

        let ret = unsafe { libc::ioctl(container_fd, VFIO_SET_IOMMU, VFIO_TYPE1_IOMMU) };
        if ret < 0 {
            return Err(std::io::Error::last_os_error().into());
        }

        Ok(groupf)
    }

    pub fn map_dma_buffer(&self, dma: &DmaBuffer) -> Result<(), VfioError> {
        let dma_map = VfioIommuType1DmaMap {
            argsz: std::mem::size_of::<VfioIommuType1DmaMap>() as u32,
            flags: VFIO_DMA_MAP_FLAG_READ | VFIO_DMA_MAP_FLAG_WRITE,
            vaddr: dma.vaddr() as u64,
            iova: dma.iova(),
            size: dma.size() as u64,
        };

        let ret = unsafe { libc::ioctl(self.container.as_raw_fd(), VFIO_IOMMU_MAP_DMA, &dma_map) };
        if ret < 0 {
            return Err(VfioError::IOError(std::io::Error::last_os_error()));
        }

        Ok(())
    }
}

#[repr(C)]
struct VfioIommuType1DmaMap {
    pub argsz: u32,
    pub flags: u32,
    pub vaddr: u64, // Process virtual address
    pub iova: u64,  // Target IO Virtual Address (Device's view)
    pub size: u64,  // Size of mapping in bytes
}

#[repr(C)]
pub struct VfioRegionInfo {
    argsz: u32,
    flags: u32,
    index: u32,
    cap_offset: u32,
    size: u64,
    offset: u64,
}

#[repr(C)]
struct VfioGroupStatus {
    argsz: u32,
    flags: u32,
}

#[derive(Debug)]
pub enum VfioError {
    GroupNotViable,
    APIVersionMismatch,
    IOMMUNotSupported,
    CannotMmapBarRegion,
    IOError(std::io::Error),
}

impl From<std::io::Error> for VfioError {
    fn from(value: std::io::Error) -> Self {
        VfioError::IOError(value)
    }
}

const fn vfio(n: u64) -> u64 {
    (b';' as u64) << 8 | (100 + n)
}
const VFIO_REGION_INFO_FLAG_MMAP: u32 = 1 << 2;
const VFIO_API_VERSION: i32 = 0;
const VFIO_TYPE1_IOMMU: libc::c_ulong = 1; // passed as the ioctl argument
const VFIO_GROUP_FLAGS_VIABLE: u32 = 1 << 0;

const VFIO_GET_API_VERSION: u64 = vfio(0);
const VFIO_CHECK_EXTENSION: u64 = vfio(1);
const VFIO_SET_IOMMU: u64 = vfio(2);
const VFIO_GROUP_GET_STATUS: u64 = vfio(3);
const VFIO_GROUP_SET_CONTAINER: u64 = vfio(4);
const VFIO_GROUP_GET_DEVICE_FD: u64 = vfio(6);
const VFIO_DEVICE_GET_REGION_INFO: u64 = vfio(8);
const VFIO_IOMMU_MAP_DMA: u64 = vfio(13); // for Part 3
const VFIO_DMA_MAP_FLAG_READ: u32 = 1 << 0;
const VFIO_DMA_MAP_FLAG_WRITE: u32 = 1 << 1;
