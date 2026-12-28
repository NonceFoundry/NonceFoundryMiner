use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub static PAUSED: AtomicBool = AtomicBool::new(false);
pub static ADJUST: AtomicI32 = AtomicI32::new(0);
pub static RECONNECT: AtomicU64 = AtomicU64::new(0);
pub static FAILBACK: AtomicU64 = AtomicU64::new(120);
pub fn command(line: &str) {
    match line.trim() {
        "pause" => PAUSED.store(true, Relaxed),
        "resume" => PAUSED.store(false, Relaxed),
        "reconnect" => {
            RECONNECT.fetch_add(1, Relaxed);
        }
        "+" | "-" => {
            let delta = if line.trim() == "+" { 5 } else { -5 };
            ADJUST.store((ADJUST.load(Relaxed) + delta).clamp(-99, 99), Relaxed);
        }
        _ => {}
    }
}

pub fn difficulty(bytes: &[u8]) -> f64 {
    2f64.powi((8 * bytes.len()) as i32) / (bytes.iter().fold(0., |a, b| a * 256. + *b as f64) + 1.)
}
pub fn delta(
    samples: &std::collections::VecDeque<(Instant, u64)>,
    now: Instant,
    work: u64,
    seconds: u64,
) -> f64 {
    let Some(&(t, n)) = samples
        .iter()
        .rev()
        .find(|(t, _)| now.duration_since(*t).as_secs() >= seconds)
        .or_else(|| samples.front())
    else {
        return 0.;
    };
    work.saturating_sub(n) as f64 / now.duration_since(t).as_secs_f64().max(0.001)
}

pub fn limits(stop: &str, resume: &str, count: usize) -> Result<Vec<(u32, u32)>> {
    let a = crate::control::intensity(stop, count)?;
    let b = crate::control::intensity(resume, count)?;
    a.into_iter()
        .zip(b)
        .map(|(hi, lo)| {
            ensure!(hi <= 85 && lo < hi, "Require resume < stop <= 85 C");
            Ok((hi, lo))
        })
        .collect()
}
pub fn adapt(duty: u32, temp: Option<u32>, high: u32) -> u32 {
    match temp {
        Some(t) if t.saturating_add(2) >= high => duty.saturating_sub(10).max(10),
        Some(t) if t.saturating_add(6) < high => (duty + 5).min(100),
        _ => duty,
    }
}
#[derive(Default)]
pub struct Audit {
    pub eligible: u64,
    pub fee: u64,
    pub exempt: u64,
    pub best: f64,
    pub current_fee: bool,
    pub paying: bool,
    pub start: u64,
}
impl Audit {
    pub fn add(&mut self, total: u64) {
        let n = total.saturating_sub(self.start);
        if self.current_fee {
            self.fee += n
        } else if self.paying {
            self.eligible += n
        } else {
            self.exempt += n
        }
        self.start = total;
    }
    pub fn view(&self) -> Value {
        json!({"user_work":self.eligible,"fee_work":self.fee,"exempt_work":self.exempt,"percent":100.*self.fee as f64/(self.fee+self.eligible).max(1) as f64})
    }
}

pub fn efficiency(good: u64, bad: u64, stale: u64) -> Option<f64> {
    let total = good + bad + stale;
    (total > 0).then(|| 100.0 * good as f64 / total as f64)
}
pub fn percent(v: Option<f64>) -> String {
    v.map_or_else(|| "--".into(), |n| format!("{n:.2}%"))
}
pub fn pool_line(blocks: Option<u64>, rate: Option<f64>) -> String {
    let count = blocks.map_or_else(|| "--".into(), |n| n.to_string());
    let speed = match rate {
        Some(n) if n >= 1e9 => format!("{:.3} GH/s", n / 1e9),
        Some(n) if n >= 1e6 => format!("{:.2} MH/s", n / 1e6),
        Some(n) if n >= 1e3 => format!("{:.2} kH/s", n / 1e3),
        Some(n) => format!("{n:.1} H/s"),
        None => "--".into(),
    };
    format!("Blocks Found {count}   Pool 15m {speed}")
}
#[derive(Default, Clone)]
struct Found {
    since: u64,
    hashes: std::collections::HashSet<String>,
}
impl Found {
    fn page(&mut self, v: &Value, login: &str, worker: &str) -> Option<bool> {
        let items = v["blocks"].as_array()?;
        let mut older = false;
        for b in items {
            if b["time_ms"].as_u64()? < self.since {
                older = true;
                continue;
            }
            let who = b["worker"].as_str()?;
            if who == login || who == worker {
                let hash = b["hash"].as_str().filter(|h| !h.is_empty())?;
                self.hashes.insert(hash.to_owned());
            }
        }
        Some(older || !v["more_blocks"].as_bool()?)
    }
}

#[derive(Default)]
pub struct Account {
    found: Arc<Mutex<Found>>,

