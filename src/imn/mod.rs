//! Adapted from Internet Money 8dfe5572, see LICENSE in this directory.
//! OpenCL GPU miner for Hallmark, Internet Money's proof of work (FishHash).
//!
//! The card builds the dataset in its own memory from the light cache, then searches nonces.
//! Every nonce the card reports is checked on the CPU before it is submitted, so a faulty
//! driver or card cannot produce an invalid block.
//!
//! If the card cannot build the dataset, the CPU does. That takes minutes, so the result is
//! kept on disk, and workers take turns. Either way, the card is compared with the CPU on a
//! set of nonces before any mining.

mod fishhash;

use clap::Parser;
use imoney_core::Hash;
use imoney_pow::target::compact_to_u256;
use imoney_pow::{network_seed, HallmarkPow, PowMode, PowParams};
use opencl3::command_queue::CommandQueue;
use opencl3::context::Context;
use opencl3::device::{Device, CL_DEVICE_TYPE_GPU};
use opencl3::kernel::{ExecuteKernel, Kernel};
use opencl3::memory::{Buffer, CL_MEM_READ_ONLY, CL_MEM_READ_WRITE};
use opencl3::platform::get_platforms;
use opencl3::program::Program;
use opencl3::types::{cl_uint, cl_ulong, CL_BLOCKING, CL_NON_BLOCKING};
use serde::Deserialize;
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::ptr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

type Error = Box<dyn std::error::Error>;

const MAINNET_GENESIS: &str = "3b4ef15fef27f97afb0c321358bcfff9014d5332ccbb0b03fd46d9017ce55841";
const KERNEL_SOURCE: &str = include_str!("search.cl");
const DATASET_SOURCE: &str = include_str!("dataset.cl");
/// Must match MAX_RESULTS in search.cl
const MAX_RESULTS: usize = 64;
/// How long one block template is searched before a fresh one is fetched
const TEMPLATE_LIFETIME: Duration = Duration::from_millis(1000);

#[derive(Parser, Debug)]
#[command(
    name = "NonceFoundry Miner -a imn",
    version,
    about = "IMN Hallmark · OpenCL"
)]
struct Args {
    /// Mine for a node: its RPC address, e.g. http://127.0.0.1:18556
    #[arg(short, long)]
    node: Option<String>,

    /// Mine through a Stratum bridge or pool instead of a node: its host and port
    #[arg(short, long)]
    stratum: Option<String>,
    #[arg(long, requires="stratum")]
    backup_pool: Option<String>,
    #[arg(long, default_value_t=1, value_parser=clap::value_parser!(u32).range(0..=100))]
    retries: u32,
    #[arg(long, default_value_t=5, value_parser=clap::value_parser!(u64).range(1..=600))]
    retry_pause: u64,
    #[arg(long, default_value_t=120)]
    failback: u64,
    #[arg(long, default_value_t=10, value_parser=clap::value_parser!(u64).range(1..=3600))]
    print_time: u64,
    #[arg(long, default_value="85")]
    temp_stop: String,
    #[arg(long, default_value="75")]
    temp_resume: String,
    /// Refuse a Stratum endpoint serving another network.
    #[arg(long, requires = "stratum")]
    expect_genesis: Option<String>,
    #[arg(long)]
    worker: Option<String>,

    /// Payout address for mined blocks (default: the node's own mining address).
    /// Required with --stratum.
    #[arg(short, long)]
    address: Option<String>,

    /// Bearer token, if the node was started with --rpc-token
    #[arg(long)]
    rpc_token: Option<String>,

    /// Read the bearer token from this file instead, so it does not appear in the process list
    #[arg(long, conflicts_with = "rpc_token")]
    rpc_token_file: Option<PathBuf>,

    /// List the graphics cards OpenCL can see and exit
    #[arg(long, default_value_t = false)]
    list_devices: bool,

    /// Which card to use, by its number in --list-devices
    #[arg(short, long, default_value_t = 0)]
    device: usize,

    /// Select performance, balanced (80% speed floor), auto (best MH/s/W), or eco.
    #[arg(long, value_enum, conflicts_with_all=["power","intensity","eco","efficiency_test"])]
    profile: Option<crate::power::Profile>,
    /// Use the RX 9070 XT efficiency preset.
    #[arg(long,conflicts_with_all = ["intensity", "power"])]
    eco: bool,
    /// Nonces per batch, as a power of two. Chosen to suit the card unless given
    #[arg(short, long)]
    intensity: Option<u32>,

    /// Dataset size for --benchmark: "full" (4.6 GB, the public networks) or "dev" (32 MB,
    /// private test networks). When mining, the size comes from the node or the pool.
    #[arg(long, default_value = "full")]
    pow_size: String,

    /// Check the card's hashes against the CPU implementation, then measure the hashrate
    #[arg(short, long, default_value_t = false)]
    benchmark: bool,
    /// Run an offline benchmark for this many seconds.
    #[arg(long, value_parser = clap::value_parser!(u64).range(1..), conflicts_with_all=["duration","node","stratum","measure","efficiency_test"])]
    bench: Option<u64>,
    #[arg(long)]
    efficiency_test: bool,
    /// Measure one profile offline after warmup.
    #[arg(long, conflicts_with = "efficiency_test")]
    measure: bool,

    /// Stop mining after this many seconds (default: run until stopped)
    #[arg(long)]
    duration: Option<u64>,

    /// Where the mining dataset is kept between runs (4.6 GB at full size).
    /// Default: a folder named imoney-cache beside this program.
    #[arg(long)]
    cache_dir: Option<PathBuf>,

    /// Build the dataset afresh every time and keep nothing on disk
    #[arg(long, default_value_t = false)]
    no_cache: bool,

    /// GPU duty cycle in percent. Actual board power depends on hardware and clocks.
    #[arg(short, long, default_value_t = 100, value_parser = clap::value_parser!(u8).range(10..=100))]
    power: u8,
}

#[derive(Deserialize)]
struct Template {
    /// Kept as the node sent it and returned with only the nonce filled in, so the miner
    /// does not need to understand the block's contents.
    block: Value,
    pre_pow_hash: Hash,
}

#[derive(Deserialize)]
struct SubmitResponse {
    success: bool,
    block_hash: Option<String>,
    error: Option<String>,
}

fn gpu_devices() -> Result<Vec<Device>, Error> {
    let mut devices = Vec::new();
    for platform in get_platforms()? {
        for id in platform.get_devices(CL_DEVICE_TYPE_GPU)? {
            devices.push(Device::new(id));
        }
    }
    Ok(devices)
}

/// The dataset in the card's memory. Drivers limit the size of one buffer, on NVIDIA to about
/// a quarter of the memory, so it may take several.
struct Dataset {
    parts: Vec<Buffer<cl_uint>>,
    /// Items in every part but the last, as a power of two.
    bits: u32,
}

impl Dataset {
    /// Picks the largest parts the card allows. Returns their size in bits and their number.
    fn layout(items: usize, max_bytes: u64) -> Result<(u32, usize), Error> {
        if items as u64 * 128 <= max_bytes {
            return Ok((31, 1));
        }
        (PART_ITEMS.trailing_zeros()..31)
            .rev()
            .find(|&bits| 128u64 << bits <= max_bytes)
            .map(|bits| (bits, items.div_ceil(1 << bits)))
            .filter(|&(_, parts)| parts <= 5)
            .ok_or_else(|| format!("the card allows buffers of only {} MB", max_bytes >> 20).into())
    }

    fn create(context: &Context, items: usize, bits: u32, parts: usize) -> Result<Self, Error> {
        let parts = (0..parts)
            .map(|i| {
                let first = i << bits;
                let words = (items - first).min(1 << bits) * 32;
                // SAFETY: created without a host pointer
                unsafe { Buffer::create(context, CL_MEM_READ_WRITE, words, ptr::null_mut()) }
            })
            .collect::<Result<_, _>>()?;
        Ok(Self { parts, bits })
    }

    /// The part holding an item, and the item's place in it.
    fn locate(&self, item: usize) -> (usize, usize) {
        (item >> self.bits, item & ((1 << self.bits) - 1))
    }

    /// Writes items that lie within one part.
    fn write(&mut self, queue: &CommandQueue, first: usize, words: &[u32]) -> Result<(), Error> {
        let (part, at) = self.locate(first);
        // SAFETY: the offset is in bytes. Callers write at most PART_ITEMS aligned items, which
        // never cross into the next part, and the write is blocking.
        unsafe { queue.enqueue_write_buffer(&mut self.parts[part], CL_BLOCKING, at * 128, words, &[])?; }
        Ok(())
    }
}

type Found = [cl_uint; 1 + 2 * MAX_RESULTS];
static NONE_FOUND: [cl_uint; 1] = [0];

const DEFAULT_INTENSITY: u32 = 18;

/// The largest power of two searched within 25 ms at `rate` hashes a second.
fn batch_for(rate: f64) -> usize {
    let fits = (rate * 0.025).max(1.0).log2() as u32;
    1 << fits.clamp(16, 22)
}

/// The job a batch was searched for.
#[derive(Clone)]
struct Job {
    id: String,
    pre_pow_hash: Hash,
    target: [u8; 32],
}

/// A batch the card is working on.
struct Running {
    slot: usize,
    done: opencl3::event::Event,
    job: Arc<Job>,
    nonces: usize,
}

/// A finished batch: its job, the nonces reported and how many were searched.
type Batch = (Arc<Job>, Vec<u64>, usize);

