use anyhow::{anyhow, ensure, Result};
use clap::Parser;
use opencl3::{
    command_queue::CommandQueue,
    context::Context,
    kernel::{ExecuteKernel, Kernel},
    memory::{Buffer, CL_MEM_READ_ONLY, CL_MEM_READ_WRITE},
    program::Program,
    types::CL_BLOCKING,
};
use serde_json::{json, Value};
use sha3::{Digest, Sha3_384};
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{SocketAddr, TcpStream},
    ptr::null_mut,
    time::{Duration, Instant},
};
#[cfg(feature = "cuda")]
#[path = "atho_cuda.rs"]
mod cuda;
#[path = "atho_pipe.rs"]
mod pipe;
#[derive(Parser, Clone)]
struct Args {
    #[arg(short = 'o', long, default_value=crate::pool::ATHO.default_pool)]
    pool: Option<String>,
    #[arg(short = 'u', long, required_unless_present = "benchmark_seconds")]
    address: Option<String>,
    /// Optional worker label, separate from the payout address.
    #[arg(long, value_parser = worker_name)]
    worker: Option<String>,
    #[arg(long, default_value = "PPLNS")]
    mode: String,
    #[arg(long, default_value_t = 0)]
    device: usize,
    #[arg(long,default_value="auto",value_parser=["auto","cuda","opencl"])]
    backend: String,
    #[arg(long, default_value_t = 0)]
    shares: u64,
    #[arg(long, alias = "seconds", default_value_t = 0)]
    run_seconds: u64,
    #[arg(long,default_value_t=400,value_parser=clap::value_parser!(u64).range(250..=5000))]
    refresh_ms: u64,
    #[arg(long)]
    until_block: bool,
    #[arg(long)]
    serial: bool,
    #[arg(long, default_value = "100")]
    intensity: String,
    #[arg(long, default_value = "85")]
    temp_stop: String,
    #[arg(long, default_value = "75")]
    temp_resume: String,
    #[arg(long,default_value_t=10,value_parser=clap::value_parser!(u64).range(1..=3600))]
    print_time: u64,
    #[arg(long)]
    backup_pool: Vec<String>,
    #[arg(long,default_value_t=1,value_parser=clap::value_parser!(u32).range(0..=100))]
    retries: u32,
    #[arg(long,default_value_t=5,value_parser=clap::value_parser!(u64).range(1..=600))]
    retry_pause: u64,
    #[arg(long, default_value_t = 120)]
    failback: u64,
    #[arg(long, alias = "bench", default_value_t = 0)]
    benchmark_seconds: u64,
}
// SHA3-384 absorbs three complete 104-byte blocks before the nonce-bearing tail.
/// Nonces per launch. Grows until a launch takes about 20 ms, so that a busy CPU, slow to
/// start the next one, costs little.
struct Batch(usize);
impl Default for Batch {
    fn default() -> Self {
        Self(1 << 23)
    }
}
impl Batch {
    /// A launch reports one share at most, so it stays well below the nonces a share takes.
    fn size(&self, target: &[u8]) -> usize {
        let top = u64::from_be_bytes(target[..8].try_into().unwrap());
        let expected = u64::MAX / top.max(1);
        self.0.min(1 << (expected / 32).max(1 << 16).ilog2())
    }
    fn adapt(&mut self, size: usize, busy: Duration) {
        if size == self.0 && busy < Duration::from_millis(20) && size < 1 << 26 {
            self.0 *= 2;
        }
    }
}
fn prepare(header: &[u8], target: &[u8]) -> Result<[u64; 31]> {
    ensure!(
        header.len() == 323 && target.len() == 48,
        "invalid ATHO job"
    );
    let mut state = [0u64; 25];
    for chunk in header[..312].chunks_exact(104) {
        for (a, b) in state.iter_mut().zip(chunk.chunks_exact(8)) {
            *a ^= u64::from_le_bytes(b.try_into()?);
        }
        keccak::f1600(&mut state);
    }
    for (i, &b) in header[312..].iter().enumerate() {
        state[i / 8] ^= (b as u64) << (8 * (i % 8))
    }
    state[2] ^= 6 << 24;
    state[12] ^= 1 << 63;
    let mut p = [0u64; 31];
    p[..25].copy_from_slice(&state);
    for (a, b) in p[25..].iter_mut().zip(target.chunks_exact(8)) {
        *a = u64::from_be_bytes(b.try_into()?);
    }
    Ok(p)
}
fn read(s: &mut BufReader<impl Read>) -> Result<Value> {
    let mut buf = Vec::new();
    s.take(4096).read_until(b'\n', &mut buf)?;
    ensure!(buf.last() == Some(&b'\n'), "pool disconnected");
    Ok(serde_json::from_slice(&buf)?)
}
fn worker_name(value: &str) -> std::result::Result<String, String> {
    if (1..=24).contains(&value.len())
        && value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
    {
        Ok(value.to_owned())
    } else {
        Err("worker must be 1-24 characters: A-Z, a-z, 0-9, _ or -".into())
    }
}

