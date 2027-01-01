mod monitor;
mod control;
mod cpu;
mod dashboard;
mod eproof;
mod gpu;
mod atho;
mod vnm;
mod multi;
mod pool;
mod ranges;
mod rig;
use anyhow::{bail, ensure, Context, Result};
use futures_util::StreamExt;
use gpu::Gpu;
use serde_json::{json, Value};
use std::{
    collections::{HashMap, VecDeque},
    io::{self, IsTerminal, Write},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncWrite, AsyncWriteExt},
    time::{sleep, timeout},
};
use tokio_util::codec::{FramedRead, LinesCodec};
const RANGE: u64 = 1 << 32;
const WAIT: Duration = Duration::from_secs(10);

fn word(v: &Value) -> Result<[u8; 32]> {
    let mut w = [0; 32];
    hex::decode_to_slice(v.as_str().context("missing hex field")?, &mut w)?;
    Ok(w)
}
fn header(a: &Value) -> Result<[u8; 127]> {
    let mut p = [0u8; 127];
    p[..11].copy_from_slice(b"QTMC_POW_V1");
    let v = u32::try_from(a[1].as_u64().context("version")?)?;
    p[11..15].copy_from_slice(&v.to_le_bytes());
    p[15..23].copy_from_slice(&a[2].as_u64().context("height")?.to_le_bytes());
    p[23..55].copy_from_slice(&word(&a[3])?);
    p[55..87].copy_from_slice(&word(&a[4])?);
    p[87..95].copy_from_slice(&a[5].as_u64().context("timestamp")?.to_le_bytes());
    p[95..].copy_from_slice(&word(&a[6])?);
    Ok(p)
}
fn valid(a: &str) -> bool {
    a.strip_prefix("qtmc1").is_some_and(|s| {
        s.len() == 40
            && s.bytes()
                .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
    })
}
fn clean(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_ascii_graphic() || *c == ' ')
        .take(65)
        .collect()
}
fn colors() -> bool {
    if !io::stdout().is_terminal() || std::env::var_os("NO_COLOR").is_some() {
        return false;
    }
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::System::Console::*;
        let h = GetStdHandle(STD_OUTPUT_HANDLE);
        let mut mode = 0;
        GetConsoleMode(h, &mut mode) != 0
            && SetConsoleMode(h, mode | ENABLE_VIRTUAL_TERMINAL_PROCESSING) != 0
    }
    #[cfg(not(windows))]
    {
        true
    }
}
struct Stats {
    direct_blocks: Option<u64>,
    prepared: Option<Authorized>,
    shared: Option<Arc<multi::Allocator>>,
    start: Instant,
    last: Instant,
    work: u64,
    good: u64,
    bad: u64,
    credited: f64,
    ms: u128,
    stale: u64,
    total_ms: u128,
    audit:monitor::Audit,
    account:monitor::Account,
    averages:[f64;3],
    block: u64,
    jobs: u64,
    history: VecDeque<(Instant, u64)>,
    events: VecDeque<String>,
    ansi: bool,
    worker: String,
    idx: usize,
    diff: f64,
    chart: VecDeque<f64>,
    endpoint: String,
    print_every: Duration,
    last_print: Instant,
    fee_recipient: Option<&'static str>,
    donation: bool,
    bus: Option<u32>,
    sensors: dashboard::Sensors,
    coin: &'static str,
    kind: &'static str,
    unit: (f64, &'static str),
    diff_text: String,
}
impl Stats {
    fn new(
        name: &str,
        worker: &str,
        idx: usize,
        pool: &pool::Pool,
        coin: &pool::Coin,
        address: &str,
    ) -> Self {
        let t = Instant::now();
        Self {
            direct_blocks: None,
            prepared: None,
            shared: None,
            start: t,
            last: t,
            work: 0,
            good: 0,
            bad: 0,
            credited: 0.,
            ms: 0,
            stale: 0,
            total_ms: 0,
            audit:Default::default(),account:Default::default(),averages:[0.;3],
            block: 0,
            jobs: 0,
            history: VecDeque::from([(t, 0)]),
            events: VecDeque::new(),
            ansi: colors(),
            worker: worker.to_string(),
            idx,
            diff: 0.,
            chart: VecDeque::new(),
            endpoint: pool.label(),
            print_every: Duration::from_secs(10),
            last_print: t,
            fee_recipient: pool.fee_recipient(coin, address),
            donation: false,
            bus: None,
            sensors: dashboard::sensors(name),
            coin: coin.name,
            kind: if coin.cpu() { "CPU" } else { "GPU" },
            unit: if coin.cpu() {
                (1e3, "kH/s")
            } else {
                (1e6, "MH/s")
            },
            diff_text: "--".into(),
        }
    }
    fn latency(&mut self, at: Instant) {
        self.latency_at(at, Instant::now());
    }
    fn latency_at(&mut self, at: Instant, received: Instant) {
        if !self.donation {
            self.ms = received.saturating_duration_since(at).as_millis();
            self.total_ms += self.ms;
        }
    }
    fn avg_ms(&self) -> u128 {
        self.total_ms / (self.good + self.bad + self.stale).max(1) as u128
    }
    fn stratum_reject(&mut self, err:&Value) {
        let code=err.get(0).or_else(||err.get("code")).unwrap_or(err).as_i64();
        self.reject(&err.to_string(),code);
    }
    fn reject(&mut self, reason: &str, code: Option<i64>) {
        let text=reason.to_ascii_lowercase();
        if code==Some(21) || ["stale","job not found","unknown job","expired job","job expired","outdated job"].iter().any(|k|text.contains(k)) {
            self.stale+=1;
            self.event(&format!("STALE {}",clean(reason)));
        } else {
            self.bad+=1;
            self.event(&format!("REJECT {}",clean(reason)));
        }
    }
    fn gpu_pause(&self) -> Option<&'static str> {
        self.shared.as_ref().and_then(|a|a.board.as_ref()).and_then(|b| b.pause(self.idx))
    }
    fn fee_label(&self) -> &'static str {
        if self.fee_recipient.is_some() {
            "1%"
        } else {
            "0%"
        }
    }
    fn event(&mut self, s: &str) {
        let line = format!(
            "{}   {}",
            dashboard::clock(self.start.elapsed().as_secs()),
            clean(s)
        );
        if let Some(board) = self.shared.as_ref().and_then(|a| a.board.as_ref()) {
            board.event(self.idx, &line);
        } else if !self.ansi {
            if self.shared.is_some() { println!("[GPU {}] {line}", self.idx) } else { println!("{line}") }
        }
        self.events.push_front(line);
        self.events.truncate(10);
    }
    fn show(&mut self, name: &str, waiting: usize, state: &str) {
        if self.last.elapsed() < Duration::from_secs(1) {
            return;
        }
        let t = Instant::now();
        self.last = t;
        self.history.push_back((t, self.work));
        while self.history.len()>902 {self.history.pop_front();}
        let rate=|span|monitor::delta(&self.history,t,self.work,span);
        self.averages=[rate(60),rate(300),rate(900)];
        let rates=self.averages.map(|x|x/self.unit.0);
        let state=if monitor::PAUSED.load(Ordering::Relaxed){"Paused"}else if self.donation && state=="Mining" {"Dev fee"} else {state};
        let speed=if matches!(state,"Paused"|"Cooling"|"Reconnecting") {0.}else{rate(10)};
        self.audit.add(self.work);
        self.account.refresh(self.coin,&self.worker);
        let account=self.account.view(if t.duration_since(self.start).as_secs()>=900{self.averages[2]}else{0.});
        let blocks=self.direct_blocks.or_else(||account["blocks_found"].as_u64());
        let pool_rate=account["hps_15m"].as_f64();
        let efficiency=monitor::efficiency(self.good,self.bad,self.stale);
        let (temp,watts)=self.shared.as_ref().and_then(|a|a.board.as_ref()).map(|b|b.sensors(self.idx)).unwrap_or_default();
        if self.kind=="GPU" && state=="Mining"{control::adjust(temp,rate(1));}
        control::report(json!({"pool":self.endpoint,"worker":self.worker,"temp_c":temp,"watts":watts,"idx":self.idx,"kind":self.kind,"coin":self.coin,"state":state,
            "hps":speed,"instant_hps":rate(1),"avg_hps":self.averages,"best_share":self.audit.best,
            "efficiency_pct":efficiency,"blocks_found":blocks,"pool_hps_15m":pool_rate,"fee":self.audit.view(),"fee_policy":self.fee_label(),
            "intensity":if self.kind=="GPU"{Some(control::duty())}else{None},"pool_stats":account,"accepted":self.good,"rejected":self.bad,"stale":self.stale,"pending":waiting,
            "latency_ms":self.ms,"avg_latency_ms":self.avg_ms(),"uptime":self.start.elapsed().as_secs()}));
        #[cfg(target_os = "linux")]
        if let Some(dir) = std::env::var_os("QTMC_STATS_DIR") {
            let file=if self.kind=="CPU"{"cpu-0.json".to_string()}else{format!("gpu-{}.json",self.idx)};
            let path = std::path::PathBuf::from(dir).join(file);
            let tmp = path.with_extension("tmp");
            let data = json!({"idx":self.idx,"bus":self.bus,"mhs":speed/1e6,"hps":speed,"kind":self.kind,"algo":self.coin.to_ascii_lowercase(),"up":self.start.elapsed().as_secs(),"good":self.good,"bad":self.bad+self.stale,"stale":self.stale,"latency_ms":self.ms});
            if let Err(e) =
                std::fs::write(&tmp, data.to_string()).and_then(|_| std::fs::rename(tmp, path))
            {
                eprintln!("Stats write failed: {e}");
            }
        }
        self.chart.push_back(speed/self.unit.0);
        if self.chart.len() > 90 {
            self.chart.pop_front();
        }
        if let Some(board) = self.shared.as_ref().and_then(|a| a.board.as_ref()) {
            board.shares(self.idx,self.stale,self.ms,self.avg_ms(),self.averages,self.audit.best,blocks,pool_rate);
            board.update(self.idx, speed/1e6, self.good, self.bad, state);
        } else if self.ansi {
            dashboard::draw(self, name, waiting, state, rates);
        } else if self.last_print.elapsed() >= self.print_every {
            self.last_print = t;
            println!("{} 1/5/15m {:.2}/{:.2}/{:.2} {} | Best Share {:.3e} | Fee {}",self.coin,rates[0],rates[1],rates[2],self.unit.1,self.audit.best,self.fee_label());
            println!("{}   Efficiency {}",monitor::pool_line(blocks,pool_rate),monitor::percent(efficiency));
            if !account.is_null(){println!("NonceFoundry {account}");}
            println!(
                "{}{state}  {:.2} {}  Accepted {}  Rejected {}  Stale {}  Pending {}  RTT {}/{} ms (last/avg)",
                if self.shared.is_some() { format!("[GPU {}] ", self.idx) } else { String::new() },
                speed/self.unit.0, self.unit.1, self.good, self.bad, self.stale, waiting, self.ms,self.avg_ms()
            );
        }
    }
}
async fn send(
    w: &mut (impl AsyncWrite + Unpin),
    id: u64,
    method: &str,
    params: Value,
) -> Result<()> {
    write_message(
        w,
        json!({"id":id,"method":format!("mining.{method}"),"params":params}),
    )
    .await
}