/// A graphics card holding the dataset and ready to search nonces.
struct GpuSearcher {
    /// Two batches at a time, so the card starts the next one without waiting for the CPU
    slots: [(Buffer<cl_uint>, Box<Found>); 2],
    running: std::collections::VecDeque<Running>,
    finished: Instant,
    queue: CommandQueue,
    kernel: Kernel,
    dataset: Dataset,
    dataset_items: cl_uint,
    header: Buffer<cl_uint>,
    target: Buffer<cl_uint>,
    results: Buffer<cl_uint>,
    duty: u8,
    /// Nonces in each batch
    batch: usize,
    /// Set when the card reported an error. Its memory is not trusted afterwards.
    failed: bool,
    // Dropped last: the buffers and queue above belong to it
    _program: Program,
    _context: Context,
}

impl GpuSearcher {
    /// Builds the dataset on the card itself.
    fn generate(device: &Device, cache: &[fishhash::Hash512], items: usize) -> Result<Self, Error> {
        Self::upload(device, items * 32, |context, queue, dataset| {
            let options = format!("-D CACHE_ITEMS={}u", cache.len());
            let program = Program::create_and_build_from_source(context, DATASET_SOURCE, &options)
                .map_err(|log| format!("the dataset kernel did not compile: {log}"))?;
            let kernel = Kernel::create(&program, "build")?;
            let flat = cache.as_flattened();
            // SAFETY: the light cache buffer has exactly the length of its source. Each work
            // item writes one half item, and the range stays inside the dataset.
            unsafe {
                let mut light =
                    Buffer::<cl_uint>::create(context, CL_MEM_READ_ONLY, flat.len(), ptr::null_mut())?;
                queue.enqueue_write_buffer(&mut light, CL_BLOCKING, 0, flat, &[])?;
                let total = items * 2;
                let mut shown = 0;
                // Short runs keep the display responsive and let the watchdog see progress
                for start in (0..total).step_by(BUILD_BATCH) {
                    let (part, _) = dataset.locate(start / 2);
                    ExecuteKernel::new(&kernel)
                        .set_arg(&light)
                        .set_arg(&dataset.parts[part])
                        .set_arg(&((part << dataset.bits) as cl_uint).wrapping_mul(2))
                        .set_global_work_offset(start)
                        .set_global_work_size(BUILD_BATCH.min(total - start))
                        .enqueue_nd_range(queue)?;
                    queue.finish()?;
                    progress(start + BUILD_BATCH, total, &mut shown);
                }
            }
            Ok(())
        })
    }

    /// Builds the dataset on the CPU in parts, copying each to the card and to `keep`.
    fn from_cpu(
        device: &Device,
        cache: &[fishhash::Hash512],
        items: usize,
        mut keep: Option<std::fs::File>,
    ) -> Result<(Self, Option<std::fs::File>), Error> {
        let gpu = Self::upload(device, items * 32, |_, queue, dataset| {
            let mut part = vec![[0u32; 32]; items.min(CPU_PART)];
            let mut shown = 0;
            for first in (0..items).step_by(CPU_PART) {
                let part = &mut part[..(items - first).min(CPU_PART)];
                fishhash::fill(cache, first, part);
                let flat = part.as_flattened();
                dataset.write(queue, first, flat)?;
                if let Some(Err(e)) = keep.as_mut().map(|file| file.write_all(as_bytes(flat))) {
                    eprintln!("[-] Could not keep the dataset on disk: {e}");
                    keep = None;
                }
                progress(first + CPU_PART, items, &mut shown);
            }
            Ok(())
        })?;
        Ok((gpu, keep))
    }

    fn from_cache(device: &Device, mut file: std::fs::File, words: usize) -> Result<Self, Error> {
        Self::upload(device, words, |_, queue, dataset| {
            stream_words(&mut file, words, |offset, chunk| {
                crate::control::alive();
                dataset.write(queue, offset / 128, chunk)
            })
        })
    }

    fn upload(
        device: &Device,
        words: usize,
        fill: impl FnOnce(&Context, &CommandQueue, &mut Dataset) -> Result<(), Error>,
    ) -> Result<Self, Error> {
        let context = Context::from_device(device)?;
        let queue = CommandQueue::create_default(&context, 0)?;
        // The dataset size is fixed for a network, and a kernel compiled with it as a constant
        // divides by it far faster than one handed it at run time
        let items = words / 32;
        let rdna4 = device.vendor_id().ok() == Some(0x1002)
            && device.name().is_ok_and(|name| matches!(name.trim(), "gfx1200" | "gfx1201"));
        // Lets the split layout be tested on cards that do not need it
        let limit = match std::env::var("NFM_MAX_BUFFER_MB").ok().and_then(|mb| mb.parse::<u64>().ok()) {
            Some(mb) => mb << 20,
            // The RX 9070 XT is about 10% faster with 2 GB buffers
            None if rdna4 => device.max_mem_alloc_size()?.min(2 << 30),
            None => device.max_mem_alloc_size()?,
        };
        let (bits, parts) = Dataset::layout(items, limit)?;
        if parts > 1 {
            println!("[*] Dataset split into {parts} buffers");
        }
        let options = format!("-D DATASET_ITEMS={items}u -D PARTS={parts} -D PART_BITS={bits}");
        let compile = |flags: &str| Program::create_and_build_from_source(&context, KERNEL_SOURCE, flags);
        let program = if rdna4 {
            let direct = compile(&format!("{options} -cl-std=CL2.0 -D IMN_RDNA4 -D IMN_DIRECT"));
            if direct.is_ok() {
                println!("[+] IMN OpenCL: RDNA 4 direct reads");
            }
            direct.or_else(|_| {
                let plain = compile(&format!("{options} -D IMN_RDNA4"));
                if plain.is_ok() {
                    println!("[+] IMN OpenCL: wave exchange");
                }
                plain
            }).or_else(|_| {
                eprintln!("IMN wave exchange unavailable, using portable OpenCL");
                compile(&options)
            })
        } else {
            compile(&options)
        }.map_err(|log| format!("the OpenCL kernel did not compile:\n{}", log))?;
        let kernel = Kernel::create(&program, "search")?;

        // SAFETY: each buffer is created with no host pointer and written from a slice of
        // exactly the length it was created with.
        let (dataset, header, target, results, slots) = unsafe {
            let mut dataset = Dataset::create(&context, items, bits, parts)?;
            fill(&context, &queue, &mut dataset)?;
            let header = Buffer::<cl_uint>::create(&context, CL_MEM_READ_ONLY, 8, ptr::null_mut())?;
            let target = Buffer::<cl_uint>::create(&context, CL_MEM_READ_ONLY, 8, ptr::null_mut())?;
            let mut results = Buffer::<cl_uint>::create(
                &context,
                CL_MEM_READ_WRITE,
                1 + 2 * MAX_RESULTS,
                ptr::null_mut(),
            )?;
            queue.enqueue_write_buffer(
                &mut results,
                CL_BLOCKING,
                0,
                &[0; 1 + 2 * MAX_RESULTS],
                &[],
            )?;
            let slot = || -> Result<_, Error> {
                let mut buffer = Buffer::<cl_uint>::create(&context, CL_MEM_READ_WRITE, 1 + 2 * MAX_RESULTS, ptr::null_mut())?;
                queue.enqueue_write_buffer(&mut buffer, CL_BLOCKING, 0, &[0; 1 + 2 * MAX_RESULTS], &[])?;
                Ok((buffer, Box::new([0; 1 + 2 * MAX_RESULTS])))
            };
            (dataset, header, target, results, [slot()?, slot()?])
        };

        Ok(Self {
            slots,
            running: Default::default(),
            finished: Instant::now(),
            queue,
            kernel,
            dataset,
            dataset_items: (words / 32) as cl_uint,
            header,
            target,
            results,
            duty: 100,
            batch: 1 << DEFAULT_INTENSITY,
            failed: false,
            _program: program,
            _context: context,
        })
    }

    /// Sets the block being mined and the target its hash must not exceed (big-endian bytes).
    fn set_work(&mut self, pre_pow_hash: &Hash, target: &[u8; 32]) -> Result<(), Error> {
        let mut header_words = [0u32; 8];
        let mut target_words = [0u32; 8];
        for i in 0..8 {
            header_words[i] =
                u32::from_le_bytes(pre_pow_hash.0[4 * i..4 * i + 4].try_into().unwrap());
            target_words[i] = u32::from_be_bytes(target[4 * i..4 * i + 4].try_into().unwrap());
        }
        // SAFETY: both buffers hold 8 words
        unsafe {
            self.queue.enqueue_write_buffer(
                &mut self.header,
                CL_BLOCKING,
                0,
                &header_words,
                &[],
            )?;
            self.queue.enqueue_write_buffer(
                &mut self.target,
                CL_BLOCKING,
                0,
                &target_words,
                &[],
            )?;
        }
        Ok(())
    }

    /// Picks the largest batch the card finishes in about 25 ms. Longer ones keep it busy when
    /// the CPU is slow to answer; much longer ones waste work each time a new block arrives.
    fn fit_batch(&mut self) -> Result<(), Error> {
        const TRIAL: usize = 1 << DEFAULT_INTENSITY;
        self.set_work(&Hash::from_bytes([1; 32]), &[0; 32])?;
        // The fastest of several: a busy CPU only ever makes a batch look slower
        let mut best = Duration::MAX;
        for i in 0..8 {
            let started = Instant::now();
            self.search_burst((i * TRIAL) as u64, TRIAL)?;
            best = best.min(started.elapsed());
        }
        self.batch = batch_for(TRIAL as f64 / best.as_secs_f64());
        Ok(())
    }

    /// Limits the card to working `percent` of the time.
    fn set_power(&mut self, percent: u8) {
        self.duty = percent.clamp(10, 100);
    }

    /// Pacing and power tuning need to time each batch on its own.
    fn can_queue(&self) -> bool {
        self.duty == 100 && !crate::power::tuning() && crate::power::duty(100) == 100
    }

    fn search(&mut self, start_nonce: u64, count: usize) -> Result<Vec<u64>, Error> {
        let found = self.search_paced(start_nonce, count);
        self.failed |= found.is_err();
        found
    }

