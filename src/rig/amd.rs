use super::Reading;
use anyhow::{ensure, Result};
use dlopen2::raw::Library;
use std::ffi::c_void;

type Handle = *mut c_void;
type Alloc = unsafe extern "C" fn(i32) -> *mut c_void;
unsafe extern "C" fn allocate(bytes: i32) -> *mut c_void {
    extern "C" {
        fn malloc(n: usize) -> *mut c_void;
    }
    if bytes <= 0 {
        return std::ptr::null_mut();
    }
    malloc(bytes as usize)
}

// Windows ADL AdapterInfo and ADLPMLogDataOutput.
#[repr(C)]
struct Adapter {
    size: i32,
    index: i32,
    udid: [u8; 256],
    bus: i32,
    device: i32,
    function: i32,
    vendor: i32,
    names: [u8; 512],
    present: i32,
    exists: i32,
    paths: [u8; 768],
    display: i32,
}
#[repr(C)]
struct Log {
    size: i32,
    sensors: [[i32; 2]; 256],
}
struct Context(Handle, unsafe extern "C" fn(Handle) -> i32);
impl Drop for Context {
    fn drop(&mut self) {
        unsafe {
            (self.1)(self.0);
        }
    }
}

pub fn read() -> Result<Vec<(u32, Reading)>> {
    let lib = Library::open(r"C:\Windows\System32\atiadlxx.dll")?;
    // Keep the DLL loaded until the last ADL call, including context destruction.
    unsafe {
        let create: unsafe extern "C" fn(Alloc, i32, *mut Handle) -> i32 =
            lib.symbol("ADL2_Main_Control_Create")?;
        let destroy = lib.symbol("ADL2_Main_Control_Destroy")?;
        let count: unsafe extern "C" fn(Handle, *mut i32) -> i32 =
            lib.symbol("ADL2_Adapter_NumberOfAdapters_Get")?;
        let info: unsafe extern "C" fn(Handle, *mut Adapter, i32) -> i32 =
            lib.symbol("ADL2_Adapter_AdapterInfo_Get")?;
        let query: unsafe extern "C" fn(Handle, i32, *mut Log) -> i32 =
            lib.symbol("ADL2_New_QueryPMLogData_Get")?;
        let mut h = std::ptr::null_mut();
        ensure!(create(allocate, 1, &mut h) == 0 && !h.is_null(), "ADL init");
        let _ctx = Context(h, destroy);
        let mut n = 0;
        ensure!(
            count(h, &mut n) == 0 && (1..=1024).contains(&n),
            "ADL count"
        );
        let mut cards: Vec<Adapter> = (0..n).map(|_| std::mem::zeroed()).collect();
        ensure!(
            info(h, cards.as_mut_ptr(), n * size_of::<Adapter>() as i32) == 0,
            "ADL info"
        );
        let mut result = Vec::new();
        for a in cards {
            if a.bus < 0 || result.iter().any(|(b, _)| *b == a.bus as u32) {
                continue;
            }
            let mut log = Log {
                size: size_of::<Log>() as i32,
                sensors: [[0; 2]; 256],
            };
            if query(h, a.index, &mut log) != 0 {
                continue;
            }
            let get = |i: usize| {
                let [ok, v] = log.sensors[i];
                (ok != 0 && v >= 0).then_some(v as u32)
            };
            let reading = Reading {
                temp: get(8),
                power: get(73),
            };
            if reading.temp.is_some() || reading.power.is_some() {
                result.push((a.bus as u32, reading));
            }
        }
        Ok(result)
    }
}