const AGENT: &str = concat!("NonceFoundryMiner/", env!("CARGO_PKG_VERSION"));

async fn subscribe(w: &mut (impl AsyncWrite + Unpin)) -> Result<()> {
    write_message(w, json!({"id":1,"method":"mining.subscribe","params":[AGENT,"vardiff/1"],"extensions":[ranges::EXT]})).await
}

async fn answer_version(w: &mut (impl AsyncWrite + Unpin), msg: &Value) -> Result<bool> {
    if msg["method"] != "client.get_version" {
        return Ok(false);
    }
    // Server requests use a separate ID space from outgoing share submissions.
    let id = &msg["id"];
    if id.is_number() || id.is_string() {
        write_message(w, json!({"id":id,"result":AGENT,"error":null})).await?;
    }
    Ok(true)
}

async fn write_message(w: &mut (impl AsyncWrite + Unpin), value: Value) -> Result<()> {
    let mut msg = serde_json::to_vec(&value)?;
    msg.push(b'\n');
    timeout(WAIT, w.write_all(&msg)).await??;
    Ok(())
}
// A pool may send its initial target and job while authorizing the worker.
async fn handshake_reply(
    w: &mut (impl AsyncWrite + Unpin),
    lines: &mut (impl StreamExt<Item = Result<String, tokio_util::codec::LinesCodecError>> + Unpin),
    id: u64,
    deferred: &mut VecDeque<Value>,
) -> Result<Value> {
    timeout(WAIT, async {
        while let Some(line) = lines.next().await {
            let msg: Value = serde_json::from_str(&line?)?;
            if answer_version(w, &msg).await? {
                continue;
            }
            if msg["method"].is_null() && msg["id"].as_u64() == Some(id) {
                return Ok(msg);
            }
            if matches!(
                msg["method"].as_str(),
                Some("mining.set_target" | "mining.set_difficulty" | "mining.notify")
            ) {
                ensure!(
                    deferred.len() < 32,
                    "Too many pool messages before authorization"
                );
                deferred.push_back(msg);
            }
        }
        bail!("Pool disconnected during handshake")
    })
    .await
    .context("Pool handshake timed out")?
}

// Socket reads must keep progressing while the GPU thread waits for a batch.
struct ReaderGuard(tokio::task::JoinHandle<()>);
impl Drop for ReaderGuard {
    fn drop(&mut self) { self.0.abort(); }
}
fn qtmc_batch(batch: usize) -> usize {
    batch.min(1 << 23)
}

async fn session(
    g: &mut Gpu,
    worker: &str,
    stats: &mut Stats,
    stop: &AtomicBool,
    pool: &pool::Pool,
    budget: u64,
) -> Result<()> {
    let start = stats.work;
    let Authorized{mut lines,mut w,mut deferred,sub}=match stats.prepared.take(){
        Some(ready)=>ready,
        None=>authorize(pool,true,worker,stats.donation).await?,
    };
    let (tx, mut inbox) = tokio::sync::mpsc::channel(128);
    let _reader = ReaderGuard(tokio::spawn(async move {
        while let Some(line) = lines.next().await {
            if tx.send((Instant::now(), line)).await.is_err() { break; }
        }
    }));
    let s=&sub["result"];
    let mut ranges=ranges::Ranges::new(&sub)?;
    if ranges.enabled(){stats.event("Nonce prefetch enabled");}
    stats.event(&format!(
        "Authorized / {}",
        clean(s[3].as_str().unwrap_or("qtmc/1"))
    ));
    let mut target = None;
    let mut job = Value::Null;
    let mut pool_paused = false;
    let mut loaded_target = None;

    let mut weight = 0f64;
    let mut pending = HashMap::<u64, (Instant, f64)>::new();
    let mut seq = 2u64;
    let mut last_msg = Instant::now();
    while !stop.load(Ordering::Relaxed) {
        let remaining = budget - (stats.work - start);
        if remaining == 0 && pending.is_empty() {
            break;
        }
        if !pool_paused {
            if let Some(params) = ranges.prepare(remaining, &mut seq)? {
                send(&mut w, seq, "next_range", params).await?;
            }
        }
        let paused = if pool_paused { Some("Waiting for pool work") } else { stats.gpu_pause() };
        let ready = paused.is_none() && remaining > 0 && ranges.offset < RANGE && pending.len() < 64;
        stats.show(
            &g.name,
            pending.len(),
            if let Some(reason) = paused { reason } else if ready {
                "Mining"
            } else if pending.len() >= 64 || remaining == 0 {
                "Waiting for shares"
            } else {
                "Waiting for job"
            },
        );
        ensure!(
            last_msg.elapsed().as_secs() < if ranges.enabled() { 60 } else { 30 }
                && pending.values().all(|(at, _)| at.elapsed().as_secs() < 30),
            "pool timeout"
        );
        let message = if let Some(msg) = deferred.pop_front() {
            Some((Instant::now(), msg))
        } else {
            let line = tokio::select! {
            biased;
            line=inbox.recv()=>Some(line),
            _=std::future::ready(()),if ready=>None,
            _=sleep(Duration::from_millis(100)),if !ready=>continue,
            };
            line.map(|line| -> Result<(Instant,Value)> {
                let (at, raw) = line.context("Pool disconnected")?;
                Ok((at,serde_json::from_str(&raw?)?))
            })
            .transpose()?
        };
        if let Some((received,msg)) = message {
            if answer_version(&mut w, &msg).await? {
                continue;
            }
            last_msg = Instant::now();
            if ranges.receive(&msg)? {
                if !ranges.enabled() {
                    stats.event("Nonce prefetch unavailable");
                }
                continue;
            }
            let a = &msg["params"];
            match msg["method"].as_str() {
                Some("mining.pause") => {
                    if !pool_paused { stats.event("Pool paused, waiting for work"); }
                    pool_paused = true;
                    job = Value::Null;
                }
                Some("mining.set_target") => {
                    let t = word(&a[0])?;
                    ensure!(
                        t[..2] == [0, 0] && t[2] < 16 && t != [0; 32],
                        "invalid share difficulty"
                    );
                    target = Some(t)
                }
                Some("mining.notify") if *a != job || target != loaded_target => {
                    let t = target.context("missing target")?;
                    let p = header(a)?;
                    g.load(gpu::Work::Qtmc(p), t).context(gpu::Failure)?;
                    weight = 2f64.powi(256) / (t.iter().fold(0., |v, b| v * 256. + *b as f64) + 1.);
                    loaded_target = Some(t);
                    pool_paused = false;
                    ranges.reset(&a[0]);
                    job = a.clone();
                    stats.jobs += 1;
                    stats.diff = weight;
                    stats.diff_text = format!("{:.2}G", weight / 1e9);
                    let height = a[2].as_u64().unwrap();
                    if stats.block != height {
                        stats.event(&format!(
                            "NEW JOB    block {height}   diff {:.2}G",
                            weight / 1e9
                        ));
                    }
                    stats.block = height;
                }
                _ => {
                    if let Some((at, value)) = msg["id"].as_u64().and_then(|id| pending.remove(&id))
                    {
                        stats.latency_at(at, received);
                        if stats.donation {
                            stats.event(if msg["result"] == true {
                                "DEV ACCEPT"
                            } else {
                                "DEV REJECT"
                            });
                        } else if msg["result"] == true {
                            stats.good += 1;
                            stats.credited += value;
                            stats.event(&format!("ACCEPT #{}   {} ms", stats.good, stats.ms))
                        } else {
                            stats.stratum_reject(&msg["error"]);
                        }
                    }
                }
            }
        } else {
            let (base, size) = if let Some(shared) = &stats.shared {
                let Some(span) = shared.claim(g.work, ranges.base, RANGE, qtmc_batch(g.batch), remaining)? else {
                    ranges.offset = RANGE;
                    continue;
                };
                span
            } else {
                (ranges.base + ranges.offset, multi::chunk(ranges.offset, RANGE, qtmc_batch(g.batch), remaining))
            };
            let scan_start = Instant::now();
            let hits = g.scan_timed(base, size).context(gpu::Failure)?;
            let busy = scan_start.elapsed();
            ranges.offset = base - ranges.base + size as u64;
            stats.work += size as u64;
            for n in hits {
                if !stats.donation {stats.audit.best=stats.audit.best.max(monitor::difficulty(&g.work.hash(n)));}
                seq += 1;
                let sent = Instant::now();
                send(
                    &mut w,
                    seq,
                    "submit",
                    json!([worker, ranges.submit_id, format!("{:08x}", n as u32)]),
                )
                .await?;
                pending.insert(seq, (sent, weight));
            }
            // Delay the next batch, never the shares just found.
            control::throttle(busy);
            tokio::task::yield_now().await;
        }
    }
    Ok(())
}

