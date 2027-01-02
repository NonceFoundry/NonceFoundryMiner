mod check;
mod console;
pub(crate) mod scheduler;
use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    io::{BufRead, BufReader, Write},
    net::TcpListener,
    process::{Child, Command, Stdio},
    sync::{atomic::Ordering, Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

const PREFIX: &str = "@nfm-stats ";
const ALIVE: &str = "@nfm-alive";

/// Tells the watchdog that slow work before mining is still moving.
pub fn alive() {
    static LAST: Mutex<Option<Instant>> = Mutex::new(None);
    if std::env::var_os("NFM_CHILD").is_none() {
        return;
    }
    let mut last = LAST.lock().unwrap();
    if last.is_none_or(|at| at.elapsed() >= Duration::from_secs(5)) {
        *last = Some(Instant::now());
        println!("{ALIVE}");
    }
}
static CHILD: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
pub fn report(data: Value) {
    if *CHILD.get_or_init(|| std::env::var_os("NFM_CHILD").is_some()) {
        println!("{PREFIX}{data}");
    }
}

pub fn intensity(spec: &str, count: usize) -> Result<Vec<u32>> {
    let mut v = spec
        .split(',')
        .map(str::parse)
        .collect::<Result<Vec<u32>, _>>()?;
    ensure!(
        v.iter().all(|n| (1..=100).contains(n)),
        "Intensity must be 1..100"
    );
    if v.len() == 1 {
        v.resize(count, v[0]);
    }
    ensure!(
        v.len() == count,
        "Specify one intensity or one per selected card"
    );
    Ok(v)
}
thread_local! {
    static DUTY:std::cell::Cell<(u32,f64)>=const{std::cell::Cell::new((100,0.))};
}
pub fn set_intensity(n: u32) {
    DUTY.set((n, 0.));
}
#[derive(Clone, Copy)]
struct Auto {
    high: u32,
    at: Instant,
    sum: f64,
    samples: u32,
    previous: Option<(u32, f64)>,
    hold: u8,
}
impl Auto {
    fn next(&mut self, level: u32, temp: Option<u32>, rate: f64) -> u32 {
        let next = crate::monitor::adapt(level, temp, self.high);
        if next < level {
            self.previous = None;
            self.hold = 1;
            return next;
        }
        if next == level && temp.is_none() {
            return level;
        }
        if self.hold > 0 {
            self.hold -= 1;
            return level;
        }
        if let Some((lower, baseline)) = self.previous.take() {
            if level > lower && rate < baseline * 1.01 {
                self.hold = 6;
                return lower;
            }
        }
        if next > level {
            self.previous = Some((level, rate));
        }
        next
    }
}
thread_local! {static AUTO:std::cell::Cell<Option<Auto>>=const{std::cell::Cell::new(None)};}
thread_local! {static PROFILE:std::cell::RefCell<Option<(std::path::PathBuf,u32)>>=const{std::cell::RefCell::new(None)};}
pub fn profile(path: Option<std::path::PathBuf>, refresh: bool) {
    if let Some(path) = path {
        let saved = if refresh {
            let _ = std::fs::remove_file(&path);
            None
        } else {
            std::fs::read_to_string(&path)
                .ok()
                .and_then(|s| s.trim().parse::<u32>().ok())
                .filter(|v| (10..=100).contains(v))
        };
        if let Some(n) = saved {
            set_intensity(n);
            println!("Restored GPU intensity {n}%");
        }
        PROFILE.set(Some((path, saved.unwrap_or(0))));
    }
}
fn remember(n: u32) {
    PROFILE.with_borrow_mut(|entry| {
        if let Some((path, old)) = entry {
            if *old == n {
                return;
            }
            if let Some(dir) = path.parent() {
                if std::fs::create_dir_all(dir).is_err() {
                    return;
                }
            }
            let tmp = path.with_extension(format!("tmp-{}", std::process::id()));
            if std::fs::write(&tmp, n.to_string())
                .and_then(|_| std::fs::rename(&tmp, &path))
                .is_ok()
            {
                *old = n;
            }
        }
    });
}
pub fn automatic(on: bool, hi: u32) {
    AUTO.set(on.then_some(Auto {
        high: hi,
        at: Instant::now(),
        sum: 0.,
        samples: 0,
        previous: None,
        hold: 0,
    }));
}
pub fn adjust(temp: Option<u32>, rate: f64) {
    if let Some(mut a) = AUTO.get() {
        if rate > 0. {
            a.sum += rate;
            a.samples += 1;
        }
        if a.at.elapsed().as_secs() >= 5 && a.samples >= 4 {
            let next = a.next(DUTY.get().0, temp, a.sum / a.samples as f64);
            if temp.is_some()
                && crate::monitor::ADJUST.load(Ordering::Relaxed) == 0
                && next <= DUTY.get().0
            {
                remember(next);
            }
            set_intensity(next);
            a.sum = 0.;
            a.samples = 0;
            a.at = Instant::now();
        }
        AUTO.set(Some(a));
    }
}
pub fn duty() -> u32 {
    (DUTY.get().0 as i32 + crate::monitor::ADJUST.load(Ordering::Relaxed)).clamp(1, 100) as u32
}
pub fn throttle(busy: Duration) {
    let (base, carry) = DUTY.get();
    let n = duty();
    if n == 100 {
        return;
    }
    // Credit timer overshoot to the next batch, especially on Windows.
    let mut idle = carry + busy.as_secs_f64() * (100 - n) as f64 / n as f64;
    if idle >= 0.0005 {
        let start = Instant::now();
        thread::sleep(Duration::from_secs_f64(idle.min(2.)));
        idle -= start.elapsed().as_secs_f64();
    }
    DUTY.set((base, idle.clamp(-0.2, 0.0005)));
}

type Rows = Arc<Mutex<BTreeMap<String, (Instant, Value)>>>;
fn api(port: u16, rows: Rows) -> Result<()> {
    let server = TcpListener::bind(("127.0.0.1", port)).context("Cannot bind local stats API")?;
    println!("Stats http://127.0.0.1:{port}/stats");
    thread::spawn(move || {
        for mut conn in server.incoming().flatten() {
            let _ = conn.set_read_timeout(Some(Duration::from_millis(500)));
            let _ = conn.set_write_timeout(Some(Duration::from_millis(500)));
            let mut buf = [0u8; 1024];
            let mut used = 0;
            let start = Instant::now();
            while used < buf.len() && start.elapsed() < Duration::from_secs(1) {
                use std::io::Read;
                match conn.read(&mut buf[used..]) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => used += n,
                }
                if buf[..used].windows(4).any(|s| s == b"\r\n\r\n") {
                    break;
                }
            }
            let (status, body) = if buf[..used].starts_with(b"GET /stats HTTP/1.") {
                let workers: Vec<_> = rows
                    .lock()
                    .unwrap()
                    .values()
                    .map(|(at, v)| {
                        let mut item = v.clone();
                        item["age_s"] = json!(at.elapsed().as_secs());
                        item
                    })
                    .collect();
                (
                    "200 OK",
                    json!({"version":env!("CARGO_PKG_VERSION"),"workers":workers}).to_string(),
                )
            } else {
                ("404 Not Found", "{}".into())
            };
            let _=write!(conn,"HTTP/1.1 {status}\r\nContent-Type: application/json\r\nCache-Control: no-store\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",body.len());
        }
    });
    Ok(())
}

