use std::ptr;

pub struct DmaBuffer {
    vaddr: *mut u8,
    size: usize,
    iova_base: u64,
    position: usize,
}

const HUGEPAGE_SIZE: usize = 1 << 21;

impl DmaBuffer {
    pub fn iova(&self) -> u64 {
        self.iova_base
    }
    pub fn size(&self) -> usize {
        self.size
    }
    pub fn vaddr(&self) -> *mut u8 {
        self.vaddr
    }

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
            return Err(DmaError::FailedToMmap(std::io::Error::last_os_error()));
        }

        Ok(Self {
            vaddr: vaddr as *mut u8,
            size: HUGEPAGE_SIZE,
            iova_base: 0x1000_0000,
            position: 0,
        })
    }

    pub fn alloc_aligned<T>(
        &mut self,
        n: usize,
        align_of: usize,
    ) -> Result<DmaRegion<T>, DmaError> {
        let position = self.position;
        let padding = if position & (align_of - 1) != 0 {
            align_of - (position & (align_of - 1))
        } else {
            0
        };

        let size = std::mem::size_of::<T>() * n;
        if padding + size >= self.size - position {
            return Err(DmaError::InsufficientSpace);
        }
        let start = position + padding;

        let iova = self.iova_base + start as u64;
        let ptr = unsafe { self.vaddr.add(start) as *mut T };
        self.position = start + size;

        Ok(DmaRegion {
            iova,
            ptr,
            size,
            length: n,
        })
    }

    pub fn alloc<T: Sized>(&mut self, n: usize) -> Result<DmaRegion<T>, DmaError> {
        self.alloc_aligned(n, std::mem::align_of::<T>())
    }
}

impl Drop for DmaBuffer {
    fn drop(&mut self) {
        unsafe { libc::munmap(self.vaddr as *mut libc::c_void, self.size) };
    }
}

#[derive(Debug)]
pub enum DmaError {
    FailedToMmap(std::io::Error),
    InsufficientSpace,
}

#[derive(Debug)]
pub struct DmaRegion<T> {
    iova: u64,
    ptr: *mut T,
    size: usize,
    // number of Ts not bytes
    length: usize,
    // TODO: add a lifetime parameter to link the Region lifetime to the Buffer liftime
}

impl<T> DmaRegion<T> {
    pub fn iova(&self) -> u64 {
        self.iova
    }
    pub fn as_ptr(&self) -> *const T {
        self.ptr
    }
    pub fn as_mut_ptr(&self) -> *mut T {
        self.ptr
    }

    pub fn ptr_of(&self, i: usize) -> *mut T {
        assert!(i < self.length);
        unsafe { self.ptr.add(i) }
    }

    pub fn iova_of(&self, i: usize) -> u64 {
        assert!(i < self.length);
        self.iova + (i * std::mem::size_of::<T>()) as u64
    }
}