    fn search_paced(&mut self, start_nonce: u64, count: usize) -> Result<Vec<u64>, Error> {
        if count < 4096 {
            return self.search_burst(start_nonce, count);
        }
        if self.duty == 100 {
            let start = Instant::now();
            let found = self.search_burst(start_nonce, count)?;
            crate::power::finish(start, count, self.duty);
            return Ok(found);
        }
        let mut found = Vec::new();
        let mut done = 0;
        while done < count {
            let burst = (count - done).min(1 << 20);
            let started = Instant::now();
            found.extend(self.search_burst(start_nonce.wrapping_add(done as u64), burst)?);
            crate::power::finish(started, burst, self.duty);
            done += burst;
        }
        Ok(found)
    }

    /// Queues a batch for the work last set. Returns an earlier one once two are queued.
    fn search_queued(&mut self, start_nonce: u64, count: usize, job: &Arc<Job>) -> Result<Option<Batch>, Error> {
        let result = self.queue_batch(start_nonce, count, job);
        self.failed |= result.is_err();
        result
    }

    fn queue_batch(&mut self, start_nonce: u64, count: usize, job: &Arc<Job>) -> Result<Option<Batch>, Error> {
        if self.running.is_empty() {
            self.finished = Instant::now();
        }
        let done = if self.running.len() == self.slots.len() { self.oldest()? } else { None };
        let slot = (0..self.slots.len()).find(|i| self.running.iter().all(|r| r.slot != *i)).unwrap_or(0);
        let (buffer, found) = &mut self.slots[slot];
        // SAFETY: the arguments match the kernel's parameters in order and type. The results
        // are read into a boxed array that is left alone until the batch is taken back, and
        // the queue is emptied before the array is dropped.
        let event = unsafe {
            if found[0] != 0 {
                self.queue.enqueue_write_buffer(buffer, CL_NON_BLOCKING, 0, &NONE_FOUND, &[])?;
            }
            let mut run = ExecuteKernel::new(&self.kernel);
            for part in &self.dataset.parts {
                run.set_arg(part);
            }
            run.set_arg(&self.dataset_items)
                .set_arg(&self.header)
                .set_arg(&(start_nonce as cl_ulong))
                .set_arg(&self.target)
                .set_arg(&*buffer)
                .set_arg(&(count as u32))
                .set_global_work_size(count.next_multiple_of(64))
                .set_local_work_size(64)
                .enqueue_nd_range(&self.queue)?;
            self.queue.enqueue_read_buffer(buffer, CL_NON_BLOCKING, 0, &mut found[..], &[])?
        };
        self.running.push_back(Running { slot, done: event, job: job.clone(), nonces: count });
        self.queue.flush()?;
        Ok(done)
    }

    /// Waits for the oldest queued batch.
    fn oldest(&mut self) -> Result<Option<Batch>, Error> {
        let Some(run) = self.running.pop_front() else { return Ok(None) };
        if let Err(e) = run.done.wait() {
            self.failed = true;
            return Err(e.into());
        }
        crate::power::finish(self.finished, run.nonces, 100);
        self.finished = Instant::now();
        let found = &self.slots[run.slot].1;
        // More hits than fit means a very low difficulty; the ones that fit are enough
        let hits = (0..(found[0] as usize).min(MAX_RESULTS))
            .map(|i| found[1 + 2 * i] as u64 | (found[2 + 2 * i] as u64) << 32)
            .collect();
        Ok(Some((run.job, hits, run.nonces)))
    }

    fn search_burst(&mut self, start_nonce: u64, count: usize) -> Result<Vec<u64>, Error> {
        let mut found = [0 as cl_uint; 1 + 2 * MAX_RESULTS];
        // SAFETY: the arguments match the kernel's parameters in order and type, and the
        // results buffer is as long as `found`.
        unsafe {
            let mut run = ExecuteKernel::new(&self.kernel);
            for part in &self.dataset.parts {
                run.set_arg(part);
            }
            run.set_arg(&self.dataset_items)
                .set_arg(&self.header)
                .set_arg(&(start_nonce as cl_ulong))
                .set_arg(&self.target)
                .set_arg(&self.results)
                .set_arg(&(count as u32))
                .set_global_work_size(count.next_multiple_of(64))
                .set_local_work_size(64)
                .enqueue_nd_range(&self.queue)?;
            self.queue
                .enqueue_read_buffer(&self.results, CL_BLOCKING, 0, &mut found, &[])?;
        }
        if found[0] == 0 {
            return Ok(Vec::new());
        }
        // SAFETY: as above
        unsafe {
            self.queue.enqueue_write_buffer(
                &mut self.results,
                CL_BLOCKING,
                0,
                &[0 as cl_uint],
                &[],
            )?;
        }
        if found[0] as usize > MAX_RESULTS {
            // Recover all nonces on low-difficulty jobs instead of silently dropping hits.
            let half = count / 2;
            let mut hits = self.search_burst(start_nonce, half)?;
            hits.extend(self.search_burst(start_nonce.wrapping_add(half as u64), count - half)?);
            return Ok(hits);
        }
        let reported = found[0] as usize;
        Ok((0..reported)
            .map(|i| found[1 + 2 * i] as u64 | (found[2 + 2 * i] as u64) << 32)
            .collect())
    }
}

impl Drop for GpuSearcher {
    fn drop(&mut self) {
        // The card may still be writing into the slots
        let _ = self.queue.finish();
    }
}

pub fn launch(mut cli: Vec<String>) -> anyhow::Result<()> {
    use anyhow::ensure;
    for arg in cli.iter_mut().skip(1) {
        match arg.as_str() {
            "-o" | "--pool" | "--url" => *arg = "--stratum".into(),
            "--seconds" => *arg = "--duration".into(),
            "--list" => *arg = "--list-devices".into(),
            _ => {}
        }
    }
    let mut args = Args::parse_from(cli);
    if args.bench.is_some() { args.benchmark = true; }
    ensure!(!args.benchmark || (args.stratum.is_none() && args.node.is_none()), "Offline benchmark cannot connect to a pool or node");
    args.eco |= args.profile == Some(crate::power::Profile::Eco);
    if matches!(
        args.profile,
        Some(crate::power::Profile::Auto | crate::power::Profile::Balanced)
    ) {
        args.intensity = Some(DEFAULT_INTENSITY);
    }
    if args.eco {
        args.intensity = Some(DEFAULT_INTENSITY);
        args.power = 69;
    }
    ensure!(
        (10..=24).contains(&args.intensity.unwrap_or(DEFAULT_INTENSITY)),
        "IMN intensity must be in 10..=24"
    );
    validate_settings(&args)?;
    if let Some(server) = &mut args.stratum {
        if let Some(s) = server.strip_prefix("stratum+tcp://") {
            *server = s.to_string();
        }
        ensure!(
            !server.contains("://") && args.node.is_none(),
            "Use one Stratum TCP endpoint"
        );
        let addr = args
            .address
            .as_mut()
            .ok_or_else(|| anyhow::anyhow!("IMN payout address required"))?;
        if let Some(expected) = validate_login(addr, server)? {
            args.expect_genesis = Some(expected.into());
        }
        if let Some(url) = &mut args.backup_pool {
            *url = url.trim_start_matches("stratum+tcp://").to_owned();
            if let Some(expected) = validate_login(addr, url)? {
                args.expect_genesis = Some(expected.into());
            }
        }
        if let Some(w) = &args.worker {
            ensure!(
                (1..=32).contains(&w.len())
                    && w.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b)),
                "Invalid worker"
            );
            addr.push('.');
            addr.push_str(w);
        }
    }
    if let Some(path) = &args.rpc_token_file {
        args.rpc_token = Some(std::fs::read_to_string(path)?.trim().to_string());
    }
    run(args).map_err(|e| anyhow::anyhow!("{}", e))
}