#[derive(Default)]
struct Plan {
    jobs: Vec<Vec<String>>,
    api: u16,
    watch: u64,
    all: bool,
    interactive: bool,
    log: Option<std::path::PathBuf>,
    log_mb: Option<u64>,
    pool_stats: bool,
}
fn number(v: &Value) -> Result<u64> {
    v.as_u64().context("Expected positive integer")
}
/// 1750, "1750,*,1650" or [1750, "*", 1650]
fn clock_list(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Array(all) => all.iter().map(clock_list).collect::<Vec<_>>().join(","),
        other => other.to_string(),
    }
}
fn config(v: Value) -> Result<Plan> {
    let mut p = Plan::default();
    let mut bench = None;
    for (key, val) in v.as_object().context("Expected config object")? {
        match key.as_str() {
            "interactive" => {
                p.interactive = val.as_bool().context("Expected interactive boolean")?
            }
            "nvidia" | "amd" => for (name, x) in val.as_object().with_context(|| format!("Expected {key} object"))? {
                crate::clocks::set(&format!("{key}-{}", name.replace('_', "-")), &clock_list(x))?;
            },
            _ if crate::clocks::option(key) => crate::clocks::set(key, &clock_list(val))?,
            "worker_per_gpu" => crate::multi::WORKER_PER_GPU.store(val.as_bool().context("Expected worker_per_gpu boolean")?, Ordering::Relaxed),
            "pool_stats" => p.pool_stats = val.as_bool().context("Expected pool_stats boolean")?,
            "log_file" => p.log = Some(val.as_str().context("Log path")?.into()),
            "log_mb" => p.log_mb = Some(number(val)?),
            "api_port" => p.api = number(val)?.try_into()?,
            "watchdog" => p.watch = number(val)?,
            "bench" => {
                let n = number(val)?;
                ensure!(n > 0, "Invalid benchmark duration");
                bench = Some(n);
            }
            "gpu" | "cpu" => {}
            _ => bail!("Unknown config key {key}"),
        }
    }
    for kind in ["gpu", "cpu"] {
        let Some(section) = v.get(kind) else { continue };
        let mut row = section.clone();
        crate::options::section(&mut row, bench.is_some())?;
        let section = &row;
        if section["coin"].as_str().is_some_and(|s|s.eq_ignore_ascii_case("imn")){
            ensure!(kind=="gpu","IMN requires a GPU mining configuration");
            p.jobs.push(crate::imn::config_args_for(section, bench)?);
            continue;
        }
        let coin = section["coin"]
            .as_str()
            .and_then(crate::coin_by_name)
            .context("Expected a supported coin")?;
        ensure!(
            coin.cpu() == (kind == "cpu"),
            "Wrong device for {}",
            coin.name
        );
        let mut args = vec!["--coin".into(), coin.symbol.into()];
        if let Some(n) = bench {
            args.extend(["--bench".into(), n.to_string()]);
        } else {
            let mut address = section["address"]
                .as_str()
                .context("Missing public address")?
                .to_owned();
            ensure!(!address.trim().is_empty(), "Missing public address");
            crate::check_login(
                &coin,
                &mut address,
                section["worker"].as_str().unwrap_or(kind),
            )?;
        }
        for (k, x) in section.as_object().unwrap() {
            match k.as_str() {
                "coin" => continue,
                "mode" if coin.symbol=="atho"=>ensure!(matches!(x.as_str(),Some("PPLNS"|"SOLO")),"Expected PPLNS or SOLO"),
                "backend" if coin.symbol=="atho"=>ensure!(matches!(x.as_str(),Some("opencl"|"cuda"|"auto")),"Invalid backend"),
                "pool" | "backup_pool" if coin.symbol=="atho"=>{crate::atho::endpoint(x.as_str().context("Expected TLS URL")?)?;},
                "refresh_ms" if coin.symbol=="atho"=>ensure!((250..=5000).contains(&number(x)?),"Invalid refresh interval"),
                "batch" if coin.symbol=="vnm" => ensure!(number(x)?.is_power_of_two() && (65536..=4194304).contains(&number(x)?),"Invalid batch"),
                "backend" if coin.symbol=="vnm" => ensure!(matches!(x.as_str(),Some("opencl"|"cuda")),"Expected opencl or cuda"),
                "pool" | "backup_pool" => {
                    crate::pool::Pool::parse_with(
                        x.as_str().context("Expected pool URL")?,
                        coin.tls(),
                    )?;
                }
                "address" | "worker" => {
                    ensure!(x.is_string(), "Expected string for {k}");
                }
                "threads" if kind == "cpu" => {
                    ensure!((1..=256).contains(&number(x)?), "Invalid threads")
                }
                "devices" if kind == "gpu" => {
                    ensure!(x.is_string() || x.is_u64(), "Expected GPU list")
                }
                "intensity" if kind == "gpu" && x == "auto" => {}
                "failback" => ensure!(number(x)? == 0 || number(x)? >= 5, "Failback seconds"),
                "temp_stop" | "temp_resume" | "intensity" if kind == "gpu" => {
                    let spec = x
                        .as_str()
                        .map(str::to_owned)
                        .unwrap_or_else(|| x.to_string());
                    intensity(&spec, spec.split(',').count())?;
                }
                "seconds" => ensure!(number(x)? > 0, "Invalid seconds"),
                "print_time" => ensure!((1..=3600).contains(&number(x)?), "Invalid print_time"),
                "retry_pause" => ensure!((1..=600).contains(&number(x)?), "Invalid retry_pause"),
                "retries" => ensure!(number(x)? <= 100, "Invalid retries"),
                "no_tune" | "portable" if !matches!(coin.symbol,"atho"|"vnm") => {
                    if x.as_bool().context("Expected boolean")? {
                        args.push(format!("--{}", k.replace('_', "-")))
                    }
                    continue;
                }
                _ => bail!("Unknown {kind} option {k}"),
            }
            let val = x
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| x.to_string());
            args.extend([format!("--{}", k.replace('_', "-")), val]);
        }
        p.jobs.push(args);
    }
    ensure!(!p.jobs.is_empty(), "Config requires cpu or gpu");
    Ok(p)
}