/// Stratum V1 session for Yespower coins on CPU threads.
async fn cpu_session(
    m: &cpu::Miner,
    worker: &str,
    stats: &mut Stats,
    stop: &AtomicBool,
    pool: &pool::Pool,
    budget: u64,
    generation: &mut u64,
    profile: Option<cpu::Params>,
) -> Result<()> {
    let start = stats.work;
    m.begin(budget);
    let mut counted = m.hashes.load(Ordering::Acquire);

    // Threads idle until this session publishes work. Clear it again on every exit path.
    struct Idle<'a>(&'a cpu::Miner);
    impl Drop for Idle<'_> {
        fn drop(&mut self) {
            self.0.set(None)
        }
    }
    let _idle = Idle(m);
    let mut monitor=m.monitor();
    while m.shares.try_recv().is_ok() {}
    let Authorized{mut lines,mut w,mut deferred,sub}=match stats.prepared.take(){
        Some(ready)=>ready,
        None=>authorize(pool,false,worker,stats.donation).await?,
    };
    let s=&sub["result"];
    let extranonce1=hex::decode(s[1].as_str().context("missing extranonce1")?)?;
    let size=s[2].as_u64().context("missing extranonce2 size")? as usize;
    stats.event(&format!("Authorized / {}", clean(&pool.label())));
    let mut progress = Instant::now();
    let mut difficulty: Option<f64> = None;
    let mut job: Option<cpu::Job> = None;
    let mut active_diff = None;
    let mut pending = HashMap::<u64, (Instant, f64)>::new();
    let mut seq = 2u64;
    let mut last_msg = Instant::now();
    let mut weight = 0f64;
    let publish = |job: &cpu::Job, d: f64, generation: &mut u64| -> Result<f64> {
        let target = cpu::target(d)?;
        *generation += 1;
        m.set(Some(Arc::new(cpu::Work {
            profile,
            generation: *generation,
            job: job.clone(),
            extranonce1: extranonce1.clone(),
            extranonce2_size: size,
            target,
        })));
        Ok(2f64.powi(256) / (target.iter().rev().fold(0., |v, b| v * 256. + *b as f64) + 1.))
    };
    while !stop.load(Ordering::Relaxed) {
        ensure!(m.healthy(), "CPU worker failed");
        let now = m.hashes.load(Ordering::Acquire);
        if now != counted || monitor::PAUSED.load(Ordering::Relaxed) {
            progress = Instant::now();
        }
        ensure!(
            !stats.donation || progress.elapsed().as_secs() < 30,
            "fee session stalled"
        );
        stats.work += now - counted;
        counted = now;
        let used = stats.work - start;
        while pending.len() < 64 {
            let Ok(share) = m.shares.try_recv() else {
                break;
            };
            if share.generation != *generation {
                continue;
            }
            if !stats.donation {
                let mut digest=share.digest;digest.reverse();
                stats.audit.best=stats.audit.best.max(monitor::difficulty(&digest));
            }
            seq += 1;
            send(
                &mut w,
                seq,
                "submit",
                json!([
                    worker,
                    share.job,
                    share.extranonce2,
                    share.ntime,
                    format!("{:08x}", share.nonce)
                ]),
            )
            .await?;
            pending.insert(seq, (Instant::now(), weight));
        }
        if used >= budget && pending.is_empty() {
            break;
        }
        let mining = job.is_some() && difficulty.is_some() && used < budget;
        if mining && !stats.donation {
            if let Some(message) = monitor.tick(Instant::now(), now) {
                stats.event(&message);
            }
        }
        stats.show(
            &format!("{} CPU threads", m.threads()),
            pending.len(),
            if mining {
                "Mining"
            } else if used >= budget {
                "Waiting for shares"
            } else {
                "Waiting for job"
            },
        );
        ensure!(
            last_msg.elapsed().as_secs() < 120
                && pending.values().all(|(at, _)| at.elapsed().as_secs() < 30),
            "pool timeout"
        );
        let message = if let Some(msg) = deferred.pop_front() {
            Some(msg)
        } else {
            tokio::select! {
                line = lines.next() => Some(serde_json::from_str::<Value>(&line.context("Pool disconnected")??)?),
                _ = sleep(Duration::from_millis(100)) => None,
            }
        };
        let Some(msg) = message else { continue };
        if answer_version(&mut w, &msg).await? {
            continue;
        }
        last_msg = Instant::now();
        let a = &msg["params"];
        match msg["method"].as_str() {
            Some("mining.set_difficulty") if used < budget => {
                let d = a[0].as_f64().context("difficulty")?;
                cpu::target(d)?;
                // Stratum V1 applies a retarget to the next notification.
                // Some servers send the first job before the first difficulty.
                if difficulty.replace(d).is_none() {
                    stats.diff_text = format!("{d:.4}");
                    if let Some(j) = &job {
                        active_diff = Some(d);
                        weight = publish(j, d, generation)?;
                    }
                }
            }
            Some("mining.notify") if used < budget => {
                let j = cpu::Job::parse(a)?;
                if job.as_ref() == Some(&j) && active_diff == difficulty {
                    continue;
                }
                active_diff = difficulty;
                if let Some(d) = difficulty {
                    stats.diff_text = format!("{d:.4}");
                }
                let height = j.height.unwrap_or(0);
                if stats.block != height || job.is_none() {
                    stats.event(&format!(
                        "NEW JOB    block {height}   diff {}",
                        stats.diff_text
                    ));
                }
                stats.block = height;
                stats.jobs += 1;
                if let Some(d) = difficulty {
                    weight = publish(&j, d, generation)?;
                }
                job = Some(j);
            }
            _ => {
                if let Some((at, value)) = msg["id"].as_u64().and_then(|id| pending.remove(&id)) {
                    stats.latency(at);
                    if stats.donation {
                        stats.event(if msg["result"] == true {
                            "DEV ACCEPT"
                        } else {
                            "DEV REJECT"
                        });
                    } else if msg["result"] == true {
                        stats.good += 1;
                        stats.credited += value;
                        stats.event(&format!("ACCEPT #{}   {} ms", stats.good, stats.ms))
                    } else {
                        stats.stratum_reject(&msg["error"]);
                    }
                }
            }
        }
    }
    Ok(())
}

enum Engine {
    Gpu(Box<Gpu>),
    Cpu(cpu::Miner, u64),
}

fn coin_by_name(name: &str) -> Option<pool::Coin> {
    pool::COINS
        .iter()
        .find(|c| c.symbol.eq_ignore_ascii_case(name))
        .map(|c| **c)
}

