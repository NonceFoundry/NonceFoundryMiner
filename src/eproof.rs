//! EPROOF pools: work and shares over HTTP, one request per connection.
use super::{clean, sleep, AGENT, WAIT};
use crate::{
    gpu::{difficulty_target, Gpu, Work},
    pool::Pool,
    Stats,
};
use anyhow::{bail, ensure, Context, Result};
use serde_json::Value;
use std::{
    hash::{BuildHasher, Hasher},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    sync::{mpsc, Semaphore},
    time::timeout,
};

/// The pool sets the top 24 bits of a nonce and the miner the rest.
const NONCE_BITS: u32 = 40;
const POLL: Duration = Duration::from_secs(2);
/// Mining goes on with the last work for this long while the pool is silent.
const SILENCE: Duration = Duration::from_secs(30);
const MAX_REPLY: usize = 64 * 1024;

pub fn valid_address(a: &str) -> bool {
    use sha3::{Digest, Sha3_256};
    let Some(rest) = a.strip_prefix("ep").or_else(|| a.strip_prefix("tep")) else {
        return false;
    };
    if rest.len() != 72 || rest.bytes().any(|b| b.is_ascii_uppercase()) {
        return false;
    }
    let Ok(raw) = hex::decode(rest) else {
        return false;
    };
    let sum = Sha3_256::new()
        .chain_update(b"\x19eonproof/address-checksum")
        .chain_update(&raw[..32])
        .finalize();
    sum[..4] == raw[32..]
}

