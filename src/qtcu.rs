use anyhow::{ensure, Result};
use dlopen2::raw::Library;
use std::ffi::c_void;
type Init = unsafe extern "C" fn(*mut *mut c_void, i32, i32) -> i32;
type Load = unsafe extern "C" fn(*mut c_void, *const u8);
type Scan = unsafe extern "C" fn(*mut c_void, u64, u32, *mut u32, *mut u64) -> i32;
type Free = unsafe extern "C" fn(*mut c_void);
pub struct Cuda {
    state: *mut c_void,
    pub threads: usize,
    load: Load,
    scan: Scan,
    free: Free,
    _lib: Library,
}
// Each instance owns a device buffer. The CUDA side selects its device on each thread.
unsafe impl Send for Cuda {}
impl Cuda {
    pub fn new(bus: u32, pre: bool) -> Result<Self> {
        let path = std::env::current_exe()?.with_file_name(if cfg!(windows) {
            "qtcu.dll"
        } else {
            "libqtcu.so"
        });
        let lib = Library::open(path)?;
        // Resolve the complete ABI before allocating device memory.
        let (init, load, scan, free): (Init, Load, Scan, Free) = unsafe {
            let version: unsafe extern "C" fn() -> i32 = lib.symbol("qt_version")?;
            ensure!(version() == 1, "Unsupported QTMC CUDA library");
            (
                lib.symbol("qt_init")?,
                lib.symbol("qt_load")?,
                lib.symbol("qt_scan")?,
                lib.symbol("qt_free")?,
            )
        };
        let mut p = std::ptr::null_mut();
        let status = unsafe { init(&mut p, bus as i32, pre.into()) };
        ensure!(status == 0 && !p.is_null(), "CUDA init error {status}");
        // Older libraries launched 256 threads per block.
        let threads = unsafe {
            lib.symbol::<unsafe extern "C" fn(*const c_void) -> i32>("qt_threads")
                .map(|query| query(p) as usize).unwrap_or(256)
        };
        Ok(Self {
            state: p,
            threads,
            load,
            scan,
            free,
            _lib: lib,
        })
    }
    pub fn load(&mut self, data: &[u8]) {
        assert_eq!(data.len(), 160);
        unsafe { (self.load)(self.state, data.as_ptr()) }
    }
    pub fn scan(
        &mut self,
        base: u64,
        count: usize,
        hits: &mut [u32; 129],
        expected: Option<[u8; 32]>,
    ) -> Result<()> {
        let mut digest = [0u64; 4];
        let ptr = if expected.is_some() {
            digest.as_mut_ptr()
        } else {
            std::ptr::null_mut()
        };
        let status = unsafe { (self.scan)(self.state, base, count as u32, hits.as_mut_ptr(), ptr) };
        ensure!(status == 0, "CUDA scan error {status}");
        if let Some(bytes) = expected {
            for (lane, chunk) in digest.iter().zip(bytes.chunks_exact(8)) {
                ensure!(lane.to_le_bytes() == chunk, "CUDA digest mismatch");
            }
        }
        Ok(())
    }
}
impl Drop for Cuda {
    fn drop(&mut self) {
        unsafe { (self.free)(self.state) }
    }
}
