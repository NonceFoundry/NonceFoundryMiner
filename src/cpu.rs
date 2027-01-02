//! Yespower 1.0 CPU mining for Stratum V1 pools (VARV, BI3 and custom parameters).
use anyhow::{ensure, Context, Result};
use sha2::{Digest, Sha256};
use std::sync::{
    atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    mpsc, Arc, RwLock,
};

static PORTABLE: AtomicBool = AtomicBool::new(false);

#[no_mangle]
extern "C" fn nfm_use_avx2() -> i32 {
    #[cfg(target_arch = "x86_64")]
    return (!PORTABLE.load(Ordering::Relaxed) && is_x86_feature_detected!("avx2")) as i32;
    #[cfg(not(target_arch = "x86_64"))]
    0
}

#[no_mangle]
extern "C" fn nfm_zen3() -> i32 {
    #[cfg(target_arch = "x86_64")]
    {
        use std::{arch::x86_64::__cpuid, sync::OnceLock};
        static VERMEER: OnceLock<bool> = OnceLock::new();
        return *VERMEER.get_or_init(|| {
            let v = __cpuid(0);
            [v.ebx, v.edx, v.ecx] == [0x68747541, 0x69746e65, 0x444d4163]
                && v.eax >= 1 && (__cpuid(1).eax & 0x0fff_0ff0) == 0x00a2_0f10
        }) as i32;
    }
    #[cfg(not(target_arch = "x86_64"))]
    0
}

fn has_sha() -> bool {
    #[cfg(target_arch = "x86_64")]
    return !PORTABLE.load(Ordering::Relaxed) && is_x86_feature_detected!("sha")
        && is_x86_feature_detected!("ssse3") && is_x86_feature_detected!("sse4.1");
    #[cfg(not(target_arch = "x86_64"))]
    false
}

#[no_mangle]
unsafe extern "C" fn nfm_sha_block(state: *mut [u32; 8], block: *const [u8; 64]) -> i32 {
    if !has_sha() { return 0; }
    // The C transform passes an aligned state and a disjoint 64-byte block.
    let input = sha2::digest::generic_array::GenericArray::from_slice(unsafe { &*block });
    sha2::compress256(unsafe { &mut *state }, std::slice::from_ref(input));
    1
}

pub fn select_kernel(portable: bool) {
    PORTABLE.store(portable, Ordering::Relaxed);
    println!("[cpu] Yespower {} / SHA-256 {}",
        if nfm_use_avx2() != 0 { "AVX2" } else { "baseline" },
        if has_sha() { "SHA-NI" } else { "portable" });
}

#[cfg(windows)]
static PAGES: AtomicBool = AtomicBool::new(false);
fn pages_requested() -> bool {
    #[cfg(windows)]
    return PAGES.load(Ordering::Relaxed);
    #[cfg(not(windows))]
    false
}

#[cfg(windows)]
pub fn large_pages(enable: bool) -> i32 {
    // SAFETY: both operations use process-local atomic counters.
    unsafe {
        if enable { PAGES.store(true, Ordering::Relaxed); nfm_large_enable(); }
        nfm_large_count()
    }
}

extern "C" {
    #[cfg(windows)]
    fn nfm_large_enable();
    #[cfg(windows)]
    fn nfm_large_count() -> i32;
    fn nfm_yespower_new() -> *mut std::ffi::c_void;
    fn nfm_yespower_hash(
        local: *mut std::ffi::c_void,
        data: *const u8,
        len: usize,
        n: u32,
        r: u32,
        pers: *const u8,
        perslen: usize,
        out: *mut u8,
    ) -> i32;
    fn nfm_yespower_free(local: *mut std::ffi::c_void);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Params {
    pub n: u32,
    pub r: u32,
    pub key: &'static str,
}
impl Params {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.n.is_power_of_two() && (1024..=1 << 20).contains(&self.n),
            "Yespower N must be a power of two from 1024"
        );
        ensure!((1..=64).contains(&self.r), "Yespower r must be 1 to 64");
        ensure!(self.key.len() <= 128, "Yespower key is too long");
        Ok(())
    }
    pub fn label(&self) -> String {
        if self.key.is_empty() {
            format!("N {} · r {}", self.n, self.r)
        } else {
            format!("N {} · r {} · {}", self.n, self.r, self.key)
        }
    }
}

/// Scratch memory owned by one thread.
pub struct Hasher(*mut std::ffi::c_void);
// SAFETY: the region is used by exactly one thread at a time and freed once.
unsafe impl Send for Hasher {}
impl Hasher {
    pub fn new() -> Result<Self> {
        // SAFETY: returns an owned allocation or null.
        let p = unsafe { nfm_yespower_new() };
        ensure!(!p.is_null(), "Yespower memory allocation failed");
        Ok(Self(p))
    }
    /// Raw 32-byte digest. Interpreted as a little-endian 256-bit number.
    pub fn hash(&mut self, p: &Params, header: &[u8; 80]) -> Result<[u8; 32]> {
        let mut out = [0u8; 32];
        // SAFETY: valid pointers and lengths. The C side keeps no references.
        let rc = unsafe {
            nfm_yespower_hash(
                self.0,
                header.as_ptr(),
                header.len(),
                p.n,
                p.r,
                p.key.as_ptr(),
                p.key.len(),
                out.as_mut_ptr(),
            )
        };
        ensure!(rc == 0, "Yespower hash failed");
        Ok(out)
    }
}
impl Drop for Hasher {
    fn drop(&mut self) {
        // SAFETY: allocated by nfm_yespower_new and freed exactly once.
        unsafe { nfm_yespower_free(self.0) }
    }
}

pub fn sha256d(data: &[u8]) -> [u8; 32] {
    Sha256::digest(Sha256::digest(data)).into()
}

