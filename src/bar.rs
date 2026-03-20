#[derive(Debug)]
pub struct BarMapping {
    pub(crate) ptr: *mut u8,
    pub(crate) size: usize,
}

impl BarMapping {
    #[inline]
    pub fn read64(&self, reg: usize) -> u64 {
        unsafe { std::ptr::read_volatile(self.ptr.add(reg) as *const u64) }
    }

    #[inline]
    pub fn read32(&self, reg: usize) -> u32 {
        unsafe { std::ptr::read_volatile(self.ptr.add(reg) as *const u32) }
    }

    #[inline]
    pub fn write32(&self, reg: usize, value: u32) {
        unsafe { std::ptr::write_volatile(self.ptr.add(reg) as *mut u32, value) }
    }

    #[inline]
    pub fn read16(&self, reg: usize) -> u16 {
        unsafe { std::ptr::read_volatile(self.ptr.add(reg) as *const u16) }
    }

    #[inline]
    pub fn write16(&self, reg: usize, value: u16) {
        unsafe { std::ptr::write_volatile(self.ptr.add(reg) as *mut u16, value) }
    }
}

impl Drop for BarMapping {
    fn drop(&mut self) {
        unsafe { libc::munmap(self.ptr as *mut libc::c_void, self.size) };
    }
}