fn login(address: &str, mode: &str, worker: Option<&str>) -> serde_json::Value {
    let mut msg = json!({"address":address,"mode":mode});
    if let Some(name) = worker {
        msg["worker"] = json!(name);
    }
    msg
}

#[cfg(test)]
#[test]
fn atho_worker_login() {
    assert_eq!(
        login("A", "SOLO", None),
        json!({"address":"A","mode":"SOLO"})
    );
    assert_eq!(login("A", "PPLNS", Some("rx-1_2"))["worker"], "rx-1_2");
    for bad in ["", "rig.1", "rig 2", "<x>", "abcdefghijklmnopqrstuvwxy"] {
        assert!(worker_name(bad).is_err());
    }
    assert!(worker_name("RX9070_XT-01").is_ok());
}

pub(crate) fn endpoint(url: &str) -> Result<crate::pool::Pool> {
    if let Some(host) = url.strip_prefix("tls://") {
        ensure!(!host.contains("://"), "invalid ATHO endpoint");
        return crate::pool::Pool::parse_with(host, true);
    }
    let local = url.parse::<SocketAddr>()?;
    ensure!(local.ip().is_loopback(), "ATHO requires tls://host:port");
    crate::pool::Pool::parse_with(url, false)
}
struct Panel {
    stats: crate::Stats,
    board: std::sync::Arc<crate::rig::Board>,
    name: String,
}
impl Panel {
    fn new(args: &Args, d: &opencl3::device::Device) -> Result<Self> {
        let id = args.device;
        let name = crate::gpu::label(d)?;
        let bus = crate::gpu::bus(d);
        let limit = crate::monitor::limits(&args.temp_stop, &args.temp_resume, 1)?[0];
        if args.intensity == "auto" {
            crate::control::automatic(true, limit.0)
        } else {
            crate::control::set_intensity(crate::control::intensity(&args.intensity, 1)?[0]);
        }
        let pool = endpoint(args.pool.as_deref().unwrap())?;
        let board = crate::rig::Board::new(
            vec![(id, name.clone(), bus, d.vendor_id()? == 0x10de)],
            format!("ATHO / {}", args.mode),
            crate::colors(),
            args.print_time,
        );
        board.thresholds(&[(id, limit)].into_iter().collect());
        board.monitor();
        let mut stats = crate::Stats::new(
            &name,
            args.worker.as_deref().unwrap_or("gpu"),
            id,
            &pool,
            &crate::pool::ATHO,
            args.address.as_deref().unwrap_or(""),
        );
        stats.bus = bus;
        stats.account.address = args.address.clone().unwrap_or_default();
        stats.account.select(
            pool.own() && std::env::var("NFM_POOL_STATS").as_deref() == Ok("1"),
            &args.mode.to_lowercase(),
        );
        stats.shared = Some(std::sync::Arc::new(crate::multi::Allocator::with_board(
            board.clone(),
        )));
        stats.direct_blocks = Some(0);
        stats.audit.paying = stats.fee_recipient.is_some();
        stats.print_every = Duration::from_secs(args.print_time);
        Ok(Self { stats, board, name })
    }
    fn tick(&mut self, waiting: usize, state: &str) {
        self.stats.show(&self.name, waiting, state);
        self.board.tick(false);
    }
}
fn validate_pools(primary: &str, backups: &[String], serial: bool) -> Result<()> {
    let mut pools = vec![endpoint(primary)?];
    for url in backups {
        let next = endpoint(url)?;
        ensure!(
            !serial && next.tls,
            "ATHO backup requires TLS in parallel mode"
        );
        ensure!(
            !pools.iter().any(|p| p.same_endpoint(&next)),
            "Duplicate pool"
        );
        pools.push(next);
    }
    Ok(())
}
pub(crate) fn validate_job(job: &[String]) -> Result<()> {
    let get = |key: &str| job.windows(2).find(|p| p[0] == key).map(|p| p[1].as_str());
    let primary = get("--pool").unwrap_or(crate::pool::ATHO.default_pool);
    let backups: Vec<_> = job
        .windows(2)
        .filter(|p| p[0] == "--backup-pool")
        .map(|p| p[1].clone())
        .collect();
    if get("--bench").is_none() {
        let addr = get("--address").unwrap_or("");
        ensure!(
            addr.len() == 53
                && addr.bytes().all(|b| b.is_ascii_alphanumeric())
                && ((!primary.starts_with("tls://") && backups.is_empty())
                    || addr.starts_with('A')),
            "Invalid ATHO address"
        );
    }
    validate_pools(primary, &backups, job.iter().any(|k| k == "--serial"))
}
pub fn launch(cli: Vec<String>) -> Result<()> {
    if cli.iter().any(|a| a == "--preview") {
        crate::rig::preview("ATHO");
        return Ok(());
    }
    let mut args = Args::parse_from(cli);
    args.mode.make_ascii_uppercase();
    ensure!(
        matches!(args.mode.as_str(), "PPLNS" | "SOLO"),
        "choose PPLNS or SOLO"
    );
    ensure!(args.failback == 0 || args.failback >= 5, "invalid failback");
    validate_pools(
        args.pool.as_deref().unwrap(),
        &args.backup_pool,
        args.serial,
    )?;
    let devices = crate::gpu::devices()?;
    let d = devices.get(args.device).ok_or(anyhow!("GPU unavailable"))?;
    println!("ATHO {} {}", crate::gpu::label(d)?, args.mode);
    let panel = Panel::new(&args, d)?;
    #[cfg(feature = "cuda")]
    if args.backend != "opencl" && d.vendor_id()? == 0x10de {
        match d
            .pci_bus_id_nv()
            .map_err(anyhow::Error::from)
            .and_then(cuda::Gpu::new)
        {
            Ok(mut gpu) => {
                return run(args, panel, "CUDA", |p, base, size| gpu.scan(p, base, size))
            }
            Err(e) if args.backend == "cuda" => return Err(e),
            Err(e) => eprintln!("CUDA unavailable ({e}), using OpenCL"),
        }
    }
    ensure!(
        args.backend != "cuda",
        "CUDA requires an NVIDIA GPU and the cuda feature"
    );
    let ctx = Context::from_device(d)?;
    let queue = CommandQueue::create_default(&ctx, 0)?;
    let build = |source, flags| Program::create_and_build_from_source(&ctx, source, flags);
    let vendor = match d.vendor_id()? {
        0x1002 if d
            .extensions()?
            .split_whitespace()
            .any(|e| e == "cl_amd_media_ops") => Some("-DATHO -DUSE_AMD -DUNROLL=1"),
        0x10de => Some("-DATHO -DUSE_NV -DUNROLL=22"),
        _ => None,
    };
    let fast = vendor.and_then(|flags| build(crate::gpu::SHA3_SOURCE, flags).ok());
    let optimized = fast.is_some();
    let program = match fast {
        Some(program) => program,
        None => build(include_str!("../search.cl"), "-DATHO").map_err(|e| anyhow!("{e}"))?,
    };
    let kernel = Kernel::create(&program, "search")?;
    unsafe {
        let mut params = Buffer::<u64>::create(&ctx, CL_MEM_READ_ONLY, 31, null_mut())?;
        let mut hit = Buffer::<u32>::create(&ctx, CL_MEM_READ_WRITE, 1, null_mut())?;
        let digest = Buffer::<u64>::create(&ctx, CL_MEM_READ_WRITE, 6, null_mut())?;
        let mut loaded = None;
        let mut launch = |p: &[u64; 31], base: u64, size: usize| -> Result<u32> {
            if loaded.as_ref() != Some(p) {
                queue.enqueue_write_buffer(&mut params, CL_BLOCKING, 0, p, &[])?;
                loaded = Some(*p);
            }
            queue.enqueue_fill_buffer(&mut hit, &[u32::MAX], 0, std::mem::size_of::<u32>(), &[])?;
            let mut cmd = ExecuteKernel::new(&kernel);
            cmd.set_arg(&params)
                .set_arg(&base)
                .set_arg(&hit)
                .set_arg(&digest)
                .set_arg(&0u32)
                .set_global_work_size(size);
            if optimized && size % 256 == 0 {
                cmd.set_local_work_size(256);
            }
            cmd.enqueue_nd_range(&queue)?;
            let mut out = [0u32];
            queue.enqueue_read_buffer(&hit, CL_BLOCKING, 0, &mut out, &[])?;
            Ok(out[0])
        };
        // The upper half of the nonce stays the same within a launch
        let scan = |p: &[u64; 31], base: u64, size: usize| -> Result<u32> {
            let left = (1u64 << 32) - (base & 0xffff_ffff);
            if size as u64 <= left {
                return launch(p, base, size);
            }
            let first = left as usize;
            match launch(p, base, first)? {
                u32::MAX => Ok(match launch(p, base.wrapping_add(left), size - first)? {
                    u32::MAX => u32::MAX,
                    i => i + first as u32,
                }),
                i => Ok(i),
            }
        };
        run(
            args,
            panel,
            if optimized { "OpenCL SHA3" } else { "OpenCL" },
            scan,
        )
    }
}
fn run(
    args: Args,
    mut panel: Panel,
    label: &str,
    mut scan: impl FnMut(&[u64; 31], u64, usize) -> Result<u32>,
) -> Result<()> {
    let h = [0x5au8; 323];
    let n = 0xfedcba9876543210u64;
    let mut t = Sha3_384::new()
        .chain_update(h)
        .chain_update(n.to_le_bytes())
        .finalize();
    ensure!(
        scan(&prepare(&h, &t)?, n, 1)? == 0,
        "GPU equality test failed"
    );
    t[47] -= 1;
    ensure!(
        scan(&prepare(&h, &t)?, n, 1)? == u32::MAX,
        "GPU boundary test failed"
    );
    // Exercise the same work group and nonce carry as a real launch.
    let base = 0x12345678fffffff0u64;
    let (target, index) = (0..256u32)
        .map(|i| {
            let hash: [u8; 48] = Sha3_384::new()
                .chain_update(h)
                .chain_update((base + i as u64).to_le_bytes())
                .finalize()
                .into();
            (hash, i)
        })
        .min()
        .unwrap();
    ensure!(
        scan(&prepare(&h, &target)?, base, 256)? == index,
        "ATHO nonce range check failed"
    );
    println!("ATHO self-test passed | {label}");
    if args.benchmark_seconds > 0 {
        let p = prepare(&h, &[0; 48])?;
        let start = Instant::now();
        let mut hashes = 0u64;
        let mut batch = Batch::default();
        while start.elapsed().as_secs() < args.benchmark_seconds {
            if let Some(state) = panel.board.pause(args.device) {
                panel.tick(0, state);
                std::thread::sleep(Duration::from_millis(100));
                continue;
            }
            let tick = Instant::now();
            let size = batch.0;
            scan(&p, hashes, size)?;
            let busy = tick.elapsed();
            batch.adapt(size, busy);
            panel.stats.work += size as u64;
            panel.tick(0, "Bench");
            crate::control::throttle(busy);
            hashes += size as u64
        }
        println!(
            "Total benchmark {:.3} MH/s",
            hashes as f64 / start.elapsed().as_secs_f64() / 1e6
        );
        return Ok(());
    }
    ensure!(
        args.address
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty()),
        "missing ATHO address"
    );
    let pool = args.pool.clone().ok_or(anyhow!("missing pool"))?;
    let address = args.address.as_deref().unwrap();
    ensure!(
        address.len() == 53 && address.bytes().all(|b| b.is_ascii_alphanumeric()),
        "use the ATHO address without a worker suffix"
    );
    if pool.starts_with("tls://") {
        ensure!(address.starts_with('A'), "expected an ATHO mainnet address");
    }
    if !args.serial {
        return pipe::mine(&args, Some(&mut panel), scan);
    }
    let mut accepted = 0;
    let mut rejected = 0u64;
    let mut blocks = 0u64;
    let mut hashes = 0u64;
    let mut compute = Duration::ZERO;
    let mut stale = 0u64;
    let session = Instant::now();
    let mut report = Instant::now();
    let mut prior = 0;
    loop {
        let result = (|| -> Result<()> {
            let remote = pool.strip_prefix("tls://");
            let (s, host) = if let Some(endpoint) = remote {
                let (name, port) = endpoint
                    .rsplit_once(':')
                    .ok_or(anyhow!("expected tls://host:port"))?;
                (
                    TcpStream::connect((name, port.parse::<u16>()?))?,
                    Some(name),
                )
            } else {
                let addr = pool.parse::<SocketAddr>()?;
                ensure!(
                    addr.ip().is_loopback(),
                    "remote connections require tls://host:port"
                );
                (
                    TcpStream::connect_timeout(&addr, Duration::from_secs(5))?,
                    None,
                )
            };
            s.set_read_timeout(Some(Duration::from_secs(15)))?;
            s.set_nodelay(true)?;
            s.set_write_timeout(Some(Duration::from_secs(10)))?;
            trait Wire: Read + Write {}
            impl<T: Read + Write> Wire for T {}
            let stream: Box<dyn Wire> = match host {
                Some(name) => Box::new(native_tls::TlsConnector::new()?.connect(name, s)?),
                None => Box::new(s),
            };
            let mut s = BufReader::new(stream);
            writeln!(
                s.get_mut(),
                "{}",
                login(address, &args.mode, args.worker.as_deref())
            )?;
            loop {
                let job = read(&mut s)?;
                ensure!(job["protocol"] == "atho-nf/1", "wrong pool protocol");
                let header = hex::decode(job["header"].as_str().ok_or(anyhow!("header"))?)?;
                let target = hex::decode(job["target"].as_str().ok_or(anyhow!("target"))?)?;
                let p = prepare(&header, &target)?;
                if remote.is_some() {
                    ensure!(
                        header[2] == 1 && target.as_slice() >= &header[275..323],
                        "invalid ATHO network or target"
                    );
                }
                let base =
                    (u32::try_from(job["prefix"].as_u64().ok_or(anyhow!("range"))?)? as u64) << 32;
                let start = Instant::now();
                let size = Batch::default().size(&target);
                for offset in (0..1u64 << 32).step_by(size) {
                    if args.run_seconds != 0 && session.elapsed().as_secs() >= args.run_seconds {
                        let t = session.elapsed().as_secs_f64();
                        println!("ATHO {t:.2}s accepted={accepted} rejected={rejected} stale={stale} blocks={blocks} effective={:.2} MH/s compute={:.2} MH/s duty={:.1}%",hashes as f64/t/1e6,hashes as f64/compute.as_secs_f64().max(1e-9)/1e6,100.*compute.as_secs_f64()/t);
                        return Ok(());
                    }
                    if let Some(state) = panel.board.pause(args.device) {
                        panel.tick(0, state);
                        std::thread::sleep(Duration::from_millis(200));
                        writeln!(s.get_mut(), "{}", json!({"refresh":true}))?;
                        break;
                    }
                    let tick = Instant::now();
                    let i = scan(&p, base + offset, size)?;
                    let cost = tick.elapsed();
                    compute += cost;
                    panel.stats.work += size as u64;
                    panel.tick(0, "Mining");
                    crate::control::throttle(cost);
                    hashes += size as u64;
                    if report.elapsed().as_secs() >= 15 {
                        println!(
                            "ATHO {:.2} MH/s | {} shares",
                            (hashes - prior) as f64 / report.elapsed().as_secs_f64() / 1e6,
                            accepted
                        );
                        prior = hashes;
                        report = Instant::now();
                    }
                    if i != u32::MAX {
                        let nonce = base + offset + i as u64;
                        let hash = Sha3_384::new()
                            .chain_update(&header)
                            .chain_update(nonce.to_le_bytes())
                            .finalize();
                        ensure!(&hash[..] <= target.as_slice(), "GPU share mismatch");
                        let last = accepted + 1 == args.shares;
                        let sent = Instant::now();
                        panel.stats.audit.best = panel
                            .stats
                            .audit
                            .best
                            .max(crate::monitor::difficulty(&hash));
                        writeln!(s.get_mut(), "{}", json!({"nonce":nonce,"last":last}))?;
                        let ack = read(&mut s)?;
                        panel.stats.latency(sent);
                        if ack["accepted"] == "block" {
                            blocks += 1;
                        }
                        if matches!(ack["accepted"].as_str(), Some("share" | "block")) {
                            accepted += 1;
                        } else {
                            rejected += 1;
                            stale += u64::from(ack["rejected"] == "stale");
                        }
                        panel.stats.good = accepted;
                        panel.stats.bad = rejected - stale;
                        panel.stats.stale = stale;
                        panel.stats.direct_blocks = Some(blocks);
                        println!(
                        "height={} {} accepted={accepted} rejected={rejected} blocks={blocks} {:.2} MH/s",
                        job["height"],
                        ack,
                        hashes as f64 / session.elapsed().as_secs_f64() / 1e6
                    );
                        if (args.until_block && blocks > 0) || (last && accepted == args.shares) {
                            return Ok(());
                        }
                        break;
                    }
                    if start.elapsed() >= Duration::from_millis(args.refresh_ms)
                        || offset + size as u64 == 1u64 << 32
                    {
                        writeln!(s.get_mut(), "{}", json!({"refresh":true}))?;
                        break;
                    }
                }
            }
        })();
        match result {
            Err(e)
                if e.downcast_ref::<std::io::Error>().is_some()
                    || e.to_string() == "pool disconnected" =>
            {
                if args.run_seconds != 0
                    && session.elapsed() + Duration::from_secs(5)
                        >= Duration::from_secs(args.run_seconds)
                {
                    return Err(e);
                }
                eprintln!("ATHO: {e}. Reconnecting in 5s");
                std::thread::sleep(Duration::from_secs(5));
            }
            other => return other,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn batch_follows_card_and_share_difficulty() {
        let mut batch = Batch::default();
        let hard = [0u8; 48];
        for _ in 0..9 {
            batch.adapt(batch.0, Duration::from_millis(4));
        }
        assert_eq!(batch.size(&hard), 1 << 26);
        batch.adapt(1 << 16, Duration::ZERO);
        assert_eq!(batch.0, 1 << 26);
        // One share in 2^32 nonces, then one in two
        let mut target = [0u8; 48];
        target[3] = 1;
        assert_eq!(batch.size(&target), 1 << 26);
        assert_eq!(batch.size(&[0x80; 48]), 1 << 16);
        let mut slow = Batch::default();
        slow.adapt(1 << 23, Duration::from_millis(30));
        assert_eq!(slow.size(&hard), 1 << 23);
    }
    #[test]
    fn atho_tail_matches_sha3() {
        let h: Vec<_> = (0..323).map(|i| i as u8).collect();
        for n in [0u64, 1, 1 << 40, u64::MAX, 0xdeadbeef12345678] {
            let hash = Sha3_384::new()
                .chain_update(&h)
                .chain_update(n.to_le_bytes())
                .finalize();
            let p = prepare(&h, &hash).unwrap();
            let mut a: [u64; 25] = p[..25].try_into().unwrap();
            a[1] ^= n << 24;
            a[2] ^= n >> 40;
            keccak::f1600(&mut a);
            for j in 0..6 {
                assert_eq!(a[j].swap_bytes(), p[25 + j]);
            }
        }
        assert!(prepare(&h[..322], &[0; 48]).is_err());
        assert!(prepare(&h, &[0; 47]).is_err());
    }
}