/// Yespower pools use the YiiMP / cpuminer-opt convention: the share target is
/// diff1 / (difficulty / 65536), where diff1 is 0xffff * 2^208.
pub const TARGET_FACTOR: f64 = 65536.0;
/// Little-endian 256-bit share target for a Stratum difficulty.
pub fn target(difficulty: f64) -> Result<[u8; 32]> {
    ensure!(
        difficulty.is_finite() && difficulty > 0.,
        "invalid share difficulty"
    );
    let value = 65535.0 * 2f64.powi(208) * TARGET_FACTOR / difficulty;
    let mut t = [0u8; 32];
    if value >= 2f64.powi(256) {
        return Ok([0xff; 32]);
    }
    // Exact for the binary64 value: mantissa bits placed at their exponent.
    let bits = value.to_bits();
    let exp = ((bits >> 52) & 0x7ff) as i32;
    ensure!(exp > 0, "share difficulty out of range");
    let mantissa = (bits & ((1 << 52) - 1)) | (1 << 52);
    let shift = exp - 1075;
    for i in 0..53i32 {
        if mantissa >> i & 1 == 1 {
            let pos = i + shift;
            if (0..256).contains(&pos) {
                t[pos as usize / 8] |= 1 << (pos % 8);
            }
        }
    }
    Ok(t)
}
/// Compare little-endian 256-bit numbers.
pub fn meets(hash: &[u8; 32], target: &[u8; 32]) -> bool {
    hash.iter().rev().cmp(target.iter().rev()).is_le()
}

/// One Stratum V1 job, ready to hash.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Job {
    pub id: String,
    pub prev: [u8; 32],
    pub coinb1: Vec<u8>,
    pub coinb2: Vec<u8>,
    pub branches: Vec<[u8; 32]>,
    pub version: u32,
    pub bits: u32,
    pub time: u32,
    pub ntime: String,
    pub height: Option<u64>,
}
fn hex32(v: &serde_json::Value) -> Result<[u8; 32]> {
    let mut w = [0; 32];
    hex::decode_to_slice(v.as_str().context("missing hex field")?, &mut w)?;
    Ok(w)
}
fn be32(v: &serde_json::Value) -> Result<u32> {
    let s = v.as_str().context("missing hex word")?;
    ensure!(s.len() == 8, "expected 4-byte hex word");
    Ok(u32::from_str_radix(s, 16)?)
}
impl Job {
    /// mining.notify params: job, prevhash, coinb1, coinb2, branches, version, nbits, ntime, clean.
    pub fn parse(a: &serde_json::Value) -> Result<Self> {
        let mut prev = hex32(&a[1])?;
        // Stratum sends the previous hash with each 4-byte word reversed.
        for w in prev.chunks_exact_mut(4) {
            w.reverse();
        }
        let coinb1 = hex::decode(a[2].as_str().context("coinb1")?)?;
        let coinb2 = hex::decode(a[3].as_str().context("coinb2")?)?;
        ensure!(coinb1.len() + coinb2.len() < 16384, "coinbase too large");
        let branches = a[4]
            .as_array()
            .context("merkle branches")?
            .iter()
            .map(hex32)
            .collect::<Result<Vec<_>>>()?;
        ensure!(branches.len() <= 32, "too many merkle branches");
        let id = a[0].as_str().context("job id")?;
        ensure!(!id.is_empty() && id.len() <= 128, "invalid job id");
        Ok(Self {
            id: id.to_owned(),
            prev,
            height: coinbase_height(&coinb1),
            coinb1,
            coinb2,
            branches,
            version: be32(&a[5])?,
            bits: be32(&a[6])?,
            time: be32(&a[7])?,
            ntime: a[7].as_str().unwrap_or_default().to_owned(),
        })
    }
    /// First 76 header bytes for one extranonce pair. The nonce follows.
    pub fn header(&self, extranonce1: &[u8], extranonce2: &[u8]) -> [u8; 80] {
        let mut coinbase = self.coinb1.clone();
        coinbase.extend_from_slice(extranonce1);
        coinbase.extend_from_slice(extranonce2);
        coinbase.extend_from_slice(&self.coinb2);
        let mut root = sha256d(&coinbase);
        for b in &self.branches {
            let mut pair = [0u8; 64];
            pair[..32].copy_from_slice(&root);
            pair[32..].copy_from_slice(b);
            root = sha256d(&pair);
        }
        let mut h = [0u8; 80];
        h[..4].copy_from_slice(&self.version.to_le_bytes());
        h[4..36].copy_from_slice(&self.prev);
        h[36..68].copy_from_slice(&root);
        h[68..72].copy_from_slice(&self.time.to_le_bytes());
        h[72..76].copy_from_slice(&self.bits.to_le_bytes());
        h
    }
}
/// BIP34 height from the coinbase script, if present. Display only.
fn coinbase_height(coinb1: &[u8]) -> Option<u64> {
    // version(4) inputs(1) prevout(36) script length(1), then the height push.
    let n = *coinb1.get(42)? as usize;
    if !(1..=8).contains(&n) {
        return None;
    }
    let mut v = [0u8; 8];
    v[..n].copy_from_slice(coinb1.get(43..43 + n)?);
    Some(u64::from_le_bytes(v))
}

/// Work shared with the hashing threads. A new generation cancels older work.
pub struct Work {
    pub profile: Option<Params>,
    pub generation: u64,
    pub job: Job,
    pub extranonce1: Vec<u8>,
    pub extranonce2_size: usize,
    pub target: [u8; 32],
}
pub struct Share {
    pub digest: [u8;32],
    pub generation: u64,
    pub job: String,
    pub extranonce2: String,
    pub ntime: String,
    pub nonce: u32,
}
// Keep each lane's cursor alive across job changes, reconnects and fee sessions.
// One byte identifies the lane. The rest of extranonce2 extends the counter.
fn extra(index: usize, cursor: u64, size: usize) -> Option<Vec<u8>> {
    let value = ((cursor >> 32) << 8) | index as u64;
    if size < 8 && value >= 1u64 << (size * 8) {
        return None;
    }
    Some(value.to_le_bytes()[..size].to_vec())
}

