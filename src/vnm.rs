use anyhow::{ensure, Context, Result};
use groestl::{Digest, Groestl512};
use serde_json::{json, Value};
use sha2::Sha256;
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpStream,
    time::Duration,
};

fn dsha(x: &[u8]) -> Vec<u8> {
    Sha256::digest(Sha256::digest(x)).to_vec()
}
fn field(v: &Value) -> Result<&str> {
    v.as_str().context("missing string")
}
fn word(v: &Value) -> Result<[u8; 4]> {
    Ok(u32::from_str_radix(field(v)?, 16)?.to_le_bytes())
}
fn header(job: &Value, extra: &str, extra2: &str) -> Result<Vec<u8>> {
    ensure!(job.as_array().is_some_and(|a| a.len() == 9), "invalid job");
    let mut root = dsha(&hex::decode(format!(
        "{}{}{}{}",
        field(&job[2])?,
        extra,
        extra2,
        field(&job[3])?
    ))?);
    for v in job[4].as_array().context("branches")? {
        let b = hex::decode(field(v)?)?;
        ensure!(b.len() == 32, "branch");
        root.extend(b);
        root = dsha(&root);
    }
    let ver = word(&job[5])?;
    ensure!(
        u32::from_le_bytes(ver) & 0x10f00 == 0x400,
        "not direct Groestl"
    );
    let mut h = ver.to_vec();
    let mut prev = hex::decode(field(&job[1])?)?;
    ensure!(prev.len() == 32, "prevhash");
    for w in prev.chunks_exact_mut(4) {
        w.reverse();
    }
    h.extend(prev);
    h.extend(root);
    h.extend(word(&job[7])?);
    h.extend(word(&job[6])?);
    h.extend([0; 4]);
    Ok(h)
}
#[path = "vnm_gpu.rs"]
mod gpu;
use crate::pool::Pool;
use std::net::ToSocketAddrs;
pub fn valid(a: &str) -> bool {
    if !(33..=35).contains(&a.len()) {
        return false;
    }
    let mut bytes = [0u8; 25];
    for c in a.bytes() {
        let Some(mut carry) = b"123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz"
            .iter()
            .position(|&x| x == c)
        else {
            return false;
        };
        for b in bytes.iter_mut().rev() {
            carry += 58 * (*b as usize);
            *b = carry as u8;
            carry >>= 8;
        }
        if carry != 0 {
            return false;
        }
    }
    !a.starts_with('1') && matches!(bytes[0], 70 | 127) && dsha(&bytes[..21])[..4] == bytes[21..]
}
pub fn cuda_count() -> Result<usize> {
    let lib =
        dlopen2::raw::Library::open(std::env::current_exe()?.with_file_name(if cfg!(windows) {
            "vnmcu.dll"
        } else {
            "libvnmcu.so"
        }))?;
    let count: unsafe extern "C" fn() -> i32 = unsafe { lib.symbol("vnm_count")? };
    let n = unsafe { count() };
    ensure!(n > 0, "No CUDA devices");
    Ok(n as usize)
}
/// The OpenCL kernel is many times faster than the CUDA library, so a card asked for by its
/// CUDA number is looked up by PCI bus. None keeps CUDA.
fn same_card(cuda: usize) -> Option<usize> {
    let name = if cfg!(windows) { "vnmcu.dll" } else { "libvnmcu.so" };
    let lib = dlopen2::raw::Library::open(std::env::current_exe().ok()?.with_file_name(name)).ok()?;
    let get_bus: unsafe extern "C" fn(i32) -> i32 = unsafe { lib.symbol("vnm_bus") }.ok()?;
    let bus = u32::try_from(unsafe { get_bus(cuda.try_into().ok()?) }).ok()?;
    crate::gpu::devices().ok()?.iter().position(|d| {
        d.vendor_id().ok() == Some(0x10de) && crate::gpu::bus(d) == Some(bus)
    })
}
pub fn endpoint(value: &str) -> Result<Pool> {
    Pool::parse_with(value, false)
}
/// Doubles a batch that takes under 12 ms. `next` is the nonce that follows; it has to be a
/// multiple of the new size for the batches to end with the nonce range.
fn larger(batch: usize, cost: Duration, next: u64, limit: usize) -> usize {
    let double = batch * 2;
    if cost < Duration::from_millis(12) && double <= limit && next % double as u64 == 0 { double } else { batch }
}
trait Wire: Read + Write + Send {}
impl<T: Read + Write + Send> Wire for T {}
type Input = BufReader<Box<dyn Wire>>;
fn read(s: &mut Input) -> Result<Value> {
    let mut line = String::new();
    s.by_ref().take(16384).read_line(&mut line)?;
    ensure!(line.ends_with('\n'), "missing or oversized message");
    Ok(serde_json::from_str(&line)?)
}
fn send(s: &mut Input, msg: Value) -> Result<()> {
    writeln!(s.get_mut(), "{msg}")?;
    s.get_mut().flush()?;
    Ok(())
}
fn connect(pool: &Pool, user: &str, worker: &str) -> Result<(Input, String, bool)> {
    let sock = (pool.host.as_str(), pool.port)
        .to_socket_addrs()?
        .take(6)
        .find_map(|addr| TcpStream::connect_timeout(&addr, Duration::from_secs(3)).ok())
        .context("connect failed")?;
    sock.set_nodelay(true)?;
    sock.set_read_timeout(Some(Duration::from_secs(12)))?;
    sock.set_write_timeout(Some(Duration::from_secs(8)))?;
    let io: Box<dyn Wire> = if pool.tls {
        Box::new(native_tls::TlsConnector::new()?.connect(&pool.host, sock)?)
    } else {
        Box::new(sock)
    };
    let mut input = BufReader::new(io);
    send(
        &mut input,
        json!({"id":1,"method":"mining.subscribe","params":["NonceFoundry",worker]}),
    )?;
    let sub = read(&mut input)?;
    let extra = field(&sub["result"][1])?;
    ensure!(
        sub["id"] == 1 && sub["result"][2] == 4 && hex::decode(extra)?.len() == 4,
        "subscription"
    );
    send(
        &mut input,
        json!({"id":2,"method":"mining.authorize","params":[user,"x"]}),
    )?;
    let auth = read(&mut input)?;
    ensure!(auth["id"] == 2 && auth["result"] == true, "login");
    Ok((input, extra.to_owned(), sub["submit_many"] == true))
}
fn next_job(input: &mut Input) -> Result<(Vec<u8>, Value)> {
    let t = read(input)?;
    ensure!(t["method"] == "mining.set_target", "target");
    let target = hex::decode(field(&t["params"][0])?)?;
    ensure!(
        target.len() == 32 && target.iter().any(|&v| v != 0),
        "invalid target"
    );
    let msg = read(input)?;
    ensure!(msg["method"] == "mining.notify", "job");
    Ok((target, msg))
}

