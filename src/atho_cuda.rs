use anyhow::{ensure, Result};
use dlopen2::raw::Library;
type Scan = unsafe extern "C" fn(i32, *mut u32, *const u64, u64, u32, *mut u32) -> i32;
type Free = unsafe extern "C" fn(i32, *mut u32);
pub struct Gpu {
    device: i32,
    hit: *mut u32,
    scan: Scan,
    free: Free,
    _lib: Library,
}
impl Gpu {
    pub fn new(bus: u32) -> Result<Self> {
        let lib = Library::open(std::env::current_exe()?.with_file_name(if cfg!(windows) {
            "athocu.dll"
        } else {
            "libathocu.so"
        }))?;
        let mut device = -1;
        let mut hit = std::ptr::null_mut();
        unsafe {
            let init: unsafe extern "C" fn(i32, *mut i32, *mut *mut u32) -> i32 =
                lib.symbol("atho_init_v1")?;
            let scan: Scan = lib.symbol("atho_scan_v1")?;
            let free: Free = lib.symbol("atho_free_v1")?;
            let rc = init(bus as i32, &mut device, &mut hit);
            ensure!(rc == 0 && !hit.is_null(), "ATHO CUDA init error {rc}");
            Ok(Self {
                device,
                hit,
                scan,
                free,
                _lib: lib,
            })
        }
    }
    pub fn scan(&mut self, p: &[u64; 31], base: u64, size: usize) -> Result<u32> {
        let n = u32::try_from(size)?;
        ensure!(n > 0, "empty job");
        let mut out = u32::MAX;
        let rc = unsafe { (self.scan)(self.device, self.hit, p.as_ptr(), base, n, &mut out) };
        ensure!(
            rc == 0 && (out < n || out == u32::MAX),
            "ATHO CUDA scan error {rc}"
        );
        Ok(out)
    }
}
impl Drop for Gpu {
    fn drop(&mut self) {
        unsafe { (self.free)(self.device, self.hit) }
    }
}