// Unlimited sessions avoid a contended write on every hash.
fn reserve(remaining: &AtomicU64) -> bool {
    let mut left = remaining.load(Ordering::Relaxed);
    while left != u64::MAX {
        if left == 0 {
            return false;
        }
        match remaining.compare_exchange_weak(left, left - 1, Ordering::Relaxed, Ordering::Relaxed)
        {
            Ok(_) => return true,
            Err(n) => left = n,
        }
    }
    true
}

mod adaptive;

pub struct Miner {
    active: Arc<AtomicUsize>,
    adaptive: bool,
    work: Arc<RwLock<Option<Arc<Work>>>>,
    pub hashes: Arc<AtomicU64>,
    remaining: Arc<AtomicU64>,
    pub shares: mpsc::Receiver<Share>,
    stop: Arc<AtomicBool>,
    threads: Vec<std::thread::JoinHandle<()>>,
}
impl Miner {
    #[cfg(test)]
    pub fn start(params: Params, count: usize) -> Result<Self> {
        Self::start_on(params, count, 0)
    }
    pub fn start_on(params: Params, count: usize, mask: usize) -> Result<Self> {
        Self::with_capacity(params, count, mask, count, false)
    }
    pub fn adaptive(params: Params, count: usize, mask: usize) -> Result<Self> {
        let limit = if mask == 0 {
            default_threads()
        } else {
            mask.count_ones() as usize
        };
        Self::with_capacity(
            params,
            count,
            mask,
            (count + 2).min(limit).min(256).max(count),
            true,
        )
    }
    fn with_capacity(
        params: Params,
        count: usize,
        mask: usize,
        capacity: usize,
        adaptive: bool,
    ) -> Result<Self> {
        params.validate()?;
        ensure!((1..=256).contains(&count), "Threads must be 1 to 256");
        let (tx, shares) = mpsc::sync_channel(4096);
        let mut miner = Self {
            active: Arc::new(AtomicUsize::new(count)),
            adaptive,
            work: Arc::default(),
            hashes: Arc::default(),
            shares,
            remaining: Arc::new(AtomicU64::new(u64::MAX)),
            stop: Arc::default(),
            threads: Vec::new(),
        };
        for index in 0..capacity {
            let active = miner.active.clone();
            let (work, hashes, stop, tx, remaining) = (
                miner.work.clone(),
                miner.hashes.clone(),
                miner.stop.clone(),
                tx.clone(),
                miner.remaining.clone(),
            );
            let mut hasher = Hasher::new()?;
            miner.threads.push(
                std::thread::Builder::new()
                    .name(format!("yespower-{index}"))
                    .spawn(move || {
                        bind_worker(worker_mask(mask, index));
                        yield_to_others();
                        let duty = std::env::var("NFM_CPU_DUTY").ok()
                            .and_then(|s| s.parse::<u32>().ok())
                            .filter(|n| (1..=100).contains(n)).unwrap_or(100);
                        let mut slice = std::time::Instant::now();
                        let mut generation = None;
                        let mut header = [0u8; 80];
                        let mut cursor = 0u64;
                        let mut extranonce2 = String::new();
                        while !stop.load(Ordering::Relaxed) {
                            if crate::monitor::PAUSED.load(Ordering::Relaxed) {
                                std::thread::park_timeout(std::time::Duration::from_millis(100));
                                continue;
                            }
                            if index >= active.load(Ordering::Acquire) {
                                std::thread::park();
                                continue;
                            }
                            // Pausing takes the write lock, so it waits for reserved hashes
                            // and their shares to finish before changing accounts.
                            let guard = work.read().unwrap();
                            let Some(w) = guard.as_ref() else {
                                drop(guard);
                                std::thread::park_timeout(std::time::Duration::from_millis(50));
                                continue;
                            };
                            if !reserve(&remaining) {
                                drop(guard);
                                std::thread::park_timeout(std::time::Duration::from_millis(10));
                                continue;
                            }
                            let nonce = cursor as u32;
                            if generation != Some(w.generation) || nonce == 0 {
                                let Some(x) = extra(index, cursor, w.extranonce2_size) else {
                                    eprintln!("CPU nonce space exhausted");
                                    stop.store(true, Ordering::Relaxed);
                                    return;
                                };
                                extranonce2 = hex::encode(&x);
                                header = w.job.header(&w.extranonce1, &x);
                                generation = Some(w.generation);
                            }
                            header[76..].copy_from_slice(&nonce.to_le_bytes());
                            match hasher.hash(w.profile.as_ref().unwrap_or(&params), &header) {
                                Ok(h) => {
                                    if meets(&h, &w.target) {
                                        let share = Share {
                                            digest:h,
                                            generation: w.generation,
                                            job: w.job.id.clone(),
                                            extranonce2: extranonce2.clone(),
                                            ntime: w.job.ntime.clone(),
                                            nonce,
                                        };
                                        // Back off without holding the job lock. A new job
                                        // can still invalidate a share while the queue drains.
                                        match tx.try_send(share) {
                                            Ok(()) => {}
                                            Err(mpsc::TrySendError::Full(mut pending)) => {
                                                hashes.fetch_add(1, Ordering::Release);
                                                cursor += 1;
                                                drop(guard);
                                                while !stop.load(Ordering::Acquire) {
                                                    std::thread::park_timeout(std::time::Duration::from_millis(2));
                                                    let current = work.read().unwrap();
                                                    if current.as_ref().map(|j|j.generation) != Some(pending.generation) {
                                                        break;
                                                    }
                                                    match tx.try_send(pending) {
                                                        Ok(()) => break,
                                                        Err(mpsc::TrySendError::Full(s)) => pending = s,
                                                        Err(mpsc::TrySendError::Disconnected(_)) => return,
                                                    }
                                                }
                                                continue;
                                            }
                                            Err(mpsc::TrySendError::Disconnected(_)) => return,
                                        }
                                    }
                                }
                                Err(e) => {
                                    eprintln!("{e}");
                                    stop.store(true, Ordering::Relaxed);
                                    return;
                                }
                            }
                            cursor += 1;
                            hashes.fetch_add(1, Ordering::Release);
                            drop(guard);
                            if duty < 100 {
                                let busy = slice.elapsed();
                                if busy >= std::time::Duration::from_millis(20) {
                                    let rest = busy.min(std::time::Duration::from_millis(100))
                                        .mul_f64((100 - duty) as f64 / duty as f64);
                                    std::thread::sleep(rest);
                                    slice = std::time::Instant::now();
                                }
                            }
                        }
                    })?,
            );
        }
        Ok(miner)
    }
    pub fn threads(&self) -> usize {
        self.active.load(Ordering::Acquire)
    }
    fn resize(&self, count: usize) {
        assert!((1..=self.threads.len()).contains(&count));
        let old = self.active.swap(count, Ordering::AcqRel);
        if count > old {
            for t in &self.threads[old..count] {
                t.thread().unpark();
            }
        }
    }
    pub fn monitor(&self) -> adaptive::Monitor<'_> {
        adaptive::Monitor::new(self)
    }
    pub fn healthy(&self) -> bool {
        !self.stop.load(Ordering::Relaxed)
    }
    pub fn begin(&self, budget: u64) {
        self.set(None);
        self.remaining.store(budget, Ordering::Relaxed);
    }
    pub fn set(&self, w: Option<Arc<Work>>) {
        *self.work.write().unwrap() = w;
        for t in &self.threads[..self.threads()] {
            t.thread().unpark();
        }
    }
}
impl Drop for Miner {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        for t in self.threads.drain(..) {
            t.thread().unpark();
            let _ = t.join();
        }
    }
}
pub fn default_threads() -> usize {
    std::thread::available_parallelism().map_or(1, |n| n.get())
}
fn scratch(p: &Params) -> u64 {
    128 * u64::from(p.n) * u64::from(p.r)
}

