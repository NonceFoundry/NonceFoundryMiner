use std::{
    io::{self, Write},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
#[cfg(windows)]
mod amd;

#[derive(Default, Clone, Copy)]
struct Reading {
    temp: Option<u32>,
    power: Option<u32>,
}
fn nvidia(text: &str) -> Vec<(u32, Reading)> {
    text.lines()
        .filter_map(|line| {
            let mut v = line.split(',').map(str::trim);
            let bus = u32::from_str_radix(v.next()?.rsplit(':').nth(1)?, 16).ok()?;
            let number = |x: &str| {
                x.parse::<f64>()
                    .ok()
                    .filter(|n| n.is_finite() && *n >= 0.)
                    .map(|n| n.round() as u32)
            };
            Some((
                bus,
                Reading {
                    temp: number(v.next()?),
                    power: number(v.next()?),
                },
            ))
        })
        .collect()
}
#[cfg(target_os = "linux")]
fn linux_amd(bus: u32) -> Reading {
    let mut reading = Reading::default();
    let Ok(devices) = std::fs::read_dir("/sys/bus/pci/devices") else {
        return reading;
    };
    for d in devices.flatten() {
        let name = d.file_name();
        let Some(id) = name.to_str().and_then(|s| s.split(':').nth(1)) else {
            continue;
        };
        if u32::from_str_radix(id, 16) != Ok(bus) {
            continue;
        }
        let Ok(dirs) = std::fs::read_dir(d.path().join("hwmon")) else {
            continue;
        };
        for dir in dirs.flatten() {
            let get = |key: &str| std::fs::read_to_string(dir.path().join(key)).ok();
            if get("name").is_none_or(|n| n.trim() != "amdgpu") {
                continue;
            }
            let val = |key: &str, scale: f64| {
                get(key)?
                    .trim()
                    .parse::<u64>()
                    .ok()
                    .map(|n| (n as f64 / scale).round() as u32)
            };
            reading.temp = val("temp1_input", 1000.);
            reading.power = val("power1_average", 1e6).or_else(|| val("power1_input", 1e6));
        }
    }
    reading
}
struct Row {
    id: usize,
    name: String,
    bus: Option<u32>,
    nv: bool,
    rate: f64,
    good: u64,
    bad: u64,
    timing: (u64,u128,u128),
    limits:(u32,u32),
    summary:([f64;3],f64),
    blocks: Option<u64>,
    pool_rate: Option<f64>,
    status: String,
    updated: Instant,
    sensor: Reading,
    cooling: bool,
    paused: bool,
}
pub struct Board {
    rows: Mutex<Vec<Row>>,
    started: Instant,
    title: String,
    color: bool,
    interval: Duration,
    last: Mutex<Option<Instant>>,
    log: Mutex<String>,
}
fn thermal(previous: bool, temp: Option<u32>,(hi,lo):(u32,u32)) -> bool {
    match temp {
        Some(t) if t>=hi => true,
        Some(t) if t<=lo => false,
        _ => previous,
    }
}
impl Board {
    pub fn multiple(&self) -> bool {
        self.rows.lock().unwrap().len() > 1
    }
    pub fn pause(&self, id: usize) -> Option<&'static str> {
        if crate::monitor::PAUSED.load(std::sync::atomic::Ordering::Relaxed){return Some("Paused");}
        self.rows
            .lock()
            .unwrap()
            .iter()
            .find(|r| r.id == id)
            .and_then(|r| {
                if r.cooling {
                    Some("Cooling")
                } else if r.paused {
                    Some("Paused")
                } else {
                    None
                }
            })
    }
    pub fn new(
        cards: Vec<(usize, String, Option<u32>, bool)>,
        title: String,
        color: bool,
        interval: u64,
    ) -> Arc<Self> {
        for (id, _, bus, nv) in &cards {
            crate::clocks::apply(*id, *bus, *nv);
        }
        let rows = cards
            .into_iter()
            .map(|(id, name, bus, nv)| Row {
                id,
                name: crate::clean(&name)
                    .replace("NVIDIA GeForce ", "")
                    .replace("AMD Radeon ", ""),
                bus,
                nv,
                rate: 0.,
                good: 0,
                bad: 0,
                timing: (0,0,0),
                limits:(85,75),
                summary:([0.;3],0.), blocks:None, pool_rate:None,
                status: "Starting".into(),
                updated: Instant::now(),
                sensor: Reading::default(),
                cooling: false,
                paused: false,
            })
            .collect();
        Arc::new(Self {
            rows: Mutex::new(rows),
            started: Instant::now(),
            title,
            color,
            interval: Duration::from_secs(if color { 1 } else { interval }),
            last: Mutex::new(None),
            log: Mutex::new(String::new()),
        })
    }
    pub fn thresholds(&self,limits:&std::collections::HashMap<usize,(u32,u32)>){
        for row in self.rows.lock().unwrap().iter_mut(){row.limits=limits[&row.id];}
    }
    pub fn monitor(self: &Arc<Self>) {
        let weak = Arc::downgrade(self);
        let control = std::env::var_os("NFM_CONTROL_DIR").map(std::path::PathBuf::from);
        let rows = self.rows.lock().unwrap();
        let has_nv = rows.iter().any(|r| r.nv);
        let has_amd = rows.iter().any(|r| !r.nv);
        std::thread::spawn(move || {
            while weak.strong_count() > 0 {
                let tick = Instant::now();
                let mut samples = Vec::new();
                if has_nv {
                    #[cfg(windows)]
                    let mut cmd = std::process::Command::new(r"C:\Windows\System32\nvidia-smi.exe");
                    #[cfg(not(windows))]
                    let mut cmd = std::process::Command::new("/usr/bin/nvidia-smi");
                    #[cfg(windows)]
                    {
                        use std::os::windows::process::CommandExt;
                        cmd.creation_flags(0x08000000);
                    }
                    if let Ok(out) = cmd
                        .args([
                            "--query-gpu=pci.bus_id,temperature.gpu,power.draw",
                            "--format=csv,noheader,nounits",
                        ])
                        .output()
                    {
                        samples = nvidia(&String::from_utf8_lossy(&out.stdout));
                    }
                }
                #[cfg(windows)]
                if has_amd {
                    samples.extend(amd::read().unwrap_or_default());
                }
                let Some(board) = weak.upgrade() else { break };
                {
                    let mut rows = board.rows.lock().unwrap();
                    for row in rows.iter_mut() {
                        row.sensor = Reading::default();
                        let Some(bus) = row.bus else { continue };
                        #[cfg(target_os = "linux")]
                        if has_amd && !row.nv {
                            row.sensor = linux_amd(bus);
                            continue;
                        }
                        let mut matched = samples.iter().filter(|(b, _)| *b == bus);
                        if let Some((_, r)) = matched.next() {
                            if matched.next().is_none() {
                                row.sensor = *r;
                            }
                        }
                    }
                }
                {
                    let mut rows = board.rows.lock().unwrap();
                    for row in rows.iter_mut() {
                        if let Some(dir) = &control {
                            row.paused = dir.join(format!("gpu-{}.pause", row.id)).is_file();
                        }
                        let pause = thermal(row.cooling, row.sensor.temp,row.limits);
                        if pause != row.cooling {
                            row.cooling = pause;
                            board.event(
                                row.id,
                                if pause {
                                    "Temperature limit reached, cooling"
                                } else {
                                    "Temperature normal, resuming"
                                },
                            );
                        }
                    }
                }
                drop(board);
                std::thread::sleep(Duration::from_secs(1).saturating_sub(tick.elapsed()));
            }
        });
    }
    pub fn event(&self, id: usize, line: &str) {
        *self.log.lock().unwrap() = format!("GPU {id}  {line}");
        if !self.color {
            println!("[GPU {id}] {line}");
        }
    }
    pub fn sensors(&self,id:usize)->(Option<u32>,Option<u32>){
        self.rows.lock().unwrap().iter().find(|r|r.id==id).map(|r|(r.sensor.temp,r.sensor.power)).unwrap_or_default()
    }
    pub fn shares(&self,id:usize,stale:u64,last:u128,avg:u128,rates:[f64;3],best:f64,blocks:Option<u64>,pool_rate:Option<f64>){
        if let Some(row)=self.rows.lock().unwrap().iter_mut().find(|r|r.id==id){row.timing=(stale,last,avg);row.summary=(rates,best);row.blocks=blocks;row.pool_rate=pool_rate;}
    }
    pub fn update(&self, id: usize, rate: f64, good: u64, bad: u64, status: &str) {
        let mut rows = self.rows.lock().unwrap();
        if let Some(row) = rows.iter_mut().find(|r| r.id == id) {
            if self.title.ends_with("Benchmark") || matches!(status,"Failed"|"Stopped"){
                crate::control::report(serde_json::json!({"idx":id,"kind":"GPU","coin":self.title.split_whitespace().next(),"state":status,"hps":rate*1e6,"temp_c":row.sensor.temp,"watts":row.sensor.power,"intensity":crate::control::duty()}));
            }
            row.rate = rate;
            row.good = good;
            row.bad = bad;
            row.status = status.into();
            row.updated = Instant::now();
        }
    }
    pub fn tick(&self, force: bool) {
        let mut last = self.last.lock().unwrap();
        if !force && last.is_some_and(|t| t.elapsed() < self.interval) {
            return;
        }
        let clear = last.is_none();
        *last = Some(Instant::now());
        let (w, h) = if self.color {
            crate::dashboard::dimensions()
        } else {
            (112, usize::MAX)
        };
        let body = self.render(w, h);
        let mut out = io::stdout().lock();
        if self.color {
            if clear {
                let _ = write!(out, "\x1b[2J");
            }
            let _ = write!(out, "\x1b[H{body}\x1b[J{}", if force { "\r\n" } else { "" });
        } else {
            let _ = writeln!(out, "{body}");
        }
        let _ = out.flush();
    }
    fn render(&self, width: usize, height: usize) -> String {
        let w = width.clamp(40, 112);
        let rows = self.rows.lock().unwrap();
        let narrow = w < 73;
        let mut lines = Vec::new();
        let mut line = |tone: &str, text: String| {
            let text: String = text.chars().take(w).collect();
            lines.push(if self.color {
                format!("\x1b[{tone}m{text:<w$}\x1b[0m\x1b[K")
            } else {
                text
            });
        };
        let elapsed = self.started.elapsed().as_secs();
        line(
            "1;30;106",
            format!(
                " NonceFoundry  |  {} GPU  |  {}  |  {}",
                rows.len(),
                crate::dashboard::clock(elapsed),
                self.title
            ),
        );
        let rate = |r: &Row| {
            if r.paused || r.cooling || r.updated.elapsed().as_secs() > 5 {
                0.
            } else {
                r.rate
            }
        };
        let total: f64 = rows.iter().map(rate).sum();
        let good: u64 = rows.iter().map(|r| r.good).sum();
        let bad: u64 = rows.iter().map(|r| r.bad).sum();
        let stale:u64=rows.iter().map(|r|r.timing.0).sum();
        let power: Option<u32> = rows.iter().map(|r| r.sensor.power).sum();
        let speed = |v: f64| {
            if v >= 1000. {
                format!("{:.3} GH/s", v / 1000.)
            } else {
                format!("{v:.2} MH/s")
            }
        };
        let val = |v: Option<u32>, unit: &str| v.map_or("--".into(), |x| format!("{x}{unit}"));
        line(
            "1;92",
            format!(" Total  {}    Power {}", speed(total), val(power, "W")),
        );
        let rule = "-".repeat(w);
        line("90", rule.clone());
        let columns = |eff: &str,
                       id: String,
                       name: &str,
                       speed: &str,
                       temp: &str,
                       watts: &str,
                       a: &str,
                       r: &str,
                       state: &str| {
            if narrow {
                format!("{id:>3} {speed:>12} {temp:>4} {watts:>5} {a:>6} {r:>4}")
            } else {
                let extra = if w >= 91 {
                    format!("{eff:>9} ")
                } else {
                    String::new()
                };
                format!(" {id:>3}  {name:<16.16} {speed:>12} {temp:>5} {watts:>6} {a:>9} {r:>8}  {extra}{state}")
            }
        };
        line(
            "96",
            columns(
                "MH/s/W",
                "GPU".into(),
                "MODEL",
                if self.title.ends_with("Benchmark") {
                    "SPEED"
                } else {
                    "SPEED 10s"
                },
                "TEMP",
                "POWER",
                if narrow { "A" } else { "ACCEPTED" },
                if narrow { "R" } else { "REJECTED" },
                "STATE",
            ),
        );
        let per = if self.color {
            height.saturating_sub(11).max(1)
        } else {
            rows.len().max(1)
        };
        let pages = rows.len().div_ceil(per).max(1);
        let page = (elapsed / 5) as usize % pages;
        for row in rows.iter().skip(page * per).take(per) {
            let state = if row.status == "Failed" {
                "Failed"
            } else if row.cooling {
                "Cooling"
            } else if row.paused {
                "Paused"
            } else if row.updated.elapsed().as_secs() > 5 {
                "No data"
            } else {
                &row.status
            };
            let detail=if self.title.ends_with("Benchmark") {state.to_string()} else {format!("{state} S{} {}/{}ms",row.timing.0,row.timing.1,row.timing.2)};
            let tone = if row.sensor.temp.is_some_and(|v| v >= 85) {
                "91"
            } else if state == "Mining" || state == "Bench" {
                "97"
            } else {
                "93"
            };
            line(
                tone,
                columns(
                    &row.sensor
                        .power
                        .filter(|p| *p > 0)
                        .map(|p| format!("{:.2}", rate(row) / p as f64))
                        .unwrap_or_else(|| "--".into()),
                    row.id.to_string(),
                    &row.name,
                    &speed(rate(row)),
                    &val(row.sensor.temp, "C"),
                    &val(row.sensor.power, "W"),
                    &row.good.to_string(),
                    &row.bad.to_string(),
                    &detail,
                ),
            );
        }
        line("90", rule);
        line(
            if bad == 0 { "92" } else { "93" },
            format!(
                " Accepted {good}    Rejected {bad}    Stale {stale}    Page {}/{}",
                page + 1,
                pages
            ),
        );
        if !self.title.ends_with("Benchmark") {
            let speeds=[0,1,2].map(|i|speed(rows.iter().map(|r|r.summary.0[i]).sum::<f64>()/1e6));
            let best=rows.iter().map(|r|r.summary.1).fold(0.,f64::max);
            let blocks=rows.iter().map(|r|r.blocks).sum();
            let pool_rate=rows.iter().map(|r|r.pool_rate).sum();
            let pct=crate::monitor::percent(crate::monitor::efficiency(good,bad,stale));
            line("97",format!(" 1/5/15m {} / {} / {}",speeds[0],speeds[1],speeds[2]));
            line("97",format!(" Best Share {best:.3e}   Efficiency {pct}"));
            line("96",format!(" {}",crate::monitor::pool_line(blocks,pool_rate)));
        }
        line("97", format!(" {}", self.log.lock().unwrap()));
        lines.join("\r\n")
    }
}
pub fn preview(coin: &str) {
    let b = Board::new(
        vec![
            (0, "RTX 5090".into(), Some(1), true),
            (1, "RTX 4070 Ti".into(), Some(2), true),
            (2, "RX 9070 XT".into(), Some(3), false),
        ],
        format!("{coin} / DEMO"),
        crate::colors(),
        1,
    );
    for (i, r) in b.rows.lock().unwrap().iter_mut().enumerate() {
        r.rate = [7210., 3250., 1740.][i];
        r.blocks=Some([1,0,0][i]);
        r.pool_rate=Some(r.rate*0.99e6);
        r.summary=([r.rate*1e6;3],1.24e10);
        r.good = [123, 61, 34][i];
        r.bad = [0, 1, 0][i];
        r.status = "Mining".into();
        r.sensor = Reading {
            temp: Some([62, 59, 61][i]),
            power: Some([480, 205, 272][i]),
        };
    }
    *b.log.lock().unwrap() = "Example data only".into();
    println!("{}", b.render(96, 24));
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn individual_pause() {
        let b = Board::new(
            vec![
                (0, "GPU".into(), Some(1), true),
                (1, "GPU".into(), Some(2), true),
            ],
            "QTMC".into(),
            false,
            1,
        );
        b.update(0, 2000., 2, 0, "Mining");
        b.update(1, 3000., 3, 0, "Mining");
        b.rows.lock().unwrap()[0].paused = true;
        assert_eq!(b.pause(0), Some("Paused"));
        assert_eq!(b.pause(1), None);
        assert!(b.render(96, 24).contains("Total  3.000 GH/s"));
        b.rows.lock().unwrap()[0].cooling = true;
        assert_eq!(b.pause(0), Some("Cooling"));
    }
    #[test]
    fn thermal_hysteresis() {
        assert!(!thermal(false, None,(85,75)));
        assert!(thermal(false, Some(85),(85,75)));
        assert!(thermal(true, None,(85,75)));
        assert!(thermal(true, Some(76),(85,75)));
        assert!(!thermal(true, Some(75),(85,75)));
    }
    #[test]
    fn pci_and_missing_sensors() {
        let data = nvidia("00000000:0A:00.0, 60, 200.51\n00000000:11:00.0, 63, [N/A]\ninvalid");
        assert_eq!(data.len(), 2);
        assert_eq!((data[0].0, data[0].1.power), (10, Some(201)));
        assert_eq!(
            (data[1].0, data[1].1.temp, data[1].1.power),
            (17, Some(63), None)
        );
    }
    #[test]
    fn combined_table() {
        let b = Board::new(
            vec![
                (2, "RTX 4080".into(), Some(8), true),
                (0, "RTX 4080".into(), Some(1), true),
            ],
            "QTMC".into(),
            false,
            1,
        );
        b.update(0, 3500., 7, 0, "Mining");
        b.update(2, 3400., 8, 1, "Mining");
        b.rows.lock().unwrap()[0].sensor = Reading {
            temp: Some(59),
            power: Some(228),
        };
        b.shares(0,0,12,10,[0.;3],22.,Some(1),Some(3e9));
        assert!(b.render(96,24).contains("Blocks Found --"));
        b.shares(2,0,10,9,[0.;3],10.,Some(2),Some(4e9));
        for width in [48, 80, 112] {
            let frame = b.render(width, 24);
            assert!(frame.contains("Blocks Found 3   Pool 15m 7.000 GH/s"));
            assert!(frame.contains("Best Share 2.200e1") && frame.contains("Efficiency 93.75%"));
            assert!(frame.lines().all(|l| l.len() <= width));
            assert!(
                frame.contains("6.900 GH/s")
                    && frame.contains("Accepted 15")
                    && frame.contains("Rejected 1")
            );
            assert!(frame.contains("Power --") && frame.contains("59C") && frame.contains("228W"));
        }
        let mut rows = b.rows.lock().unwrap();
        rows[1].sensor.power = Some(212);
        rows[0].updated = Instant::now() - Duration::from_secs(8);
        drop(rows);
        let frame = b.render(100, 24);
        assert!(
            frame.contains("3.500 GH/s") && frame.contains("No data") && frame.contains("440W")
        );
    }
}