fn run(args: Args) -> Result<(), Error> {
    if (args.measure || args.efficiency_test) && (args.stratum.is_some() || args.node.is_some()) {
        return Err("Offline measurement cannot use a pool or node".into());
    }
    let devices = gpu_devices().map_err(|e| format!("OpenCL is not available: {}", e))?;
    if args.list_devices {
        for (i, device) in devices.iter().enumerate() {
            println!(
                "{}: {} ({}, {} MB)",
                i,
                crate::gpu::label(device).unwrap_or_default(),
                device.vendor().unwrap_or_default().trim(),
                device.global_mem_size().unwrap_or(0) / (1 << 20)
            );
        }
        return Ok(());
    }
    let device = devices
        .get(args.device)
        .ok_or("no such graphics card; see --list-devices")?;
    println!("[*] Card: {}", crate::gpu::label(device).unwrap_or_default());

    crate::power::start(&device, args.profile, args.power, true);

    if let Some(server) = &args.stratum {
        if args.address.is_none() {
            return Err("--stratum needs --address, the address to be paid".into());
        }
        let mut active = server;
        let mut failures = 0;
        let mut loaded = None;
        let mut view = None;
        let mut clock = crate::pool::FeeClock::default();
        loop {
            if let Some(developer) = crate::pool::IMN.developer_address.filter(|_| clock.due()) {
                let account = format!("{developer}.dev");
                let result = mine_stratum(device, crate::pool::IMN.default_pool, &args, &mut loaded, &mut view, &mut clock, Some(&account));
                clock.reset();
                match result {
                    Ok(()) => return Ok(()),
                    Err(e) if e.is::<Turn>() => {}
                    Err(e) => println!("[*] Fee unavailable ({e}), returning to user"),
                }
                continue;
            }
            match mine_stratum(device, active, &args, &mut loaded, &mut view, &mut clock, None) {
                Ok(()) => return Ok(()),
                Err(e) if e.is::<Turn>() => {}
                Err(e) if e.is::<PrimaryReady>() => {
                    active = server;
                    failures = 0;
                    println!("[+] Primary IMN pool available");
                }
                Err(e) if args.duration.is_some() => return Err(e),
                Err(e) => {
                    failures += 1;
                    if let Some(backup) = &args.backup_pool {
                        if failures > args.retries {
                            active = if active == server { backup } else { server };
                            failures = 0;
                        }
                    }
                    eprintln!("[-] {e}. Reconnecting to {active} in {}s.",args.retry_pause);
                    std::thread::sleep(Duration::from_secs(args.retry_pause));
                }
            }
        }
    }

    let Some(node) = args.node.as_deref().map(|n| n.trim_end_matches('/')) else {
        if !args.benchmark && !args.measure && !args.efficiency_test {
            return Err("give --node or --stratum to mine, or --benchmark".into());
        }
        let params = match args.pow_size.as_str() {
            "full" | "mainnet" => PowParams::mainnet(),
            "dev" => PowParams::dev(),
            other => return Err(format!("unknown --pow-size {}", other).into()),
        };
        let (mut gpu, _) = load(device, params, Hash::from_hex(MAINNET_GENESIS)?, &args)?;
        if args.measure || args.efficiency_test {
            gpu.set_work(&Hash::from_bytes([1; 32]), &[0; 32])?;
            let levels: &[u32] = if args.eco { &[] } else { &[17, 19, 20] };
            let duties: &[u8] = if args.eco {
                crate::efficiency::FINE_DUTIES
            } else {
                crate::efficiency::COARSE_DUTIES
            };
            return crate::efficiency::sweep(
                args.measure.then_some((gpu.batch, args.power)),
                1 << 18,
                levels,
                duties,
                |nonce, n| gpu.search_burst(nonce, n).map(|_| ()),
            );
        }
        return benchmark(&mut gpu, args.bench.unwrap_or(10));
    };

    if args.rpc_token.is_some() && node.starts_with("http://") && !is_this_machine(node) {
        eprintln!("[!] The token goes to {} unencrypted. Use an SSH tunnel or HTTPS to reach a node on another machine.", node);
    }
    // The node's genesis hash seeds the proof of work for its network
    let info: serde_json::Value = ureq::get(&format!("{}/api/v1/info", node))
        .call()?
        .into_json()?;
    let genesis = Hash::from_hex(
        info["genesis_hash"]
            .as_str()
            .ok_or("node did not report a genesis hash")?,
    )?;
    let (mut gpu, pow) = load(device, pow_params_of(&info)?, genesis, &args)?;
    println!(
        "[+] Connected to {} ({})",
        node,
        info["network"].as_str().unwrap_or("unknown network")
    );
    mine(&mut gpu, &pow, node, &args)
}

/// The dataset sizes a node reports for its network. A node from before it reported them
/// is a small-dataset one.
fn pow_params_of(info: &serde_json::Value) -> Result<PowParams, Error> {
    match (
        info["pow_light_cache_items"].as_u64(),
        info["pow_dataset_items"].as_u64(),
    ) {
        (Some(cache), Some(dataset)) => known_pow_params(cache, dataset),
        _ => Ok(PowParams::dev()),
    }
}

/// See `PowParams::known`.
fn known_pow_params(light_cache_items: u64, dataset_items: u64) -> Result<PowParams, Error> {
    PowParams::known(light_cache_items, dataset_items).ok_or_else(|| {
        format!(
            "the server asks for a dataset of unknown size ({} cache items, {} dataset items)",
            light_cache_items, dataset_items
        )
        .into()
    })
}