fn candidates(logical: usize, cache: Option<u64>, per: u64) -> Vec<usize> {
    let max = logical.clamp(1, 256);
    let Some(bytes) = cache else {
        return vec![max];
    };
    // Sample both sides of the cache capacity. Not all of each region is hot.
    let mut counts: Vec<_> = [4, 6, 7, 8, 10, 12]
        .into_iter()
        .map(|scale| ((bytes * scale / (4 * per)) as usize).clamp(1, max))
        .collect();
    if counts.last() == Some(&max) {
        counts.extend([max * 3 / 4, max * 7 / 8, max - 1].map(|n| n.max(1)));
    }
    let center = ((2 * bytes / per) as usize).clamp(1, max);
    if center < max {
        counts.extend([center.saturating_sub(1).max(1), center + 1]);
    }
    counts.sort_unstable();
    counts.dedup();
    counts
}

pub fn auto_threads(p: &Params) -> usize {
    let max = default_threads().clamp(1, 256);
    l3_bytes().map_or(max, |l3| ((2 * l3 / scratch(p)) as usize).clamp(1, max))
}

pub fn benchmark_work() -> Result<Arc<Work>> {
    let job = Job::parse(&serde_json::json!([
        "bench",
        "00".repeat(32),
        "00",
        "00",
        [],
        "20000000",
        "1e00ffff",
        "00000000",
        true
    ]))?;
    Ok(Arc::new(Work {
        profile: None,
        generation: 1,
        job,
        extranonce1: vec![0; 4],
        extranonce2_size: 4,
        target: [0; 32],
    }))
}

#[cfg(windows)]
pub fn physical_cores(all: bool) -> usize {
    use windows_sys::Win32::System::{
        SystemInformation::*,
        Threading::{GetActiveProcessorGroupCount, GetCurrentProcess, GetProcessAffinityMask},
    };
    let mut len = 0;
    let (mut allowed, mut system) = (0, 0);
    // SAFETY: single group only. Read the fixed header and first group from
    // each variable-length processor record after checking the returned size.
    unsafe {
        if GetActiveProcessorGroupCount() != 1
            || GetProcessAffinityMask(GetCurrentProcess(), &mut allowed, &mut system) == 0
        {
            return 0;
        }
        GetLogicalProcessorInformationEx(RelationProcessorCore, std::ptr::null_mut(), &mut len);
        let mut buf = vec![0u64; (len as usize).div_ceil(8)];
        if len == 0
            || GetLogicalProcessorInformationEx(
                RelationProcessorCore,
                buf.as_mut_ptr().cast(),
                &mut len,
            ) == 0
        {
            return 0;
        }
        let mut pos = 0;
        let mut classes = [0usize; 256];
        while pos + 8 <= len as usize {
            let ptr = buf.as_ptr().cast::<u8>().add(pos);
            let size = ptr.add(4).cast::<u32>().read_unaligned() as usize;
            if size < 8 + std::mem::size_of::<PROCESSOR_RELATIONSHIP>() || pos + size > len as usize
            {
                return 0;
            }
            let core = ptr.add(8).cast::<PROCESSOR_RELATIONSHIP>().read_unaligned();
            if core.GroupCount != 1 || core.GroupMask[0].Group != 0 {
                return 0;
            }
            let available = core.GroupMask[0].Mask & allowed;
            classes[core.EfficiencyClass as usize] |= available & available.wrapping_neg();
            pos += size;
        }
        if all {
            return classes.iter().fold(0, |acc, &m| acc | m);
        }
        let mut masks = classes.into_iter().rev().filter(|m| *m != 0);
        let best = masks.next().unwrap_or(0);
        // On symmetric SMT processors compare one sibling per physical
        // core with normal scheduling. Avoid retesting an identical mask.
        if best != allowed {
            best
        } else {
            0
        }
    }
}
#[derive(Clone, Copy, Default)]
struct Topology {
    fast: usize,
    physical: usize,
    allowed: usize,
}