struct Finished(Rows, usize);
impl Drop for Finished {
    fn drop(&mut self) {
        let prefix = format!("{}/", self.1);
        for (k, (_, v)) in self.0.lock().unwrap().iter_mut() {
            if k.starts_with(&prefix) {
                v["state"] = json!("Stopped");
                v["hps"] = json!(0);
            }
        }
    }
}
struct Running {
    child: Child,
    alive: Arc<Mutex<Instant>>,
    reader: Option<thread::JoinHandle<()>>,
    stuck: bool,
    unkillable: bool,
}
/// How long a killed worker may take to exit. One stuck in a GPU driver ignores the kill.
const KILL_GRACE: Duration = Duration::from_millis(if cfg!(test) { 500 } else { 10_000 });
/// A worker that ran this long gets its full number of restarts back.
const STABLE: Duration = Duration::from_secs(30 * 60);
impl Running {
    /// Ends the worker. Returns false if it is still there when the grace period is over.
    fn end(&mut self) -> bool {
        // Once it is known to be stuck there is no point in waiting again
        let grace = if self.stuck { Duration::ZERO } else { KILL_GRACE };
        if !(cfg!(test) && self.unkillable) {
            let _ = self.child.kill();
        }
        self.stuck = !exits_within(&mut self.child, grace);
        !self.stuck
    }
}
fn exits_within(child: &mut Child, grace: Duration) -> bool {
    let start = Instant::now();
    loop {
        if !matches!(child.try_wait(), Ok(None)) {
            return true;
        }
        if start.elapsed() >= grace {
            return false;
        }
        thread::sleep(Duration::from_millis(50));
    }
}
impl Drop for Running {
    fn drop(&mut self) {
        // The reader ends with the worker, so it cannot be joined while the worker is stuck
        if self.end() {
            if let Some(h) = self.reader.take() {
                let _ = h.join();
            }
        }
    }
}
/// Keeps the cards of a stuck worker visible, at zero speed.
fn report_stuck(rows: &Rows, id: usize) {
    let prefix = format!("{id}/");
    for (_, (at, v)) in rows.lock().unwrap().iter_mut().filter(|(k, _)| k.starts_with(&prefix)) {
        *at = Instant::now();
        v["state"] = json!("Failed");
        v["hps"] = json!(0);
        v["instant_hps"] = json!(0);
        #[cfg(target_os = "linux")]
        if let (Some(dir), Some(idx)) = (std::env::var_os("QTMC_STATS_DIR"), v["idx"].as_u64()) {
            let path = std::path::Path::new(&dir).join(format!("gpu-{idx}.json"));
            let old = std::fs::read(&path).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok());
            if let Some(mut data) = old.filter(Value::is_object) {
                data["mhs"] = json!(0);
                data["hps"] = json!(0);
                let tmp = path.with_extension("tmp");
                let _ = std::fs::write(&tmp, data.to_string()).and_then(|_| std::fs::rename(&tmp, &path));
            }
        }
    }
}
/// Workers must not inherit the HiveOS lock: one stuck in a driver would hold it after the
/// miner is gone and no new miner could start.
#[cfg(target_os = "linux")]
fn keep_lock_private() {
    if let Some(fd) = std::env::var("NFM_LOCK_FD").ok().and_then(|v| v.parse::<i32>().ok()).filter(|n| *n > 2) {
        // SAFETY: only sets a flag on a descriptor; an invalid one is refused
        unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC); }
    }
}
#[derive(Clone, Default)]
struct Channels {
    senders: console::Sender,
    log: Arc<Mutex<Option<console::Log>>>,
    stats: bool,
    ledger: Arc<crate::multi::Allocator>,
    isolated: bool,
}
fn launch(
    args: &[String],
    id: usize,
    rows: Rows,
    restarts: u32,
    channels: Channels,
) -> Result<Running> {
    let mut state = channels.senders.lock().unwrap();
    let isolated = channels.isolated && scheduler::gpu_job(args);
    let mut command=Command::new(std::env::current_exe()?);
    #[cfg(test)]
    command.env("TEST_ATTEMPT",restarts.to_string());
    let mut child = command
        .args(args)
        .env("NFM_CHILD", "1")
        .env("NFM_ISOLATED", if isolated { "1" } else { "0" })
        .env("NFM_PAUSED", if state.paused { "1" } else { "0" })
        .env("NFM_ADJUST", state.adjust.to_string())
        .env("NFM_POOL_STATS", if channels.stats { "1" } else { "0" })
        .env("NO_COLOR", "1")
        .envs(crate::clocks::export())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let output = child.stdout.take().unwrap();
    let (tx, rx) = std::sync::mpsc::channel::<String>();
    state.listeners.push(tx.clone());
    drop(state);
    let mut pipe = child.stdin.take().unwrap();
    thread::spawn(move || {
        for cmd in rx {
            if writeln!(pipe, "{cmd}").is_err() {
                break;
            }
        }
    });
    let log_file = channels.log.clone();
    let alive = Arc::new(Mutex::new(Instant::now()));
    let beat = alive.clone();
    let reader = thread::spawn(move || {
        let mut stalled = BTreeMap::<u64, Instant>::new();
        for line in BufReader::new(output).lines().map_while(Result::ok) {
            if isolated && scheduler::dispatch(&line, &channels.ledger, &tx) {
                continue;
            }
            if line == ALIVE {
                *beat.lock().unwrap() = Instant::now();
                continue;
            }
            {
                let mut out = log_file.lock().unwrap();
                if let Some(log) = out.as_mut() {
                    if let Err(e) = log.append(&format!("[{}] {line}", id + 1)) {
                        eprintln!("Log error {e}");
                        *out = None;
                    }
                }
            }
            if let Some(data) = line.strip_prefix(PREFIX) {
                if let Ok(mut v) = serde_json::from_str::<Value>(data) {
                    if !v.is_object() {
                        continue;
                    }
                    v["restarts"] = json!(restarts);
                    let gpu = v["idx"].as_u64().unwrap_or_default();
                    if matches!(v["kind"].as_str(),Some("GPU" | "CPU"))
                        && matches!(v["state"].as_str(), Some("Mining" | "Dev fee" | "Bench"))
                        && v["hps"].as_f64() == Some(0.)
                    {
                        let start = stalled.entry(gpu).or_insert_with(Instant::now);
                        v["zero_s"] = json!(start.elapsed().as_secs());
                    } else {
                        stalled.remove(&gpu);
                    }
                    rows.lock()
                        .unwrap()
                        .insert(format!("{id}/{}", v["idx"]), (Instant::now(), v));
                }
            } else {
                println!("[{}] {line}", id + 1);
            }
        }
    });
    Ok(Running {
        child,
        alive,
        reader: Some(reader),
        stuck: false,
        unkillable: cfg!(test) && args.iter().any(|a| a.ends_with("simulated_stuck")),
    })
}
fn expired(rows: &Rows, id: usize, start: Instant, limit: u64) -> bool {
    if limit == 0 {
        return false;
    }
    let prefix = format!("{id}/");
    let guard = rows.lock().unwrap();
    if guard
        .iter()
        .any(|(k, (_, v))| k.starts_with(&prefix) && v["zero_s"].as_u64().unwrap_or(0) >= limit)
    {
        return true;
    }
    let mut matches = guard.iter().filter(|(k, (_, v))| {
        k.starts_with(&prefix) && v["state"] != "Failed" && v["state"] != "Stopped"
    });
    let Some((_, (first, _))) = matches.next() else {
        // A terminal report can precede process exit and stream cleanup.
        // Allow a normal shutdown, but still recover a stuck child.
        if let Some(last) = guard.iter().filter(|(k, _)| k.starts_with(&prefix))
            .map(|(_, (at, _))| at).max() {
            return last.elapsed().as_secs() >= limit;
        }
        return start.elapsed().as_secs() >= limit.max(180);
    };
    first.elapsed().as_secs() >= limit
        || matches.any(|(_, (at, _))| at.elapsed().as_secs() >= limit)
}
fn run(mut p: Plan) -> Result<()> {
    for job in &p.jobs {
        if scheduler::atho(job) && scheduler::gpu_job(job) {
            crate::atho::validate_job(job)?;
        }
        if scheduler::vnm(job) && scheduler::gpu_job(job) && !job.iter().any(|a|a=="--bench"){
            let get=|key:&str|job.windows(2).find(|a|a[0]==key).map(|a|a[1].as_str());
            crate::vnm::pools(job)?;
            ensure!(get("--address").is_some_and(crate::vnm::valid),"Invalid VNM payout address");
        }
    }
    let isolated = p.watch > 0 && !p.all;
    if !isolated {
        let mut jobs=vec![];
        for args in p.jobs {
            if (scheduler::separate(&args) || scheduler::imn_multi(&args)) && scheduler::gpu_job(&args) {
                jobs.extend(scheduler::expand(vec![args])?);
            } else {jobs.push(args)}
        }
        p.jobs=jobs;
    }
    if isolated {
        p.jobs = scheduler::expand(p.jobs)?;
    }
    ensure!(
        p.watch == 0 || p.watch >= 30,
        "Watchdog minimum is 30 seconds"
    );
    supervise(p,isolated,crate::stop_signal()?)
}
fn supervise(p: Plan, isolated: bool, stop: Arc<std::sync::atomic::AtomicBool>) -> Result<()> {
    #[cfg(target_os = "linux")]
    keep_lock_private();
    let rows = Rows::default();
    if p.api != 0 {
        api(p.api, rows.clone())?;
    }
    let mb = p.log_mb.unwrap_or(5);
    ensure!((1..=1024).contains(&mb), "Log size must be 1..1024 MB");
    let channels = Channels {
        stats: p.pool_stats,
        isolated,
        ..Default::default()
    };
    if let Some(path) = p.log {
        *channels.log.lock().unwrap() = Some(console::Log::open(path, mb * 1048576)?);
    }
    if p.interactive {
        console::console(rows.clone(), stop.clone(), channels.senders.clone());
    }
    let mut handles = vec![];
    for (id, args) in p.jobs.into_iter().enumerate() {
        if p.all {
            println!("Benchmark {}", args[1].to_uppercase());
        }
        let rows = rows.clone();
        let stop = stop.clone();
        let watch = p.watch;
        let channels = channels.clone();
        let handle = thread::spawn(move || -> Result<()> {
            let limit = args
                .windows(2)
                .find(|p| matches!(p[0].as_str(), "--seconds" | "--bench"))
                .and_then(|p| p[1].parse::<u64>().ok())
                .filter(|n| *n > 0);
            let epoch = Instant::now();
            let mut attempt = 0;
            for restarts in 0u32.. {
                if restarts > 0 && limit.is_some_and(|n| epoch.elapsed().as_secs() >= n) {
                    return Ok(());
                }
                if stop.load(Ordering::Relaxed) {
                    return Ok(());
                }
                rows.lock()
                    .unwrap()
                    .retain(|k, _| !k.starts_with(&format!("{id}/")));
                let _cleanup = Finished(rows.clone(), id);
                let mut current = args.clone();
                if restarts > 0 {
                    if let Some(n) = limit {
                        if let Some(pos) = current
                            .iter()
                            .position(|v| matches!(v.as_str(), "--seconds" | "--bench"))
                        {
                            current[pos + 1] = n
                                .saturating_sub(epoch.elapsed().as_secs())
                                .max(1)
                                .to_string();
                        }
                    }
                }
                let mut proc = launch(&current, id, rows.clone(), restarts, channels.clone())?;
                let launched = Instant::now();
                loop {
                    if stop.load(Ordering::Relaxed) {
                        return Ok(());
                    }
                    if let Some(status) = proc.child.try_wait()? {
                        if status.success() {
                            return Ok(());
                        }
                        eprintln!("Worker {} exited: {status}", id + 1);
                        break;
                    }
                    // There are no statistics to check while a worker prepares its dataset
                    let alive = *proc.alive.lock().unwrap();
                    if alive.elapsed().as_secs() >= watch && expired(&rows, id, alive, watch) {
                        eprintln!("Worker {} missed heartbeat", id + 1);
                        break;
                    }
                    thread::sleep(Duration::from_millis(200));
                }
                if !proc.end() {
                    eprintln!("Worker {} is stuck in the GPU driver and cannot be stopped. Other workers keep mining. Reboot to recover this GPU.", id + 1);
                    let mut shown: Option<Instant> = None;
                    while !exits_within(&mut proc.child, Duration::from_millis(200)) {
                        if stop.load(Ordering::Relaxed) {
                            return Ok(());
                        }
                        if shown.is_none_or(|at| at.elapsed() >= Duration::from_secs(5)) {
                            shown = Some(Instant::now());
                            report_stuck(&rows, id);
                        }
                    }
                    eprintln!("Worker {} was released by the GPU driver", id + 1);
                }
                drop(proc);
                if launched.elapsed() >= STABLE {
                    attempt = 0;
                }
                ensure!(watch > 0 && attempt < 3, "Worker {} stopped", id + 1);
                drop(_cleanup);
                eprintln!("Watchdog restarting worker {} ({}/3)", id + 1, attempt + 1);
                attempt += 1;
                thread::sleep(Duration::from_secs(2));
            }
            Ok(())
        });
        handles.push(handle);
        if p.all {
            if let Some(h) = handles.last() {
                while !h.is_finished() {
                    thread::sleep(Duration::from_millis(100));
                }
            }
        }
    }
    let mut failed = false;
    for h in handles {
        if let Err(e) = h
            .join()
            .map_err(|_| anyhow::anyhow!("Supervisor thread failed"))?
        {
            eprintln!("{e}");
            failed = true;
        }
    }
    ensure!(!failed, "Worker failure");
    Ok(())
}

