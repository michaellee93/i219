use std::ptr;

pub struct DmaBuffer {
    pub(crate) vaddr: *mut u8,
    pub(crate) size: usize,
    pub(crate) iova_base: u64,
    offset: usize,
}

const HUGEPAGE_SIZE: usize = 2 << 20;

impl DmaBuffer {
    pub fn new() -> Result<Self, DmaError> {
        let vaddr = unsafe {
            libc::mmap(
                ptr::null_mut(),
                HUGEPAGE_SIZE,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_HUGETLB,
                -1,
                0,
            )
        };

        if vaddr == libc::MAP_FAILED {
            return Err(DmaError::FailedToMmap);
        }

        Ok(Self {
            vaddr: vaddr as *mut u8,
            size: HUGEPAGE_SIZE,
            iova_base: vaddr as u64,
            offset: 0,
        })
    }
}

impl Drop for DmaBuffer {
    fn drop(&mut self) {
        unsafe { libc::munmap(self.vaddr as *mut libc::c_void, self.size) };
    }
}

pub enum DmaError {
    FailedToMmap,
}