impl Topology {
    fn detect() -> Self {
        #[cfg(windows)]
        {
            use windows_sys::Win32::System::Threading::{
                GetActiveProcessorGroupCount, GetCurrentProcess, GetProcessAffinityMask,
            };
            let (mut allowed, mut system) = (0, 0);
            // SAFETY: query this process with two writable masks.
            if unsafe {
                GetActiveProcessorGroupCount() == 1
                    && GetProcessAffinityMask(GetCurrentProcess(), &mut allowed, &mut system) != 0
            } {
                return Self { fast: physical_cores(false), physical: physical_cores(true), allowed };
            }
        }
        Self::default()
    }

    // Leave the first performance core free for desktop and interrupt work.
    fn reserved_fast(self) -> usize {
        if self.fast == self.physical || self.fast.count_ones() < 3 {
            return 0;
        }
        let mask = self.fast & self.fast.wrapping_sub(1);
        if mask & !self.allowed == 0 { mask } else { 0 }
    }

    fn placement(self, count: usize) -> usize {
        if self.physical == 0 || count == 0 || count > self.allowed.count_ones() as usize {
            return 0;
        }
        let mut selected = 0usize;
        for mut group in [self.fast, self.physical & !self.fast, self.allowed & !self.physical] {
            while group != 0 && selected.count_ones() < count as u32 {
                selected |= group & group.wrapping_neg();
                group &= group - 1;
            }
        }
        if selected & !self.allowed == 0 { selected } else { 0 }
    }
}

#[test]
fn hybrid_placement() {
    let cpu = Topology { fast: 0x5555, physical: 0xffff5555, allowed: 0xffffffff };
    assert_eq!(cpu.reserved_fast(), 0x5554);
    assert_eq!(Topology { physical: cpu.fast, ..cpu }.reserved_fast(), 0);
    assert_eq!(cpu.placement(8), 0x5555);
    assert_eq!(cpu.placement(24), 0xffff5555);
    assert_eq!(cpu.placement(28), 0xffff55ff);
    assert_eq!(cpu.placement(33), 0);
    assert_eq!(Topology::default().placement(8), 0);
}

fn worker_mask(mut mask: usize, index: usize) -> usize {
    if mask == 0 { return 0; }
    for _ in 0..index {
        mask &= mask.wrapping_sub(1);
    }
    mask & mask.wrapping_neg()
}

#[test]
fn separate_cpu_masks() {
    assert_eq!(worker_mask(0, 1), 0);
    assert_eq!(worker_mask(0x501, 0), 1);
    assert_eq!(worker_mask(0x501, 1), 0x100);
    assert_eq!(worker_mask(0x501, 2), 0x400);
}

/// Lowers the priority of a CPU mining thread. The threads that feed the GPUs need the CPU for
/// an instant between batches, and a card stands idle for as long as they wait for it.
fn yield_to_others() {
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::System::Threading::*;
        SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
    }
    // On Linux the nice value belongs to the thread, not the whole process
    #[cfg(target_os = "linux")]
    unsafe {
        libc::setpriority(libc::PRIO_PROCESS, 0, 15);
    }
}

fn bind_worker(_mask: usize) {
    #[cfg(windows)]
    if _mask != 0 {
        use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadAffinityMask};
        // SAFETY: applies only to this worker until it exits.
        if unsafe { SetThreadAffinityMask(GetCurrentThread(), _mask) } == 0 {
            eprintln!("CPU affinity unavailable, using OS scheduling");
        }
    }
}

fn profile_path(
    params: Params,
    logical: usize,
    cache: Option<u64>,
    topology: Topology,
) -> Option<std::path::PathBuf> {
    use std::{env, path::PathBuf};
    #[cfg(windows)]
    let base = PathBuf::from(env::var_os("LOCALAPPDATA")?);
    #[cfg(not(windows))]
    let base = env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .or_else(|| env::var_os("HOME").map(|v| PathBuf::from(v).join(".cache")))?;
    #[cfg(target_arch = "x86_64")]
    let model = {
        use std::arch::x86_64::__cpuid;
        let mut bytes = Vec::new();
        if __cpuid(0x80000000).eax >= 0x80000004 {
            for id in 0x80000002..=0x80000004 {
                let r = __cpuid(id);
                for word in [r.eax, r.ebx, r.ecx, r.edx] {
                    bytes.extend(word.to_le_bytes());
                }
            }
        }
        bytes
    };
    #[cfg(not(target_arch = "x86_64"))]
    let model = env::consts::ARCH.as_bytes();
    let mask = topology.fast;
    let mut id = Sha256::new();
    id.update(model);
    if matches!(params.r, 8 | 32) && params.n == 2048 && nfm_use_avx2() != 0 && nfm_zen3() != 0 {
        id.update(b"zen3-pwx");
    }
    id.update(topology.physical.to_le_bytes());
    id.update(topology.allowed.to_le_bytes());
    id.update(format!(
        "v6:{}:{params:?}:{logical}:{cache:?}:{mask}:{}:{}:{}{}",
        env!("CARGO_PKG_VERSION"),
        pages_requested(), nfm_use_avx2(), has_sha(),
        if params.r == 32 && params.n == 2048 && nfm_use_avx2() != 0 { "-xy" } else { "" }
    ));
    Some(
        base.join("NonceFoundryMiner")
            .join(format!("cpu-{}.json", hex::encode(&id.finalize()[..12]))),
    )
}

