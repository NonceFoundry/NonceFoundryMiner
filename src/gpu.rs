use anyhow::{anyhow, ensure, Context as _, Result};
use opencl3::{
    command_queue::CommandQueue,
    context::Context,
    device::{get_all_devices, Device, CL_DEVICE_TYPE_GPU},
    kernel::{ExecuteKernel, Kernel},
    memory::{Buffer, CL_MEM_READ_ONLY, CL_MEM_READ_WRITE},
    program::Program,
    types::CL_BLOCKING,
};
use sha3::{Digest, Sha3_256};
use std::{ptr::null_mut, sync::OnceLock};
pub fn devices() -> Result<Vec<Device>> {
    Ok(get_all_devices(CL_DEVICE_TYPE_GPU)?
        .into_iter()
        .map(Device::new)
        .filter(|d| matches!(d.vendor_id(), Ok(0x1002 | 0x10de)))
        .collect())
}
#[cfg(feature = "cuda")]
#[path = "qtcu.rs"]
mod qtcu;
enum Backend {
    OpenCl(OpenCl),
    #[cfg(feature = "cuda")]
    Cuda(qtcu::Cuda),
}
struct OpenCl {
    queue: CommandQueue,
    job: Buffer<u8>,
    hit: Buffer<u32>,
    digest: Buffer<u8>,
    kernel: Kernel,
}
pub struct Gpu {
    backend: Backend,
    pub(crate) work: Work,
    target: [u8; 32],
    pub name: String,
    pub batch: usize,
    group: usize,
}
/// What a kernel searches: the hashed bytes ahead of the nonce.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum Work {
    Qtmc([u8; 127]),
    Eproof([u8; 160]),
}
impl Work {
    pub fn hash(&self, n: u64) -> [u8; 32] {
        match self {
            Self::Qtmc(p) => hash(p, n),
            Self::Eproof(p) => Sha3_256::new()
                .chain_update(EPROOF_TAG)
                .chain_update(p)
                .chain_update(n.to_be_bytes())
                .finalize()
                .into(),
        }
    }
    /// Words given to the kernel. EPROOF spans two sponge blocks, so the first
    /// one, which has no nonce, is absorbed here once.
    fn words(&self) -> Vec<u8> {
        match self {
            Self::Qtmc(p) => {
                let mut v = p.to_vec();
                v.push(0);
                v
            }
            Self::Eproof(p) => {
                let mut m = [0u8; 2 * RATE];
                m[..15].copy_from_slice(EPROOF_TAG);
                m[15..175].copy_from_slice(p);
                m[183] = 6;
                m[2 * RATE - 1] = 0x80;
                let mut state = [0u64; 25];
                absorb(&mut state, &m[..RATE]);
                keccak::f1600(&mut state);
                absorb(&mut state, &m[RATE..]);
                state.iter().flat_map(|v| v.to_le_bytes()).collect()
            }
        }
    }
    /// A mined block of the chain: work, nonce, hash.
    fn sample(eproof: bool) -> Result<(Self, u64, String)> {
        if eproof {
            let v: Vec<_> = include_str!("eproof.txt").split_whitespace().collect();
            let header = hex::decode(v[0])?;
            return Ok((
                Self::Eproof(header[..160].try_into()?),
                u64::from_be_bytes(header[160..].try_into()?),
                v[1].to_owned(),
            ));
        }
        let v: Vec<_> = include_str!("vector.txt").split_whitespace().collect();
        let mut p = [0u8; 127];
        hex::decode_to_slice(v[0], &mut p)?;
        p.reverse();
        Ok((Self::Qtmc(p), u64::from_str_radix(v[1], 16)?, v[2].to_owned()))
    }
}
fn absorb(state: &mut [u64; 25], block: &[u8]) {
    for (lane, b) in state.iter_mut().zip(block.chunks_exact(8)) {
        *lane ^= u64::from_le_bytes(b.try_into().unwrap());
    }
}
/// SHA3-256 absorbs 136 bytes at a time.
const RATE: usize = 136;
const EPROOF_TAG: &[u8; 15] = b"\x0eeonproof/block";
pub fn hash(p: &[u8; 127], n: u64) -> [u8; 32] {
    Sha3_256::new()
        .chain_update(p)
        .chain_update(n.to_le_bytes())
        .finalize()
        .into()
}
/// EPROOF compares the first 16 bytes of the hash with (2^128 - 1) / difficulty.
pub fn difficulty_target(difficulty: u64) -> [u8; 32] {
    let mut t = [0xff; 32];
    t[..16].copy_from_slice(&(u128::MAX / u128::from(difficulty.max(1))).to_be_bytes());
    t
}
// Rotate the starting profile to spread boost and temperature changes evenly.
fn fastest(n: usize, mut sample: impl FnMut(usize) -> Result<f64>) -> Result<(usize, Vec<Option<f64>>)> {
    let mut measurements = vec![Some([0.; 3]); n];
    for pass in 0..3 {
        for step in 0..n {
            let i = (pass + step) % n;
            if let Some(rates) = &mut measurements[i] {
                match sample(i) {
                    Ok(rate) if rate.is_finite() && rate > 0. => rates[pass] = rate,
                    _ => measurements[i] = None,
                }
            }
        }
    }
    let medians: Vec<_> = measurements.into_iter().map(|m| m.map(|mut rates| {
        rates.sort_by(f64::total_cmp);
        rates[1]
    })).collect();
    let mut winner = None;
    let mut top = 0.;
    for (i, &rate) in medians.iter().enumerate() {
        if let Some(r) = rate {
            if r > top { winner = Some(i); top = r; }
        }
    }
    Ok((winner.context("All QTMC GPU backends failed")?, medians))
}

