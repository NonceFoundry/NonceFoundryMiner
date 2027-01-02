use super::*;
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};

enum Command {
    Refresh,
    Submit(u64),
}
struct Work {
    header: Vec<u8>,
    target: Vec<u8>,
    params: [u64; 31],
    base: u64,
    next: u64,
    since: Instant,
}
impl Work {
    fn tip(&self) -> &[u8] {
        &self.header[3..59]
    }
    fn height(&self) -> u64 {
        u64::from_le_bytes(self.header[3..11].try_into().unwrap())
    }
}
enum Event {
    Job(usize, Work),
    Ack(usize, Value),
    Error(usize, String),
    Tip(Vec<u8>),
}
fn network(
    pool: &str,
    address: &str,
    mode: &str,
    worker: Option<&str>,
    lane: usize,
    tx: &Sender<Event>,
    rx: Receiver<Command>,
) -> Result<()> {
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

    let watch = lane == 2;
    writeln!(s.get_mut(), "{}", {
        let mut msg = super::login(address, mode, worker);
        msg["watch_tip"] = json!(watch);
        msg
    })?;
    loop {
        let j = read(&mut s)?;
        ensure!(j["protocol"] == "atho-nf/1", "wrong pool protocol");
        let header = hex::decode(j["header"].as_str().ok_or(anyhow!("header"))?)?;
        let target = hex::decode(j["target"].as_str().ok_or(anyhow!("target"))?)?;
        let params = prepare(&header, &target)?;
        if remote.is_some() {
            ensure!(
                header[2] == 1 && target.as_slice() >= &header[275..323],
                "invalid network or target"
            );
        }
        if watch {
            if j["watch_tip"] != true {
                println!("ATHO pool uses polling");
                return Ok(());
            }
            tx.send(Event::Tip(header[3..59].to_vec()))
                .map_err(|_| anyhow!("closed"))?;
            continue;
        }
        let base = (u32::try_from(j["prefix"].as_u64().ok_or(anyhow!("range"))?)? as u64) << 32;
        tx.send(Event::Job(
            lane,
            Work {
                header,
                target,
                params,
                base,
                next: 0,
                since: Instant::now(),
            },
        ))
        .map_err(|_| anyhow!("closed"))?;
        match rx.recv() {
            Ok(Command::Refresh) => writeln!(s.get_mut(), "{}", json!({"refresh":true}))?,
            Ok(Command::Submit(nonce)) => {
                writeln!(s.get_mut(), "{}", json!({"nonce":nonce,"last":false}))?;
                let ack = read(&mut s)?;

                tx.send(Event::Ack(lane, ack))
                    .map_err(|_| anyhow!("closed"))?;
            }
            Err(_) => return Ok(()),
        }
    }
}
fn start(i: usize, args: &Args, tx: Sender<Event>) -> Sender<Command> {
    let (out, rx) = mpsc::channel();
    let worker = args.worker.clone();
    let (pool, address, mode) = (
        args.pool.clone().unwrap(),
        args.address.clone().unwrap(),
        args.mode.clone(),
    );
    std::thread::spawn(move || {
        if let Err(e) = network(&pool, &address, &mode, worker.as_deref(), i, &tx, rx) {
            let _ = tx.send(Event::Error(i, e.to_string()));
        }
    });
    out
}
pub(super) fn mine(
    input: &Args,
    mut panel: Option<&mut super::Panel>,
    mut scan: impl FnMut(&[u64; 31], u64, usize) -> Result<u32>,
) -> Result<()> {
    let mut selected = input.clone();
    let args = &mut selected;
    let mut failed = [0u32; 2];
    let mut index = 0usize;
    let mut probe = None;
    let mut primary_ready = false;
    let mut switched = Instant::now();
    let mut last_probe = switched;
    let reconnect = || crate::monitor::RECONNECT.load(std::sync::atomic::Ordering::Relaxed);
    let mut generation = reconnect();
    let mut submitted = [Instant::now(); 2];
    let (mut tx, mut rx) = mpsc::channel();
    let mut lanes = [start(0, args, tx.clone()), start(1, args, tx.clone())];
    let mut _watch = start(2, args, tx.clone());
    let mut rewatch = None;
    let mut candidate = [false; 2];
    let mut sent_tip: [Vec<u8>; 2] = Default::default();
    let mut retired = Vec::new();
    let mut jobs: [Option<Work>; 2] = [None, None];
    let mut pending = [false; 2];
    let (mut accepted, mut rejected, mut stale, mut blocks) = (0u64, 0, 0, 0);
    let (mut hashes, mut compute) = (0u64, Duration::ZERO);
    let mut tip = Vec::new();
    let mut changes = 0;
    let mut pushed = false;
    let mut active = 0;
    let session = Instant::now();
    let mut report = session;
    let mut retry = [None; 2];
    let mut stop = false;
    let mut last_work = session;
    let mut batch = Batch::default();
    let mut clock = crate::pool::FeeClock::default();
    let mut turn: Option<(Instant, Duration)> = None;
    let recipient = |url: &str| -> Result<Option<&'static str>> {
        Ok(super::endpoint(url)?
            .fee_recipient(&crate::pool::ATHO, input.address.as_deref().unwrap_or("")))
    };
    let mut developer = recipient(args.pool.as_deref().unwrap())?;
    println!("ATHO Dev fee {}", if developer.is_some() { "1%" } else { "0%" });
    loop {
        let mut wait = false;
        if rewatch.is_some_and(|at| Instant::now() >= at) {
            _watch = start(2, args, tx.clone());
            rewatch = None;
        }
        loop {
            let event = match rx.try_recv() {
                Ok(e) => e,
                Err(TryRecvError::Empty) => break,
                Err(_) => return Err(anyhow!("pool workers disconnected")),
            };
            match event {
                Event::Error(i, msg) => {
                    eprintln!("ATHO lane {i}: {msg}");
                    if i == 2 {
                        pushed = false;
                        rewatch = Some(Instant::now() + Duration::from_secs(5));
                        continue;
                    }
                    candidate[i] = false;
                    pending[i] = false;
                    jobs[i] = None;
                    failed[i] = failed[i].saturating_add(1);
                    retry[i] = Some(Instant::now() + Duration::from_secs(args.retry_pause));
                }
                // The developer's shares stay out of the user's numbers
                Event::Ack(i, a) if turn.is_some() => {
                    candidate[i] = false;
                    pending[i] = false;
                    if a["rejected"] == "stale" || a["accepted"] == "block" {
                        retired = sent_tip[i].clone();
                    }
                }
                Event::Ack(i, a) => {
                    if let Some(ui) = panel.as_deref_mut() {
                        ui.stats.latency(submitted[i]);
                    }
                    candidate[i] = false;
                    pending[i] = false;
                    if matches!(a["accepted"].as_str(), Some("share" | "block")) {
                        accepted += 1;
                        blocks += u64::from(a["accepted"] == "block");
                        if a["accepted"] == "block" {
                            retired = sent_tip[i].clone();
                            for k in 0..2 {
                                if jobs[k].take().is_some() {
                                    let _ = lanes[k].send(Command::Refresh);
                                }
                            }
                        }
                    } else {
                        rejected += 1;
                        stale += u64::from(a["rejected"] == "stale");
                        if a["rejected"] == "stale" {
                            retired = sent_tip[i].clone();
                        }
                    }
                    println!("ATHO accepted={accepted} rejected={rejected} stale={stale} blocks={blocks}");
                }
                Event::Tip(t) => {
                    if !pushed {
                        println!("ATHO tip notifications enabled");
                        pushed = true;
                    }
                    if tip.is_empty()
                        || u64::from_le_bytes(t[..8].try_into()?)
                            >= u64::from_le_bytes(tip[..8].try_into()?)
                    {
                        if !tip.is_empty() && tip != t {
                            changes += 1
                        }
                        tip = t;
                    }
                }
                Event::Job(i, w) => {
                    failed[i] = 0;
                    if tip.is_empty()
                        || w.height() > u64::from_le_bytes(tip[..8].try_into()?)
                        || (!pushed
                            && w.height() == u64::from_le_bytes(tip[..8].try_into()?)
                            && w.tip() != tip)
                    {
                        if !tip.is_empty() {
                            changes += 1;
                        }
                        tip = w.tip().to_vec();
                    }
                    ensure!(
                        !jobs[1 - i]
                            .as_ref()
                            .is_some_and(|v| v.base == w.base && v.header == w.header),
                        "overlapping pool jobs"
                    );
                    jobs[i] = Some(w);
                }
            }
        }
        if args.run_seconds != 0 && session.elapsed().as_secs() >= args.run_seconds {
            stop = true;
        }
        if args.shares != 0 && accepted >= args.shares || args.until_block && blocks > 0 {
            stop = true;
        }
        if report.elapsed().as_secs() >= 15 || stop && !pending.contains(&true) {
            let t = session.elapsed().as_secs_f64().max(1e-9);
            println!("ATHO {t:.2}s accepted={accepted} rejected={rejected} stale={stale} blocks={blocks} effective={:.2} MH/s compute={:.2} MH/s duty={:.1}% changes={changes} push={pushed}",hashes as f64/t/1e6,hashes as f64/compute.as_secs_f64().max(1e-9)/1e6,100.*compute.as_secs_f64()/t);
            report = Instant::now();
            if stop && !pending.contains(&true) {
                return Ok(());
            }
        }
        let switch = !args.backup_pool.is_empty()
            && failed.iter().all(|n| *n > args.retries)
            && switched.elapsed().as_secs() >= args.retry_pause;
        // Keep mining on the backup until the primary delivers a validated job.
        if index != 0 && args.failback > 0 && !stop && turn.is_none() {
            if probe.is_none() && last_probe.elapsed().as_secs() >= args.failback {
                let (events, replies) = mpsc::channel();
                probe = Some((start(0, input, events), replies));
            }
            if let Some((_, replies)) = &probe {
                match replies.try_recv() {
                    Ok(Event::Job(..)) => primary_ready = true,
                    Err(TryRecvError::Empty) => {}
                    _ => {
                        probe = None;
                        last_probe = Instant::now();
                    }
                }
            }
        }
        // After 99 parts for the user comes one for the developer
        let fee_switch = match turn {
            Some((since, done)) => {
                done >= crate::pool::FeeClock::SLOT
                    || since.elapsed().as_secs() >= 180
                    || failed.iter().any(|n| *n > 0)
                    || done.is_zero() && since.elapsed().as_secs() >= 20
            }
            None => clock.due(),
        };
        wait |= fee_switch;
        if fee_switch && !stop && !pending.contains(&true) {
            if turn.take().is_some() {
                println!("ATHO returning to user");
                clock.reset();
                args.pool = Some(if index == 0 { input.pool.as_ref().unwrap() } else { &input.backup_pool[index - 1] }.clone());
                args.address = input.address.clone();
                args.worker = input.worker.clone();
                args.mode = input.mode.clone();
            } else {
                println!("ATHO Dev fee 1% / NonceFoundry PPLNS");
                turn = Some((Instant::now(), Duration::ZERO));
                args.pool = Some(crate::pool::ATHO.default_pool.into());
                args.address = developer.map(Into::into);
                args.worker = Some("dev".into());
                args.mode = "PPLNS".into();
            }
            switched = Instant::now();
            failed = [0; 2];
            candidate = [false; 2];
            (tx, rx) = mpsc::channel();
            lanes = [start(0, args, tx.clone()), start(1, args, tx.clone())];
            _watch = start(2, args, tx.clone());
            rewatch = None;
            retry = [None; 2];
            jobs = [None, None];
            tip.clear();
            retired.clear();
            pushed = false;
            last_work = Instant::now();
            if let Some(ui) = panel.as_deref_mut() {
                ui.stats.audit.add(hashes);
                ui.stats.donation = turn.is_some();
                ui.stats.audit.current_fee = turn.is_some();
                ui.stats.endpoint = super::endpoint(args.pool.as_deref().unwrap())?.label();
            }
            continue;
        }
        if !stop
            && turn.is_none()
            && (switch || primary_ready || generation != reconnect())
            && !pending.contains(&true)
        {
            index = if primary_ready || generation != reconnect() {
                0
            } else {
                (index + 1) % (1 + input.backup_pool.len())
            };
            probe = None;
            primary_ready = false;
            args.pool = Some(
                if index == 0 {
                    input.pool.as_ref().unwrap()
                } else {
                    &input.backup_pool[index - 1]
                }
                .clone(),
            );
            println!("ATHO switching to {}", args.pool.as_deref().unwrap());
            developer = recipient(args.pool.as_deref().unwrap())?;
            generation = reconnect();
            switched = Instant::now();
            last_probe = switched;
            failed = [0; 2];
            (tx, rx) = mpsc::channel();
            lanes = [start(0, args, tx.clone()), start(1, args, tx.clone())];
            _watch = start(2, args, tx.clone());
            rewatch = None;
            retry = [None; 2];
            jobs = [None, None];
            tip.clear();
            retired.clear();
            pushed = false;
            last_work = Instant::now();
            if let Some(ui) = panel.as_deref_mut() {
                let pool = super::endpoint(args.pool.as_deref().unwrap())?;
                ui.stats.audit.add(hashes);
                ui.stats.fee_recipient = developer;
                ui.stats.audit.paying = developer.is_some();
                ui.stats.endpoint = pool.label();
                ui.stats.account.select(
                    pool.own() && std::env::var("NFM_POOL_STATS").as_deref() == Ok("1"),
                    &args.mode.to_lowercase(),
                );
            }
            continue;
        }
        for i in 0..2 {
            if retry[i].is_some_and(|t| Instant::now() >= t) {
                lanes[i] = start(i, args, tx.clone());
                retry[i] = None;
                last_work = Instant::now();
            }
            if jobs[i]
                .as_ref()
                .is_some_and(|w| w.tip() == retired || w.tip() != tip || w.next >= 1 << 32)
            {
                jobs[i] = None;
                let _ = lanes[i].send(Command::Refresh);
            }
        }
        if jobs[active].is_none() {
            active = 1 - active;
        }
        let idle = 1 - active;
        if let Some(w) = &jobs[idle] {
            if jobs[active].is_some()
                && w.since.elapsed()
                    >= Duration::from_millis(if pushed { 4000 } else { args.refresh_ms })
            {
                jobs[idle] = None;
                let _ = lanes[idle].send(Command::Refresh);
            }
        }
        if args.shares != 0
            && accepted + pending.iter().filter(|x| **x).count() as u64 >= args.shares
            || candidate.contains(&true)
        {
            wait = true
        }
        if let Some(ui) = panel.as_deref_mut() {
            let pause = ui.board.pause(args.device);
            ui.stats.good = accepted;
            ui.stats.stale = stale;
            ui.stats.bad = rejected - stale;
            ui.stats.work = hashes;
            ui.stats.direct_blocks = Some(blocks);
            ui.tick(
                pending.iter().filter(|v| **v).count(),
                pause.unwrap_or(if jobs[active].is_none() && !pending.contains(&true) {
                    "Reconnecting"
                } else {
                    "Mining"
                }),
            );
            if pause.is_some() && !stop {
                if jobs[active]
                    .as_ref()
                    .is_some_and(|j| j.since.elapsed() > Duration::from_secs(4))
                {
                    jobs[active] = None;
                    let _ = lanes[active].send(Command::Refresh);
                }
                last_work = Instant::now();
                std::thread::sleep(Duration::from_millis(100));
                continue;
            }
        }
        if stop || wait || jobs[active].is_none() {
            if (pending.contains(&true) || retry.iter().all(Option::is_none))
                && last_work.elapsed() > Duration::from_secs(40)
            {
                return Err(anyhow!("pool work timeout"));
            }
            std::thread::sleep(Duration::from_millis(1));
            continue;
        }
        let standby = jobs[1 - active].is_some();
        let w = jobs[active].as_mut().unwrap();
        if w.since.elapsed()
            >= Duration::from_millis(if pushed { 5000 } else { args.refresh_ms * 2 })
            && (standby || w.since.elapsed().as_secs() >= 6)
        {
            jobs[active] = None;
            let _ = lanes[active].send(Command::Refresh);
            continue;
        }
        let size = batch.size(&w.target);
        let base = w.base + w.next;
        last_work = Instant::now();
        let id = scan(&w.params, base, size)?;
        let busy = last_work.elapsed();
        batch.adapt(size, busy);
        compute += busy;
        match &mut turn {
            Some((_, done)) => *done += busy,
            None if developer.is_some() => clock.add(busy),
            None => {}
        }
        hashes += size as u64;
        w.next += size as u64;
        if id != u32::MAX {
            let n = base + u64::from(id);
            let h = Sha3_384::new()
                .chain_update(&w.header)
                .chain_update(n.to_le_bytes())
                .finalize();
            ensure!(
                (id as usize) < size && &h[..] <= w.target.as_slice(),
                "GPU share mismatch"
            );
            if let Some(ui) = panel.as_deref_mut().filter(|_| turn.is_none()) {
                ui.stats.audit.best = ui.stats.audit.best.max(crate::monitor::difficulty(&h));
            }
            submitted[active] = Instant::now();
            pending[active] = lanes[active].send(Command::Submit(n)).is_ok();
            sent_tip[active] = w.tip().to_vec();
            candidate[active] = pending[active] && &h[..] <= &w.header[275..323];
            jobs[active] = None;
        }
        crate::control::throttle(busy);
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
    use std::sync::Arc;

    #[test]
    fn rotation_and_checked_failback() {
        let primary = TcpListener::bind("127.0.0.1:0").unwrap();
        let backup = TcpListener::bind("127.0.0.1:0").unwrap();
        let args = Args::parse_from([
            "atho",
            "-o",
            &primary.local_addr().unwrap().to_string(),
            "-u",
            &"A".repeat(53),
            "--backup-pool",
            &backup.local_addr().unwrap().to_string(),
            "--retries",
            "0",
            "--retry-pause",
            "1",
            "--failback",
            "1",
            "--seconds",
            "7",
        ]);
        let restored = Arc::new(AtomicBool::new(false));
        let stop = Arc::new(AtomicBool::new(false));
        let mut servers = vec![];
        for (port, is_primary) in [(primary, true), (backup, false)] {
            let restored = restored.clone();
            let stop = stop.clone();
            servers.push(std::thread::spawn(move||{
                port.set_nonblocking(true).unwrap();
                let mut n=0u32;
                while !stop.load(Ordering::Acquire) {
                    let Ok((s,_))=port.accept() else{std::thread::sleep(Duration::from_millis(5));continue};
                    s.set_nonblocking(false).unwrap();
                    s.set_read_timeout(Some(Duration::from_secs(8))).unwrap();
                    n+=1;
                    if is_primary && !restored.load(Ordering::Acquire){continue}
                    std::thread::spawn(move||{
                        let mut r=BufReader::new(s);
                        let Ok(login)=read(&mut r) else{return};
                        let watch=login["watch_tip"]==true;
                        let mut h=[0u8;323];h[3]=if is_primary{2}else{1};
                        let frame=json!({"protocol":"atho-nf/1","header":hex::encode(h),"target":hex::encode([0;48]),"watch_tip":watch,"prefix":n});
                        while writeln!(r.get_mut(),"{frame}").is_ok() && read(&mut r).is_ok(){}
                    });
                }
                n
            }));
        }
        let mut h = [0u8; 323];
        h[3] = 2;
        let expected = prepare(&h, &[0; 48]).unwrap();
        let mut since = None;
        let result = mine(&args, None, |params, _, _| {
            if params == &expected {
                return Err(anyhow!("restored"));
            }
            let start = since.get_or_insert_with(Instant::now);
            if start.elapsed() > Duration::from_millis(1450) {
                restored.store(true, Ordering::Release)
            }
            std::thread::sleep(Duration::from_millis(4));
            Ok(u32::MAX)
        });
        stop.store(true, Ordering::Release);
        let counts: Vec<_> = servers.into_iter().map(|s| s.join().unwrap()).collect();
        assert_eq!(result.unwrap_err().to_string(), "restored");
        assert_eq!(counts[1], 3, "failed primary probe interrupted backup");
    }
    #[test]
    fn push_replaces_both_old_jobs_before_refresh_timer() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let args = Args::parse_from([
            "atho",
            "-o",
            &listener.local_addr().unwrap().to_string(),
            "-u",
            &"A".repeat(53),
            "--refresh-ms",
            "5000",
        ]);
        let next = Arc::new(AtomicU32::new(1));
        let scanning = Arc::new(AtomicBool::new(false));
        let started = scanning.clone();
        let server = std::thread::spawn(move || {
            for _ in 0..3 {
                let (s, _) = listener.accept().unwrap();
                let next = next.clone();
                let scanning = scanning.clone();
                std::thread::spawn(move || {
                    let mut r = BufReader::new(s);
                    let login = read(&mut r).unwrap();
                    let watch = login["watch_tip"] == true;
                    for height in [1, 2] {
                        let mut h = [0u8; 323];
                        h[3] = height;
                        let frame = json!({"protocol":"atho-nf/1","header":hex::encode(h),"target":hex::encode([0;48]),"watch_tip":watch,"prefix":next.fetch_add(1,Ordering::Relaxed)});
                        if writeln!(r.get_mut(), "{frame}").is_err() {
                            return;
                        }
                        if watch {
                            if height == 2 {
                                std::thread::sleep(Duration::from_millis(100));
                                return;
                            }
                            for _ in 0..1000 {
                                if scanning.load(Ordering::Acquire) {
                                    break;
                                }
                                std::thread::sleep(Duration::from_millis(1));
                            }
                        } else if height == 1 {
                            assert_eq!(read(&mut r).unwrap()["refresh"], true);
                        }
                    }
                });
            }
        });
        let mut h = [0u8; 323];
        h[3] = 2;
        let expected = prepare(&h, &[0; 48]).unwrap();
        let t = Instant::now();
        let result = mine(&args, None, |p, _, _| {
            if p == &expected {
                return Err(anyhow!("received replacement"));
            }
            started.store(true, Ordering::Release);
            ensure!(t.elapsed().as_secs() < 2, "push timed out");
            std::thread::sleep(Duration::from_millis(1));
            Ok(u32::MAX)
        });
        server.join().unwrap();
        assert_eq!(result.unwrap_err().to_string(), "received replacement");
        assert!(t.elapsed() < Duration::from_secs(2));
    }
}