fn read_profile(data: &str, logical: usize, mask: usize) -> Option<(usize, usize, f64)> {
    let v: serde_json::Value = serde_json::from_str(data).ok()?;
    let count = usize::try_from(v["threads"].as_u64()?).ok()?;
    let pinned = usize::try_from(v["mask"].as_u64()?).ok()?;
    let rate = v["hps"].as_f64()?;
    if !(1..=logical.min(256)).contains(&count)
        || rate <= 0.
        || (pinned != 0 && (pinned & !mask != 0 || count != pinned.count_ones() as usize))
    {
        return None;
    }
    Some((count, pinned, rate))
}

pub fn tune_threads(params: Params, refresh: bool) -> Result<(usize, usize)> {
    use std::time::{Duration, Instant};
    let cache = l3_bytes();
    let logical = default_threads();
    let topology = Topology::detect();
    let mut choices = if logical <= 16 {
        (1..=logical).collect()
    } else {
        candidates(logical, cache, scratch(&params))
    };
    // Include the physical-core count if it is near the cache-based candidates.
    let physical = topology.physical.count_ones() as usize;
    if physical > 0 && physical <= logical && physical <= *choices.last().unwrap() {
        choices.push(physical);
        choices.sort_unstable();
        choices.dedup();
    }
    if choices.len() == 1 {
        return Ok((choices[0], 0));
    }
    println!(
        "[cpu] L3 {} MiB | scratch {} KiB/thread",
        cache.unwrap_or_default() >> 20,
        scratch(&params) >> 10
    );
    let work = benchmark_work()?;
    let measure = |count, millis, mask| -> Result<f64> {
        let miner = Miner::start_on(params, count, mask)?;
        miner.set(Some(work.clone()));
        std::thread::sleep(Duration::from_millis(200));
        let mut rates = [0.; 3];
        for rate in &mut rates {
            let before = miner.hashes.load(Ordering::Acquire);
            let start = Instant::now();
            std::thread::sleep(Duration::from_millis(millis));
            *rate = (miner.hashes.load(Ordering::Acquire) - before) as f64
                / start.elapsed().as_secs_f64();
        }
        ensure!(miner.healthy(), "CPU tuning failed");
        rates.sort_by(f64::total_cmp);
        Ok(rates[1])
    };
    let path = profile_path(params, logical, cache, topology);
    if !refresh {
        if let Some((count, affinity, expected)) = path
            .as_ref()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .and_then(|s| {
                let (count, pinned, rate) = read_profile(&s, logical, topology.allowed)?;
                (pinned == 0 || pinned == topology.placement(count) || pinned == topology.reserved_fast())
                    .then_some((count, pinned, rate))
            })
        {
            let current = measure(count, 500, affinity)?;
            if current >= 0.9 * expected {
                println!("[cpu] Saved profile: {count} threads at {current:.0} H/s");
                return Ok((count, affinity));
            }
            println!("[cpu] Below 90% of saved speed, retuning");
        }
    }
    let save = |count: usize, affinity: usize, rate: f64| {
        if let Some(p) = path.as_ref() {
            let v = serde_json::json!({"threads":count,"mask":affinity,"hps":rate});
            if std::fs::create_dir_all(p.parent().unwrap())
                .and_then(|_| std::fs::write(p, v.to_string()))
                .is_err()
            {
                eprintln!("[cpu] Could not save tuning profile");
            }
        }
        (count, affinity)
    };
    let mut results = Vec::new();
    for count in choices {
        let rate = measure(count, 200, 0)?;
        println!("[cpu] {count:3} threads   {rate:.0} H/s");
        results.push((count, rate));
    }
    // Retest the fastest profiles under sustained load, in reverse trial order.
    results.sort_by(|a, b| b.1.total_cmp(&a.1));
    results.truncate(3);
    results.sort_by_key(|r| std::cmp::Reverse(r.0));
    for (count, rate) in &mut results {
        let sustained = measure(*count, 650, 0)?;
        println!("[cpu] {count:3} threads   {sustained:.0} H/s (retest)");
        *rate = sustained;
    }
    let best = select_threads(&results)?;
    let base = results.iter().find(|r| r.0 == best).unwrap().1;
    // A thread count that loses under OS scheduling can still win when pinned.
    let mut trial = None;
    let mut placements: Vec<_> = results.iter().map(|&(n, _)| (n, topology.placement(n))).collect();
    if params.r == 32 && params.n == 2048 {
        let spare = topology.reserved_fast();
        if spare != 0 {
            placements.push((spare.count_ones() as usize, spare));
            let full = (topology.fast.count_ones() as usize, topology.fast);
            if !placements.contains(&full) {
                placements.push(full);
            }
        }
    }
    for (count, mask) in placements {
        if mask == 0 {
            continue;
        }
        let rate = measure(count, 500, mask)?;
        println!("[cpu] {count:3} threads   {rate:.0} H/s (affinity {mask:#x})");
        if trial.is_none_or(|(_, _, peak)| rate > peak) {
            trial = Some((count, mask, rate));
        }
    }
    if let Some((count, mask, rate)) = trial {
        if rate > base * 1.03 {
            // Reverse the order on confirmation to limit warm-up bias.
            let confirm = measure(count, 900, mask)?;
            let baseline = measure(best, 900, 0)?;
            println!("[cpu] Confirm: {count} pinned {confirm:.0} H/s, {best} auto {baseline:.0} H/s");
            if affinity_wins([rate, confirm], [base, baseline]) {
                println!("[cpu] Using affinity {mask:#x}");
                return Ok(save(count, mask, confirm));
            }
        }
    }
    Ok(save(best, 0, base))
}

fn affinity_wins(pinned: [f64; 2], auto: [f64; 2]) -> bool {
    pinned.into_iter().zip(auto).all(|(p, a)| a > 0. && p > a * 1.03)
}

fn select_threads(results: &[(usize, f64)]) -> Result<usize> {
    let peak = results.iter().map(|r| r.1).fold(0., f64::max);
    ensure!(peak > 0., "No CPU benchmark results");
    results
        .iter()
        .filter(|r| r.1 >= peak * 0.98)
        .map(|r| r.0)
        .min()
        .context("No valid thread count")
}