/// True when an http:// address names this machine.
fn is_this_machine(url: &str) -> bool {
    let rest = url.trim_start_matches("http://");
    let authority = rest.split('/').next().unwrap_or(rest);
    let host = match authority.rsplit_once(':') {
        Some((host, port)) if port.bytes().all(|b| b.is_ascii_digit()) => host,
        _ => authority,
    };
    let host = host.trim_start_matches('[').trim_end_matches(']');
    host.eq_ignore_ascii_case("localhost")
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

/// Datasets smaller than this build in a moment and are not worth keeping on disk.
const CACHE_MIN_BYTES: usize = 256 << 20;

/// Where the dataset for one network is kept. The name carries what the dataset depends on:
/// the network's genesis hash (which seeds it) and both sizes.
fn cache_path(args: &Args, params: PowParams, genesis: &Hash) -> Option<PathBuf> {
    if args.no_cache {
        return None;
    }
    let dir = match &args.cache_dir {
        Some(dir) => dir.clone(),
        // Small datasets are only kept when a folder is named for them
        None if (params.dataset_items as usize * 128) < CACHE_MIN_BYTES => return None,
        // Beside the program: on the drive the user chose to put it on, and easy to find
        None => std::env::current_exe().ok()?.parent()?.join("imoney-cache"),
    };
    Some(dir.join(format!(
        "hallmark-{}-{}-{}.dataset",
        &genesis.to_hex()[..16],
        params.light_cache_items,
        params.dataset_items
    )))
}

/// The bytes of a dataset as they are stored: each word little-endian.
fn as_bytes(flat: &[u32]) -> &[u8] {
    // SAFETY: any u32 is four valid bytes, and the length is exactly the slice's size
    unsafe { std::slice::from_raw_parts(flat.as_ptr().cast::<u8>(), std::mem::size_of_val(flat)) }
}

const UPLOAD_WORDS: usize = PART_ITEMS * 32;

fn stream_words(
    reader: &mut impl Read,
    words: usize,
    mut write: impl FnMut(usize, &[u32]) -> Result<(), Error>,
) -> Result<(), Error> {
    let mut buffer = vec![0u32; words.min(UPLOAD_WORDS)];
    for start in (0..words).step_by(UPLOAD_WORDS) {
        let chunk = &mut buffer[..(words - start).min(UPLOAD_WORDS)];
        // SAFETY: every byte pattern is a valid u32. The mutable borrow ends before upload.
        let bytes = unsafe {
            std::slice::from_raw_parts_mut(chunk.as_mut_ptr().cast::<u8>(), std::mem::size_of_val(chunk))
        };
        reader.read_exact(bytes)?;
        if cfg!(target_endian = "big") {
            chunk.iter_mut().for_each(|word| *word = u32::from_le(*word));
        }
        write(start * 4, chunk)?;
    }
    Ok(())
}

fn open_cache(path: &PathBuf, params: PowParams) -> Option<(std::fs::File, usize)> {
    let words = params.dataset_items as usize * 32;
    let file = std::fs::File::open(path).ok()?;
    (file.metadata().ok()?.len() == words as u64 * 4).then_some((file, words))
}

/// Half items the card computes per run.
const BUILD_BATCH: usize = 1 << 18;
/// Items copied to the card at a time. Parts of a split dataset are a multiple of this.
const PART_ITEMS: usize = 1 << 18;
/// Items the CPU computes before copying them to the card (32 MB).
const CPU_PART: usize = PART_ITEMS;

fn progress(done: usize, total: usize, shown: &mut usize) {
    crate::control::alive();
    let percent = done.min(total) * 100 / total;
    if percent / 20 > *shown / 20 {
        *shown = percent;
        println!("[*] Dataset {percent}%");
    }
}

/// Waits until no other worker on this machine is building a dataset on the CPU.
fn turn(cache: Option<&PathBuf>) -> Option<std::fs::File> {
    let path = match cache.and_then(|path| path.parent()) {
        Some(dir) => {
            let _ = std::fs::create_dir_all(dir);
            dir.join("build.lock")
        }
        None => std::env::temp_dir().join("noncefoundry-imn.lock"),
    };
    let file = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(path).ok()?;
    let mut told = false;
    loop {
        match file.try_lock() {
            Ok(()) => return Some(file),
            Err(std::fs::TryLockError::Error(_)) => return None,
            Err(std::fs::TryLockError::WouldBlock) => {
                if !told {
                    println!("[*] Another worker is building the dataset, waiting...");
                    told = true;
                }
                crate::control::alive();
                std::thread::sleep(Duration::from_millis(500));
            }
        }
    }
}

/// Gets the dataset onto the card and confirms the card computes the same hashes as the CPU.
/// Returns the card and a light engine for checking what it finds.
fn load(
    device: &Device,
    params: PowParams,
    genesis: Hash,
    args: &Args,
) -> Result<(GpuSearcher, HallmarkPow), Error> {
    let items = params.dataset_items as usize;
    let megabytes = items * 128 / (1 << 20);
    crate::control::alive();
    let light = HallmarkPow::new(params, genesis, PowMode::Light);
    light.context();
    crate::control::alive();
    let light_cache = fishhash::build_light_cache(&network_seed(&genesis), params.light_cache_items);

    if std::env::var_os("NFM_CPU_DATASET").is_none() {
        println!("[*] Building the mining dataset ({megabytes} MB) on the card...");
        let started = Instant::now();
        match GpuSearcher::generate(device, &light_cache, items)
            .and_then(|mut gpu| check_against_cpu(&mut gpu, &light).map(|()| gpu))
        {
            Ok(gpu) => {
                println!("[+] Built in {:.1?}; the card matches the CPU", started.elapsed());
                return Ok((with_power(gpu, args), light));
            }
            Err(e) => eprintln!("[-] The card could not build the dataset ({e}). Using the CPU."),
        }
    }

    let cache = cache_path(args, params, &genesis);
    if let Some(gpu) = stored(device, params, &light, cache.as_ref()) {
        return Ok((with_power(gpu, args), light));
    }
    let _turn = turn(cache.as_ref());
    // Another worker may have finished it while this one waited
    if let Some(gpu) = stored(device, params, &light, cache.as_ref()) {
        return Ok((with_power(gpu, args), light));
    }
    println!("[*] Building the mining dataset ({megabytes} MB) on the CPU...");
    let started = Instant::now();
    // Written under another name first, so a stopped run never leaves a file that looks complete
    let partial = cache.as_ref().map(|path| path.with_extension("partial"));
    let file = partial.as_ref().filter(|_| cfg!(target_endian = "little")).and_then(|path| {
        std::fs::File::create(path)
            .map_err(|e| eprintln!("[-] Could not keep the dataset on disk: {e}"))
            .ok()
    });
    let built = GpuSearcher::from_cpu(device, &light_cache, items, file)
        .and_then(|(mut gpu, file)| check_against_cpu(&mut gpu, &light).map(|()| (gpu, file)));
    let kept = matches!(&built, Ok((_, Some(_))));
    let built = built.map(|(gpu, _)| gpu);
    if let (Some(path), Some(partial)) = (&cache, &partial) {
        if kept && std::fs::rename(partial, path).is_ok() {
            println!("[+] Kept in {} for next time", path.display());
        } else {
            let _ = std::fs::remove_file(partial);
        }
    }
    let gpu = built?;
    println!("[+] Built in {:.1?}; the card matches the CPU", started.elapsed());
    Ok((with_power(gpu, args), light))
}

fn with_power(mut gpu: GpuSearcher, args: &Args) -> GpuSearcher {
    gpu.set_power(args.power);
    match args.intensity {
        Some(power) => gpu.batch = 1 << power,
        // Pacing works best with short batches
        None if args.power < 100 => {}
        None => gpu.failed |= gpu.fit_batch().is_err(),
    }
    gpu
}

/// Loads a dataset an earlier run kept on disk.
fn stored(
    device: &Device,
    params: PowParams,
    light: &HallmarkPow,
    path: Option<&PathBuf>,
) -> Option<GpuSearcher> {
    let path = path?;
    let started = Instant::now();
    let (file, words) = open_cache(path, params)?;
    match GpuSearcher::from_cache(device, file, words)
        .and_then(|mut gpu| check_against_cpu(&mut gpu, light).map(|()| gpu))
    {
        Ok(gpu) => {
            println!("[+] Dataset loaded from {} in {:.1?}; the card matches the CPU",
                path.display(), started.elapsed());
            Some(gpu)
        }
        Err(e) => {
            eprintln!("[-] The stored dataset is not usable ({e}). Building it again.");
            let _ = std::fs::remove_file(path);
            None
        }
    }
}

/// Compares the card with the CPU on a set of nonces: for each, the card must accept the
/// nonce against a target equal to the CPU's hash and reject it against a target one lower.
fn check_against_cpu(gpu: &mut GpuSearcher, pow: &HallmarkPow) -> Result<(), Error> {
    let header = Hash::from_bytes([0x01; 32]);
    // Cross both lane and workgroup boundaries, including a partial final group.
    let target = [0x40; 32];
    gpu.set_work(&header, &target)?;
    let mut hits = gpu.search(91, 39)?;
    hits.sort_unstable();
    let expected: Vec<u64> = (91..130)
        .filter(|&n| pow.calculate_hash(&header, n).0 <= target)
        .collect();
    if hits != expected {
        return Err("OpenCL batch disagrees with CPU".into());
    }
    for i in 0..32u64 {
        let nonce = i.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ (i << 7);
        let expected = pow.calculate_hash(&header, nonce);

        // A target equal to the hash must accept the nonce
        gpu.set_work(&header, &expected.0)?;
        if gpu.search(nonce, 1)? != vec![nonce] {
            return Err(
                format!("the card's hash for nonce {} differs from the CPU's", nonce).into(),
            );
        }
        // A target one below the hash must reject it
        let mut below = expected.0;
        for byte in below.iter_mut().rev() {
            let (value, borrow) = byte.overflowing_sub(1);
            *byte = value;
            if !borrow {
                break;
            }
        }
        gpu.set_work(&header, &below)?;
        if !gpu.search(nonce, 1)?.is_empty() {
            return Err(format!(
                "the card accepted nonce {} against a target below its hash",
                nonce
            )
            .into());
        }
    }
    Ok(())
}

/// Measures the card's hashrate. `load` has already compared it with the CPU.
fn benchmark(gpu: &mut GpuSearcher, seconds: u64) -> Result<(), Error> {
    let batch = gpu.batch;
    let header = Hash::from_bytes([0x01; 32]);
    // An unreachable target, so every batch runs in full
    gpu.set_work(&header, &[0u8; 32])?;
    let job = Arc::new(Job { id: String::new(), pre_pow_hash: header, target: [0; 32] });
    let mut nonce = 0u64;
    let mut started = Instant::now();
    let mut hashes = 0u64;
    let mut warm = false;
    while !warm || started.elapsed() < Duration::from_secs(seconds) {
        let done = if gpu.can_queue() {
            gpu.search_queued(nonce, batch, &job)?.map_or(0, |(_, _, nonces)| nonces)
        } else {
            gpu.search(nonce, batch)?;
            batch
        };
        nonce += batch as u64;
        hashes += done as u64;
        if !warm && done > 0 {
            (warm, hashes, started) = (true, 0, Instant::now());
        }
    }
    println!(
        "[+] {:.2} MH/s ({} hashes in {:.1?})",
        hashes as f64 / started.elapsed().as_secs_f64() / 1e6,
        hashes,
        started.elapsed()
    );
    Ok(())
}

/// The work a Stratum server last sent.
#[derive(Default)]
struct StratumWork {
    job_id: String,
    pre_pow_hash: Option<Hash>,
    target: Option<[u8; 32]>,
    next_target: Option<[u8; 32]>,
    /// Publish the target and its job together.
    version: u64,
    accepted: u64,
    rejected: u64,
    disconnected: bool,
    sent: std::collections::BTreeMap<u64,Instant>,
    stale: u64,
    ms: u128,
    total_ms: u128,
}

/// Shares a working card would have found, on average, before its silence is looked into.
/// A healthy card gets there by bad luck about once in 160 000 shares.
const SILENT_SHARES: f64 = 12.0;

/// Notices a card that keeps hashing but no longer finds valid shares.
#[derive(Default)]
struct Watch {
    /// Shares expected since the last valid one
    due: f64,
    wrong: u32,
    checks: u32,
}

impl Watch {
    fn searched(&mut self, nonces: usize, target: &[u8; 32]) {
        let chance = target.iter().rev().fold(0.0, |sum, &byte| (sum + f64::from(byte)) / 256.0);
        self.due += nonces as f64 * chance;
    }

    fn valid(&mut self) {
        self.due = 0.0;
        self.checks = 0;
    }

    fn suspicious(&self) -> bool {
        self.wrong >= 3 || self.due >= SILENT_SHARES * f64::from(self.checks + 1)
    }

    /// The card passed a check. Returns false if it has been silent too long regardless.
    fn passed(&mut self) -> bool {
        self.wrong = 0;
        if self.due >= SILENT_SHARES * f64::from(self.checks + 1) {
            self.checks += 1;
        }
        self.checks < 3
    }
}

/// Longest message accepted from a Stratum server. Its replies and jobs are a few hundred
/// bytes; without a limit a hostile server could send one endless line and fill memory.
const MAX_STRATUM_LINE: u64 = 16 * 1024;
/// A Stratum server silent for this long is treated as gone.
const STRATUM_SILENCE: Duration = Duration::from_secs(5 * 60);

/// Reads one JSON message from a Stratum server, refusing one longer than `MAX_STRATUM_LINE`.
fn read_stratum_line(reader: &mut impl BufRead) -> Result<Value, Error> {
    let mut line = String::new();
    let read = reader
        .by_ref()
        .take(MAX_STRATUM_LINE)
        .read_line(&mut line)?;
    if read == 0 {
        return Err("the server closed the connection".into());
    }
    if !line.ends_with('\n') {
        return Err("the server sent a message that is too long".into());
    }
    Ok(serde_json::from_str(&line)?)
}

#[derive(Debug)]
struct PrimaryReady;
impl std::fmt::Display for PrimaryReady {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {f.write_str("IMN primary available")}
}
impl std::error::Error for PrimaryReady {}
/// The developer's turn begins or is over; not a fault of the connection.
#[derive(Debug)]
struct Turn;
impl std::fmt::Display for Turn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {f.write_str("IMN fee turn")}
}
impl std::error::Error for Turn {}
/// Statistics of the user's pool. They outlive the connection, so a developer turn keeps them.
struct View {
    server: String,
    board: Arc<crate::rig::Board>,
    stats: crate::Stats,
}

// A TCP accept alone does not establish that the primary is serving this network.
fn probe(server: &str, genesis: &str) -> Result<bool, Error> {
    use std::net::ToSocketAddrs;
    let addr = server.to_socket_addrs()?.next().ok_or("Missing pool address")?;
    let timeout = Duration::from_secs(4);
    let mut socket = TcpStream::connect_timeout(&addr,timeout)?;
    socket.set_read_timeout(Some(timeout))?;
    socket.set_write_timeout(Some(timeout))?;
    writeln!(socket,"{}",json!({"id":1,"method":"mining.subscribe","params":[crate::AGENT]}))?;
    let reply=read_stratum_line(&mut BufReader::new(socket))?;
    Ok(reply["id"]==1 && reply["error"].is_null() &&
        reply["result"][1].as_str().is_some_and(|v|u16::from_str_radix(v,16).is_ok()) &&
        reply["result"][3]["genesis_hash"]==genesis)
}


/// A card with its dataset, and the network it belongs to.
struct Loaded {
    genesis: Hash,
    params: PowParams,
    gpu: GpuSearcher,
    pow: HallmarkPow,
}