mod imn;
mod power;
mod efficiency;
#[tokio::main(worker_threads = 2)]
async fn main() -> Result<()> {
    let mut selection: Option<String> = None;
    let mut endpoint = None;
    let mut backups = Vec::new();
    let mut retries = 1u32;
    let mut pause = 5u64;
    let Some(raw)=control::prepare()? else{return Ok(())};
    if let Some(i)=raw.windows(2).position(|a|matches!(a[0].as_str(),"--coin"|"-a"|"--algo") && a[1].eq_ignore_ascii_case("imn")){
        let mut cli=raw;
        cli.drain(i..i+2);
        cli.insert(0,"noncefoundryminer --coin imn".into());
        return imn::launch(cli);
    }
    if let Some(i)=raw.windows(2).position(|a|matches!(a[0].as_str(),"--coin"|"-a"|"--algo") && a[1].eq_ignore_ascii_case("atho")){
        let mut cli=raw;
        cli.drain(i..i+2);
        cli.insert(0,"noncefoundryminer --coin atho".into());
        return atho::launch(cli);
    }
    if raw.windows(2).any(|a| matches!(a[0].as_str(),"--coin"|"-a"|"--algo") && a[1].eq_ignore_ascii_case("vnm")) {
        return vnm::run(&raw);
    }
    let mut args=raw.into_iter();
    let mut intensity=None;
    let (mut high,mut low)=("85".to_string(),"75".to_string());
    let mut addr = String::new();
    let mut worker = None;
    let mut device_spec = None;
    let idx = 0usize;
    let mut threads = None;
    let (mut n, mut r, mut key) = (None, None, None::<String>);
    let mut test = false;
    let mut list = false;
    #[cfg(windows)]
    let mut huge = false;
    #[cfg(windows)]
    let mut affinity = None;
    let mut tune = true;
    let mut refresh = false;
    let mut portable = false;
    let mut preview = false;
    let mut bench = 0u64;
    let mut seconds = 0;
    let mut print_time = 10u64;
    while let Some(a) = args.next() {
        match a.as_str() {
            "--list-coins" => {
                let mut coins: Vec<_> = pool::COINS.iter().map(|coin| {
                    let mut row=json!({"symbol":coin.symbol,"pool":coin.default_pool,"cpu":coin.cpu()});
                    if coin.algo==pool::Algo::Atho {
                        row["modes"]=json!(["PPLNS","SOLO"]);
                        row["protocol"]=json!("atho-nf/1");
                    }
                    row
                }).collect();
                coins.push(json!({"symbol":"imn","cpu":false,"pool":"noncefoundry.online:19461","solo_pool":"noncefoundry.online:19462","protocol":"stratum+tcp","modes":["PPLNS","SOLO"],"requires_pool":true}));
                println!("{}", json!({"version": env!("CARGO_PKG_VERSION"), "coins": coins}));
                return Ok(());
            }
            "--version" | "-V" => {
                println!(
                    "NonceFoundry Miner v{} | qtmc, eproof, atho, vnm, imn (GPU), varv, bi3, yespower (CPU) | dev fee {}",
                    env!("CARGO_PKG_VERSION"),
                    pool::FEE_POLICY
                );
                return Ok(());
            }
            "--coin" | "--algo" | "-a" => {
                let name = args
                    .next()
                    .context("missing coin or algorithm")?
                    .to_ascii_lowercase();
                ensure!(
                    a != "--coin" || coin_by_name(&name).is_some(),
                    "Unknown coin. Choose QTMC, ATHO, VNM, EPROOF, VARV or BI3"
                );
                ensure!(
                    selection.as_ref().is_none_or(|old| old == &name),
                    "Conflicting coin or algorithm"
                );
                selection = Some(name);
            }
            "--pool" | "--url" | "-o" => endpoint = Some(args.next().context("pool")?),
            "--backup-pool" => backups.push(args.next().context("missing backup pool")?),
            "--retries" => {
                retries = args.next().context("missing retries")?.parse()?;
                ensure!(retries <= 100, "Retries must be 0 to 100");
            }
            "--retry-pause" => {
                pause = args.next().context("missing retry pause")?.parse()?;
                ensure!((1..=600).contains(&pause), "Retry pause must be 1 to 600 seconds");
            }
            "--address" => addr = args.next().context("address")?,
            "--worker" => worker = Some(args.next().context("worker")?),
            "--device" | "--devices" => {
                ensure!(device_spec.is_none(), "Specify GPU selection only once");
                device_spec = Some(args.next().context("Expected all or a GPU list")?);
            }
            "--threads" | "-t" => threads = Some(args.next().context("threads")?.parse()?),
            "--param-n" | "-N" => n = Some(args.next().context("N")?.parse()?),
            "--param-r" | "-R" => r = Some(args.next().context("r")?.parse()?),
            "--param-key" | "-K" => key = Some(args.next().context("key")?),
            "--temp-stop"=>high=args.next().context("stop temperature")?,
            "--temp-resume"=>low=args.next().context("resume temperature")?,
            "--failback"=>{let n=args.next().context("seconds")?.parse::<u64>()?;ensure!(n==0 || n>=5,"Minimum failback interval 5 seconds");monitor::FAILBACK.store(n,Ordering::Relaxed);},
            "--intensity" => intensity=Some(args.next().context("intensity percent")?),
            "--bench" => {bench=args.next().context("duration")?.parse()?; ensure!(bench>0,"Invalid duration");},
            "--print-time" => {
                print_time = args.next().context("Print interval in seconds")?.parse()?;
                ensure!(
                    (1..=3600).contains(&print_time),
                    "Print interval must be 1 to 3600 seconds"
                );
            }
            "--seconds" => seconds = args.next().context("duration")?.parse()?,
            #[cfg(windows)]
            "--huge-pages" => huge = true,
            #[cfg(windows)]
            "--cpu-affinity" => affinity = Some(args.next().context("missing affinity")?),
            "--no-tune" => tune = false,
            "--retune" => refresh = true,
            "--portable" => portable = true,
            "--test" => test = true,
            "--list" => list = true,
            "--preview" => preview = true,
            "--help" | "-h" => {
                println!("NonceFoundry Miner\n\
                    noncefoundryminer (--coin COIN | -a ALGO) --address ADDRESS [--worker NAME] [-o HOST:PORT] [options]\n\n\
                    Algorithms\n  qtmc      QTMC on AMD / NVIDIA GPU (CUDA / OpenCL), qtmc/1, TLS by default\n  \
                    imn       IMN Hallmark OpenCL, --coin IMN --help\n  eproof    EPROOF on AMD / NVIDIA GPU (OpenCL), HTTP pool protocol, no dev fee\n  \
                    varv      VARV Yespower on CPU, Stratum V1\n  bi3       BI3 Yespower on CPU, Stratum V1\n  \
                    yespower  Custom Yespower 1.0 (external pools: 1% via VARV 2048/8 or BI3 2048/32, otherwise 0%): --param-n N --param-r R [--param-key KEY] -o HOST:PORT\n\n\
                    ATHO --coin ATHO --pool tls://noncefoundry.online:19511 --address ADDRESS --mode PPLNS|SOLO --device 0 [--until-block]\n\
                    GPU  --devices all|0,2 (default all) --device INDEX --list --no-tune --portable\n\
                    CPU  Auto-tune VARV/BI3 at startup and during mining. Override with --threads N, --no-tune or --retune\n\
                    Windows CPU  --huge-pages --cpu-affinity physical|performance|0xMASK\n\
                    Console  --interactive --log-file PATH --log-mb 5 --pool-stats\n  \
                    GPU  --intensity auto --temp-stop 85 --temp-resume 75 --failback 120\n  \
                    Rig  --config FILE | --api-port PORT --watchdog SECONDS --intensity 100,80\n  \
                    Check  --check-config [FILE] --diagnostics\n  \
                    Offline  --bench-all SECONDS [--no-tune]\n  \
                    All  --list-coins --test --bench SECONDS --print-time SECONDS --seconds LIMIT --preview\n\
                    Pool recovery  --backup-pool HOST:PORT (repeatable) --retries N (1) --retry-pause SECONDS (5)\n\
                    Pools: stratum+ssl:// or stratum+tcp://. ATHO requires tls://host:port. Bare host:port uses TLS for QTMC and TCP for other coins.\n\
                    Dev fee {}", pool::FEE_POLICY);
                println!("ATHO GPU | --coin atho --mode PPLNS|SOLO --backend auto|opencl|cuda --devices all|0,2");
                println!("VNM Groestl GPU | --coin vnm --backend opencl|cuda --devices all --pool HOST:PORT");
                return Ok(());
            }
            _ => bail!("Unknown option {a}"),
        }
    }
    ensure!(!refresh || (tune && threads.is_none() && !list && !test && !preview && !portable && selection.as_deref()!=Some("yespower")), "--retune requires automatic mining or benchmark mode");
    let algo = selection.as_deref().unwrap_or("qtmc");
    let coin = if algo == "yespower" {
        let key: &'static str = Box::leak(key.unwrap_or_default().into_boxed_str());
        let params = cpu::Params {
            n: n.context("yespower needs --param-n")?,
            r: r.context("yespower needs --param-r")?,
            key,
        };
        params.validate()?;
        ensure!(endpoint.is_some(), "yespower needs a pool: -o HOST:PORT");
        pool::custom_yespower(params)
    } else {
        ensure!(
            n.is_none() && r.is_none() && key.is_none(),
            "--param-* options apply to -a yespower only"
        );
        coin_by_name(algo).context("Supported algorithms: qtmc, eproof, atho, vnm, varv, bi3, yespower")?
    };
    ensure!(
        threads.is_none() || coin.cpu(),
        "--threads requires a CPU algorithm"
    );
    #[cfg(windows)]
    let fixed_mask = {
        ensure!(coin.cpu() || (!huge && affinity.is_none()), "CPU memory and affinity require CPU mining");
        if huge { cpu::large_pages(true); }
        if let Some(value) = affinity {
            ensure!(!refresh, "Manual affinity conflicts with --retune");
            let mask = match value.as_str() {
                "physical" => cpu::physical_cores(true),
                "performance" => {
                    let fast = cpu::physical_cores(false);
                    if fast == 0 { cpu::physical_cores(true) } else { fast }
                }
                _ => usize::from_str_radix(value.trim_start_matches("0x"),16)?,
            };
            let count = mask.count_ones() as usize;
            let mut allowed = 0;
            let mut system = 0;
            use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessAffinityMask, GetActiveProcessorGroupCount};
            // SAFETY: both masks are writable, and the handle is for this process.
            ensure!(unsafe { GetActiveProcessorGroupCount() == 1 && GetProcessAffinityMask(GetCurrentProcess(), &mut allowed, &mut system) != 0 }
                && mask & !allowed == 0, "Affinity outside allowed CPU set");
            ensure!(mask != 0 && threads.is_none_or(|n| n <= count), "Invalid affinity or too many threads");
            threads = Some(threads.unwrap_or(count));
            println!("[cpu] Affinity {mask:#x}");
            mask
        } else { 0 }
    };
    #[cfg(not(windows))]
    let fixed_mask = 0;
    let worker = worker.unwrap_or_else(|| if coin.cpu() { "cpu" } else { "gpu" }.to_owned());
    let pool =
        pool::Pool::parse_with(endpoint.as_deref().unwrap_or(coin.default_pool), coin.tls())?;
    let mut pools = vec![pool];
    for url in backups {
        let next = pool::Pool::parse_with(&url, coin.tls())?;
        ensure!(!pools.iter().any(|p| p.same_endpoint(&next)), "Duplicate pool");
        pools.push(next);
    }
    let pool = &pools[0];
    if preview && !coin.cpu() && device_spec.is_some() {
        rig::preview(coin.name);
        return Ok(());
    }
    if preview {
        let mut stats = Stats::new("Preview", "rig01", 0, pool, &coin, &addr);
        stats.start = Instant::now() - Duration::from_secs(60);
        stats.good = 5;
        stats.ms = 20;
        stats.jobs = 30;
        stats.block = 12345;
        let rate = if coin.cpu() { 4_200. } else { 210e6 };
        stats.work = (rate * 60.) as u64;
        stats.credited = rate * 61.;
        stats.diff_text = if coin.cpu() {
            "0.0625".into()
        } else {
            "2.15G".into()
        };
        let scale = stats.unit.0;
        stats.chart = VecDeque::from(
            [0.6, 0.75, 0.95, 1.0, 0.97, 0.9, 1.0, 1.01, 1.0].map(|x| x * rate / scale),
        );
        stats.ansi = true;
        stats.event("PREVIEW    Example data / offline");
        let r = rate / stats.unit.0;
        println!(
            "{}",
            dashboard::frame(
                &stats,
                if coin.cpu() {
                    "Example CPU"
                } else {
                    "Example GPU"
                },
                0,
                "Preview",
                [r, r, r],
                90,
                24
            )
        );
        return Ok(());
    }
    ensure!(!coin.cpu() || device_spec.is_none(), "GPU selection requires a GPU coin");
    ensure!(!coin.cpu() || intensity.is_none(),"Intensity requires a GPU");
    let built = match coin.algo {
        pool::Algo::Atho=>anyhow::bail!("Use --coin atho"),
        pool::Algo::Groestl=>anyhow::bail!("Use --coin vnm"),
        pool::Algo::Qtmc | pool::Algo::Eproof => {
            let devices =
                gpu::devices().context("Check your OpenCL loader and AMD or NVIDIA driver")?;
            for (i, d) in devices.iter().enumerate() {
                println!("[{i}] {}", d.name().unwrap_or_else(|_|"Unknown GPU".into()))
            }
            if list {
                return Ok(());
            }
            let ids = multi::select(device_spec.as_deref().unwrap_or("all"), devices.len())?;
            if !test && bench == 0 {
                check_login(&coin, &mut addr, &worker)?;
            }
            let auto=intensity.as_deref()==Some("auto");
            let limits=ids.iter().copied().zip(monitor::limits(&high,&low,ids.len())?).collect::<HashMap<_,_>>();
            let levels=control::intensity(if auto{"90"}else{intensity.as_deref().unwrap_or("100")},ids.len())?;
            let duties=ids.iter().copied().zip(levels).collect::<HashMap<_,_>>();
            let multi_gpu = ids.len() > 1;
            let mut cards = Vec::new();
            let requested = ids.len();
            let mut errors = Vec::new();
            let mut pending = tokio::task::JoinSet::new();
            for id in ids {
                let device = devices[id];
                pending.spawn_blocking(move || {
                    let result = gpu::initialize(id, &device, coin.algo == pool::Algo::Eproof, portable, tune, refresh);
                    (id,result)
                });
            }
            while let Some(joined) = pending.join_next().await {
                match joined {
                    Ok((id,Ok((gpu,bus)))) => cards.push((id,gpu,bus)),
                    Ok((id,Err(e))) => errors.push(format!("GPU {id}: {e:#}")),
                    Err(e) => errors.push(format!("GPU setup: {e}")),
                }
            }
            for error in &errors {eprintln!("Skipped {error}");}
            ensure!(!cards.is_empty(), "No working GPU out of {requested}");
            cards.sort_by_key(|card|card.0);
            if test {
                ensure!(errors.is_empty(), "Some requested GPUs failed verification");
                return Ok(());
            }
            {
                let stop = stop_signal()?;
                let board = rig::Board::new(
                    cards.iter().map(|(id,g,bus)| (*id,g.name.clone(),*bus,devices[*id].vendor_id().ok()==Some(0x10de))).collect(),
                    format!("{} / {}",coin.name,if bench>0 {"Benchmark".into()}else{format!("{} / Fee {}", pool.label(), if pool.fee_recipient(&coin,&addr).is_some() {"1%"} else {"0%"})}),
                    colors(),print_time,
                );
                board.thresholds(&limits);
                board.monitor();
                let shared = Arc::new(multi::Allocator::with_board(board.clone()));
                let mut tasks = tokio::task::JoinSet::new();
                for (id, mut g, bus) in cards {
                    let worker = if multi_gpu { multi::worker(&worker,id)? } else {worker.clone()};
                    let (pools, addr, stop, shared) = (pools.clone(), addr.clone(), stop.clone(), shared.clone());
                    let worker_board = board.clone();
                    let duty=duties[&id];
                    let high=limits[&id].0;
                    let path=if auto{gpu::profile_path(&devices[id],coin.algo==pool::Algo::Eproof).map(|p|p.with_extension(format!("{}-{}-{}.intensity",high,limits[&id].1,portable)))}else{None};
                    let handle = tokio::runtime::Handle::current();
                    tasks.spawn_blocking(move || -> Result<f64> {
                        control::set_intensity(duty);
                        control::automatic(auto,high);
                        control::profile(path,refresh);
                        control::report(json!({"idx":id,"kind":"GPU","coin":coin.name,"state":"Starting","hps":0}));
                        println!("[GPU {id}] Intensity {}%",control::duty());
                        if bench > 0 {
                            let start = Instant::now();
                            let mut n = 0u64;
                            let mut sample = (start,0u64);
                            while start.elapsed().as_secs() < bench && !stop.load(Ordering::Relaxed) {
                                if let Some(reason) = worker_board.pause(id) {
                                    worker_board.update(id,0.,0,0,reason);
                                    std::thread::sleep(Duration::from_millis(250));
                                    continue;
                                }
                                let busy=Instant::now();
                                g.scan(((id as u64) << 32) | (n & 0xffffffff), g.batch, false)?;
                                control::throttle(busy.elapsed());
                                n += g.batch as u64;
                                if sample.0.elapsed().as_secs() >= 1 {
                                    let rate = (n-sample.1) as f64 / sample.0.elapsed().as_secs_f64() / 1e6;
                                    control::adjust(worker_board.sensors(id).0,rate);
                                    worker_board.update(id,rate,0,0,"Bench");
                                    sample = (Instant::now(), n);
                                }
                            }
                            let rate = n as f64 / start.elapsed().as_secs_f64().max(1e-6) / 1e6;
                            worker_board.update(id,rate,0,0,"Bench");
                            return Ok(rate);
                        }
                        handle.block_on(run_engine(Engine::Gpu(Box::new(g)), bus, stop, Some(shared),
                            coin, worker, id, pools, addr, print_time, seconds, retries, pause))?;
                        Ok(0.)
                    });
                }
                let mut total = 0.;
                let mut failure = None;
                let mut refresh = tokio::time::interval(Duration::from_millis(250));
                while !tasks.is_empty() {
                    let joined = tokio::select! {
                        _ = refresh.tick() => {board.tick(false); continue;},
                        Some(result) = tasks.join_next() => result,
                    };
                    match joined.map_err(anyhow::Error::from).and_then(|v| v) {
                        Ok(rate) => total += rate,
                        Err(err) => {
                            eprintln!("GPU worker failed: {err:#}");
                            failure.get_or_insert(err);
                        }
                    }
                }
                board.tick(true);
                if let Some(err) = failure { return Err(err); }
                if bench > 0 { println!("Total benchmark {total:.3} MH/s"); }
                return Ok(());
            }
        }
        pool::Algo::Yespower(params) => {
            if !list && !test && bench == 0 {
                check_login(&coin, &mut addr, &worker)?;
            }
            cpu::select_kernel(portable);
            let live_tune = tune && threads.is_none() && coin.symbol != "yespower" && bench == 0;
            let (threads, mask) = match threads {
                Some(n) => {
                    ensure!((1..=256).contains(&n), "Threads must be 1 to 256");
                    (n, fixed_mask)
                }
                None if tune && !list && !test && coin.symbol != "yespower" => {
                    cpu::tune_threads(params, refresh)?
                }
                None => (cpu::auto_threads(&params), 0),
            };
            println!(
                "[cpu] {} logical CPUs - {} threads - Yespower 1.0 {}",
                cpu::default_threads(),
                threads,
                params.label()
            );
            if list {
                return Ok(());
            }
            let mut h = cpu::Hasher::new()?;
            let header: [u8; 80] = std::array::from_fn(|i| i as u8);
            let digest = hex::encode(h.hash(&params, &header)?);
            let expected = match coin.symbol {
                "varv" => Some("757a410daff6f040692bdb64ff06bf6f00b95de24b9616f66e70ef6c7087e1e3"),
                "bi3" => Some("0a4d406fce572a075a0425fab49e993b3bcdcf2bf68af6a7c93986ab192b4a31"),
                _ => None,
            };
            ensure!(
                expected.is_none_or(|e| e == digest),
                "Yespower self-test failed"
            );
            println!(
                "Self-test {} {}",
                coin.name,
                if expected.is_some() {
                    "OK"
                } else {
                    "hash computed"
                }
            );
            #[cfg(windows)]
            if huge {
                println!("[cpu] Large page self-test: {}", if cpu::large_pages(false) > 0 { "active" } else { "fallback" });
            }
            if test {
                return Ok(());
            }
            drop(h);
            let miner = if live_tune {
                cpu::Miner::adaptive(params, threads, mask)?
            } else {
                cpu::Miner::start_on(params, threads, mask)?
            };
            if bench > 0 {
                miner.set(Some(cpu::benchmark_work()?));
                let start = Instant::now();
                let stop=stop_signal()?;
                let mut sample=(start,0);
                for _ in 0..bench {
                    sleep(Duration::from_secs(1)).await;
                    let n=miner.hashes.load(Ordering::Acquire);
                    let hps=(n-sample.1) as f64/sample.0.elapsed().as_secs_f64();
                    sample=(Instant::now(),n);
                    let paused=monitor::PAUSED.load(Ordering::Relaxed);
                    control::report(json!({"idx":0,"kind":"CPU","coin":coin.name,"state":if paused{"Paused"}else{"Bench"},"hps":if paused{0.}else{hps}}));
                    if stop.load(Ordering::Acquire){break}
                }
                ensure!(miner.healthy(), "CPU worker stopped");
                #[cfg(windows)]
                if huge { println!("[cpu] Large pages: {}/{threads}",cpu::large_pages(false)); }
                let n = miner.hashes.load(Ordering::Acquire);
                println!(
                    "Benchmark {:.2} kH/s ({threads} threads)",
                    n as f64 / start.elapsed().as_secs_f64() / 1e3
                );
                return Ok(());
            }
            (Engine::Cpu(miner, 0), None)
        }
    };
    let (engine, bus) = built;
    run_engine(engine, bus, stop_signal()?, None, coin, worker, idx, pools, addr,
               print_time, seconds, retries, pause).await
}

