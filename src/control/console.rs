use super::*;
use std::fs::{File, OpenOptions};
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;

pub(super) struct Log {
    path: PathBuf,
    limit: u64,
    size: u64,
    file: Option<File>,
}
impl Log {
    pub(super) fn open(path: PathBuf, limit: u64) -> Result<Self> {
        ensure!(
            path.extension().is_some_and(|s| s == "log"),
            "Log filename must end in .log"
        );
        let file = OpenOptions::new().append(true).create(true).open(&path)?;
        let size = file.metadata()?.len();
        Ok(Self {
            path,
            limit,
            size,
            file: Some(file),
        })
    }
    fn backup(&self, n: usize) -> PathBuf {
        self.path.with_extension(format!("log.{n}"))
    }
    pub(super) fn append(&mut self, line: &str) -> Result<()> {
        if self.size + line.len() as u64 + 1 > self.limit {
            self.file.take();
            for i in (1..=3).rev() {
                let src = if i == 1 {
                    self.path.clone()
                } else {
                    self.backup(i - 1)
                };
                if src.exists() {
                    std::fs::rename(src, self.backup(i))?;
                }
            }
            self.file = Some(
                OpenOptions::new()
                    .create_new(true)
                    .write(true)
                    .open(&self.path)?,
            );
            self.size = 0;
        }
        writeln!(self.file.as_mut().context("Log closed")?, "{line}")?;
        self.size += line.len() as u64 + 1;
        Ok(())
    }
}
#[derive(Default)]
pub(super) struct Settings {
    pub paused: bool,
    pub adjust: i32,
    pub listeners: Vec<std::sync::mpsc::Sender<String>>,
}
pub(super) type Sender = Arc<Mutex<Settings>>;
pub(super) fn console(rows: Rows, stop: Arc<AtomicBool>, senders: Sender) {
    thread::spawn(move || {
        let mut paused = false;
        let mut sample = None;
        let help="S stats | G GPUs | P pause/resume | B 10s sample | +/- intensity | R reconnect | H help | Q quit (press Enter)";
        println!("{help}");
        for cmd in std::io::stdin().lock().lines().map_while(Result::ok) {
            let key = cmd.trim().to_ascii_lowercase();
            let send = match key.as_str() {
                "s" | "g" => {
                    let r = rows.lock().unwrap();
                    for (_, v) in r.values() {
                        if key == "g" && v["kind"] != "GPU" {
                            continue;
                        }
                        let num = |n: &Value| {
                            n.as_f64()
                                .map(|x| format!("{x:.2}"))
                                .unwrap_or_else(|| "--".into())
                        };
                        let label = |n: &Value| n.as_str().unwrap_or("--").to_owned();
                        let avg = &v["avg_hps"];
                        println!(
                            "{} {} #{} {} | {} H/s | 1/5/15m {} / {} / {} H/s",
                            label(&v["coin"]),
                            label(&v["kind"]),
                            v["idx"],
                            label(&v["state"]),
                            num(&v["hps"]),
                            num(&avg[0]),
                            num(&avg[1]),
                            num(&avg[2])
                        );
                        if v["kind"] == "GPU" {
                            println!(
                                "  Temp {} C | Power {} W | Intensity {}%",
                                num(&v["temp_c"]),
                                num(&v["watts"]),
                                num(&v["intensity"])
                            );
                        }
                        if v["accepted"].is_number() {
                            println!("  A/R/S {}/{}/{} | Best Share {} | RTT {} ms | Dev fee {} | Measured {}%",v["accepted"],v["rejected"],v["stale"],num(&v["best_share"]),v["latency_ms"],label(&v["fee_policy"]),num(&v["fee"]["percent"]));
                            println!("  {}   Efficiency {}",crate::monitor::pool_line(v["blocks_found"].as_u64(),v["pool_hps_15m"].as_f64()),crate::monitor::percent(v["efficiency_pct"].as_f64()));
                            if let Some(pool) = v.get("pool_stats").filter(|p| p.is_object()) {
                                println!("  Pool/local {}% | Pending {} | Available {} | Last payout {}",num(&pool["ratio_pct"]),pool["pending"],pool["available"],pool["last_payout"]);
                            }
                        }
                    }
                    continue;
                }
                "b" => {
                    if sample
                        .as_ref()
                        .is_some_and(|t: &Instant| t.elapsed().as_secs() < 10)
                    {
                        continue;
                    }
                    sample = Some(Instant::now());
                    let snapshot = rows.clone();
                    println!("Measuring active workers for 10 seconds");
                    thread::spawn(move || {
                        let mut speeds = BTreeMap::<String, (f64, u32)>::new();
                        for _ in 0..10 {
                            thread::sleep(Duration::from_secs(1));
                            for (k, (t, v)) in snapshot.lock().unwrap().iter() {
                                if t.elapsed().as_secs() > 2 {
                                    continue;
                                }
                                if let Some(h) =
                                    v["instant_hps"].as_f64().or_else(|| v["hps"].as_f64())
                                {
                                    let p =
                                        speeds.entry(format!("{} {}", v["coin"], k)).or_default();
                                    p.0 += h;
                                    p.1 += 1;
                                }
                            }
                        }
                        for (k, (total, n)) in speeds {
                            println!(
                                "Live benchmark {k} {:.2} H/s ({n} samples)",
                                total / n as f64
                            );
                        }
                    });
                    continue;
                }
                "p" => {
                    paused = !paused;
                    if paused {
                        "pause"
                    } else {
                        "resume"
                    }
                }
                "r" => "reconnect",
                "+" => "+",
                "-" => "-",
                "q" => {
                    stop.store(true, Ordering::Relaxed);
                    break;
                }
                _ => {
                    println!("{help}");
                    continue;
                }
            };
            println!("Command {send}");
            let mut state = senders.lock().unwrap();
            state.paused = paused;
            if send == "+" || send == "-" {
                state.adjust = (state.adjust + if send == "+" { 5 } else { -5 }).clamp(-99, 99);
            }
            state
                .listeners
                .retain(|tx| tx.send(send.to_owned()).is_ok());
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rotation() {
        let dir = std::env::temp_dir().join(format!(
            "nfm-log-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir(&dir).unwrap();
        let p = dir.join("rig.log");
        let mut log = Log::open(p.clone(), 4).unwrap();
        for i in 0..6 {
            log.append(&format!("abc{i}")).unwrap();
        }
        assert_eq!(
            std::fs::read_to_string(log.backup(1)).unwrap().trim(),
            "abc4"
        );
        assert!(!log.backup(4).exists());
        drop(log);
        for i in 1..=3 {
            std::fs::remove_file(p.with_extension(format!("log.{i}"))).unwrap();
        }
        std::fs::remove_file(p).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }
}