/// The status code and the JSON body of one reply.
async fn call(pool: &Pool, method: &str, path: &str, body: &str) -> Result<(u16, Value)> {
    timeout(WAIT, async {
        let mut s = pool.connect().await?;
        let request = format!(
            "{method} {path} HTTP/1.1\r\nHost: {}:{}\r\nUser-Agent: {AGENT}\r\nAccept: application/json\r\n\
             Content-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            pool.host,
            pool.port,
            body.len()
        );
        s.write_all(request.as_bytes()).await?;
        s.flush().await?;
        let mut raw = Vec::new();
        let mut buf = [0u8; 4096];
        loop {
            if let Some(reply) = parse(&raw)? {
                return Ok(reply);
            }
            let n = s.read(&mut buf).await?;
            ensure!(n > 0, "Incomplete reply from the pool");
            raw.extend_from_slice(&buf[..n]);
            ensure!(raw.len() <= MAX_REPLY, "Oversized reply from the pool");
        }
    })
    .await
    .context("Pool timed out")?
}
/// None until the whole reply is there.
fn parse(raw: &[u8]) -> Result<Option<(u16, Value)>> {
    let Some(end) = raw.windows(4).position(|w| w == b"\r\n\r\n") else {
        return Ok(None);
    };
    let head = std::str::from_utf8(&raw[..end])?;
    let code = head
        .strip_prefix("HTTP/1.")
        .and_then(|s| s.split(' ').nth(1))
        .context("Not an EPROOF pool")?
        .parse()?;
    let length: usize = head
        .lines()
        .filter_map(|l| l.split_once(':'))
        .find(|(k, _)| k.eq_ignore_ascii_case("content-length"))
        .context("Pool reply has no length")?
        .1
        .trim()
        .parse()?;
    ensure!(length <= MAX_REPLY, "Oversized reply from the pool");
    let body = &raw[end + 4..];
    if body.len() < length {
        return Ok(None);
    }
    // Refusals may come as plain text.
    let value = serde_json::from_slice(&body[..length])
        .unwrap_or_else(|_| Value::from(String::from_utf8_lossy(&body[..length]).into_owned()));
    Ok(Some((code, value)))
}
fn why(code: u16, v: &Value) -> String {
    clean(v["error"].as_str().or(v.as_str()).unwrap_or(&format!("HTTP {code}")))
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Job {
    header: [u8; 160],
    share: u64,
    prefix: u64,
}
impl Job {
    fn read(v: &Value) -> Result<Self> {
        let mut raw = [0u8; 168];
        hex::decode_to_slice(v["header"].as_str().context("no header")?, &mut raw)
            .context("Invalid block header")?;
        let share = v["share_difficulty"].as_u64().context("no share difficulty")?;
        ensure!(share >= 1 << 12, "Share difficulty too low for a GPU");
        let prefix: u64 = v["nonce_prefix"].as_str().context("no nonce prefix")?.parse()?;
        ensure!(prefix << (64 - NONCE_BITS) == 0, "Invalid nonce prefix");
        Ok(Self { header: raw[..160].try_into()?, share, prefix })
    }
    fn number(&self, at: usize) -> u64 {
        u64::from_be_bytes(self.header[at..at + 8].try_into().unwrap())
    }
    fn height(&self) -> u64 {
        self.number(8)
    }
    fn difficulty(&self) -> u64 {
        self.number(120)
    }
}
async fn fetch(pool: &Pool, path: &str) -> Result<Job> {
    let (code, v) = call(pool, "GET", path, "").await?;
    ensure!(code == 200, "{}", why(code, &v));
    Job::read(&v)
}

enum Verdict {
    /// Names the block, if the share was one.
    Accepted(Option<String>),
    Rejected(String),
}
/// A share may be a block, so a pool that did not answer is asked again.
async fn submit(pool: &Pool, header: &str) -> Verdict {
    let mut last = String::new();
    for attempt in 0..4u64 {
        if attempt > 0 {
            sleep(Duration::from_millis(500 << attempt)).await;
        }
        match call(pool, "POST", "/share", header).await {
            Ok((200, v)) => return Verdict::Accepted(v["block"].as_str().map(clean)),
            Ok((code, v)) => {
                last = why(code, &v);
                if attempt > 0 && last.contains("already") {
                    return Verdict::Accepted(None);
                }
                if code < 500 && code != 429 {
                    break;
                }
            }
            Err(e) => last = clean(&e.to_string()),
        }
    }
    Verdict::Rejected(last)
}

enum Reply {
    Job(Result<Job>),
    Share(Verdict, Instant, f64),
}

pub async fn available(pool:&Pool,login:&str)->bool{
    let (address,worker)=login.split_once('.').unwrap_or((login,""));
    matches!(call(pool,"GET","/status","").await,Ok((200,v)) if v.get("pool").is_some())
        && fetch(pool,&format!("/work/{address}?worker={worker}")).await.is_ok()
}
pub async fn session(
    g: &mut Gpu,
    login: &str,
    stats: &mut Stats,
    stop: &AtomicBool,
    pool: &Pool,
    budget: u64,
) -> Result<()> {
    let start = stats.work;
    let (address, worker) = login.split_once('.').unwrap_or((login, ""));
    let path: Arc<str> = format!("/work/{address}?worker={worker}").into();
    let pool = Arc::new(pool.clone());
    let (code, about) = call(&pool, "GET", "/status", "").await?;
    ensure!(code == 200, "{}", why(code, &about));
    stats.event(&format!(
        "Connected / {} / {} / pool fee {}%",
        clean(about["pool"].as_str().unwrap_or("EPROOF pool")),
        clean(about["network"].as_str().unwrap_or("?")),
        about["fee_percent"].as_f64().map_or("?".into(), |f| f.to_string())
    ));
    if let Some(mode) = about["mode"].as_str() {
        stats.event(&format!("Authorized / {}", clean(mode)));
    }
    let (tx, mut rx) = mpsc::unbounded_channel();
    let lanes = Arc::new(Semaphore::new(4));
    let mut job: Option<Job> = None;
    // Where the search began and how far it went within the miner's part of the nonce.
    let random_start = || std::hash::RandomState::new().build_hasher().finish() & (0xff << 32);
    let origin = if crate::control::scheduler::enabled(){0}else{stats.shared.as_ref().map_or_else(random_start, |a| *a.origin.get_or_init(random_start))};
    let mut done = 0u64;
    let mut pending = 0usize;
    let (mut asking, mut due, mut heard) = (false, Instant::now(), Instant::now());
    while !stop.load(Ordering::Relaxed) {
        let remaining = budget - (stats.work - start);
        if remaining == 0 && pending == 0 {
            break;
        }
        if !asking && due <= Instant::now() {
            asking = true;
            let (tx, pool, path) = (tx.clone(), pool.clone(), path.clone());
            tokio::spawn(async move {
                let _ = tx.send(Reply::Job(fetch(&pool, &path).await));
            });
        }
        while let Ok(reply) = rx.try_recv() {
            match reply {
                Reply::Job(Ok(next)) => {
                    asking = false;
                    due = Instant::now() + POLL;
                    heard = Instant::now();
                    if job == Some(next) {
                        continue;
                    }
                    g.load(Work::Eproof(next.header), difficulty_target(next.share)).context(crate::gpu::Failure)?;
                    done = 0;
                    stats.jobs += 1;
                    stats.diff = next.share as f64;
                    stats.diff_text = format!("{:.2}G", next.share as f64 / 1e9);
                    if stats.block != next.height() {
                        stats.event(&format!(
                            "NEW JOB    block {}   net diff {:.2}G",
                            next.height(),
                            next.difficulty() as f64 / 1e9
                        ));
                    }
                    stats.block = next.height();
                    job = Some(next);
                }
                Reply::Job(Err(e)) => {
                    asking = false;
                    due = Instant::now() + POLL;
                    if job.is_none() || heard.elapsed() > SILENCE {
                        bail!("{e}");
                    }
                }
                Reply::Share(verdict, at, weight) => {
                    pending -= 1;
                    stats.latency(at);
                    match verdict {
                        Verdict::Accepted(block) => {
                            if stats.donation {
                                stats.event("DEV ACCEPT");
                            } else {
                                stats.good += 1;
                                stats.credited += weight;
                                stats.event(&match &block {
                                    Some(b) => format!("ACCEPT #{}   BLOCK {}", stats.good, b.chars().take(16).collect::<String>()),
                                    None => format!("ACCEPT #{}   {} ms", stats.good, stats.ms),
                                });
                            }
                            if block.is_some() {
                                due = Instant::now();
                            }
                        }
                        Verdict::Rejected(_) if stats.donation => stats.event("DEV REJECT"),
                        Verdict::Rejected(e) => {
                            stats.reject(&e,None);
                        }
                    }
                }
            }
        }
        let paused = stats.gpu_pause();
        let ready = job.filter(|_| paused.is_none() && remaining > 0 && pending < 64 && done < 1 << NONCE_BITS);
        stats.show(
            &g.name,
            pending,
            match ready {
                Some(_) => "Mining",
                None if paused.is_some() => paused.unwrap(),
                None if job.is_none() => "Waiting for job",
                None => "Waiting for shares",
            },
        );
        let Some(j) = ready else {
            sleep(Duration::from_millis(50)).await;
            continue;
        };
        let (base, size) = if let Some(shared) = &stats.shared {
            let Some(span) = shared.claim(g.work, j.prefix, 1 << NONCE_BITS, g.batch, remaining)? else {
                done = 1 << NONCE_BITS;
                continue;
            };
            (j.prefix | ((span.0.wrapping_add(origin)) & ((1 << NONCE_BITS)-1)),span.1)
        } else {
            let low = (origin + done) & ((1 << NONCE_BITS) - 1);
            (j.prefix | low, crate::multi::chunk(low, 1 << NONCE_BITS, g.batch, remaining))
        };
        let hits = g.mining_scan(base, size).context(crate::gpu::Failure)?;
        done += size as u64;
        stats.work += size as u64;
        for n in hits {
            if !stats.donation {stats.audit.best=stats.audit.best.max(crate::monitor::difficulty(&g.work.hash(n)[..16]));}
            pending += 1;
            let header = format!("{}{n:016x}", hex::encode(j.header));
            let (tx, pool, lanes) = (tx.clone(), pool.clone(), lanes.clone());
            tokio::spawn(async move {
                let at = Instant::now();
                let _lane = lanes.acquire_owned().await;
                let _ = tx.send(Reply::Share(submit(&pool, &header).await, at, j.share as f64));
            });
        }
        tokio::task::yield_now().await;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    #[test]
    fn addresses_carry_a_checksum() {
        let good = "tepa7bad1a0d0cf0054b2a41881d451a44b0e441e8fc65a1ac38850323fed6cf128bb40c3e2";
        assert!(valid_address(good) && valid_address(&good[1..]));
        assert!(!valid_address(&good.replace("c3e2", "c3e3")));
        assert!(!valid_address(&good.to_uppercase()));
        assert!(!valid_address(&good[..70]) && !valid_address("ep") && !valid_address(""));
    }
    #[test]
    fn replies() {
        let whole = b"HTTP/1.1 200 OK\r\ncontent-length: 11\r\n\r\n{\"block\":1}";
        for cut in 0..whole.len() {
            assert!(parse(&whole[..cut]).unwrap().is_none(), "{cut}");
        }
        assert_eq!(parse(whole).unwrap().unwrap().1["block"], 1);
        let (code, v) = parse(b"HTTP/1.1 503 x\r\nContent-Length: 4\r\n\r\nbusy").unwrap().unwrap();
        assert_eq!((code, why(code, &v)), (503, "busy".into()));
        assert!(parse(b"{\"id\":1}\r\n\r\n").is_err());
        assert!(parse(b"HTTP/1.1 200 OK\r\nContent-Length: 99999999\r\n\r\n").is_err());
    }
    #[test]
    fn jobs() {
        let header = include_str!("eproof.txt").split_whitespace().next().unwrap();
        let mut v = serde_json::json!({"header":header,"share_difficulty":1<<28,"nonce_prefix":(5u64<<40).to_string()});
        let j = Job::read(&v).unwrap();
        assert_eq!((j.height(), j.difficulty(), j.prefix >> 40), (17892, 18953529969, 5));
        v["nonce_prefix"] = "7".into();
        assert!(Job::read(&v).is_err());
        v["nonce_prefix"] = "0".into();
        v["share_difficulty"] = 0.into();
        assert!(Job::read(&v).is_err());
    }
    /// A pool that answers each connection with the next of `replies`.
    async fn pretend(replies: Vec<&'static str>) -> (Pool, tokio::task::JoinHandle<Vec<String>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let pool = Pool::parse(&format!("stratum+tcp://{}", listener.local_addr().unwrap())).unwrap();
        let server = tokio::spawn(async move {
            let mut asked = Vec::new();
            for reply in replies {
                let (mut s, _) = listener.accept().await.unwrap();
                let mut buf = vec![0; 4096];
                let mut n = 0;
                while !buf[..n].ends_with(b"abc") {
                    n += s.read(&mut buf[n..]).await.unwrap();
                }
                asked.push(String::from_utf8_lossy(&buf[..n]).into_owned());
                s.write_all(reply.as_bytes()).await.unwrap();
            }
            asked
        });
        (pool, server)
    }
    #[tokio::test]
    async fn primary_needs_valid_work() {
        let listener=TcpListener::bind("127.0.0.1:0").await.unwrap();
        let pool=Pool::parse_with(&listener.local_addr().unwrap().to_string(),false).unwrap();
        let server=tokio::spawn(async move {
            let header=include_str!("eproof.txt").split_whitespace().next().unwrap();
            for diff in [0,1<<28] {
                for (path, body) in [
                    ("/status",serde_json::json!({"pool":"test"})),
                    ("/work/login?worker=rig",serde_json::json!({"header":header,"share_difficulty":diff,"nonce_prefix":"0"}))
                ] {
                    let mut stream=listener.accept().await.unwrap().0;
                    let mut raw=Vec::new();
                    while !raw.ends_with(b"\r\n\r\n") {raw.push(stream.read_u8().await.unwrap());}
                    assert!(raw.starts_with(format!("GET {path} ").as_bytes()));
                    let reply=format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",body.to_string().len());
                    stream.write_all(reply.as_bytes()).await.unwrap();
                }
            }
        });
        assert!(!available(&pool,"login.rig").await);
        assert!(available(&pool,"login.rig").await);
        server.await.unwrap();
    }
    #[tokio::test]
    async fn a_share_is_sent_again_until_it_is_answered() {
        let (pool, server) = pretend(vec![
            "HTTP/1.1 503 x\r\nContent-Length: 0\r\n\r\n",
            "",
            "HTTP/1.1 422 x\r\nContent-Length: 42\r\n\r\n{\"error\":\"this share was already counted\"} ",
        ])
        .await;
        assert!(matches!(submit(&pool, "abc").await, Verdict::Accepted(None)));
        let asked = server.await.unwrap();
        assert!(asked[0].starts_with("POST /share HTTP/1.1\r\n") && asked[0].contains(AGENT));
        let (pool, _server) = pretend(vec!["HTTP/1.1 422 x\r\nContent-Length: 17\r\n\r\n{\"error\":\"stale\"}"]).await;
        assert!(matches!(submit(&pool, "abc").await, Verdict::Rejected(e) if e == "stale"));
    }
}