fn stop_signal() -> Result<Arc<AtomicBool>> {
    let stop = Arc::new(AtomicBool::new(false));
    let flag = stop.clone();
    ctrlc::set_handler(move || flag.store(true, Ordering::Relaxed))?;
    Ok(stop)
}

type Socket=Box<dyn pool::Transport>;
struct Authorized {
    lines: FramedRead<tokio::io::ReadHalf<Socket>,LinesCodec>,
    w: tokio::io::WriteHalf<Socket>,
    deferred: VecDeque<Value>,
    sub: Value,
}
async fn authorize(pool:&pool::Pool,qtmc:bool,worker:&str,fee:bool)->Result<Authorized>{
    let (r,mut w)=tokio::io::split(pool.connect().await?);
    let mut lines=FramedRead::new(r,LinesCodec::new_with_max_length(if qtmc{16384}else{65536}));
    if qtmc {subscribe(&mut w).await?;}else{write_message(&mut w,json!({"id":1,"method":"mining.subscribe","params":[AGENT]})).await?;}
    let mut deferred=VecDeque::new();
    let sub=handshake_reply(&mut w,&mut lines,1,&mut deferred).await?;
    let s=&sub["result"];
    ensure!(sub["error"].is_null(),"Subscription rejected");
    if qtmc {
        ensure!(s[0]=="qtmc/1" && s[2]==4,"invalid subscription");
        ranges::Ranges::new(&sub)?;
        ensure!(!fee || s[3]=="PPLNS","Developer endpoint did not confirm PPLNS");
    }else{
        ensure!(s[1].as_str().is_some_and(|v|v.len()<=32 && hex::decode(v).is_ok()) && s[2].as_u64().is_some_and(|n|(1..=8).contains(&n)),"invalid subscription");
    }
    send(&mut w,2,"authorize",json!([worker,"x"])).await?;
    let auth=handshake_reply(&mut w,&mut lines,2,&mut deferred).await?;
    ensure!(auth["result"]==true && auth["error"].is_null(),"authorization failed: {}",clean(&auth["error"].to_string()));
    Ok(Authorized{lines,w,deferred,sub})
}