fn mine_stratum(
    device: &Device,
    server: &str,
    args: &Args,
    loaded: &mut Option<Loaded>,
    view: &mut Option<View>,
    clock: &mut crate::pool::FeeClock,
    developer: Option<&str>,
) -> Result<(), Error> {
    let turn = developer.is_some();
    let address = developer
        .or(args.address.as_deref())
        .ok_or("--stratum needs --address, the address to be paid")?;
    let stream = if turn {
        use std::net::ToSocketAddrs;
        let addr = server.to_socket_addrs()?.next().ok_or("Missing pool address")?;
        TcpStream::connect_timeout(&addr, Duration::from_secs(4))
    } else {
        TcpStream::connect(server)
    }
    .map_err(|e| format!("could not connect to {}: {}", server, e))?;
    stream.set_nodelay(true)?;
    stream.set_write_timeout(Some(Duration::from_secs(10)))?;
    // A pool sends new work every few seconds; one silent this long is gone, so reconnect
    // rather than hash stale work
    stream.set_read_timeout(Some(if turn { Duration::from_secs(20) } else { STRATUM_SILENCE }))?;
    struct Session(TcpStream);
    impl Drop for Session {
        fn drop(&mut self) { let _ = self.0.shutdown(std::net::Shutdown::Both); }
    }
    let _session = Session(stream.try_clone()?);
    let mut writer = stream.try_clone()?;
    let mut reader = BufReader::new(stream);
    let mut send = |message: Value| -> Result<(), Error> {
        let mut line = message.to_string();
        line.push('\n');
        Ok(writer.write_all(line.as_bytes())?)
    };
    let read =
        |reader: &mut BufReader<TcpStream>| -> Result<Value, Error> { read_stratum_line(reader) };

    send(
        json!({ "id": 1, "method": "mining.subscribe", "params": [concat!("NonceFoundryMiner/", env!("CARGO_PKG_VERSION"))] }),
    )?;
    let subscribed = read(&mut reader)?;
    let result = &subscribed["result"];
    let extranonce = result[1]
        .as_str()
        .and_then(|hex| u16::from_str_radix(hex, 16).ok())
        .ok_or("the server did not assign an extranonce")?;
    let network = &result[3];
    let genesis = Hash::from_hex(
        network["genesis_hash"]
            .as_str()
            .ok_or("the server did not name its network")?,
    )?;
    let params = known_pow_params(
        network["light_cache_items"]
            .as_u64()
            .ok_or("the server did not give the cache size")?,
        network["dataset_items"]
            .as_u64()
            .ok_or("the server did not give the dataset size")?,
    )?;

    if let Some(expected) = &args.expect_genesis {
        if genesis.to_hex() != *expected {
            return Err("Unexpected IMN pool genesis".into());
        }
    }
    if address.starts_with("imn:") && params != PowParams::mainnet() {
        return Err("Wrong IMN network".into());
    }
    if !loaded.as_ref().is_some_and(|l| l.genesis == genesis && l.params == params && !l.gpu.failed) {
        if turn {
            return Err("another network".into());
        }
        // Free the card's memory before filling it again
        *loaded = None;
        let (gpu, pow) = load(device, params, genesis, args)?;
        *loaded = Some(Loaded { genesis, params, gpu, pow });
    }
    let Loaded { gpu, pow, .. } = loaded.as_mut().unwrap();
    let batch = gpu.batch;
    // Batches of an earlier connection
    while gpu.oldest()?.is_some() {}

    send(json!({ "id": 2, "method": "mining.authorize", "params": [address, "x"] }))?;
    if !turn {
        println!("[+] Connected to {}", server);
    }

    // A reader thread keeps the latest work; the search loop below picks it up between batches
    let work = Arc::new(Mutex::new(StratumWork::default()));
    {
        let work = work.clone();
        std::thread::spawn(move || {
            while let Ok(message) = read(&mut reader) {
                let mut work = work.lock().unwrap();
                match message["method"].as_str() {
                    Some("mining.set_target") => {
                        let target = message["params"][0]
                            .as_str()
                            .and_then(|hex| hex::decode(hex).ok());
                        let Some(value) = target.and_then(|bytes| bytes.try_into().ok()) else {
                            work.disconnected = true;
                            return;
                        };
                        work.next_target = Some(value);
                    }
                    Some("mining.notify") => {
                        if let Some(t) = work.next_target.take() {
                            work.target = Some(t);
                        }
                        work.job_id = message["params"][0]
                            .as_str()
                            .unwrap_or_default()
                            .to_string();
                        work.pre_pow_hash = message["params"][1]
                            .as_str()
                            .and_then(|hex| Hash::from_hex(hex).ok());
                        work.version += 1;
                    }
                    // A reply: id 2 is the login, anything higher a share
                    _ => match message["id"].as_u64() {
                        Some(2) if !message["error"].is_null() => {
                            eprintln!(
                                "[-] Login refused: {}",
                                message["error"][1].as_str().unwrap_or("no reason given")
                            );
                            work.disconnected = true;
                            return;
                        }
                        Some(id) if id > 2 => {
                            let Some(at) = work.sent.remove(&id) else { continue };
                            work.ms = at.elapsed().as_millis();
                            work.total_ms += work.ms;
                            if message["result"].as_bool() == Some(true) {
                                work.accepted += 1;
                            } else {
                                if message["error"][0].as_i64() == Some(21) ||
                                    message["error"][1].as_str().is_some_and(|s|s.to_ascii_lowercase().contains("stale")) {
                                    work.stale += 1;
                                }
                                work.rejected += 1;
                                if work.rejected <= 3 {
                                    eprintln!(
                                        "IMN rejection code {}",
                                        message["error"][0].as_i64().unwrap_or(-1)
                                    );
                                }
                            }
                        }
                        _ => {}
                    },
                }
            }
            work.lock().unwrap().disconnected = true;
        });
    }

    let pool = crate::pool::Pool::parse_with(server, false)?;
    let name = crate::gpu::label(device)?;
    let bus = crate::gpu::bus(device);
    let id = args.device;
    let mode = match pool.port { 19461 => "pplns", 19462 => "solo", _ => "custom" };
    if !turn && view.as_ref().is_none_or(|v| v.server != server) {
    let board = crate::rig::Board::new(
        vec![(id, name.clone(), bus, device.vendor_id()? == 0x10de)],
        format!("IMN / {}",mode.to_uppercase()), crate::colors(), args.print_time,
    );
    let limit = crate::monitor::limits(&args.temp_stop,&args.temp_resume,1)?[0];
    board.thresholds(&[(id,limit)].into_iter().collect());
    board.monitor();
    let wallet = address.split('.').next().unwrap_or(address);
    let mut stats = crate::Stats::new(&name, args.worker.as_deref().unwrap_or("gpu"), id, &pool, &crate::pool::IMN, wallet);
    stats.bus = bus;
    stats.account.address = wallet.into();
    stats.account.select(pool.own() && std::env::var("NFM_POOL_STATS").as_deref()==Ok("1"),mode);
    stats.shared = Some(Arc::new(crate::multi::Allocator::with_board(board.clone())));
    stats.print_every = Duration::from_secs(args.print_time);
    stats.fee_recipient = stats.fee_recipient.filter(|_| genesis.to_hex() == MAINNET_GENESIS);
    println!("[*] Dev fee {}", stats.fee_label());
    *view = Some(View { server: server.to_owned(), board, stats });
    }
    let View { board, stats, .. } = view.as_mut().ok_or("no user session yet")?;
    stats.audit.add(stats.work);
    stats.donation = turn;
    stats.audit.current_fee = turn;
    stats.audit.paying = stats.fee_recipient.is_some();
    stats.endpoint = pool.label();
    if turn {
        stats.event("Dev fee 1% / NonceFoundry PPLNS");
    }
    let paying = stats.fee_recipient.is_some();
    // Shares and hashes of earlier connections
    let (good, bad, stale, work_before, ms_before) =
        (stats.good, stats.bad, stats.stale, stats.work, stats.total_ms);
    let mut developed = Duration::ZERO;
    let mut finished = Instant::now();
    let connected = Instant::now();
    let reconnect = crate::monitor::RECONNECT.load(std::sync::atomic::Ordering::Relaxed);
    let started = stats.start;
    let mut hashes: u64 = 0;
    let mut next_id: u64 = 3;
    // This connection's nonces all start with the extranonce; the rest counts up
    let mut counter: u64 = rand::random::<u64>() & 0x0000_ffff_ffff_ffff;
    let mut last_probe = Instant::now();
    let mut probe_task: Option<std::thread::JoinHandle<bool>> = None;
    let mut loaded_version = 0;
    let mut current: Option<Arc<Job>> = None;
    let mut watch = Watch::default();
    let mut leaving: Option<Instant> = None;
    loop {
        let pending;
        {
            let work = work.lock().unwrap();
            if work.disconnected {
                return Err("the server closed the connection".into());
            }
            if work.version != loaded_version {
                loaded_version = work.version;
                if let (Some(pre_pow_hash), Some(target)) = (work.pre_pow_hash, work.target) {
                    gpu.set_work(&pre_pow_hash, &target)?;
                    current = Some(Arc::new(Job { id: work.job_id.clone(), pre_pow_hash, target }));
                }
            }
            pending = (next_id - 3).saturating_sub(work.accepted + work.rejected);
            if !turn {
                stats.good = good + work.accepted;
                stats.stale = stale + work.stale;
                stats.bad = bad + work.rejected - work.stale;
                stats.ms = work.ms;
                stats.total_ms = ms_before + work.total_ms;
            }
            stats.jobs = loaded_version;
        }
        if turn && (current.is_none() && connected.elapsed().as_secs() >= 20 || connected.elapsed().as_secs() >= 180) {
            return Err("no work in time".into());
        }
        if if turn { developed >= crate::pool::FeeClock::SLOT } else { clock.due() } {
            // Let the last shares be answered before leaving
            if pending > 0 && leaving.get_or_insert_with(Instant::now).elapsed() < Duration::from_secs(1) {
                std::thread::sleep(Duration::from_millis(5));
                continue;
            }
            return Err(Box::new(Turn));
        }
        if !turn && args.duration.is_none() && args.failback > 0 && args.stratum.as_deref()!=Some(server) {
            if probe_task.as_ref().is_some_and(|t|t.is_finished()) {
                if probe_task.take().unwrap().join().unwrap_or(false) {return Err(Box::new(PrimaryReady));}
            }
            if probe_task.is_none() && last_probe.elapsed().as_secs()>=args.failback {
                last_probe=Instant::now();
                let primary=args.stratum.clone().unwrap();
                let network=genesis.to_hex();
                probe_task=Some(std::thread::spawn(move || probe(&primary,&network).unwrap_or(false)));
            }
        }
        if reconnect != crate::monitor::RECONNECT.load(std::sync::atomic::Ordering::Relaxed) {
            let _ = writer.shutdown(std::net::Shutdown::Both);
            return Err("Manual reconnect".into());
        }
        let paused = board.pause(id);
        stats.work = work_before + hashes;
        stats.imn_power = gpu.duty;
        if pending >= 1024 {return Err("Too many unanswered shares".into());}
        stats.show(&name, pending as usize, paused.unwrap_or(if current.is_some() {"Mining"} else {"Waiting"}));
        board.tick(false);
        if args
            .duration
            .is_some_and(|seconds| started.elapsed() >= Duration::from_secs(seconds))
        {
            let deadline = Instant::now() + Duration::from_secs(3);
            while Instant::now() < deadline {
                let w = work.lock().unwrap();
                if w.disconnected || w.accepted + w.rejected >= next_id - 3 {
                    break;
                }
                drop(w);
                std::thread::sleep(Duration::from_millis(10));
            }
            let _work = work.lock().unwrap();
            println!(
                "[*] Finished: {} shares accepted, {} rejected, {:.2} MH/s average",
                stats.good,
                stats.bad + stats.stale,
                stats.work as f64 / started.elapsed().as_secs_f64() / 1e6
            );
            return Ok(());
        }
        if paused.is_some() {
            // Their job will be old by the time mining resumes
            while gpu.oldest()?.is_some() {}
            std::thread::sleep(Duration::from_millis(100));
            continue;
        }
        let adjust = crate::monitor::ADJUST.load(std::sync::atomic::Ordering::Relaxed);
        gpu.set_power((i32::from(args.power) + adjust).clamp(10,100) as u8);
        let Some(job) = &current else {
            std::thread::sleep(Duration::from_millis(50));
            continue;
        };

        let start_nonce = (extranonce as u64) << 48 | counter;
        let done = if gpu.can_queue() {
            gpu.search_queued(start_nonce, batch, job)?
        } else {
            // The batch searched here takes its turn after those still queued
            match gpu.oldest()? {
                Some(done) => {
                    counter = counter.wrapping_sub(batch as u64);
                    Some(done)
                }
                None => Some((job.clone(), gpu.search(start_nonce, batch)?, batch)),
            }
        };
        counter = counter.wrapping_add(batch as u64) & 0x0000_ffff_ffff_ffff;
        let Some((job, candidates, searched)) = done else { continue };
        let Job { id: job_id, pre_pow_hash, target } = &*job;
        hashes += searched as u64;
        let busy = finished.elapsed().min(Duration::from_secs(1));
        finished = Instant::now();
        if turn {
            developed += busy;
        } else if paying {
            clock.add(busy);
        }
        watch.searched(searched, target);
        // Private devnet can solve multiple blocks per batch. Only send one per tip.
        let dev = params.light_cache_items == PowParams::dev().light_cache_items;
        for nonce in candidates {
            let digest = pow.calculate_hash(pre_pow_hash, nonce).0;
            if digest > *target {
                eprintln!("[-] The card reported nonce {} but the CPU rejects it; check the card and driver", nonce);
                watch.wrong += 1;
                continue;
            }
            watch.valid();
            if !turn {
                stats.audit.best = stats.audit.best.max(crate::monitor::difficulty(&digest));
            }
            work.lock().unwrap().sent.insert(next_id, Instant::now());
            send(
                json!({ "id": next_id, "method": "mining.submit", "params": [address, job_id, format!("{:016x}", nonce)] }),
            )?;
            next_id += 1;
            if dev {
                std::thread::sleep(Duration::from_millis(250));
                break;
            }
        }
        if watch.suspicious() {
            eprintln!("[!] GPU {id} finds no valid shares. Checking it against the CPU.");
            let checked = check_against_cpu(gpu, pow);
            if checked.is_err() || !watch.passed() {
                // Reconnecting fills the card's memory again
                gpu.failed = true;
                let why = checked.err().map_or_else(|| "no shares for too long".into(), |e| e.to_string());
                return Err(format!("GPU {id} gives wrong results ({why}). Rebuilding its dataset; lower the overclock if this repeats").into());
            }
            if let Some(job) = &current {
                gpu.set_work(&job.pre_pow_hash, &job.target)?;
            }
        }
    }
}

