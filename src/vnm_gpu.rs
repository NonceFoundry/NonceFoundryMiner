use anyhow::{ensure, Result};
use dlopen2::raw::Library;
use groestl::{Digest, Groestl512};
use opencl3::{
    command_queue::CommandQueue,
    context::Context,
    kernel::{ExecuteKernel, Kernel},
    memory::{Buffer, CL_MEM_READ_ONLY, CL_MEM_READ_WRITE},
    program::Program,
    types::CL_BLOCKING,
};
use std::ptr::null_mut;
pub const N: usize = 65536;
/// Most nonces per call, for OpenCL and for the CUDA library.
pub const LARGEST: usize = 1 << 22;
const LARGEST_CUDA: usize = 262144;
type Scan = unsafe extern "C" fn(i32, *const u8, u32, u32, *mut u8, u32) -> i32;
pub enum Device {
    /// The last number is how many nonces a work item takes
    Cl(CommandQueue, Kernel, Buffer<u8>, Buffer<u8>, usize),
    Cu(Library, Scan, i32),
}
impl Device {
    pub fn new(kind: &str, id: usize) -> Result<Self> {
        if kind == "cuda" {
            let path = std::env::current_exe()?.with_file_name(if cfg!(windows) {
                "vnmcu.dll"
            } else {
                "libvnmcu.so"
            });
            let lib = Library::open(path)?;
            let scan: Scan = unsafe { lib.symbol("vnm_scan_v3")? };
            return Ok(Self::Cu(lib, scan, id.try_into()?));
        }
        ensure!(kind == "opencl", "expected opencl or cuda");
        let devices = crate::gpu::devices()?;
        ensure!(id < devices.len(), "missing GPU");
        let d = &devices[id];
        println!("VNM OpenCL | {}", crate::gpu::label(d)?);
        let ctx = Context::from_device(d)?;
        let build = |source: &str, nonces: usize| -> Result<Self> {
            let prog = Program::create_and_build_from_source(&ctx, source, "").map_err(anyhow::Error::msg)?;
            let k = Kernel::create(&prog, "vnm_hash")?;
            let queue = CommandQueue::create_default(&ctx, 0)?;
            unsafe {
                Ok(Self::Cl(
                    queue,
                    k,
                    Buffer::create(&ctx, CL_MEM_READ_ONLY, 112, null_mut())?,
                    Buffer::create(&ctx, CL_MEM_READ_WRITE, N * 32, null_mut())?,
                    nonces,
                ))
            }
        };
        let sliced = build(include_str!("vnm.cl"), 2).and_then(|mut gpu| gpu.verify().map(|_| gpu));
        sliced.or_else(|e| {
            eprintln!("VNM fast kernel unavailable, using lookup tables: {}", e.to_string().lines().next().unwrap_or(""));
            build(include_str!("../cuda/vnm.cl"), 1)
        })
    }
    pub fn largest(&self) -> usize {
        if matches!(self, Self::Cu(..)) { LARGEST_CUDA } else { LARGEST }
    }
    pub fn find(&mut self, h: &[u8], start: u32, target: &[u8], batch: usize) -> Result<Vec<u32>> {
        ensure!(h.len() == 80 && target.len() == 32, "invalid job");
        let mut input = [0u8; 112];
        input[..80].copy_from_slice(h);
        input[80..].copy_from_slice(target);
        input[80..].reverse();
        let mut result = vec![0u8; batch / 8];
        self.scan(&input, start, &mut result, batch)?;
        let mut hits = Vec::new();
        for (i, b) in result.chunks_exact(4).enumerate() {
            let mut word = u32::from_le_bytes(b.try_into().unwrap());
            while word != 0 {
                hits.push(start + (32 * i) as u32 + word.trailing_zeros());
                word &= word - 1;
            }
        }
        Ok(hits)
    }
    fn scan(&mut self, h: &[u8], start: u32, out: &mut [u8], batch: usize) -> Result<()> {
        ensure!(
            ((batch == N && h.len() == 80 && out.len() == N * 32)
                || (h.len() == 112 && out.len() == batch / 8))
                && batch.is_power_of_two() && (N..=self.largest()).contains(&batch)
                && start <= u32::MAX - (batch as u32 - 1),
            "invalid batch"
        );
        let filter = u32::from(out.len() == batch / 8);
        unsafe {
            match self {
                Self::Cu(_lib, scan, id) => {
                    let rc = scan(
                        *id,
                        h.as_ptr(),
                        start,
                        batch as u32,
                        out.as_mut_ptr(),
                        filter,
                    );
                    ensure!(rc == 0, "CUDA error {rc}")
                }
                Self::Cl(q, k, input, output, nonces) => {
                    q.enqueue_write_buffer(input, CL_BLOCKING, 0, h, &[])?;
                    if filter == 1 {
                        q.enqueue_fill_buffer(output, &[0u8; 4], 0, out.len(), &[])?;
                    }
                    ExecuteKernel::new(k)
                        .set_arg(input)
                        .set_arg(&start)
                        .set_arg(output)
                        .set_arg(&filter)
                        .set_global_work_size(batch / *nonces)
                        .set_local_work_size(64)
                        .enqueue_nd_range(q)?;
                    q.enqueue_read_buffer(output, CL_BLOCKING, 0, out, &[])?;
                }
            }
        }
        Ok(())
    }
    pub fn verify(&mut self) -> Result<()> {
        let mut h = [0u8; 80];
        for (i, b) in h.iter_mut().enumerate() {
            *b = i as u8;
        }
        let mut out = vec![0u8; 32 * N];
        for start in [0, u32::MAX - N as u32 + 1] {
            self.scan(&h, start, &mut out, N)?;
            let (i, min) = out
                .chunks_exact(32)
                .enumerate()
                .min_by(|a, b| a.1.iter().rev().cmp(b.1.iter().rev()))
                .unwrap();
            let target: Vec<u8> = min.iter().rev().copied().collect();
            ensure!(
                self.find(&h, start, &target, N)? == [start + i as u32],
                "GPU target equality"
            );
            ensure!(
                self.find(&h, start, &[0; 32], N)?.is_empty(),
                "GPU false positive"
            );
            ensure!(
                self.find(&h, start, &[255; 32], N)?
                    .into_iter()
                    .eq((0..N as u32).map(|i| start + i)),
                "GPU all matches"
            );
            for i in (0..N).step_by(127).chain([N - 1]) {
                h[76..].copy_from_slice(&(start + i as u32).to_le_bytes());
                let expected = Groestl512::digest(Groestl512::digest(h));
                ensure!(
                    expected[..32] == out[i * 32..i * 32 + 32],
                    "GPU mismatch at {}",
                    start + i as u32
                );
            }
        }
        Ok(())
    }
}