async fn run_engine(
    mut engine: Engine, bus: Option<u32>, stop: Arc<AtomicBool>,
    shared: Option<Arc<multi::Allocator>>, coin: pool::Coin, worker: String,
    idx: usize, pools: Vec<pool::Pool>, addr: String, print_time: u64,
    seconds: u64, retries: u32, pause: u64,
) -> Result<()> {
    let pool = &pools[0];
    let fee_coin = pool::fee_coin(&coin);
    let fee_pool = if fee_coin.default_pool.is_empty() {
        ensure!(fee_coin.developer_address.is_none(), "Missing fee endpoint");
        pool.clone()
    } else {
        pool::Pool::parse_with(fee_coin.default_pool, fee_coin.tls())?
    };
    let mut cycle = pool::Cycle::new(coin.unit);
    let device_name = match &engine {
        Engine::Gpu(g) => g.name.clone(),
        Engine::Cpu(m, _) => format!("{} CPU threads", m.threads()),
    };
    let mut stats = Stats::new(if shared.is_some() {""} else {&device_name}, &worker, idx, pool, &coin, &addr);
    if shared.is_some() {
        stats.ansi = false;
        stats.shared = shared;
        stats.event(&format!("{device_name} | Worker {worker}"));
    }
    control::report(json!({"idx":idx,"kind":stats.kind,"coin":coin.name,"state":"Connecting","hps":0}));
    let mut route = pool::Route::default();
    if stats.shared.as_ref().and_then(|a| a.board.as_ref()).is_none() || !colors() {
        println!(
            "{} | Pool {} | Dev fee {}",
            coin.name,
            stats.endpoint,
            stats.fee_label()
        );
        for backup in pools.iter().skip(1) {
            let fee = if backup.fee_recipient(&coin, &addr).is_some() { "1%" } else { "0%" };
            println!("Backup {} | Dev fee {fee}", backup.label());
        }
        if pools.iter().any(|p| p.fee_recipient(&coin, &addr).is_some()) {
            println!("Developer work: {} on {} (PPLNS)", fee_coin.name, fee_pool.label());
        }
    } else {
        stats.event(&format!("{} | Dev fee {}",stats.endpoint,stats.fee_label()));
    }
    stats.bus = bus;
    stats.print_every = Duration::from_secs(print_time);
    if stats.ansi {
        print!("\x1b[2J\x1b[H");
    }
    let user = format!("{addr}.{worker}");
    if seconds > 0 {
        let flag = stop.clone();
        tokio::spawn(async move {
            sleep(Duration::from_secs(seconds)).await;
            flag.store(true, Ordering::Relaxed);
        });
    }
    let mut resets = 0;
    stats.account.address=addr.clone();
    let mut reconnect=monitor::RECONNECT.load(Ordering::Relaxed);
    let mut last_probe=Instant::now();
    while !stop.load(Ordering::Relaxed) {
        let before = stats.work;
        stats.donation = cycle.donation;
        let pool = &pools[route.index];
        stats.fee_recipient = pool.fee_recipient(&coin, &addr);
        let enabled=pool.own() && coin.symbol!="yespower" && std::env::var("NFM_POOL_STATS").as_deref()==Ok("1");
        stats.account.select(enabled,match pool.port {3444|19422|19432|19442=>"solo",3443|19421|19431|19441=>"pplns",_=>"all"});
        stats.audit.paying=stats.fee_recipient.is_some();
        stats.audit.current_fee=cycle.donation;
        let dev = stats.fee_recipient.map(|address| if stats.shared.as_ref().and_then(|a|a.board.as_ref()).is_some_and(|b|b.multiple()) {
            format!("{address}.dev_{idx}")
        } else { format!("{address}.dev") });
        let endpoint = cycle.endpoint(pool, &fee_pool);
        let started = Instant::now();
        let jobs = stats.jobs;
        stats.endpoint = endpoint.label();
        let (account, budget) = if let Some(dev) = &dev {
            (
                if cycle.donation { dev } else { &user },
                cycle.limit() - cycle.done,
            )
        } else {
            (&user, u64::MAX)
        };
        stats.event(if cycle.donation {
            "Dev fee 1% / NonceFoundry PPLNS / connecting"
        } else {
            "User / connecting"
        });
        let cpu_start = match &engine {
            Engine::Cpu(m, _) => Some(m.hashes.load(Ordering::Acquire)),
            _ => None,
        };
        let run = async {
            match &mut engine {
                Engine::Gpu(g) if coin.algo == pool::Algo::Eproof => {
                    eproof::session(g, account, &mut stats, &stop, endpoint, budget).await
                }
                Engine::Gpu(g) => session(g, account, &mut stats, &stop, endpoint, budget).await,
                Engine::Cpu(m, generation) => {
                    let profile = match (cycle.donation, fee_coin.algo) {
                        (true, pool::Algo::Yespower(p)) => Some(p),
                        _ => None,
                    };
                    cpu_session(m, account, &mut stats, &stop, endpoint, budget, generation, profile).await
                }
            }
        };
        let mut switch=false;
        let mut prepared=None;
        let result = {
            let session=async {
                if cycle.donation && cpu_start.is_none() {
                    timeout(Duration::from_secs(180), run).await.unwrap_or_else(|_| Err(anyhow::anyhow!("fee timeout")))
                } else {run.await}
            };
            tokio::pin!(session);
            let back=monitor::FAILBACK.load(Ordering::Relaxed);
            let probe=async {
                loop{
                    sleep(Duration::from_millis(300)).await;
                    let req=monitor::RECONNECT.load(Ordering::Relaxed);
                    if req!=reconnect {reconnect=req;break;}
                    if route.index!=0 && back>0 && last_probe.elapsed().as_secs()>=back {
                        last_probe=Instant::now();
                        if coin.algo==pool::Algo::Eproof {
                            if eproof::available(&pools[0],&user).await {break;}
                        }else if let Ok(Ok(ready))=timeout(WAIT,authorize(&pools[0],coin.algo==pool::Algo::Qtmc,&user,false)).await {
                            prepared=Some(ready);
                            break;
                        }
                    }
                }
            };
            tokio::select!{
                res=&mut session=>res,
                _=probe,if !cycle.donation=>{switch=true;Ok(())}
            }
        };
        // Idle has joined any in-flight hash before this final snapshot.
        if let (Engine::Cpu(m, _), Some(start)) = (&engine, cpu_start) {
            stats.work = before + (m.hashes.load(Ordering::Acquire) - start);
            ensure!(m.healthy(), "CPU worker stopped");
        }
        stats.audit.add(stats.work);
        if dev.is_some() {
            cycle.advance(stats.work - before, result.is_err());
        }
        if switch && !cycle.donation {
            stats.prepared=prepared;
            route=pool::Route::default();
            last_probe=Instant::now();
            stats.event("Reconnecting to primary");
            continue;
        }
        if result.is_ok() && !stats.donation {
            route.reset();
        }
        if let Err(e) = result {
            if e.is::<gpu::Failure>() {
                if started.elapsed().as_secs() >= 60 && stats.work > before { resets = 0; }
                resets += 1;
                stats.event(&format!("GPU error: {e:#}"));
                if let Engine::Gpu(card) = &mut engine {
                    if resets <= 2 {
                        stats.show(&device_name,0,"Recovering");
                        sleep(Duration::from_secs(2)).await;
                        if let Ok(replacement) = gpu::recover(idx,bus,coin.algo==pool::Algo::Eproof) {
                            **card = replacement;
                            stats.event("Recovered with portable OpenCL");
                            continue;
                        }
                    }
                }
                if let Some(b)=stats.shared.as_ref().and_then(|a|a.board.as_ref()){
                    b.update(idx,0.,stats.good,stats.bad,"Failed");
                }
                return Err(e.context(format!("GPU {idx} recovery failed")));
            }
            if stats.donation {
                stats.event("Fee unavailable / returning to user");
                continue;
            }
            // Complete any earned fee interval on the original route first.
            if cycle.donation {
                continue;
            }
            let stable = stats.jobs > jobs && started.elapsed().as_secs() >= 60;
            if route.index==0{last_probe=Instant::now();}
            route.failure(pools.len(), retries, stable);
            stats.event(&format!("{e} / retry in {pause}s on {}", pools[route.index].label()));
            for _ in 0..pause * 10 {
                if stop.load(Ordering::Relaxed) {
                    break;
                }
                stats.show(&device_name, 0, "Reconnecting");
                sleep(Duration::from_millis(100)).await;
            }
        }
    }
    if let Some(board) = stats.shared.as_ref().and_then(|a| a.board.as_ref()) {
        board.update(idx,0.,stats.good,stats.bad,"Stopped");
    } else {
        println!("[{worker}] Stopped. Accepted {}  Rejected {}  Stale {}", stats.good, stats.bad, stats.stale);
    }
    Ok(())
}