    cache: Arc<Mutex<Option<(Instant, Value)>>>,
    last: Option<Instant>,
    pub active: bool,
    pub address: String,
    pub mode: String,
}
impl Account {
    pub fn select(&mut self, active: bool, mode: &str) {
        if active != self.active || mode != self.mode {
            self.cache = Default::default();
            self.found = Default::default();
            self.last = None;
            self.mode = mode.to_owned();
            self.active = active;
        }
    }
    pub fn refresh(&mut self, coin: &str, worker: &str) {
        if !self.active
            || self.address.is_empty()
            || self.last.is_some_and(|t| t.elapsed().as_secs() < 60)
        {
            return;
        }
        self.last = Some(Instant::now());
        let cache = self.cache.clone();
        let found = self.found.clone();

        {
            let mut f = found.lock().unwrap();
            if f.since == 0 {
                f.since = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_secs()
                    * 1000;
            }
        }
        let (coin, addr, worker, mode) = (
            coin.to_ascii_lowercase(),
            self.address.clone(),
            worker.to_owned(),
            self.mode.clone(),
        );
        tokio::spawn(async move {
            let _ = tokio::time::timeout(Duration::from_secs(15), async {
                let mut response = fetch(&coin, &addr, &mode, 0).await?;
                let mut data =
                    summary(&response, &addr, &worker).context("Missing pool workers")?;

                let at = Instant::now();
                let mut next = found.lock().unwrap().clone();
                let login = format!("{addr}.{worker}");
                let high = response["blocks"]
                    .as_array()
                    .and_then(|a| a.iter().filter_map(|b| b["time_ms"].as_u64()).max());
                // Pages are newest first. Keep an overlap for delayed block records.
                for page in 0..8 {
                    match next.page(&response, &login, &worker) {
                        Some(true) => {
                            data["blocks_found"] = json!(next.hashes.len());
                            next.since = next.since.max(high.unwrap_or(0).saturating_sub(120_000));
                            *found.lock().unwrap() = next;
                            break;
                        }
                        Some(false) if page < 7 => {
                            let Ok(more) = fetch(&coin, &addr, &mode, page + 1).await else {
                                break;
                            };
                            response = more;
                        }
                        _ => break,
                    }
                }
                *cache.lock().unwrap() = Some((at, data));
                Ok::<(), anyhow::Error>(())
            })
            .await;
        });
    }
    pub fn view(&self, local: f64) -> Value {
        if !self.active {
            return Value::Null;
        }
        let guard = self.cache.lock().unwrap();
        let Some((at, data)) = guard.as_ref() else {
            return Value::Null;
        };
        if at.elapsed().as_secs() > 150 {
            return Value::Null;
        }
        let mut v = data.clone();
        v["age_s"] = json!(at.elapsed().as_secs());
        if let Some(h) = v["hps_15m"].as_f64().filter(|_| local > 0.) {
            v["ratio_pct"] = json!(100. * h / local);
        }
        v
    }
}
fn summary(v: &Value, address: &str, worker: &str) -> Option<Value> {
    let workers = v["workers"].as_object()?;
    let rate = workers
        .get(&format!("{address}.{worker}"))
        .or_else(|| workers.get(worker))
        .and_then(|w| w["rate_15m"].as_f64());
    let last = v["payments"].as_array().and_then(|a| {
        a.iter()
            .filter(|p| p["status"] == "confirmed")
            .max_by_key(|p| p["created_ms"].as_u64())
    });
    Some(
        json!({"hps_15m":rate,"pending":v["balance"]["pending_atomic"].as_f64().map(|n|n/1e8),
 "available":v["balance"]["available_atomic"].as_f64().map(|n|n/1e8),
 "last_payout":last.and_then(|p|p["amount_atomic"].as_f64()).map(|n|n/1e8),
 "last_payout_ms":last.and_then(|p|p["created_ms"].as_u64())}),
    )
}
async fn fetch(coin: &str, address: &str, mode: &str, page: u32) -> Result<Value> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let api = crate::pool::Pool::parse_with("noncefoundry.online:443", true)?;
    let mut s = api.connect().await?;
    let body =
        json!({"address":address,"hours":24,"page":0,"block_page":page,"mode":mode,"worker":null})
            .to_string();
    let req=format!("POST /{coin}/api/miner HTTP/1.1\r\nHost: noncefoundry.online\r\nUser-Agent: {}\r\nContent-Type: application/json\r\nAccept: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",crate::AGENT,body.len());
    s.write_all(req.as_bytes()).await?;
    s.flush().await?;
    let mut buf = Vec::new();
    s.take(1048577).read_to_end(&mut buf).await?;
    ensure!(buf.len() <= 1048576, "Large response");
    decode(&buf)
}
fn decode(raw: &[u8]) -> Result<Value> {
    let i = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .context("Missing headers")?;
    let headers = std::str::from_utf8(&raw[..i])?.to_ascii_lowercase();
    ensure!(
        headers.split_whitespace().nth(1) == Some("200"),
        "Pool stats unavailable"
    );
    let mut body = &raw[i + 4..];
    let mut data = Vec::new();
    if headers.contains("transfer-encoding: chunked") {
        loop {
            let j = body
                .windows(2)
                .position(|w| w == b"\r\n")
                .context("Invalid chunk")?;
            let n = usize::from_str_radix(
                std::str::from_utf8(&body[..j])?.split(';').next().unwrap(),
                16,
            )?;
            body = &body[j + 2..];
            if n == 0 {
                break;
            }
            ensure!(
                n <= body.len().saturating_sub(2) && &body[n..n + 2] == b"\r\n",
                "Invalid chunk length"
            );
            data.extend_from_slice(&body[..n]);
            body = &body[n + 2..];
        }
        body = &data;
    }
    Ok(serde_json::from_slice(body)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn optional_pool_check() -> Result<()> {
        let Ok(address) = std::env::var("NFM_CHECK_PUBLIC_QTMC") else {
            return Ok(());
        };
        ensure!(crate::valid(&address), "Expected public address");
        let v = tokio::time::timeout(Duration::from_secs(12), fetch("qtmc", &address, "pplns", 0))
            .await??;
        let worker = v["workers"]
            .as_object()
            .context("workers")?
            .keys()
            .find_map(|s| s.strip_prefix(&format!("{address}.")))
            .context("no worker")?;
        Found::default()
            .page(&v, &format!("{address}.{worker}"), worker)
            .context("blocks")?;
        let data = summary(&v, &address, worker).context("summary")?;
        ensure!(
            data["hps_15m"].is_number()
                && data["pending"].is_number()
                && data["available"].is_number(),
            "Invalid data"
        );
        ensure!(!data.to_string().contains(&address), "Address in API");
        Ok(())
    }
    #[test]
    fn worker_blocks_and_metrics() {
        let mut f = Found {
            since: 100,
            ..Default::default()
        };
        let v = json!({"more_blocks":true,"blocks":[
            {"worker":"a.rig","hash":"one","time_ms":130,"status":"pending"},
            {"worker":"a.rig2","hash":"other","time_ms":120},
            {"worker":"b.rig","hash":"other2","time_ms":120}]});
        assert_eq!(f.page(&v, "a.rig", "rig"), Some(false));
        let next = json!({"more_blocks":true,"blocks":[
            {"worker":"a.rig","hash":"one","time_ms":130,"status":"confirmed"},
            {"worker":"rig","hash":"two","time_ms":110},
            {"worker":"rig","hash":"old","time_ms":99}]});
        assert_eq!(f.page(&next, "a.rig", "rig"), Some(true));
        assert_eq!(f.hashes.len(), 2);
        assert_eq!(f.page(&json!({}), "a.rig", "rig"), None);
        assert_eq!(efficiency(0, 0, 0), None);
        assert_eq!(percent(efficiency(98, 1, 1)), "98.00%");
        assert_eq!(
            pool_line(Some(2), Some(1.5e9)),
            "Blocks Found 2   Pool 15m 1.500 GH/s"
        );
    }
    #[test]
    fn pool_data() {
        let v = json!({"workers":{"account.rig":{"rate_15m":200}},"balance":{"pending_atomic":250000000},"payments":[{"status":"confirmed","amount_atomic":123000000,"created_ms":2},{"status":"queued","amount_atomic":20,"created_ms":3}]});
        let s = summary(&v, "account", "rig").unwrap();
        assert_eq!(s["pending"], 2.5);
        assert_eq!(s["last_payout"], 1.23);
        assert_eq!(s["hps_15m"], 200.);
        assert!(summary(&v, "account", "other").unwrap()["hps_15m"].is_null());
        assert_eq!(
            decode(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\n{}\r\n0\r\n\r\n")
                .unwrap(),
            json!({})
        );
    }
    #[test]
    fn windows() {
        let t = Instant::now();
        let h = [
            (t, 0),
            (t + Duration::from_secs(600), 600),
            (t + Duration::from_secs(840), 1080),
        ]
        .into();
        let end = t + Duration::from_secs(900);
        assert_eq!(delta(&h, end, 1260, 60), 3.);
        assert_eq!(delta(&h, end, 1260, 300), 2.2);
        assert_eq!(delta(&h, end, 1260, 900), 1.4);
    }
    #[test]
    fn audit() {
        let mut a = Audit::default();
        a.add(500);
        a.paying = true;
        a.add(599);
        a.current_fee = true;
        a.add(600);
        assert_eq!(a.view()["percent"], 1.);
        assert_eq!(a.exempt, 500);
    }
    #[test]
    fn heat() {
        assert!(limits("86", "75", 1).is_err());
        assert!(limits("80,81", "81", 2).is_err());
        assert_eq!(adapt(85, Some(79), 80), 75);
        assert_eq!(adapt(95, Some(55), 80), 100);
        assert_eq!(adapt(90, None, 85), 90);
    }
}