/// One kernel for QTMC, ATHO and EPROOF.
pub const SHA3_SOURCE: &str = include_str!("sha3.cl");

impl Gpu {
    /// Selects the shared SHA-3 kernel, which AMD cards always use.
    const SHA3: &'static str = "sha3";

    const FUSED_FLAGS: &'static str = "-DNV_SHF -DNV_XOR -DFUSE_THETA";

    const FUSED_LAST: &'static str = "-DNV_SHF -DNV_XOR -DFUSE_THETA -DSPLIT_LAST";

    fn profiles(eproof:bool)->impl Iterator<Item=(bool,usize,&'static str,&'static str)> {
        let fast = "-DNV_SHF -DNV_XOR -DSPLIT_LAST";
        [
            (false, 23, fast, "SHF + LOP3 / 23"),
            (false, 8, fast, "SHF + LOP3 / 8"),
            (false, 4, fast, "SHF + LOP3 / 4"),
            (false, 24, "-DNV_SHF", "SHF / 24"),
            (false, 23, "-DSPLIT_LAST", "LOP3 / 23"),
            (false, 12, "", "LOP3 / 12"),
            (false, 6, "", "LOP3 / 6"),
            (true, 24, "", "OpenCL / 24"),
            (false, 1, Self::SHA3, "SHA3 / 1"),
            (false, 22, Self::SHA3, "SHA3 / 22"),
        ]
        .into_iter()
        .chain((!eproof).then_some((
            false, 24, Self::FUSED_FLAGS, "Fused theta / 24",
        )))
        .chain((!eproof).then_some((false, 23, Self::FUSED_LAST, "Fused theta / 23")))
    }
    fn cached(d:&Device,eproof:bool,text:&str)->Result<Self>{
        let (label,group)=text.trim().split_once('|').context("Profile format")?;
        #[cfg(feature="cuda")]
        if !eproof && matches!(label,"CUDA"|"CUDA precompute") {
            return Self::cuda_profile(d,label=="CUDA precompute");
        }
        let (plain,rounds,flags,_) = Self::profiles(eproof)
            .chain(std::iter::once((false,24,"","LOP3 / 24")))
            .find(|item|item.3==label).context("Unknown profile")?;
        let mut gpu=Self::new(d,eproof,plain,rounds,flags)?;
        let group:usize=group.parse()?;
        ensure!(matches!(group,32|64|128|256|512),"Invalid group size");
        gpu.group=group;
        gpu.verify()?;
        Ok(gpu)
    }