fn check_login(coin: &pool::Coin, addr: &mut String, worker: &str) -> Result<()> {
    if addr.is_empty() {
        ensure!(std::env::var_os("NFM_CHILD").is_none(),"Supervised mining requires a public address");
        print!("Public {} payout address > ", coin.name);
        io::stdout().flush()?;
        io::stdin().read_line(addr)?;
        *addr = addr.trim().to_owned();
    }
    ensure!(coin.valid_address(addr), "Invalid {} address", coin.name);
    ensure!(
        (1..=32).contains(&worker.len())
            && worker
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'),
        "Invalid worker"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn qtmc_reply_time_excludes_consumer_delay() {
        let pool = pool::Pool::parse(pool::QTMC.default_pool).unwrap();
        let mut stats = Stats::new("GPU", "local", 0, &pool, &pool::QTMC, "test");
        let sent = Instant::now() - Duration::from_secs(2);
        stats.latency_at(sent, sent + Duration::from_millis(297));
        assert_eq!((stats.ms, stats.total_ms), (297, 297));
        stats.donation = true;
        stats.latency_at(sent, Instant::now());
        assert_eq!(stats.total_ms, 297);
    }

    #[test]
    fn qtmc_short_batches_preserve_range_and_budget() {
        for original in [1 << 20, 1 << 23, 1 << 25] {
            let batch = qtmc_batch(original);
            assert!(batch <= original && batch <= 1 << 23);
            let mut cursor = 0;
            while cursor < RANGE {
                let size = multi::chunk(cursor, RANGE, batch, RANGE - cursor);
                assert!(size.is_power_of_two() && size <= batch);
                cursor += size as u64;
            }
            assert_eq!(cursor, RANGE);
            assert_eq!(multi::chunk(0, RANGE, batch, 17), 16);
            assert_eq!(multi::chunk(RANGE - 8, RANGE, batch, 17), 8);
        }
    }

    #[tokio::test]
    async fn cancelling_session_stops_its_reader() {
        let (sender, mut receiver) = tokio::sync::mpsc::channel(1);
        let reader = ReaderGuard(tokio::spawn(async move {
            sender.send(1).await.unwrap();
            std::future::pending::<()>().await;
            drop(sender);
        }));
        assert_eq!(receiver.recv().await, Some(1));
        drop(reader);
        assert_eq!(timeout(Duration::from_secs(1), receiver.recv()).await.unwrap(), None);
    }

    #[test]
    fn separate_share_outcomes() {
        let pool=pool::Pool::parse(pool::QTMC.default_pool).unwrap();
        let mut stats=Stats::new("GPU","local",0,&pool,&pool::QTMC,"test");
        stats.stratum_reject(&json!([21,"missing",null]));
        stats.stratum_reject(&json!({"message":"STALE share"}));
        stats.reject("job expired",None);
        stats.stratum_reject(&json!([23,"low difficulty",null]));
        assert_eq!((stats.stale,stats.bad),(3,1));
        stats.total_ms=100;
        stats.donation=true;
        stats.latency(Instant::now()-Duration::from_secs(2));
        assert_eq!(stats.avg_ms(),25);
    }

    #[test]
    fn block_one() {
        let v = include_str!("vector.txt")
            .split_whitespace()
            .collect::<Vec<_>>();
        let mut raw = hex::decode(v[0]).unwrap();
        raw.reverse();
        let a = json!([
            "work",
            1,
            1,
            hex::encode(&raw[23..55]),
            hex::encode(&raw[55..87]),
            1797109352,
            hex::encode(&raw[95..]),
            true
        ]);
        let h = header(&a).unwrap();
        assert_eq!(hex::encode(gpu::hash(&h, 5108908)), v[2]);
    }
    #[test]
    fn addresses() {
        assert!(valid(&format!("qtmc1{}", "a".repeat(40))));
        assert!(!valid("qtmc1"));
        assert!(!valid(&"a".repeat(45)));
    }
}

#[cfg(test)]
mod handshake_tests {
    use super::*;
    use futures_util::stream;
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[ignore = "requires an OpenCL GPU"]
    async fn concurrent_gpu_sessions() -> Result<()> {
        // Two independent contexts can test the scheduler even on a single card.
        let devices = gpu::devices()?;
        let d = devices.first().context("No OpenCL device")?;
        let mut cards = Vec::new();
        for _ in 0..2 {
            let mut g = Gpu::select(d, false, false, false)?;
            g.batch = 1 << 20;
            cards.push(g);
        }
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let pool = pool::Pool::parse(&format!("stratum+tcp://{}", listener.local_addr()?))?;
        let stop = Arc::new(AtomicBool::new(false));
        let shared = Arc::new(multi::Allocator::default());
        let mut handles = Vec::new();
        for (i, g) in cards.into_iter().enumerate() {
            let (stop, pool, shared) = (stop.clone(), pool.clone(), shared.clone());
            let runtime = tokio::runtime::Handle::current();
            handles.push(tokio::task::spawn_blocking(move || {
                runtime.block_on(run_engine(Engine::Gpu(Box::new(g)), None, stop,
                    Some(shared), pool::QTMC, multi::worker("rig", i)?, i, vec![pool],
                    format!("qtmc1{}", "a".repeat(40)), 10, 5, 1, 1))
            }));
        }
        let mut sockets = vec![];
        for _ in 0..2 {
            let (stream, _) = timeout(WAIT, listener.accept()).await??;
            let (r,w) = stream.into_split();
            sockets.push((FramedRead::new(r, LinesCodec::new()),w));
        }
        let mut names = std::collections::HashSet::new();
        let mut raw = hex::decode(include_str!("vector.txt").split_whitespace().next().unwrap())?;
        raw.reverse();
        for (r,w) in &mut sockets {
            let _:Value = serde_json::from_str(&r.next().await.unwrap()?)?;
            write_message(w,json!({"id":1,"result":["qtmc/1","00000000",4,"PPLNS"]})).await?;
            let auth:Value = serde_json::from_str(&r.next().await.unwrap()?)?;
            names.insert(auth["params"][0].as_str().unwrap().split('.').last().unwrap().to_string());
            write_message(w,json!({"id":2,"result":true})).await?;
        }
        assert!(names.contains("rig_0") && names.contains("rig_1"));
        for (_,w) in &mut sockets {
            write_message(w,json!({"method":"mining.set_target","params":[format!("00000{}","f".repeat(59))]})).await?;
            write_message(w,json!({"method":"mining.notify","params":["same",1,1,hex::encode(&raw[23..55]),hex::encode(&raw[55..87]),1797109352,hex::encode(&raw[95..]),true]})).await?;
        }
        let mut seen = std::collections::HashSet::new();
        for _ in 0..12 {
            for (r,w) in &mut sockets {
                let v:Value = serde_json::from_str(&timeout(WAIT,r.next()).await?.context("closed")??)?;
                assert_eq!(v["method"],"mining.submit");
                assert!(seen.insert(v["params"][2].clone()),"duplicate share");
                write_message(w,json!({"id":v["id"],"result":true})).await?;
            }
        }
        stop.store(true,Ordering::Relaxed);
        for h in handles { timeout(WAIT,h).await???; }
        assert_eq!(seen.len(),24);
        Ok(())
    }


    #[tokio::test]
    async fn qtmc_probe_requires_authorization() -> Result<()> {
        let listener=tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let pool=pool::Pool::parse_with(&listener.local_addr()?.to_string(),false)?;
        let server=tokio::spawn(async move {
            for allowed in [false,true] {
                let (r,mut w)=listener.accept().await?.0.into_split();
                let mut lines=FramedRead::new(r,LinesCodec::new());
                let _=lines.next().await.context("subscribe")??;
                write_message(&mut w,json!({"id":1,"result":["qtmc/1","00000000",4,"PPLNS"]})).await?;
                let auth:Value=serde_json::from_str(&lines.next().await.context("login")??)?;
                assert_eq!(auth["params"][0],"wallet.rig");
                write_message(&mut w,json!({"id":2,"result":allowed})).await?;
            }
            Ok::<_,anyhow::Error>(())
        });
        for allowed in [false,true] {
            assert_eq!(timeout(WAIT,authorize(&pool,true,"wallet.rig",false)).await?.is_ok(),allowed);
        }
        server.await??;
        Ok(())
    }

    #[tokio::test]
    async fn cpu_cycle_delivers_boundary_shares_without_replays() -> Result<()> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let pool = pool::Pool::parse(&format!("stratum+tcp://{}", listener.local_addr()?))?;
        let server = tokio::spawn(async move {
            let mut seen = std::collections::HashSet::new();
            for (name, n) in [("user", 99), ("dev", 1)] {
                let (socket, _) = listener.accept().await.unwrap();
                let (r, mut w) = socket.into_split();
                let mut lines = FramedRead::new(r, LinesCodec::new());
                while let Some(line) = lines.next().await {
                    let msg: Value = serde_json::from_str(&line.unwrap()).unwrap();
                    let id = &msg["id"];
                    match msg["method"].as_str().unwrap() {
                        "mining.subscribe" => {
                            write_message(&mut w, json!({"id":id,"result":[[],"01020304",4]}))
                                .await
                                .unwrap()
                        }
                        "mining.authorize" => {
                            assert_eq!(msg["params"][0], name);
                            write_message(&mut w, json!({"id":id,"result":true}))
                                .await
                                .unwrap();
                            for _ in 0..2 {
                                write_message(
                                    &mut w,
                                    json!({"method":"mining.set_difficulty","params":[0.0000001]}),
                                )
                                .await
                                .unwrap();
                                write_message(&mut w,json!({"method":"mining.notify","params":["same","00".repeat(32),"00","00",[],"20000000","1e00ffff","01000000",true]})).await.unwrap();
                            }
                        }
                        "mining.submit" => {
                            let a = &msg["params"];
                            assert_eq!(a[0], name);
                            assert!(seen.insert((a[2].clone(), a[4].clone())));
                            write_message(&mut w, json!({"id":id,"result":true}))
                                .await
                                .unwrap();
                        }
                        _ => panic!("unexpected request"),
                    }
                }
                assert_eq!(seen.len(), if n == 99 { 99 } else { 100 });
            }
        });
        let mut stats = Stats::new("CPU", "test", 0, &pool, &pool::VARV, "user");
        let pool::Algo::Yespower(params) = pool::VARV.algo else {
            unreachable!()
        };
        let miner = cpu::Miner::start(params, 4)?;
        let stop = AtomicBool::new(false);
        let mut generation = 0;
        let mut cycle = pool::Cycle::new(1);
        for name in ["user", "dev"] {
            stats.donation = cycle.donation;
            let before = stats.work;
            timeout(
                WAIT,
                cpu_session(
                    &miner,
                    name,
                    &mut stats,
                    &stop,
                    &pool,
                    cycle.limit(),
                    &mut generation,
                    cycle.donation.then_some(params),
                ),
            )
            .await??;
            cycle.advance(stats.work - before, false);
        }
        timeout(WAIT, server).await??;
        assert_eq!(
            (stats.work, stats.good, stats.bad, generation),
            (100, 99, 0, 2)
        );
        assert!(!cycle.donation);
        Ok(())
    }

    #[tokio::test]
    #[ignore = "requires an OpenCL GPU"]
    async fn dev_session_refuses_unconfirmed_pplns_before_authorize() -> Result<()> {
        let devices = gpu::devices()?;
        let mut gpu = Gpu::select(devices.first().context("No GPU")?, false, false, false)?;
        for mode in [json!("SOLO"), Value::Null] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
            let endpoint = pool::Pool::parse(&format!("stratum+tcp://{}", listener.local_addr()?))?;
            let server = tokio::spawn(async move {
                let (mut socket, _) = listener.accept().await.unwrap();
                let (r, mut w) = socket.split();
                let mut lines = FramedRead::new(r, LinesCodec::new());
                let sub: Value =
                    serde_json::from_str(&lines.next().await.unwrap().unwrap()).unwrap();
                assert_eq!(sub["method"], "mining.subscribe");
                write_message(
                    &mut w,
                    json!({"id":1,"result":["qtmc/1","00000000",4,mode]}),
                )
                .await
                .unwrap();
                assert!(lines.next().await.is_none());
            });
            let mut stats = Stats::new("Test", "rig", 0, &endpoint, &pool::QTMC, "user");
            stats.donation = true;
            let stop = AtomicBool::new(false);
            let result = timeout(
                WAIT,
                session(&mut gpu, "dev", &mut stats, &stop, &endpoint, pool::UNIT),
            )
            .await?;
            assert!(result
                .unwrap_err()
                .to_string()
                .contains("did not confirm PPLNS"));
            assert_eq!(stats.work, 0);
            timeout(WAIT, server).await??;
        }
        Ok(())
    }

    #[tokio::test]
    async fn identifies_miner_on_subscribe_and_version_request() -> Result<()> {
        let mut w = Vec::new();
        subscribe(&mut w).await?;
        assert!(answer_version(&mut w, &json!({"method":"client.get_version","id":"v1"})).await?);
        assert!(answer_version(&mut w, &json!({"method":"client.get_version","id":null})).await?);
        assert!(!answer_version(&mut w, &json!({"id":3,"result":true})).await?);
        let agent = format!("NonceFoundryMiner/{}", env!("CARGO_PKG_VERSION"));
        let lines = String::from_utf8(w)?;
        let messages: Vec<Value> = lines
            .lines()
            .map(serde_json::from_str)
            .collect::<Result<_, _>>()?;
        assert_eq!(
            messages,
            vec![
                json!({"id":1,"method":"mining.subscribe","params":[agent,"vardiff/1"],"extensions":[ranges::EXT]}),
                json!({"id":"v1","result":agent,"error":null}),
            ]
        );
        Ok(())
    }

    #[tokio::test]
    async fn keeps_notifications_in_order_during_handshake() {
        let mut w = Vec::new();
        let messages = [
            r#"{"id":1,"method":"client.get_version","params":[]}"#,
            r#"{"method":"mining.set_target"}"#,
            r#"{"id":1,"result":["qtmc/1","00000000",4]}"#,
            r#"{"method":"mining.notify"}"#,
            r#"{"id":2,"result":true}"#,
        ];
        let mut lines = stream::iter(messages.map(|msg| Ok(msg.to_owned())));
        let mut deferred = VecDeque::new();
        assert_eq!(
            handshake_reply(&mut w, &mut lines, 1, &mut deferred)
                .await
                .unwrap()["result"][0],
            "qtmc/1"
        );
        assert_eq!(
            handshake_reply(&mut w, &mut lines, 2, &mut deferred)
                .await
                .unwrap()["result"],
            true
        );
        assert_eq!(
            serde_json::from_slice::<Value>(&w).unwrap(),
            json!({"id":1,"result":AGENT,"error":null})
        );
        let methods: Vec<_> = deferred
            .iter()
            .map(|m| m["method"].as_str().unwrap())
            .collect();
        assert_eq!(methods, ["mining.set_target", "mining.notify"]);
    }
}
