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
#[derive(Parser)]
struct Args {
    #[arg(short = 'o', long, required_unless_present = "benchmark_seconds")]
    pool: Option<String>,
    #[arg(short = 'u', long, required_unless_present = "benchmark_seconds")]
    address: Option<String>,
    #[arg(long, default_value = "PPLNS")]
    mode: String,
    #[arg(long, default_value_t = 0)]
    device: usize,
    #[arg(long,default_value="auto",value_parser=["auto","cuda","opencl"])]
    backend: String,
    #[arg(long, default_value_t = 0)]
    shares: u64,
    #[arg(long, default_value_t = 0)]
    run_seconds: u64,
    #[arg(long,default_value_t=1000,value_parser=clap::value_parser!(u64).range(250..=5000))]
    refresh_ms: u64,
    #[arg(long)]
    until_block: bool,
    #[arg(long, default_value_t = 0)]
    benchmark_seconds: u64,
}
// SHA3-384 absorbs three complete 104-byte blocks before the nonce-bearing tail.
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
pub fn launch(cli: Vec<String>) -> Result<()> {
    let mut args = Args::parse_from(cli);
    args.mode.make_ascii_uppercase();
    ensure!(
        matches!(args.mode.as_str(), "PPLNS" | "SOLO"),
        "choose PPLNS or SOLO"
    );
    let devices = crate::gpu::devices()?;
    let d = devices.get(args.device).ok_or(anyhow!("GPU unavailable"))?;
    println!("ATHO {} {}", d.name()?, args.mode);
    #[cfg(feature = "cuda")]
    if args.backend != "opencl" && d.vendor_id()? == 0x10de {
        match d
            .pci_bus_id_nv()
            .map_err(anyhow::Error::from)
            .and_then(cuda::Gpu::new)
        {
            Ok(mut gpu) => return run(args, "CUDA", |p, base, size| gpu.scan(p, base, size)),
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
    let build =
        |flags| Program::create_and_build_from_source(&ctx, include_str!("../search.cl"), flags);
    let amd = d.name()? == "gfx1201"
        && d.extensions()?
            .split_whitespace()
            .any(|e| e == "cl_amd_media_ops");
    let fast = amd
        .then(|| build("-DATHO -DUSE_AMD -DSPLIT_LAST -DATHO_SHORT").ok())
        .flatten();
    let optimized = fast.is_some();
    let program = match fast {
        Some(program) => program,
        None => build("-DATHO").map_err(|e| anyhow!("{e}"))?,
    };
    let kernel = Kernel::create(&program, "search")?;
    unsafe {
        let mut params = Buffer::<u64>::create(&ctx, CL_MEM_READ_ONLY, 31, null_mut())?;
        let mut hit = Buffer::<u32>::create(&ctx, CL_MEM_READ_WRITE, 1, null_mut())?;
        let digest = Buffer::<u64>::create(&ctx, CL_MEM_READ_WRITE, 6, null_mut())?;
        let mut loaded = None;
        let scan = |p: &[u64; 31], base: u64, size: usize| -> Result<u32> {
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
        run(
            args,
            if optimized { "AMD media ops" } else { "OpenCL" },
            scan,
        )
    }
}
fn run(
    args: Args,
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
        while start.elapsed().as_secs() < args.benchmark_seconds {
            scan(&p, hashes, 1 << 24)?;
            hashes += 1 << 24
        }
        println!(
            "ATHO {:.2} MH/s ({} hashes)",
            hashes as f64 / start.elapsed().as_secs_f64() / 1e6,
            hashes
        );
        return Ok(());
    }
    ensure!(
        args.address
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty()),
        "missing ATHO address"
    );
    let pool = args.pool.ok_or(anyhow!("missing pool"))?;
    let address = args.address.as_deref().unwrap();
    ensure!(
        address.len() == 53 && address.bytes().all(|b| b.is_ascii_alphanumeric()),
        "use the ATHO address without a worker suffix"
    );
    if pool.starts_with("tls://") {
        ensure!(address.starts_with('A'), "expected an ATHO mainnet address");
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
                json!({"address":args.address,"mode":args.mode})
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
                // Keep batches small on low difficulty jobs to avoid discarding extra shares.
                let size = if target[1] > 0 {
                    1 << 16
                } else if target[2] > 0 {
                    1 << 20
                } else {
                    1 << 24
                };
                for offset in (0..1u64 << 32).step_by(size) {
                    if args.run_seconds != 0 && session.elapsed().as_secs() >= args.run_seconds {
                        let t = session.elapsed().as_secs_f64();
                        println!("ATHO {t:.2}s accepted={accepted} rejected={rejected} stale={stale} blocks={blocks} effective={:.2} MH/s compute={:.2} MH/s duty={:.1}%",hashes as f64/t/1e6,hashes as f64/compute.as_secs_f64().max(1e-9)/1e6,100.*compute.as_secs_f64()/t);
                        return Ok(());
                    }
                    let tick = Instant::now();
                    let i = scan(&p, base + offset, size)?;
                    compute += tick.elapsed();
                    hashes += size as u64;
                    if report.elapsed().as_secs() >= 15 {
                        println!(
                            "ATHO {:.2} MH/s · {} shares",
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
                        writeln!(s.get_mut(), "{}", json!({"nonce":nonce,"last":last}))?;
                        let ack = read(&mut s)?;
                        if ack["accepted"] == "block" {
                            blocks += 1;
                        }
                        if matches!(ack["accepted"].as_str(), Some("share" | "block")) {
                            accepted += 1;
                        } else {
                            rejected += 1;
                            stale += u64::from(ack["rejected"] == "stale");
                        }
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