    pub fn select(d: &Device, eproof: bool, portable: bool, tune: bool) -> Result<Self> {
        Self::choose(d,eproof,portable,tune,None,false)
    }
    fn choose(d:&Device,eproof:bool,portable:bool,tune:bool,cache:Option<&std::path::Path>,refresh:bool)->Result<Self>{
        #[cfg(feature = "cuda")]
        if !portable && !eproof && d.vendor_id()? == 0x10de {
            match std::env::var("NFM_QTMC_BACKEND").as_deref().unwrap_or("auto") {
                "auto" => {}
                "cuda" => return Self::cuda_profile(d, false),
                "pre" => return Self::cuda_profile(d, true),
                "fused23" => {
                    let mut g = Self::new(d, false, false, 23, Self::FUSED_LAST)?;
                    g.verify()?;
                    return Ok(g);
                }
                "fused" => {
                    let mut g = Self::new(d, false, false, 24, Self::FUSED_FLAGS)?;
                    g.verify()?;
                    return Ok(g);
                }
                _ => anyhow::bail!("Expected auto, cuda, pre, fused or fused23"),
            }
        }
        if let Some(path)=cache.filter(|_|!refresh) {
            if let Ok(text)=std::fs::read_to_string(path) {
                if let Ok(mut g)=Self::cached(d,eproof,&text) {
                    if g.sample_rate().is_ok() {
                        println!("Verified saved GPU profile {}",text.trim());
                        return Ok(g);
                    }
                }
            }
        }
        let init = |portable, unroll, flags| -> Result<Self> {
            let mut gpu = Self::new(d, eproof, portable, unroll, flags)?;
            gpu.verify()?;
            Ok(gpu)
        };
        let mut fallback = false;
        let mut best = match init(portable, 24, "") {
            Ok(g) => g,
            Err(e) if !portable => {
                eprintln!("Optimized kernel failed ({e}). Checking portable mode.");
                fallback = true;
                init(true, 24, "")?
            }
            Err(e) => return Err(e),
        };
        if portable || !tune || d.vendor_id()? != 0x10de {
            return Ok(best);
        }
        // Warm up boost clocks before measuring the first profile.
        let warm = std::time::Instant::now();
        while warm.elapsed().as_millis() < 400 {
            best.scan(0, best.batch, false)?;
        }
        let mut speed = match best.tune_groups(d) {
            Ok(rate) => rate,
            Err(e) if !fallback => {
                eprintln!("NVIDIA tuning failed ({e}). Retrying portable mode.");
                fallback = true;
                best = init(true, 24, "")?;
                best.tune_groups(d)?
            }
            Err(e) => return Err(e),
        };
        let baseline = if fallback { "OpenCL / 24" } else { "LOP3 / 24" };
        let mut label = baseline;
        let mut challenger = None;
        for (plain, rounds, flags, name) in Self::profiles(eproof) {
            if fallback && plain {
                continue;
            }
            println!("Testing {name}");
            match init(plain, rounds, flags).and_then(|mut g| Ok((g.tune_groups(d)?, g))) {
                Ok((rate, g)) if rate > speed * 1.01 => {
                    challenger = Some(g);
                    speed = rate;
                    label = name;
                }
                Err(e) => eprintln!("Skipping {name}: {e}"),
                _ => {}
            }
        }
        if let Some(mut other) = challenger {
            let (winner, samples) = fastest(2, |i| if i==0 {best.sample_rate()} else {other.sample_rate()})?;
            let choose_other = winner == 1 && samples[0].is_none_or(|base|samples[1].unwrap()>base*1.01);
            if choose_other {best=other;} else {label=baseline;}
            speed=samples[usize::from(choose_other)].context("Failed retest")?;
        }
        #[cfg(feature = "cuda")]
        if !eproof {
            let mut profiles = vec![(label, best)];
            for (name, pre) in [("CUDA", false), ("CUDA precompute", true)] {
                match Self::cuda_profile(d, pre) {
                    Ok(g) => profiles.push((name, g)),
                    Err(err) => eprintln!("Skipping {name}: {err}"),
                }
            }
            if profiles.len() > 1 {
                let (index, samples) = fastest(profiles.len(), |i| profiles[i].1.sample_rate())?;
                for ((name, _), median) in profiles.iter().zip(&samples) {
                    if let Some(value) = median {
                        println!("  {name}  {value:.2} MH/s");
                    }
                }
                (label, best) = profiles.swap_remove(index);
                speed = samples[index].unwrap();
            } else {
                best = profiles.pop().unwrap().1;
            }
        }
        println!(
            "Selected {label}   WG {}   batch {}   {speed:.2} MH/s",
            best.group, best.batch
        );
        if let Some(path)=cache {
            if let Some(dir)=path.parent(){
                let _=std::fs::create_dir_all(dir).and_then(|_|std::fs::write(path,format!("{label}|{}",best.group)));
            }
        }
        Ok(best)
    }
    #[cfg(feature = "cuda")]
    fn cuda_profile(d: &Device, pre: bool) -> Result<Self> {
        let cuda = qtcu::Cuda::new(d.pci_bus_id_nv()?, pre)?;
        let mut g = Self {
            group: cuda.threads,
            backend: Backend::Cuda(cuda),
            work: Work::Qtmc([0; 127]),
            target: [0; 32],
            name: d.name()?,
            batch: 1 << 18,
        };
        println!("QTMC CUDA{}", if pre { " precompute" } else { "" });
        g.verify()?;
        Ok(g)
    }
    fn sample_rate(&mut self) -> Result<f64> {
        self.scan(0, self.batch, false)?;
        let start = std::time::Instant::now();
        let mut count = 0u64;
        while start.elapsed().as_millis() < 450 {
            self.scan(count & 0xffffffff, self.batch, false)?;
            count += self.batch as u64;
        }
        Ok(count as f64 / start.elapsed().as_secs_f64() / 1e6)
    }
    fn tune_groups(&mut self, d: &Device) -> Result<f64> {
        let limit = match &self.backend {
            Backend::OpenCl(cl) => cl.kernel.get_work_group_size(d.id())?,
            #[cfg(feature = "cuda")]
            Backend::Cuda(_) => anyhow::bail!("CUDA uses fixed launch dimensions"),
        };
        let mut choice = (0., self.group);
        let baseline = self.group;
        for group in [256, 128, 64, 512, 32] {
            if group > limit {
                continue;
            }
            self.group = group;
            let trial = (|| -> Result<f64> {
                self.scan(0, 4096, true)?;
                self.scan(0, self.batch, false)?;
                let mut samples = [0.; 3];
                for rate in &mut samples {
                    let start = std::time::Instant::now();
                    let mut count = 0u64;
                    while start.elapsed().as_millis() < 120 {
                        self.scan(count & 0xffffffff, self.batch, false)?;
                        count += self.batch as u64;
                    }
                    *rate = count as f64 / start.elapsed().as_secs_f64() / 1e6;
                }
                samples.sort_by(f64::total_cmp);
                Ok(samples[1])
            })();
            if let Ok(rate) = trial {
                println!("  WG {group:3}   {rate:.2} MH/s");
                if rate > choice.0 * 1.01 {
                    choice = (rate, group)
                }
            }
        }
        self.group = baseline;
        ensure!(choice.0 > 0., "No working NVIDIA group");
        self.group = choice.1;
        self.verify()?;
        Ok(choice.0)
    }
    fn new(d: &Device, eproof: bool, portable: bool, unroll: usize, flags: &str) -> Result<Self> {
        ensure!(d.endian_little()?, "Little-endian GPU required");
        let ctx = Context::from_device(d)?;
        let queue = CommandQueue::create_default(&ctx, 0)?;
        let amd = d.vendor_id()? == 0x1002
            && !portable
            && d.extensions()?
                .split_whitespace()
                .any(|e| e == "cl_amd_media_ops");
        let nv = d.vendor_id()? == 0x10de && !portable;
        let opts = if nv {
            "-DALL_HITS -DNV_LOP"
        } else {
            "-DALL_HITS"
        };
        let (source, opts) = if amd || flags == Self::SHA3 {
            let coin = if eproof { "EPROOF" } else { "QTMC" };
            let vendor = if nv { "-DUSE_NV" } else { "-DUSE_AMD" };
            // A plain loop is as fast on AMD and builds in half a second
            let unroll = if amd { 1 } else { unroll };
            (SHA3_SOURCE.to_owned(), format!("-D{coin} {vendor} -DUNROLL={unroll}"))
        } else {
            let source = include_str!("../search.cl")
                .replace("#pragma unroll 24", &format!("#pragma unroll {unroll}"));
            let coin = if eproof { "-DEPROOF " } else { "" };
            (source, format!("{coin}{opts} {flags}"))
        };
        let prog = Program::create_and_build_from_source(&ctx, &source, opts.trim())
            .map_err(|e| anyhow!("{e}"))?;
        let kernel = Kernel::create(&prog, "search")?;
        let limit = kernel.get_work_group_size(d.id())?;
        let group = [256, 128, 64, 32, 16, 8, 4, 2, 1]
            .into_iter()
            .find(|&n| n <= limit && (nv || amd || n <= 128))
            .context("Invalid group limit")?;
        let name = label(d)?;
        println!(
            "GPU  {}   |   {}   |   WG {}   |   Unroll {unroll}",
            name,
            if nv {
                "NVIDIA LOP3"
            } else if amd {
                "AMD media ops"
            } else {
                "OpenCL portable"
            },
            group
        );
        // Fixed allocation sizes match search.cl: hashed and target words, count + 128 hits, digest.
        unsafe {
            Ok(Self {
                backend: Backend::OpenCl(OpenCl {
                    queue,
                    job: Buffer::create(&ctx, CL_MEM_READ_ONLY, if eproof { 232 } else { 160 }, null_mut())?,
                    hit: Buffer::create(&ctx, CL_MEM_READ_WRITE, 129, null_mut())?,
                    digest: Buffer::create(&ctx, CL_MEM_READ_WRITE, 32, null_mut())?,
                    kernel,
                }),
                work: if eproof { Work::Eproof([0; 160]) } else { Work::Qtmc([0; 127]) },
                target: [0; 32],
                name,
                batch: 1 << 18,
                group,
            })
        }
    }
    pub fn load(&mut self, work: Work, target: [u8; 32]) -> Result<()> {
        ensure!(
            matches!(work, Work::Eproof(_)) == matches!(self.work, Work::Eproof(_)),
            "Kernel built for another coin"
        );
        let mut buf = work.words();
        for word in target.chunks_exact(8) {
            buf.extend(word.iter().rev());
        }
        match &mut self.backend {
            #[cfg(feature = "cuda")]
            Backend::Cuda(cuda) => cuda.load(&buf),
            Backend::OpenCl(cl) => unsafe {
                cl.queue.enqueue_write_buffer(&mut cl.job, CL_BLOCKING, 0, &buf, &[])?;
            },
        }
        self.work = work;
        self.target = target;
        Ok(())
    }
    pub fn mining_scan(&mut self,base:u64,size:usize)->Result<Vec<u64>> {
        let start=std::time::Instant::now();
        let hits=self.scan_timed(base,size)?;
        crate::control::throttle(start.elapsed());
        Ok(hits)
    }
    pub fn scan_timed(&mut self,base:u64,size:usize)->Result<Vec<u64>> {
        let start=std::time::Instant::now();
        let hits=self.scan(base,size,false)?;
        ensure!(start.elapsed().as_secs()<30,"GPU scan stalled");
        Ok(hits)
    }
    pub fn scan(&mut self, base: u64, size: usize, trace: bool) -> Result<Vec<u64>> {
        ensure!(
            size.is_power_of_two()
                && size <= 1 << 26
                && (base & 0xffffffff) + size as u64 <= 1 << 32,
            "Invalid suffix range"
        );
        let mut out = [0u32; 129];
        let expected = trace.then(|| self.work.hash(base));
        match &mut self.backend {
            #[cfg(feature = "cuda")]
            Backend::Cuda(cuda) => cuda.scan(base, size, &mut out, expected)?,
            Backend::OpenCl(cl) => cl.scan(base, size, self.group, &mut out, expected)?,
        }
        if out[0] > 128 {
            ensure!(size > 128, "Invalid device count");
            let half = size / 2;
            let mut v = self.scan(base, half, false)?;
            v.extend(self.scan(base + half as u64, half, false)?);
            return Ok(v);
        }
        let mut hits = Vec::new();
        for &i in &out[1..1 + out[0] as usize] {
            ensure!((i as usize) < size, "GPU index");
            let n = base + i as u64;
            ensure!(self.work.hash(n) <= self.target, "Invalid GPU share");
            hits.push(n)
        }
        hits.sort_unstable();
        Ok(hits)
    }
    pub fn verify(&mut self) -> Result<()> {
        let (p, n, known) = Work::sample(matches!(self.work, Work::Eproof(_)))?;
        ensure!(hex::encode(p.hash(n)) == known, "Known block fixture");
        let target = match &p {
            Work::Qtmc(p) => p[95..].try_into()?,
            Work::Eproof(p) => difficulty_target(u64::from_be_bytes(p[120..128].try_into()?)),
        };
        self.load(p, target)?;
        ensure!(
            self.scan(n - 4095, 4096, true)?.contains(&n),
            "Known block nonce"
        );
        let base = 0xaabbccddffff0000;
        let mut t = [255; 32];
        t[0] = 0;
        t[1] = 63;
        self.load(p, t)?;
        // All tuning profiles share the same fixed CPU reference vector.
        static EXPECTED: [OnceLock<Vec<u64>>; 2] = [OnceLock::new(), OnceLock::new()];
        let expected = EXPECTED[usize::from(matches!(p, Work::Eproof(_)))].get_or_init(|| {
            (base..=base + 65535)
                .filter(|&n| p.hash(n) <= t)
                .collect()
        });
        ensure!(
            *expected == self.scan(base, 65536, true)?,
            "Prefix or target mismatch"
        );
        // Equal leading words must fall through to the final target word.
        let mut exact = p.hash(n);
        self.load(p, exact)?;
        ensure!(self.scan(n, 1, false)? == [n], "Exact target");
        exact[31] -= 1;
        self.load(p, exact)?;
        ensure!(self.scan(n, 1, false)?.is_empty(), "Below target");
        self.load(p, [0; 32])?;
        println!(
            "PASS  Known block  |  {} matching shares  |  65,536 CPU checks",
            expected.len()
        );
        // Long enough that a busy CPU, slow to start the next batch, costs little
        loop {
            let start = std::time::Instant::now();
            self.scan(0, self.batch, false)?;
            if start.elapsed().as_millis() >= 20 || self.batch >= 1 << 26 {
                break;
            }
            self.batch *= 2;
        }
        Ok(())
    }
}

