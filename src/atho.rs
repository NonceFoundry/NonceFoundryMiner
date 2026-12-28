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
#[derive(Parser)]
struct Args {
    #[arg(short = 'o', long)]
    pool: String,
    #[arg(short = 'u', long)]
    address: String,
    #[arg(long, default_value="PPLNS",value_parser=["PPLNS","SOLO"])]
    mode: String,
    #[arg(long, default_value_t = 0)]
    device: usize,
    #[arg(long, default_value_t = 0)]
    shares: u64,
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
    let args = Args::parse_from(cli);
    if args.pool.starts_with("tls://") {
        ensure!(
            args.address.starts_with('A'),
            "expected an ATHO mainnet address"
        );
    }
    ensure!(
        matches!(args.mode.as_str(), "PPLNS" | "SOLO"),
        "choose PPLNS or SOLO"
    );
    ensure!(
        args.pool.starts_with("tls://")
            || args
                .pool
                .parse::<SocketAddr>()
                .is_ok_and(|a| a.ip().is_loopback()),
        "expected tls://host:port"
    );
    ensure!(
        args.address.len() == 53 && args.address.bytes().all(|b| b.is_ascii_alphanumeric()),
        "use the ATHO address without a worker suffix"
    );
    let devices = crate::gpu::devices()?;
    let d = devices.get(args.device).ok_or(anyhow!("GPU unavailable"))?;
    println!("ATHO {} {}", d.name()?, args.mode);
    let ctx = Context::from_device(d)?;
    let queue = CommandQueue::create_default(&ctx, 0)?;
    let program =
        Program::create_and_build_from_source(&ctx, include_str!("../search.cl"), "-DATHO")
            .map_err(|e| anyhow!("{e}"))?;
    let kernel = Kernel::create(&program, "search")?;
    unsafe {
        let mut params = Buffer::<u64>::create(&ctx, CL_MEM_READ_ONLY, 31, null_mut())?;
        let mut hit = Buffer::<u32>::create(&ctx, CL_MEM_READ_WRITE, 1, null_mut())?;
        let digest = Buffer::<u64>::create(&ctx, CL_MEM_READ_WRITE, 6, null_mut())?;
        let mut scan = |p: &[u64; 31], base: u64, size: usize| -> Result<u32> {
            queue.enqueue_write_buffer(&mut params, CL_BLOCKING, 0, p, &[])?;
            queue.enqueue_write_buffer(&mut hit, CL_BLOCKING, 0, &[u32::MAX], &[])?;
            ExecuteKernel::new(&kernel)
                .set_arg(&params)
                .set_arg(&base)
                .set_arg(&hit)
                .set_arg(&digest)
                .set_arg(&0u32)
                .set_global_work_size(size)
                .enqueue_nd_range(&queue)?;
            let mut out = [0u32];
            queue.enqueue_read_buffer(&hit, CL_BLOCKING, 0, &mut out, &[])?;
            Ok(out[0])
        };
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
        t[47] = t[47].checked_sub(1).ok_or(anyhow!("invalid test vector"))?;
        ensure!(
            scan(&prepare(&h, &t)?, n, 1)? == u32::MAX,
            "GPU boundary test failed"
        );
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
        let mut accepted = 0;
        let mut scanned = 0u64;
        let mut report = Instant::now();
        loop {
            let session = (|| -> Result<()> {
                let remote = args.pool.strip_prefix("tls://");
                let (s, host) = if let Some(endpoint) = remote {
                    let (name, port) = endpoint
                        .rsplit_once(':')
                        .ok_or(anyhow!("expected tls://host:port"))?;
                    (
                        TcpStream::connect((name, port.parse::<u16>()?))?,
                        Some(name),
                    )
                } else {
                    let addr = args.pool.parse::<SocketAddr>()?;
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
                    let base = (u32::try_from(job["prefix"].as_u64().ok_or(anyhow!("range"))?)?
                        as u64)
                        << 32;
                    let start = Instant::now();
                    let size = if target[1] > 0 { 1 << 16 } else { 1 << 22 };
                    for offset in (0..1u64 << 32).step_by(size) {
                        let i = scan(&p, base + offset, size)?;
                        scanned += size as u64;
                        if report.elapsed().as_secs() >= 15 {
                            println!(
                                "ATHO {:.2} MH/s · {} shares",
                                scanned as f64 / report.elapsed().as_secs_f64() / 1e6,
                                accepted
                            );
                            scanned = 0;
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
                            if ack["accepted"].is_string() {
                                accepted += 1;
                            }
                            println!("height={} {} accepted={accepted}", job["height"], ack);
                            if (args.until_block && ack["accepted"] == "block")
                                || (last && accepted == args.shares)
                            {
                                return Ok(());
                            }
                            break;
                        }
                        if start.elapsed() >= Duration::from_secs(1)
                            || offset + size as u64 == 1u64 << 32
                        {
                            writeln!(s.get_mut(), "{}", json!({"refresh":true}))?;
                            break;
                        }
                    }
                }
            })();
            match session {
                Ok(()) => return Ok(()),
                Err(e)
                    if e.downcast_ref::<std::io::Error>().is_some()
                        || e.to_string() == "pool disconnected" =>
                {
                    eprintln!("ATHO: {e}. Reconnecting in 5s");
                    std::thread::sleep(Duration::from_secs(5));
                }
                Err(e) => return Err(e),
            }
        }
    }
}