#[cfg(target_os = "linux")]
fn l3_bytes() -> Option<u64> {
    // Sum distinct L3 instances (one per CCD or socket).
    let mut seen = std::collections::BTreeMap::new();
    for cpu in std::fs::read_dir("/sys/devices/system/cpu").ok()?.flatten() {
        let dir = cpu.path().join("cache/index3");
        let (Ok(size), Ok(ids)) = (
            std::fs::read_to_string(dir.join("size")),
            std::fs::read_to_string(dir.join("shared_cpu_list")),
        ) else {
            continue;
        };
        let size = size.trim();
        let kib: u64 = size.strip_suffix('K').unwrap_or(size).parse().ok()?;
        seen.insert(ids.trim().to_owned(), kib * 1024);
    }
    let total: u64 = seen.values().sum();
    (total > 0).then_some(total)
}
#[cfg(windows)]
fn l3_bytes() -> Option<u64> {
    use windows_sys::Win32::System::SystemInformation::{
        GetLogicalProcessorInformation, RelationCache, SYSTEM_LOGICAL_PROCESSOR_INFORMATION,
    };
    let mut len = 0u32;
    // SAFETY: the first call reports the buffer size; the second fills it.
    unsafe {
        GetLogicalProcessorInformation(std::ptr::null_mut(), &mut len);
        let n = len as usize / std::mem::size_of::<SYSTEM_LOGICAL_PROCESSOR_INFORMATION>();
        let mut buf: Vec<SYSTEM_LOGICAL_PROCESSOR_INFORMATION> = Vec::with_capacity(n);
        if n == 0 || GetLogicalProcessorInformation(buf.as_mut_ptr(), &mut len) == 0 {
            return None;
        }
        buf.set_len(len as usize / std::mem::size_of::<SYSTEM_LOGICAL_PROCESSOR_INFORMATION>());
        let total: u64 = buf
            .iter()
            .filter(|i| i.Relationship == RelationCache && i.Anonymous.Cache.Level == 3)
            .map(|i| u64::from(i.Anonymous.Cache.Size))
            .sum();
        (total > 0).then_some(total)
    }
}
#[cfg(not(any(windows, target_os = "linux")))]
fn l3_bytes() -> Option<u64> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn portable_matches_accelerated() -> Result<()> {
        struct Restore(bool);
        impl Drop for Restore {
            fn drop(&mut self) {
                PORTABLE.store(self.0, Ordering::Relaxed);
            }
        }
        let _restore = Restore(PORTABLE.load(Ordering::Relaxed));
        let mut h = Hasher::new()?;
        for coin in [crate::pool::VARV, crate::pool::BI3] {
            let crate::pool::Algo::Yespower(params) = coin.algo else { unreachable!() };
            for i in 0..32u32 {
                let mut header = std::array::from_fn(|j| (j as u8).wrapping_mul(37).wrapping_add(i as u8));
                header[76..].copy_from_slice(&i.wrapping_mul(0x9e3779b9).to_le_bytes());
                PORTABLE.store(true, Ordering::Relaxed);
                let reference = h.hash(&params, &header)?;
                PORTABLE.store(false, Ordering::Relaxed);
                assert_eq!(h.hash(&params, &header)?, reference, "{} header {i}", coin.symbol);
            }
        }
        Ok(())
    }

    // Consensus vectors shared with the NonceFoundry pool: header bytes 0..80.
    #[test]
    fn profile_limits() {
        let data = r#"{"threads":6,"mask":63,"hps":1610}"#;
        assert_eq!(read_profile(data, 16, 255), Some((6, 63, 1610.)));
        assert!(read_profile(data, 16, 0xfe).is_none());
        assert!(read_profile(&data.replace("63", "31"), 16, 255).is_none());
        assert!(read_profile(data, 4, 255).is_none());
        assert!(read_profile(data, 16, 0).is_none());
        assert!(read_profile("{}", 16, 255).is_none());
        assert!(read_profile(&data.replace("1610", "0"), 16, 255).is_none());
    }

    #[test]
    fn affinity_needs_two_wins() {
        assert!(affinity_wins([104., 210.], [100., 200.]));
        assert!(!affinity_wins([110., 205.], [100., 200.]));
        assert!(!affinity_wins([103., 210.], [100., 200.]));
        assert!(!affinity_wins([104., 210.], [0., 200.]));
    }

    #[test]
    fn stable_thread_choice() {
        assert_eq!(select_threads(&[(9, 100.), (6, 97.), (7, 98.)]).unwrap(), 7);
        assert!(select_threads(&[(8, 0.)]).is_err());
    }

    #[test]
    fn cache_profiles() {
        let l3 = Some(36 << 20);
        for n in [24, 28, 32] {
            assert!(candidates(32, l3, 2 << 20).contains(&n));
        }
        for n in [6, 7, 8, 9, 10, 11] {
            assert!(candidates(32, l3, 8 << 20).contains(&n));
        }
        assert!(candidates(16, Some(32 << 20), 8 << 20).contains(&6));
        assert_eq!(candidates(16, Some(32 << 20), 2 << 20), [12, 14, 15, 16]);
        assert_eq!(candidates(1, l3, 2 << 20), [1]);
        assert_eq!(candidates(512, None, 2 << 20), [256]);
    }

    #[test]
    fn nonce_carry() {
        assert_eq!(extra(255, u32::MAX as u64, 4), Some(vec![255, 0, 0, 0]));
        assert_eq!(extra(255, 1 << 32, 4), Some(vec![255, 1, 0, 0]));
        assert_eq!(extra(0, 1 << 32, 1), None);
    }

    #[test]
    fn fee_profile_only_applies_to_its_job() -> Result<()> {
        for coin in [crate::pool::VARV, crate::pool::BI3] {
            let crate::pool::Algo::Yespower(dev) = coin.algo else { unreachable!() };
            let user = Params { key: "custom test", ..dev };
            let m = Miner::start(user, 1)?;
            let mut reference = Hasher::new()?;
            for (i, profile) in [None, Some(dev), None].into_iter().enumerate() {
                let mut work = benchmark_work()?;
                let w = Arc::get_mut(&mut work).unwrap();
                w.generation = i as u64 + 1;
                w.profile = profile;
                w.target[31] = 128;
                let start = m.hashes.load(Ordering::Acquire);
                let mut header = w.job.header(&w.extranonce1, &[0; 4]);
                let mut expected = Vec::new();
                for n in start..start+16 {
                    header[76..].copy_from_slice(&(n as u32).to_le_bytes());
                    if meets(&reference.hash(if i==1 { &dev } else { &user }, &header)?, &w.target) {
                        expected.push(n as u32);
                    }
                }
                m.begin(16);
                m.set(Some(work));
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
                while m.hashes.load(Ordering::Acquire) < start+16 {
                    assert!(std::time::Instant::now() < deadline);
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
                m.set(None);
                assert_eq!(m.shares.try_iter().map(|s| s.nonce).collect::<Vec<_>>(), expected);
            }
        }
        Ok(())
    }

    #[test]
    fn exact_cpu_budget_and_unique_shares() -> Result<()> {
        use std::time::Duration;
        let miner = Miner::start(
            Params {
                n: 2048,
                r: 8,
                key: "BigCoin/yespower1.0",
            },
            4,
        )?;
        let mut seen = std::collections::HashSet::new();
        let mut total = 0;
        for (generation, budget) in [(1, 99), (2, 1), (3, 17), (4, 82), (5, 1)] {
            miner.begin(budget);
            let mut work = benchmark_work()?;
            let w = Arc::get_mut(&mut work).unwrap();
            w.target = [255; 32];
            w.generation = generation;
            miner.set(Some(work));
            for _ in 0..budget {
                let share = miner.shares.recv_timeout(Duration::from_secs(3))?;
                assert_eq!(share.generation, generation);
                assert!(seen.insert((share.extranonce2, share.nonce)));
            }
            miner.set(None);
            total += budget;
            assert_eq!(miner.hashes.load(Ordering::Acquire), total);
            assert!(miner.shares.try_recv().is_err());
        }
        Ok(())
    }

    #[test]
    fn consensus_vectors() -> Result<()> {
        let header: [u8; 80] = std::array::from_fn(|i| i as u8);
        let mut h = Hasher::new()?;
        for (p, raw) in [
            (
                Params {
                    n: 2048,
                    r: 8,
                    key: "BigCoin/yespower1.0",
                },
                "757a410daff6f040692bdb64ff06bf6f00b95de24b9616f66e70ef6c7087e1e3",
            ),
            (
                Params {
                    n: 2048,
                    r: 32,
                    key: "BI3LYX",
                },
                "0a4d406fce572a075a0425fab49e993b3bcdcf2bf68af6a7c93986ab192b4a31",
            ),
        ] {
            assert_eq!(hex::encode(h.hash(&p, &header)?), raw);
        }
        Ok(())
    }
    #[test]
    fn targets_follow_pool_bits() -> Result<()> {
        // The pool sends 2^(bits-32) * 65535 for a target of 2^(256-bits).
        for bits in [6, 9, 15, 24, 40] {
            let t = target(2f64.powi(bits - 32) * 65535.0)?;
            let mut expect = [0u8; 32];
            let pos = (256 - bits) as usize;
            expect[pos / 8] = 1 << (pos % 8);
            assert_eq!(t, expect, "bits {bits}");
        }
        let mut below = [0u8; 32];
        below[31] = 0x01;
        assert!(meets(&below, &target(2f64.powi(6 - 32) * 65535.0)?));
        below[31] = 0x04; // exactly the target: accepted
        assert!(meets(&below, &target(2f64.powi(6 - 32) * 65535.0)?));
        below[0] = 1; // one above the target
        assert!(!meets(&below, &target(2f64.powi(6 - 32) * 65535.0)?));
        assert_eq!(target(1e-30)?, [0xff; 32]);
        assert!(target(0.).is_err());
        Ok(())
    }
    #[test]
    fn job_header_matches_pool_layout() -> Result<()> {
        // Same layout as the pool: prevhash word swap, coinbase merkle leaf, LE fields.
        let prev: Vec<u8> = (0..32).collect();
        let mut swapped = prev.clone();
        for w in swapped.chunks_exact_mut(4) {
            w.reverse();
        }
        let branch = [9u8; 32];
        let a = json!([
            "job1",
            hex::encode(&swapped),
            "0100",
            "ff00",
            [hex::encode(branch)],
            "20000000",
            "1e00ffff",
            "6555aabb",
            true
        ]);
        let job = Job::parse(&a)?;
        let h = job.header(&[1, 2, 3, 4], &[5, 6, 7, 8]);
        assert_eq!(&h[4..36], &prev[..]);
        let leaf = sha256d(&[1, 0, 1, 2, 3, 4, 5, 6, 7, 8, 0xff, 0]);
        let mut pair = [0u8; 64];
        pair[..32].copy_from_slice(&leaf);
        pair[32..].copy_from_slice(&branch);
        assert_eq!(&h[36..68], &sha256d(&pair));
        assert_eq!(&h[..4], &0x20000000u32.to_le_bytes());
        assert_eq!(&h[68..72], &0x6555aabbu32.to_le_bytes());
        assert_eq!(&h[72..76], &0x1e00ffffu32.to_le_bytes());
        assert_eq!(job.ntime, "6555aabb");
        Ok(())
    }
    #[test]
    fn bip34_height() {
        let mut c = vec![0u8; 42];
        c.extend([3, 0x49, 0x63, 0x00]);
        assert_eq!(coinbase_height(&c), Some(0x6349));
        assert_eq!(coinbase_height(&[0; 10]), None);
    }
}