pub fn prepare() -> Result<Option<Vec<String>>> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    if *CHILD.get_or_init(|| std::env::var_os("NFM_CHILD").is_some()) {
        if std::env::var("NFM_ISOLATED").as_deref() == Ok("1") {
            scheduler::init();
        }
        crate::monitor::PAUSED.store(
            std::env::var("NFM_PAUSED").as_deref() == Ok("1"),
            Ordering::Relaxed,
        );
        crate::monitor::ADJUST.store(
            std::env::var("NFM_ADJUST")
                .ok()
                .and_then(|v| v.parse::<i32>().ok())
                .unwrap_or_default()
                .clamp(-99, 99),
            Ordering::Relaxed,
        );
        thread::spawn(|| {
            for line in std::io::stdin().lock().lines().map_while(Result::ok) {
                if !scheduler::response(&line) {
                    crate::monitor::command(&line);
                }
            }
            std::process::exit(0);
        });
        return Ok(Some(args));
    }
    let args = crate::options::normalize(args)?;
    match args.first().map(String::as_str) {
        Some("--diagnostics") => {
            ensure!(args.len() == 1, "Use --diagnostics alone");
            check::diagnostics();
            return Ok(None);
        }
        Some("--check-config") | Some("--config") => {
            let check_only = args[0] == "--check-config";
            ensure!(
                args.len() == 2 || (check_only && args.len() == 1),
                "Use --config FILE or --check-config [FILE]"
            );
            let plan = check::load(std::path::Path::new(
                args.get(1).map(String::as_str).unwrap_or("config.json"),
            ))?;
            if check_only {
                check::validate(&plan, true)?;
                println!(
                    "Configuration OK | {} workers | {} | no mining",
                    plan.jobs.len(),
                    if plan.jobs[0].iter().any(|a| a == "--bench") {
                        "benchmark"
                    } else {
                        "pool"
                    }
                );
            } else {
                run(plan)?;
            }
            return Ok(None);
        }
        _ => {}
    }
    if scheduler::separate(&args) && args.iter().any(|a|matches!(a.as_str(),"-h"|"--help"|"--list"|"--version")){
        return Ok(Some(vec![args.iter().find(|a|matches!(a.as_str(),"-h"|"--help"|"--list"|"--version")).unwrap().clone()]));
    }
    let mut p = Plan::default();
    let mut rest = vec![];
    let mut it = args.into_iter();
    let mut all = None;
    while let Some(a) = it.next() {
        match a.as_str() {
            "--interactive" => p.interactive = true,
            "--pool-stats" => p.pool_stats = true,
            _ if a.strip_prefix("--").is_some_and(crate::clocks::option) =>
                crate::clocks::set(&a[2..], &it.next().with_context(|| format!("{a} needs a value"))?)?,
            "--worker-per-gpu" => crate::multi::WORKER_PER_GPU.store(true, Ordering::Relaxed),
            "--log-file" => p.log = Some(it.next().context("Log path")?.into()),
            "--log-mb" => p.log_mb = Some(it.next().context("Log size")?.parse()?),
            "--api-port" => p.api = it.next().context("API port")?.parse()?,
            "--watchdog" => p.watch = it.next().context("Watchdog seconds")?.parse()?,
            "--bench-all" => {
                let n = it.next().context("Seconds per coin")?.parse::<u64>()?;
                ensure!(n > 0, "Invalid duration");
                all = Some(n);
            }
            _ => {
                let flag = matches!(
                    a.as_str(),
                    "--eco" | "--benchmark" | "--efficiency-test" | "--measure" | "--no-cache" | "--until-block" | "--serial" | "--no-tune"
                        | "--portable"
                        | "--retune"
                        | "--list"
                        | "--test"
                        | "--preview"
                        | "--huge-pages"
                        | "--version"
                        | "--help"
                        | "-h"
                        | "--list-coins"
                );
                rest.push(a);
                if !flag {
                    if let Some(v) = it.next() {
                        rest.push(v);
                    }
                }
            }
        }
    }
    let mut coins=rest.windows(2).filter(|p|matches!(p[0].as_str(),"--coin"|"-a"|"--algo")).map(|p|p[1].as_str());
    if let Some(first)=coins.next(){
        ensure!(coins.all(|c|c.eq_ignore_ascii_case(first)),"Conflicting coin or algorithm");
    }
    if scheduler::separate(&rest) {
        let mut i=0;
        while i<rest.len(){
            match rest[i].as_str(){
                "--test" => {rest[i]="--bench".into();rest.insert(i+1,"3".into());},
                "-u"=>rest[i]="--address".into(),
                "-o"=>rest[i]="--pool".into(),
                "--benchmark-seconds"=>rest[i]="--bench".into(),
                "--run-seconds"=>rest[i]="--seconds".into(),
                "--serial"|"--until-block"|"--preview"=>{i+=1;continue},
                _=>{}
            }
            i+=2;
        }
    }
    if rest.iter().any(|a|a=="--bench"){
        let duration=rest.windows(2).find(|p|p[0]=="--bench").context("Missing benchmark duration")?[1].parse::<u64>()?;
        ensure!(duration>0 && !rest.iter().any(|a|a=="--seconds"),"Use a positive benchmark duration without --seconds");
    }
    if let Some(n) = all {
        ensure!(
            rest.iter().all(|s| s == "--no-tune"),
            "Only --no-tune supported with --bench-all"
        );
        p.all = true;
        for c in crate::pool::COINS.into_iter() {
            let mut a = vec![
                "--coin".into(),
                c.symbol.into(),
                "--bench".into(),
                n.to_string(),
            ];
            if !matches!(c.symbol,"atho"|"vnm"){a.extend(rest.clone());}
            p.jobs.push(a);
        }
        p.jobs.push(vec!["--coin".into(),"imn".into(),"--bench".into(),n.to_string()]);
    } else if (scheduler::separate(&rest) && scheduler::gpu_job(&rest)) || scheduler::imn_multi(&rest) || p.watch > 0 || p.api > 0 || p.interactive || p.log.is_some() || p.pool_stats {
        ensure!(
            rest.iter().any(|a| matches!(
                a.as_str(),
                "--address" | "-u" | "--bench" | "--benchmark-seconds" | "--test" | "--list" | "--preview"
            )),
            "Supervised mining requires --address"
        );
        p.jobs.push(rest);
    } else {
        return Ok(Some(rest));
    }
    run(p)?;
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn intensity_cache_restores_and_resets() {
        let path = std::env::temp_dir().join(format!("nfm-{}-test.intensity", std::process::id()));
        profile(Some(path.clone()), true);
        remember(80);
        remember(95);
        set_intensity(100);
        profile(Some(path.clone()), false);
        assert_eq!(DUTY.get().0, 95);
        std::fs::write(&path, "101").unwrap();
        set_intensity(100);
        profile(Some(path.clone()), false);
        assert_eq!(DUTY.get().0, 100);
        profile(Some(path.clone()), true);
        assert!(!path.exists());
        PROFILE.set(None);
    }
    #[test]
    fn intensity_plateau() {
        automatic(true, 85);
        let mut a = AUTO.get().unwrap();
        assert_eq!(a.next(90, Some(50), 100.), 95);
        assert_eq!(a.next(95, Some(50), 100.3), 90);
        assert_eq!(a.next(90, Some(84), 120.), 80);
        automatic(false, 85);
    }
    #[test]
    fn intensity_validation() {
        assert_eq!(intensity("80", 2).unwrap(), [80, 80]);
        assert_eq!(intensity("90,40", 2).unwrap(), [90, 40]);
        for s in ["0", "101", "40,", "20,30,40"] {
            assert!(intensity(s, 2).is_err());
        }
    }
    #[test]
    fn safe_config() {
        assert_eq!(
            config(json!({"bench":2,"cpu":{"coin":"varv"},"gpu":{"coin":"QTMC"}}))
                .unwrap()
                .jobs
                .len(),
            2
        );
        for v in [
            json!({"cpu":{"coin":"varv"}}),
            json!({"bench":0,"gpu":{"coin":"QTMC"}}),
            json!({"gpu":{"coin":"BI3"},"bench":1}),
            json!({"gpu":{"coin":"QTMC","intensity":101},"bench":2}),
            json!({"bench":1,"cpu":{"coin":"BI3","typo":1}}),
        ] {
            assert!(config(v).is_err());
        }
    }
    #[test]
    fn simulated_gpu(){
        if std::env::var_os("TEST_ATTEMPT").is_none(){return}
        report(json!({"idx":0,"kind":"GPU","coin":"ATHO","state":"Mining","hps":123}));
        if std::env::var("TEST_ATTEMPT").unwrap()=="0"{
            thread::sleep(Duration::from_secs(12));
        }
    }
    #[test]
    fn simulated_cpu(){
        if std::env::var_os("TEST_ATTEMPT").is_none(){return}
        for _ in 0..22{
            report(json!({"idx":0,"kind":"CPU","coin":"BI3","state":"Mining","hps":456}));
            thread::sleep(Duration::from_millis(200));
        }
    }
    #[test]
    fn dual_watchdog_isolates_stalled_worker(){
        let path=std::env::temp_dir().join(format!("dual-watch-{}.log",std::process::id()));
        let _=std::fs::remove_file(&path);
        let jobs=["gpu","cpu"].into_iter().map(|kind|vec!["--exact".into(),format!("control::tests::simulated_{kind}"),"--nocapture".into()]).collect();
        let p=Plan{jobs,watch:1,log:Some(path.clone()),..Default::default()};
        supervise(p,true,Arc::new(std::sync::atomic::AtomicBool::new(false))).unwrap();
        let log=std::fs::read_to_string(&path).unwrap();
        let _=std::fs::remove_file(path);
        assert_eq!(log.matches("\"coin\":\"ATHO\"").count(),2,"{log}");
        assert_eq!(log.matches("\"coin\":\"BI3\"").count(),22,"{log}");
        let mut lines=log.lines().filter(|s|s.contains(PREFIX));
        assert!(lines.any(|s|s.contains("BI3")));
        assert!(lines.any(|s|s.contains("ATHO")));
        assert!(lines.any(|s|s.contains("BI3")));
    }
    #[test]
    fn simulated_stuck(){
        if std::env::var_os("TEST_ATTEMPT").is_none(){return}
        report(json!({"idx":1,"kind":"GPU","coin":"IMN","state":"Mining","hps":789}));
        if std::env::var("TEST_ATTEMPT").unwrap()=="0"{
            thread::sleep(Duration::from_secs(6));
        }
    }
    #[test]
    fn stuck_worker_does_not_block_the_others(){
        let path=std::env::temp_dir().join(format!("stuck-{}.log",std::process::id()));
        let _=std::fs::remove_file(&path);
        let jobs=|names:&[&str]|names.iter().map(|n|vec!["--exact".into(),format!("control::tests::simulated_{n}"),"--nocapture".into()]).collect();
        let p=Plan{jobs:jobs(&["stuck","cpu"]),watch:1,log:Some(path.clone()),..Default::default()};
        supervise(p,true,Arc::new(std::sync::atomic::AtomicBool::new(false))).unwrap();
        let log=std::fs::read_to_string(&path).unwrap();
        let _=std::fs::remove_file(path);
        // Started again only after the driver let go of it
        assert_eq!(log.matches("\"coin\":\"IMN\"").count(),2,"{log}");
        assert_eq!(log.matches("\"coin\":\"BI3\"").count(),22,"{log}");
        // Stopping the miner does not wait for it
        let stop=Arc::new(std::sync::atomic::AtomicBool::new(false));
        let later=stop.clone();
        thread::spawn(move||{thread::sleep(Duration::from_secs(3));later.store(true,Ordering::Relaxed)});
        let start=Instant::now();
        supervise(Plan{jobs:jobs(&["stuck"]),watch:1,..Default::default()},true,stop).unwrap();
        assert!(start.elapsed()<Duration::from_secs(5));
    }
    #[test]
    fn zero_speed_restarts_only_active_workers() {
        let rows = Rows::default();
        let now = Instant::now();
        rows.lock()
            .unwrap()
            .insert("1/0".into(), (now, json!({"state":"Mining","zero_s":30})));
        assert!(expired(&rows, 1, now, 30));
        rows.lock()
            .unwrap()
            .insert("1/0".into(), (now, json!({"state":"Paused","hps":0})));
        assert!(!expired(&rows, 1, now, 30));
    }
    #[test]
    fn shutdown_after_long_run_is_not_startup_timeout() {
        let rows = Rows::default();
        let now = Instant::now();
        let start = now - Duration::from_secs(335);
        assert!(expired(&rows, 0, start, 45));
        for state in ["Stopped", "Failed"] {
            rows.lock().unwrap().insert("0/2".into(), (now, json!({"state":state})));
            assert!(!expired(&rows, 0, start, 45));
            rows.lock().unwrap().insert("0/2".into(), (now - Duration::from_secs(46), json!({"state":state})));
            assert!(expired(&rows, 0, start, 45));
        }
    }
    #[test]
    fn missed_device_heartbeat() {
        let rows = Rows::default();
        let now = Instant::now();
        rows.lock().unwrap().insert(
            "1/0".into(),
            (now - Duration::from_secs(31), json!({"state":"Mining"})),
        );
        rows.lock()
            .unwrap()
            .insert("1/1".into(), (now, json!({"state":"Mining"})));
        assert!(expired(&rows, 1, now, 30));
        assert!(!expired(&rows, 0, now, 30));
        assert!(!expired(&rows, 1, now, 0));
    }
}