/// Mines for a node: fetch a block template, search for a nonce, submit, repeat.
fn mine(
    gpu: &mut GpuSearcher,
    pow: &HallmarkPow,
    node: &str,
    args: &Args,
) -> Result<(), Error> {
    let batch = gpu.batch;
    let template_url = match &args.address {
        Some(address) => format!("{}/api/v1/mining/template?address={}", node, address),
        None => format!("{}/api/v1/mining/template", node),
    };
    let submit_url = format!("{}/api/v1/mining/submit", node);

    let mut hashes: u64 = 0;
    let mut blocks_found: u64 = 0;
    let started = Instant::now();
    let mut last_report = Instant::now();
    loop {
        if args
            .duration
            .is_some_and(|seconds| started.elapsed() >= Duration::from_secs(seconds))
        {
            println!(
                "[*] Finished: {} blocks accepted, {:.2} MH/s average",
                blocks_found,
                hashes as f64 / started.elapsed().as_secs_f64() / 1e6
            );
            return Ok(());
        }
        let template: Template = match ureq::get(&template_url).call() {
            Ok(response) => response.into_json()?,
            Err(e) => {
                eprintln!("[-] Could not fetch work: {}. Retrying...", e);
                std::thread::sleep(Duration::from_secs(2));
                continue;
            }
        };
        let mut block = template.block;
        let pre_pow_hash = template.pre_pow_hash;
        let bits = block["header"]["bits"]
            .as_u64()
            .ok_or("the node's work has no difficulty")? as u32;
        gpu.set_work(&pre_pow_hash, &compact_to_u256(bits))?;

        let fetched = Instant::now();
        let mut nonce = rand::random::<u64>();
        let mut found = None;
        while found.is_none() && fetched.elapsed() < TEMPLATE_LIFETIME {
            let candidates = gpu.search(nonce, batch)?;
            nonce = nonce.wrapping_add(batch as u64);
            hashes += batch as u64;
            for candidate in candidates {
                if pow.verify(&pre_pow_hash, candidate, bits) {
                    found = Some(candidate);
                    break;
                }
                eprintln!("[-] The card reported nonce {} but the CPU rejects it; check the card and driver", candidate);
            }
        }

        if let Some(nonce) = found {
            block["header"]["nonce"] = json!(nonce);
            let mut request = ureq::post(&submit_url);
            if let Some(token) = &args.rpc_token {
                request = request.set("Authorization", &format!("Bearer {}", token));
            }
            match request.send_json(serde_json::json!({ "block": block })) {
                Ok(response) => {
                    let result: SubmitResponse = response.into_json()?;
                    if result.success {
                        blocks_found += 1;
                        println!(
                            "[+] Block accepted: {} | DAA score {} | {} found so far",
                            result.block_hash.unwrap_or_default(),
                            block["header"]["daa_score"],
                            blocks_found
                        );
                    }
                }
                // A stale template (another block arrived first) is rejected; that is normal
                Err(ureq::Error::Status(400, response)) => {
                    let result: SubmitResponse = response.into_json()?;
                    println!(
                        "[*] Block not accepted: {}",
                        result.error.unwrap_or_default()
                    );
                }
                Err(ureq::Error::Status(401, _)) => {
                    return Err("the node requires --rpc-token".into())
                }
                Err(e) => eprintln!("[-] Could not submit block: {}", e),
            }
        }

        if last_report.elapsed() > Duration::from_secs(10) {
            println!(
                "[*] {:.2} MH/s",
                hashes as f64 / started.elapsed().as_secs_f64() / 1e6
            );
            last_report = Instant::now();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A server can only pick one of the dataset sizes the networks use.
    #[test]
    fn only_known_dataset_sizes_are_accepted() {
        let mainnet = PowParams::mainnet();
        assert_eq!(
            known_pow_params(
                mainnet.light_cache_items as u64,
                mainnet.dataset_items as u64
            )
            .unwrap(),
            mainnet
        );
        assert_eq!(known_pow_params(16_411, 262_147).unwrap(), PowParams::dev());
        assert!(known_pow_params(0, 0).is_err());
        assert!(known_pow_params(16_411, u32::MAX as u64).is_err());
        // A size that a cast to 32 bits would have turned into a known one
        assert!(known_pow_params(16_411, (1u64 << 32) + 262_147).is_err());
    }

    /// An endless line from a server is refused instead of filling memory.
    #[test]
    fn stratum_messages_have_a_length_limit() {
        let ok = b"{\"id\":1,\"result\":true}\n".to_vec();
        assert_eq!(
            read_stratum_line(&mut BufReader::new(&ok[..])).unwrap()["result"],
            json!(true)
        );
        let endless = vec![b'x'; MAX_STRATUM_LINE as usize * 4];
        let err = read_stratum_line(&mut BufReader::new(&endless[..]))
            .unwrap_err()
            .to_string();
        assert!(err.contains("too long"), "{}", err);
    }

    #[test]
    fn a_token_is_only_sent_in_the_clear_to_this_machine() {
        assert!(is_this_machine("http://127.0.0.1:18556"));
        assert!(is_this_machine("http://localhost:18556/"));
        assert!(is_this_machine("http://[::1]:18556"));
        assert!(!is_this_machine("http://192.168.0.2:18556"));
        assert!(!is_this_machine("http://node.example:18556"));
    }
}

#[cfg(test)]
fn config_args(section: &Value) -> anyhow::Result<Vec<String>> {
    config_args_for(section, None)
}

pub fn eligible_devices() -> anyhow::Result<Vec<usize>> {
    let devices = gpu_devices().map_err(|e| anyhow::anyhow!("OpenCL: {e}"))?;
    let ids: Vec<_> = devices.iter().enumerate().filter(|(_,device)| {
        matches!(device.vendor_id(), Ok(0x1002 | 0x10de)) &&
            device.global_mem_size().unwrap_or_default() >= PowParams::mainnet().dataset_items as u64 * 128
    }).map(|(i,_)|i).collect();
    anyhow::ensure!(!ids.is_empty(), "No compatible AMD or NVIDIA GPU for IMN");
    Ok(ids)
}

pub fn device_count() -> anyhow::Result<usize> {
    Ok(gpu_devices().map_err(|e| anyhow::anyhow!("OpenCL: {e}"))?.len())
}

pub fn config_args_for(section: &Value, bench: Option<u64>) -> anyhow::Result<Vec<String>> {
    use anyhow::{ensure, Context};
    let mut args = vec!["--coin".into(), "imn".into()];
    for (k, v) in section.as_object().context("Expected IMN object")? {
        if k == "coin" {
            continue;
        }
        ensure!(
            matches!(
                k.as_str(),
                "address"
                    | "pool"
                    | "worker"
                    | "device"
                    | "devices"
                    | "seconds"
                    | "power"
                    | "backup_pool"
                    | "retries"
                    | "retry_pause"
                    | "failback"
                    | "temp_stop"
                    | "temp_resume"
                    | "print_time"
                    | "intensity"
                    | "expect_genesis"
                    | "profile"
                    | "cache_dir"
            ),
            "Unknown IMN option {k}"
        );
        let val = if let Some(s) = v.as_str() {
            s.to_owned()
        } else {
            v.as_u64()
                .context("Expected string or integer")?
                .to_string()
        };
        args.extend([format!("--{}", k.replace('_', "-")), val]);
    }
    ensure!(section.get("device").is_none() || section.get("devices").is_none(), "Specify GPU selection only once");
    if let Some(n) = bench { args.extend(["--bench".into(),n.to_string()]); }
    let mut check = args[1..].to_vec();
    if let Some(i) = check.iter().position(|a|a=="--devices") {
        crate::multi::select(&check[i+1],256)?;
        check.drain(i..i+2);
    }
    for flag in check.iter_mut().skip(1).step_by(2) {
        if flag == "--pool" {
            *flag = "--stratum".into();
        }
    }
    let parsed = Args::try_parse_from(check)?;
    validate_settings(&parsed)?;
    ensure!((10..=24).contains(&parsed.intensity.unwrap_or(DEFAULT_INTENSITY)), "Invalid intensity");
    if bench.is_some() { return Ok(args); }
    let addr = parsed.address.context("IMN address required")?;

    let server = parsed.stratum.context("IMN pool required")?;
    validate_login(
        &addr,
        server.strip_prefix("stratum+tcp://").unwrap_or(&server),
    )?;
    let (host, port) = server
        .strip_prefix("stratum+tcp://")
        .unwrap_or(&server)
        .rsplit_once(':')
        .context("Expected host:port")?;
    ensure!(
        !host.is_empty() && !host.contains('/') && port.parse::<u16>().is_ok_and(|p| p != 0),
        "Invalid IMN pool"
    );
    if let Some(w) = parsed.worker {
        ensure!(
            (1..=32).contains(&w.len())
                && w.bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"_-".contains(&c)),
            "Invalid worker"
        );
    }
    ensure!((10..=24).contains(&parsed.intensity.unwrap_or(DEFAULT_INTENSITY)), "Invalid intensity");
    if let Some(g) = parsed.expect_genesis {
        ensure!(Hash::from_hex(&g).is_ok(), "Invalid genesis");
    }
    Ok(args)
}

pub fn check_device(i: usize) -> anyhow::Result<()> {
    let cards = gpu_devices().map_err(|e| anyhow::anyhow!("OpenCL: {e}"))?;
    anyhow::ensure!(i < cards.len(), "IMN GPU unavailable");
    Ok(())
}

fn validate_settings(args: &Args) -> anyhow::Result<()> {
    use anyhow::ensure;
    ensure!(args.failback == 0 || args.failback >= 5, "Failback must be 0 or at least 5 seconds");
    crate::monitor::limits(&args.temp_stop,&args.temp_resume,1)?;
    if let Some(url) = &args.stratum {
        let primary = crate::pool::Pool::parse_with(url,false)?;
        ensure!(!primary.tls,"IMN requires TCP");
        if let Some(backup) = &args.backup_pool {
            let other = crate::pool::Pool::parse_with(backup,false)?;
            ensure!(!other.tls && !primary.same_endpoint(&other),"Expected a different IMN TCP backup");
            ensure!(!(primary.own() && other.own() && primary.port!=other.port),"Backup changes payout mode");
            if let Some(addr) = &args.address {
                validate_login(addr,backup.strip_prefix("stratum+tcp://").unwrap_or(backup))?;
            }
        }
    }
    Ok(())
}

fn validate_login(addr: &str, server: &str) -> anyhow::Result<Option<&'static str>> {
    use anyhow::ensure;
    use imoney_core::{Address, AddressType};
    let decoded = Address::decode(addr).map_err(|_| anyhow::anyhow!("Invalid IMN address"))?;
    ensure!(
        decoded.to_string() == addr
            && matches!(
                decoded.address_type,
                AddressType::PubKeyHash | AddressType::PostQuantumHash
            ),
        "Expected a canonical IMN wallet address"
    );
    if let Some((host, port)) = server.rsplit_once(':') {
        if host
            .trim_end_matches('.')
            .eq_ignore_ascii_case("noncefoundry.online")
        {
            ensure!(
                addr.starts_with("imn:") && matches!(port, "19461" | "19462"),
                "Invalid IMN mainnet address or port"
            );
            let expected = MAINNET_GENESIS;
            return Ok(Some(expected));
        }
    }
    Ok(None)
}
#[cfg(test)]
mod login_tests {
    use super::*;
    use imoney_core::{Address, AddressType, Network};
    #[test]
    fn supported_wallets_only() {
        for kind in [
            AddressType::PubKeyHash,
            AddressType::PostQuantumHash,
            AddressType::ScriptHash,
        ] {
            let a = Address::from_public_key(Network::Testnet, kind, &[7; 32]).to_string();
            assert!(validate_login(&a, "NONCEFOUNDRY.ONLINE.:19462").is_err());
            let job = json!({"coin":"IMN","address":a,"worker":"test_1","pool":"127.0.0.1:19461","device":0});
            assert_eq!(config_args(&job).is_ok(), kind != AddressType::ScriptHash);
        }
    }
}