fn select_account(stats: &mut crate::Stats, pool: &Pool) {
    stats.account.select(
        pool.own() && std::env::var("NFM_POOL_STATS").as_deref() == Ok("1"),
        match pool.port {
            19501 => "pplns",
            19502 => "solo",
            _ => "all",
        },
    );
}
pub(crate) fn pools(args: &[String]) -> Result<Vec<Pool>> {
    let primary = args
        .windows(2)
        .find(|p| matches!(p[0].as_str(), "--pool" | "-o"))
        .map(|p| p[1].as_str())
        .unwrap_or(crate::pool::VNM.default_pool);
    let mut pools = vec![endpoint(primary)?];
    for pair in args.windows(2).filter(|p| p[0] == "--backup-pool") {
        let next = endpoint(&pair[1])?;
        ensure!(
            !pools.iter().any(|p| p.same_endpoint(&next)),
            "Duplicate pool"
        );
        pools.push(next);
    }
    Ok(pools)
}
pub fn run(args: &[String]) -> Result<()> {
    let get = |key: &str| args.windows(2).find(|a| a[0] == key).map(|p| p[1].as_str());
    if args.iter().any(|a| a == "--preview") {
        crate::rig::preview("VNM");
        return Ok(());
    }
    let seconds = get("--seconds").unwrap_or("0").parse::<u64>()?;
    let interval = get("--print-time")
        .unwrap_or("10")
        .parse::<u64>()?
        .clamp(1, 3600);
    // Without --batch it grows until a call takes long enough to keep the card busy
    let fixed = get("--batch").map(str::parse::<usize>).transpose()?;
    let mut batch = fixed.unwrap_or(gpu::N);
    ensure!(
        batch.is_power_of_two() && (gpu::N..=gpu::LARGEST).contains(&batch),
        "batch must be a power of two from 65536 to 4194304"
    );
    let intensity = get("--intensity").unwrap_or("100");
    if intensity == "auto" {
        crate::control::automatic(true, get("--temp-stop").unwrap_or("85").parse()?);
    } else {
        crate::control::set_intensity(crate::control::intensity(intensity, 1)?[0]);
    }
    let kind = get("--backend").unwrap_or("opencl");
    let bench = args.iter().any(|a| a == "--test" || a == "--bench");
    let pools = pools(args)?;
    let user = get("--address").unwrap_or("");
    let id = get("--device")
        .or_else(|| get("--devices"))
        .unwrap_or("0")
        .parse::<usize>()?;
    let (kind, card) = match (kind == "cuda").then(|| same_card(id)).flatten() {
        Some(card) => ("opencl", card),
        None => (kind, id),
    };
    let mut device = gpu::Device::new(kind, card)?;
    batch = batch.min(device.largest());
    let (name, bus, nv) = if let gpu::Device::Cu(lib, _, index) = &device {
        let get_bus: unsafe extern "C" fn(i32) -> i32 = unsafe { lib.symbol("vnm_bus")? };
        (
            "CUDA".to_string(),
            u32::try_from(unsafe { get_bus(*index) }).ok(),
            true,
        )
    } else {
        let devices = crate::gpu::devices()?;
        let d = devices.get(card).context("GPU disconnected")?;
        (crate::gpu::label(d)?, crate::gpu::bus(d), d.vendor_id()? == 0x10de)
    };
    let board = crate::rig::Board::new(
        vec![(id, name.clone(), bus, nv)],
        format!("VNM / {kind}"),
        crate::colors(),
        interval,
    );
    let limits = crate::monitor::limits(
        get("--temp-stop").unwrap_or("85"),
        get("--temp-resume").unwrap_or("75"),
        1,
    )?;
    board.thresholds(&[(id, limits[0])].into_iter().collect());
    board.monitor();
    device.verify()?;
    println!("PASS VNM double Groestl-512 | 1036 CPU comparisons");

    if bench {
        if fixed.is_none() {
            for _ in 0..40 {
                let b = std::time::Instant::now();
                device.find(&[0; 80], 0, &[0; 32], batch)?;
                batch = larger(batch, b.elapsed(), 0, device.largest());
            }
        }
        let start = std::time::Instant::now();
        let mut n = 0u64;
        let mut last = start;
        let duration = get("--bench").unwrap_or("3").parse::<u64>()?;
        while start.elapsed().as_secs() < duration {
            if let Some(state) = board.pause(id) {
                crate::control::report(
                    json!({"idx":id,"kind":"GPU","coin":"VNM","state":state,"hps":0}),
                );
                std::thread::sleep(Duration::from_millis(250));
                continue;
            }
            let b = std::time::Instant::now();
            device.find(&[0; 80], n as u32, &[0; 32], batch)?;
            let cost = b.elapsed();
            n += batch as u64;
            if last.elapsed().as_secs() >= 1 {
                crate::control::report(
                    json!({"idx":id,"kind":"GPU","coin":"VNM","state":"Bench","hps":n as f64/start.elapsed().as_secs_f64()}),
                );
                last = std::time::Instant::now();
            }
            crate::control::throttle(cost);
        }
        println!(
            "Total benchmark {:.3} MH/s",
            n as f64 / start.elapsed().as_secs_f64() / 1e6
        );
        return Ok(());
    }
    ensure!(
        (33..=35).contains(&user.len()) && user.bytes().all(|c| c.is_ascii_alphanumeric()),
        "VNM address required"
    );
    let count: usize = get("--shares")
        .map(str::parse)
        .transpose()?
        .unwrap_or(usize::MAX - 3);
    ensure!(count > 0, "positive share count");
    ensure!(valid(user), "invalid VNM address checksum");
    let retries = get("--retries").unwrap_or("1").parse::<usize>()?;
    let pause = get("--retry-pause").unwrap_or("5").parse::<u64>()?;
    let failback = get("--failback").unwrap_or("120").parse::<u64>()?;
    ensure!(
        retries <= 100 && (1..=600).contains(&pause) && (failback == 0 || failback >= 5),
        "invalid retry policy"
    );
    let pool = &pools[0];
    let worker = get("--worker").unwrap_or("gpu");
    let mut stats = crate::Stats::new(&name, worker, id, &pool, &crate::pool::VNM, user);
    stats.shared = Some(std::sync::Arc::new(crate::multi::Allocator::with_board(
        board.clone(),
    )));
    stats.bus = bus;
    stats.print_every = Duration::from_secs(interval);
    stats.account.address = user.to_owned();
    let mut busy = Duration::ZERO;
    let mut wait = Duration::ZERO;
    let mut accepted = 0usize;
    let mut last_report = std::time::Instant::now();
    let mut index = 0;
    let mut failures = 0;
    let mut round = 0u32;
    let mut missed = 0usize;
    let expired = |start: std::time::Instant| seconds > 0 && start.elapsed().as_secs() >= seconds;
    let reconnect = || crate::monitor::RECONNECT.load(std::sync::atomic::Ordering::Relaxed);
    let mut requested = reconnect();
    let fee_pool = endpoint(crate::pool::VNM.default_pool)?;
    let mut clock = crate::pool::FeeClock::default();
    while !expired(stats.start) && accepted < count {
        let current = &pools[index];
        stats.endpoint = current.label();
        select_account(&mut stats, current);
        let recipient = current.fee_recipient(&crate::pool::VNM, user);
        let turn = recipient.is_some() && clock.due();
        stats.audit.add(stats.work);
        stats.donation = turn;
        stats.fee_recipient = recipient;
        stats.audit.paying = recipient.is_some();
        stats.audit.current_fee = turn;
        let (current, user, worker) = match recipient {
            Some(developer) if turn => (&fee_pool, developer, "dev"),
            _ => (current, user, worker),
        };
        if turn {
            stats.endpoint = current.label();
            stats.event("Dev fee 1% / NonceFoundry PPLNS");
        } else {
            println!("VNM | {worker} | {kind} | {} | Dev fee {}", stats.endpoint, stats.fee_label());
        }
        let mut developed = Duration::ZERO;
        let turn_start = std::time::Instant::now();
        let mut gpu_failure = false;
        let result = (|| -> Result<()> {
            let (mut input, mut extra, mut many) = connect(current, user, worker)?;
            let mut last_probe = std::time::Instant::now();
            let mut probe: Option<std::thread::JoinHandle<Result<_>>> = None;
            let mut ready = None;
            while !expired(stats.start) && accepted < count {
                if requested != reconnect() {
                    requested = reconnect();
                    return Ok(());
                }
                if turn && (developed >= crate::pool::FeeClock::SLOT || turn_start.elapsed().as_secs() >= 180)
                    || !turn && clock.due()
                {
                    return Ok(());
                }
                if !turn && index > 0 && failback > 0 {
                    if probe.as_ref().is_some_and(|p| p.is_finished()) {
                        let result = probe.take().unwrap().join();
                        last_probe = std::time::Instant::now();
                        if let Ok(Ok((session, en, grouped, job))) = result {
                            input = session;
                            extra = en;
                            many = grouped;
                            ready = Some(job);
                            index = 0;
                            failures = 0;
                            stats.endpoint = pools[0].label();
                            select_account(&mut stats, &pools[0]);
                            stats.audit.add(stats.work);
                            stats.fee_recipient = pools[0].fee_recipient(&crate::pool::VNM, user);
                            stats.audit.paying = stats.fee_recipient.is_some();
                            println!("VNM primary restored | {}", stats.endpoint);
                        }
                    }
                    if probe.is_none() && last_probe.elapsed().as_secs() >= failback {
                        let (primary, login, rig) =
                            (pools[0].clone(), user.to_owned(), worker.to_owned());
                        probe = Some(std::thread::spawn(move || -> Result<_> {
                            let (mut session, en, grouped) = connect(&primary, &login, &rig)?;
                            let job = next_job(&mut session)?;
                            header(&job.1["params"], &en, "00000000")?;
                            Ok((session, en, grouped, job))
                        }));
                    }
                }
                let job_wait = std::time::Instant::now();
                let (target, msg) = match ready.take() {
                    Some(job) => job,
                    None => next_job(&mut input)?,
                };
                wait += job_wait.elapsed();
                let j = &msg["params"];
                round = round.checked_add(1).context("extranonce exhausted")?;
                let mut extra2 = format!("{round:08x}");
                let mut h = header(j, &extra, &extra2)?;
                let start = std::time::Instant::now();
                let mut next = 0u64;
                loop {
                    if next > u32::MAX as u64 {
                        // All nonces tried: the same job goes on with another extranonce
                        round = round.checked_add(1).context("extranonce exhausted")?;
                        extra2 = format!("{round:08x}");
                        h = header(j, &extra, &extra2)?;
                        next = 0;
                    }
                    let base = next as u32;
                    if requested != reconnect() {
                        requested = reconnect();
                        return Ok(());
                    }
                    while let Some(state) = board.pause(id) {
                        stats.show(&name, 0, state);
                        board.tick(false);
                        if seconds > 0 && stats.start.elapsed().as_secs() >= seconds {
                            return Ok(());
                        }
                        std::thread::sleep(Duration::from_millis(250));
                    }
                    if seconds > 0 && stats.start.elapsed().as_secs() >= seconds {
                        return Ok(());
                    }
                    let scan_start = std::time::Instant::now();
                    gpu_failure = true;
                    let hit = device.find(&h, base, &target, batch)?;
                    gpu_failure = false;
                    let cost = scan_start.elapsed();
                    busy += cost;
                    if turn {
                        developed += cost;
                    } else if stats.fee_recipient.is_some() {
                        clock.add(cost);
                    }
                    stats.work += batch as u64;
                    next += batch as u64;
                    if fixed.is_none() {
                        batch = larger(batch, cost, next, device.largest());
                    }
                    if last_report.elapsed() >= Duration::from_secs(1) {
                        stats.show(&name, 0, "Mining");
                        board.tick(false);
                        last_report = std::time::Instant::now();
                    }
                    if !hit.is_empty() {
                        ensure!(hit.len() <= 4096, "target too easy");
                        let mut candidates = Vec::new();
                        for nonce in hit {
                            h[76..].copy_from_slice(&nonce.to_le_bytes());
                            let mut digest =
                                Groestl512::digest(Groestl512::digest(&h))[..32].to_vec();
                            digest.reverse();
                            ensure!(digest <= target, "GPU mismatch");
                            if !turn {
                                stats.audit.best =
                                    stats.audit.best.max(crate::monitor::difficulty(&digest));
                            }
                            candidates.push((digest, nonce));
                        }
                        // A block candidate must precede any lower difficulty shares.
                        candidates.sort_unstable();
                        let limit = if many { 128 } else { 1 };
                        let take = candidates.len().min(limit).min(count - accepted);
                        if candidates.len() > take {
                            missed += candidates.len() - take;
                        }
                        let nonces: Vec<String> = candidates
                            .iter()
                            .take(take)
                            .map(|(_, n)| format!("{n:08x}"))
                            .collect();
                        let grouped = take > 1;
                        let id = round as u64 + 2;
                        let method = if grouped {
                            "mining.submit_many"
                        } else {
                            "mining.submit"
                        };
                        let payload = if grouped {
                            json!(nonces)
                        } else {
                            json!(nonces[0])
                        };
                        let sent = std::time::Instant::now();
                        send(
                            &mut input,
                            json!({"id":id,"method":method,"params":[user,j[0],extra2,j[7],payload]}),
                        )?;
                        let r = read(&mut input)?;
                        ensure!(r["id"] == id, "unexpected reply");
                        let results = if grouped {
                            r["result"]
                                .as_array()
                                .context("missing batch reply")?
                                .as_slice()
                        } else {
                            std::slice::from_ref(&r)
                        };
                        ensure!(results.len() == take, "wrong result count");
                        for result in results.iter().filter(|_| !turn) {
                            stats.latency(sent);
                            if result["result"] == true && result["error"].is_null() {
                                stats.good += 1;
                                accepted += 1;
                                if let Some(block) = result["block"].as_bool() {
                                    *stats.direct_blocks.get_or_insert(0) += block as u64;
                                }
                            } else {
                                stats.stratum_reject(&result["error"]);
                                ensure!(result["error"][0] == 21, "rejected {result}");
                            }
                        }
                        failures = 0;
                        crate::control::throttle(cost);
                        break;
                    }
                    crate::control::throttle(cost);
                    if if turn { developed >= crate::pool::FeeClock::SLOT } else { clock.due() } {
                        return Ok(());
                    }
                    ensure!(start.elapsed().as_secs() < 150, "job timeout");
                }
            }
            Ok(())
        })();
        let failure = result.as_ref().err().map(|e| e.to_string());
        if turn {
            clock.reset();
        }
        if let Err(e) = result {
            if gpu_failure
                || e.to_string() == "GPU mismatch"
                || e.to_string().starts_with("CUDA error")
            {
                return Err(e);
            }
            if turn {
                stats.event(&format!("Fee unavailable ({}) / returning to user", failure.unwrap_or_default()));
                continue;
            }
            failures += 1;
            eprintln!("VNM {}: {e}", stats.endpoint);
            if failures > retries {
                index = (index + 1) % pools.len();
                failures = 0;
            }
            let until = std::time::Instant::now() + Duration::from_secs(pause);
            while !expired(stats.start) && std::time::Instant::now() < until {
                stats.show(&name, 0, "Reconnecting");
                board.tick(false);
                std::thread::sleep(Duration::from_millis(250));
            }
        } else if !turn && !clock.due() {
            index = 0;
        }
    }
    stats.donation = false;
    ensure!(stats.work > 0, "No VNM work received");
    let elapsed = stats.start.elapsed().as_secs_f64();
    stats.last = std::time::Instant::now() - Duration::from_secs(2);
    stats.show(&name, 0, "Mining");
    board.tick(true);
    println!(
        "VNM summary {}",
        json!({"not_submitted":missed,"seconds":elapsed,"hashes":stats.work,"hps":stats.work as f64/elapsed,"busy_s":busy.as_secs_f64(),"job_wait_s":wait.as_secs_f64(),"accepted":stats.good,"rejected":stats.bad,"stale":stats.stale,"blocks":stats.direct_blocks,"temp":board.sensors(id).0})
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn batches_end_with_the_nonces() {
        let (mut batch, mut next) = (gpu::N, 0u64);
        while next <= u32::MAX as u64 {
            next += batch as u64;
            batch = larger(batch, Duration::from_millis(1), next, gpu::LARGEST);
        }
        assert_eq!((next, batch), (1 << 32, gpu::LARGEST));
        assert_eq!(larger(65536, Duration::from_millis(20), 0, gpu::LARGEST), 65536);
        assert_eq!(larger(262144, Duration::ZERO, 0, 262144), 262144);
    }
    #[test]
    fn primary_job_probe() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let pool = endpoint(&listener.local_addr().unwrap().to_string()).unwrap();
        let server = std::thread::spawn(move || {
            for version in ["20000000", "20000400"] {
                let stream = listener.accept().unwrap().0;
                stream
                    .set_read_timeout(Some(Duration::from_secs(3)))
                    .unwrap();
                let mut input: Input = BufReader::new(Box::new(stream));
                assert_eq!(read(&mut input).unwrap()["params"][1], "rig");
                send(&mut input, json!({"id":1,"result":[[],"01020304",4]})).unwrap();
                assert_eq!(read(&mut input).unwrap()["params"][0], "wallet");
                send(&mut input, json!({"id":2,"result":true})).unwrap();
                send(
                    &mut input,
                    json!({"method":"mining.set_target","params":["fe".repeat(32)]}),
                )
                .unwrap();
                send(&mut input,json!({"method":"mining.notify","params":["job","00".repeat(32),"00","00",[],version,"1e00ffff","01000000",true]})).unwrap();
            }
        });
        for ok in [false, true] {
            let (mut session, en, _) = connect(&pool, "wallet", "rig").unwrap();
            let job = next_job(&mut session).unwrap();
            assert_eq!(header(&job.1["params"], &en, "00000000").is_ok(), ok);
        }
        server.join().unwrap();
    }
    #[test]
    fn fees_and_networks() {
        for url in [
            "stratum+ssl://pool.example:443",
            "127.0.0.1:19501",
            "noncefoundry.online:19502",
        ] {
            let pool = endpoint(url).unwrap();
            assert_eq!(pool.tls, url.starts_with("stratum+ssl"));
            for coin in crate::pool::COINS {
                assert_eq!(
                    pool.fee_recipient(coin, "user").is_some(),
                    crate::pool::ENABLED && !pool.own() && coin.developer_address.is_some()
                );
            }
        }
        assert!(endpoint("http://server:80").is_err());
        assert!(pools(&["--backup-pool".into(), "NONCEFOUNDRY.online:19501".into()]).is_err());
        assert!(!valid("V111111111111111111111111111111111"));
    }
}