impl OpenCl {
    fn scan(&mut self, base: u64, size: usize, group: usize, out: &mut [u32;129], expected: Option<[u8;32]>) -> Result<()> {
        // In-order queue and blocking host transfers keep buffers alive through execution.
        unsafe {
            // Queue the counter reset ahead of the kernel without a host round trip.
            if self
                .queue
                .enqueue_fill_buffer(&mut self.hit, &[0u32], 0, 4, &[])
                .is_err()
            {
                self.queue
                    .enqueue_write_buffer(&mut self.hit, CL_BLOCKING, 0, &[0], &[])?;
            }
            ExecuteKernel::new(&self.kernel)
                .set_arg(&self.job)
                .set_arg(&base)
                .set_arg(&self.hit)
                .set_arg(&self.digest)
                .set_arg(&(expected.is_some() as u32))
                .set_global_work_size(size)
                .set_local_work_size(size.min(group))
                .enqueue_nd_range(&self.queue)?;
            self.queue
                .enqueue_read_buffer(&self.hit, CL_BLOCKING, 0, out, &[])?;
            if let Some(hash) = expected {
                let mut buf = [0u8; 32];
                self.queue
                    .enqueue_read_buffer(&self.digest, CL_BLOCKING, 0, &mut buf, &[])?;
                ensure!(buf == hash, "GPU digest mismatch");
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn failed_retest_disqualified() -> Result<()> {
        for failed in 0..3 {
            let mut n=0;
            let (idx,rates)=fastest(2, |i| {
                if i==0 {return Ok(100.);}
                n+=1;
                ensure!(n!=failed+1,"sample failed");
                Ok(500.)
            })?;
            assert_eq!(idx,0);
            assert_eq!(rates[1],None);
        }
        Ok(())
    }
    #[test]
    fn backend_selection() -> Result<()> {
        for winner in 0..3 {
            let (idx, _) = fastest(3, |i| Ok(if i == winner { 7500. } else { 7100. }))?;
            assert_eq!(idx, winner);
        }
        let mut passes = [0; 3];
        let (idx, rates) = fastest(3, |i| {
            passes[i] += 1;
            match (i, passes[i]) {
                (1, 2) => anyhow::bail!("device error"),
                (2, 1) => Ok(9000.),
                (2, _) => Ok(6900.),
                (1, _) => Ok(8500.),
                _ => Ok(7100.),
            }
        })?;
        assert_eq!(idx, 0);
        assert_eq!(rates, [Some(7100.), None, Some(6900.)]);
        assert!(fastest(2, |_| Ok(f64::NAN)).is_err());
        Ok(())
    }
    #[test]
    #[ignore = "requires an NVIDIA OpenCL GPU"]
    fn fused_theta_matches_cpu() -> Result<()> {
        let devices = devices()?;
        let d = devices.iter().find(|d| d.vendor_id().ok() == Some(0x10de))
            .context("No NVIDIA GPU")?;
        let mut g = Gpu::new(d, false, false, 24, Gpu::FUSED_FLAGS)?;
        g.verify()?;
        let work = Work::Qtmc([0x5a; 127]);
        let mut target = [255; 32];
        target[0] = 63;
        g.load(work, target)?;
        // A batch must stay inside its allocated 32-bit suffix range.
        ensure!(g.scan((1u64 << 32) - 256, 512, false).is_err(), "Crossed suffix boundary");
        for start in [0xff00, (1u64 << 32) - 512, 1u64 << 32, u64::MAX - 511] {
            let expected: Vec<_> = (0..512).map(|i| start + i)
                .filter(|&n| work.hash(n) <= target).collect();
            assert_eq!(g.scan(start, 512, false)?, expected);
        }
        Ok(())
    }

    #[test]
    #[ignore = "requires an OpenCL GPU"]
    fn split_round_matches_cpu() -> Result<()> {
        let devices = devices()?;
        let d = devices.first().ok_or_else(|| anyhow!("No GPU"))?;
        for (rounds, eproof) in [(4, false), (8, false), (23, false), (4, true), (23, true)] {
            let mut g = Gpu::new(d, eproof, true, rounds, "-DSPLIT_LAST")?;
            g.verify()?;
            let p = if eproof { Work::Eproof([0x5a; 160]) } else { Work::Qtmc([0x5a; 127]) };
            g.load(p, [255; 32])?;
            let base = u64::MAX - 511;
            ensure!(
                g.scan(base, 512, false)? == (base..=u64::MAX).collect::<Vec<_>>(),
                "Lost shares"
            );
        }
        Ok(())
    }
}

#[derive(Debug)]
pub struct Failure;
impl std::fmt::Display for Failure {
    fn fmt(&self, f:&mut std::fmt::Formatter<'_>)->std::fmt::Result {f.write_str("GPU operation failed")}
}
impl std::error::Error for Failure {}
/// The card's retail name. AMD reports only a chip code such as gfx1032 as the device name.
pub fn label(d:&Device)->Result<String>{
    if d.vendor_id()?==0x1002 {
        if let Ok(name)=d.board_name_amd() {
            let name=name.trim_matches(|c:char|c=='\0'||c.is_whitespace());
            if !name.is_empty(){return Ok(name.to_owned())}
        }
    }
    Ok(d.name()?.trim().to_owned())
}
pub fn bus(d:&Device)->Option<u32>{
    match d.vendor_id().ok()? {
        0x10de=>d.pci_bus_id_nv().ok(),
        0x1002=>d.pci_bus_id_amd().ok(),
        _=>None,
    }
}
pub fn profile_path(d:&Device,eproof:bool)->Option<std::path::PathBuf>{
    use std::{env,path::PathBuf,hash::{Hash,Hasher}};
    let dir=env::var_os("LOCALAPPDATA").or_else(||env::var_os("XDG_CACHE_HOME"))
        .map(PathBuf::from).or_else(||env::var_os("HOME").map(|v|PathBuf::from(v).join(".cache")))?;
    let mut key=std::collections::hash_map::DefaultHasher::new();
    let exe=env::current_exe().ok()?;
    let cuda=exe.with_file_name(if cfg!(windows){"qtcu.dll"}else{"libqtcu.so"});
    (d.name().ok()?,d.driver_version().ok()?,bus(d)?,eproof,env!("CARGO_PKG_VERSION"),cfg!(feature="cuda"),
      std::fs::metadata(exe).ok()?.modified().ok()?,std::fs::metadata(cuda).and_then(|m|m.modified()).ok()).hash(&mut key);
    Some(dir.join("NonceFoundryMiner").join(format!("gpu-{:016x}.profile",key.finish())))
}
pub fn initialize(id:usize,d:&Device,eproof:bool,portable:bool,tune:bool,refresh:bool)->Result<(Gpu,Option<u32>)>{
    println!("[GPU {id}] Checking {}",label(d)?);
    let path=if tune && !portable && d.vendor_id()?==0x10de {profile_path(d,eproof)}else{None};
    let g=Gpu::choose(d,eproof,portable,tune,path.as_deref(),refresh)?;
    println!("[GPU {id}] Ready  {}  WG {}",g.name,g.group);
    Ok((g,bus(d)))
}
pub fn recover(id:usize,expected:Option<u32>,eproof:bool)->Result<Gpu>{
    let list=devices()?;
    let d=list.get(id).context("Device removed")?;
    ensure!(expected.is_some() && bus(d)==expected,"GPU changed");
    if let Some(path)=profile_path(d,eproof){let _=std::fs::remove_file(path);}
    Gpu::select(d,eproof,true,false)
}