#[cfg(test)]
mod upload_tests {
    use super::*;
    #[test]
    fn upload_tail_and_offsets() {
        let mut input = std::io::repeat(0).take((UPLOAD_WORDS * 4) as u64)
            .chain(std::io::Cursor::new([1, 2, 3, 4]));
        let mut sizes = Vec::new();
        stream_words(&mut input, UPLOAD_WORDS + 1, |offset, data| {
            sizes.push((offset, data.len(), data[0]));
            Ok(())
        }).unwrap();
        assert_eq!(sizes, [(0, UPLOAD_WORDS, 0), (UPLOAD_WORDS * 4, 1, 0x04030201)]);
    }

    #[test]
    fn dataset_layout_follows_the_buffer_limit() {
        let items = PowParams::mainnet().dataset_items as usize;
        let layout = |mb: u64| Dataset::layout(items, mb << 20).ok();
        assert_eq!(layout(13_000), Some((31, 1)));
        assert_eq!(layout(4_096), Some((25, 2))); // 16 GB NVIDIA
        assert_eq!(layout(3_072), Some((24, 3))); // 12 GB
        assert_eq!(layout(2_048), Some((24, 3))); // 8 GB
        assert_eq!(layout(2_047), Some((23, 5)));
        assert_eq!(layout(1_536), Some((23, 5))); // 6 GB
        assert_eq!(layout(1_000), None);
    }

    #[test]
    fn silent_cards_are_checked() {
        let mut target = [0u8; 32];
        target[2] = 1; // one nonce in 2^24
        let mut watch = Watch::default();
        watch.searched(1 << 24, &target);
        assert!((watch.due - 1.0).abs() < 1e-9 && !watch.suspicious());
        watch.searched(11 << 24, &target);
        assert!(watch.suspicious());
        // Bad luck: the card is fine, so the next check comes later
        assert!(watch.passed() && !watch.suspicious());
        watch.searched(12 << 24, &target);
        assert!(watch.suspicious() && watch.passed());
        watch.searched(12 << 24, &target);
        assert!(watch.suspicious() && !watch.passed());
        watch.valid();
        assert!(!watch.suspicious());
        watch.wrong = 3;
        assert!(watch.suspicious() && watch.passed() && !watch.suspicious());
    }

    #[test]
    fn batch_fits_the_card() {
        assert_eq!(batch_for(57e6), 1 << 20);
        assert_eq!(batch_for(140e6), 1 << 21);
        assert_eq!(batch_for(12e6), 1 << 18);
        assert_eq!(batch_for(0.0), 1 << 16);
        assert_eq!(batch_for(f64::INFINITY), 1 << 22);
    }

    #[test]
    fn truncated_input_is_not_uploaded() {
        let mut input = &b"abc"[..];
        assert!(stream_words(&mut input, 1, |_, _| panic!("partial data")).is_err());
    }
}
