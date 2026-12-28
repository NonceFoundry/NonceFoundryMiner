use super::Miner;
use std::time::{Duration, Instant};

// Sample completed user hashes only. A session owns its trial and restores
// the last confirmed setting if disconnected during a measurement.
pub struct Monitor<'a> {
    miner: &'a Miner,
    sample: Option<(Instant, u64)>,
    baseline: f64,
    low: u8,
    cooldown: u8,
    committed: usize,
    trial: Option<Trial>,
}

struct Trial {
    next: Vec<usize>,
    scores: Vec<(usize, f64)>,
    confirm: Option<(usize, f64)>,
}

impl<'a> Monitor<'a> {
    pub(super) fn new(miner: &'a Miner) -> Self {
        Self {
            miner,
            sample: None,
            baseline: 0.,
            low: 0,
            cooldown: 0,
            committed: miner.threads(),
            trial: None,
        }
    }

    pub fn tick(&mut self, now: Instant, hashes: u64) -> Option<String> {
        if !self.miner.adaptive {
            return None;
        }
        let (start, before) = *self.sample.get_or_insert((now, hashes));
        let elapsed = now.duration_since(start);
        let window = if self.trial.is_some() { 5 } else { 10 };
        if elapsed < Duration::from_secs(window) {
            return None;
        }
        self.sample = Some((now, hashes));
        if hashes <= before || elapsed > Duration::from_secs(window + 2) {
            self.low = 0;
            self.trial = None;
            self.miner.resize(self.committed);
            return None;
        }
        let rate = (hashes - before) as f64 / elapsed.as_secs_f64();
        if let Some(trial) = &mut self.trial {
            let count = self.miner.threads();
            if let Some((winner, reference)) = trial.confirm {
                if rate > reference * 1.03 {
                    self.committed = winner;
                    self.baseline = rate;
                } else {
                    self.baseline = reference;
                }
            } else {
                trial.scores.push((count, rate));
                if let Some(next) = trial.next.pop() {
                    self.miner.resize(next);
                    return Some(format!("CPU tuning / {next} threads"));
                }
                // Compare against a fresh control after the sweep, so a
                // temporary slowdown ending mid-trial cannot win by itself.
                let (winner, peak) = trial
                    .scores
                    .iter()
                    .copied()
                    .max_by(|a, b| a.1.total_cmp(&b.1))?;
                if peak > rate * 1.03 {
                    trial.confirm = Some((winner, rate));
                    self.miner.resize(winner);
                    return Some(format!("CPU checking / {winner} threads"));
                }
                self.baseline = rate;
            }
            self.trial = None;
            self.cooldown = 12;
            self.miner.resize(self.committed);
            return Some(format!(
                "CPU selected / {} threads / {:.0} H/s",
                self.committed, self.baseline
            ));
        }
        if self.cooldown > 0 {
            self.cooldown -= 1;
        }
        if self.baseline == 0. || rate >= self.baseline * 0.9 {
            self.low = 0;
            self.baseline = if self.baseline == 0. {
                rate
            } else {
                0.8 * self.baseline + 0.2 * rate
            };
            return None;
        }
        self.low += 1;
        if self.low < 3 || self.cooldown > 0 {
            return None;
        }
        self.low = 0;
        let n = self.committed;
        let mut next = vec![n];
        for candidate in [n + 2, n + 1, n.saturating_sub(2), n.saturating_sub(1)] {
            if (1..=self.miner.threads.len()).contains(&candidate) {
                next.push(candidate);
            }
        }
        if next.len() == 1 {
            return None;
        }
        let first = next.pop()?;
        self.trial = Some(Trial {
            next,
            scores: Vec::new(),
            confirm: None,
        });
        self.miner.resize(first);
        Some(format!("CPU rate down / testing {first} threads"))
    }
}
impl Drop for Monitor<'_> {
    fn drop(&mut self) {
        if self.trial.is_some() {
            self.miner.resize(self.committed);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cpu::{benchmark_work, Params};
    use std::{
        collections::HashSet,
        sync::{atomic::Ordering, Arc},
    };

    fn run(params: Params, count: usize) -> anyhow::Result<()> {
        let miner = Miner::adaptive(params, count, 0)?;
        if miner.threads.len() < count + 2 {
            return Ok(());
        }
        let mut monitor = miner.monitor();
        let mut time = Instant::now();
        let mut total = 0;
        let mut seen = HashSet::new();
        let mut lanes = [0u32; 256];
        monitor.tick(time, total);
        let mut generation = 0;
        // Hold the real job bytes constant across sessions. Each successful
        // hash is a share, including the first after a parked lane resumes.
        let mut batch = |seconds: u64, rate: u64, monitor: &mut Monitor| -> anyhow::Result<()> {
            generation += 1;
            let mut work = benchmark_work()?;
            let w = Arc::get_mut(&mut work).unwrap();
            w.target = [255; 32];
            w.generation = generation;
            let budget = seconds * rate;
            miner.begin(budget);
            miner.set(Some(work.clone()));
            for _ in 0..budget {
                let s = miner.shares.recv_timeout(Duration::from_secs(5))?;
                assert_eq!(s.generation, generation);
                let x = hex::decode(s.extranonce2)?;
                let k = x[0] as usize;
                assert_eq!(lanes[k], s.nonce);
                lanes[k] += 1;
                let mut header = work.job.header(&work.extranonce1, &x);
                header[76..].copy_from_slice(&s.nonce.to_le_bytes());
                assert!(seen.insert(header));
            }
            miner.set(None);
            total += budget;
            assert_eq!(miner.hashes.load(Ordering::Acquire), total);
            time += Duration::from_secs(seconds);
            monitor.tick(time, total);
            Ok(())
        };
        for rate in [100, 80, 100, 80, 80] {
            batch(10, rate, &mut monitor)?;
            assert_eq!(miner.threads(), count);
        }
        batch(10, 80, &mut monitor)?;
        let mut trace = vec![];
        for rate in [82, 75, 97, 84, 80, 96] {
            trace.push(miner.threads());
            batch(5, rate, &mut monitor)?;
        }
        assert_eq!(
            trace,
            [count - 1, count - 2, count + 1, count + 2, count, count + 1]
        );
        assert_eq!(miner.threads(), count + 1);
        for _ in 0..12 {
            batch(10, 70, &mut monitor)?;
        }
        assert_eq!(miner.threads(), count);
        drop(monitor);
        assert_eq!(miner.threads(), count + 1);
        assert_eq!(seen.len() as u64, total);
        assert!(lanes[..count + 2].iter().all(|n| *n > 0));
        println!(
            "{}: {trace:?} {total} unique headers, {} lanes",
            params.key,
            count + 2
        );
        Ok(())
    }

    #[test]
    fn adaptive_varv() -> anyhow::Result<()> {
        run(
            Params {
                n: 2048,
                r: 8,
                key: "BigCoin/yespower1.0",
            },
            (super::super::default_threads().saturating_sub(2)).clamp(3, 27),
        )
    }
    #[test]
    fn adaptive_bi3() -> anyhow::Result<()> {
        run(
            Params {
                n: 2048,
                r: 32,
                key: "BI3LYX",
            },
            6,
        )
    }
    #[test]
    fn uninterrupted_work() -> anyhow::Result<()> {
        for (r, key, n) in [(8, "BigCoin/yespower1.0", 27), (32, "BI3LYX", 8)] {
            let count = n.min(super::super::default_threads());
            if count < 3 {
                continue;
            }
            let miner = Miner::adaptive(Params { n: 2048, r, key }, count, 0)?;
            let mut work = benchmark_work()?;
            Arc::get_mut(&mut work).unwrap().target = [255; 32];
            let mut monitor = miner.monitor();
            let mut now = Instant::now();
            let mut seen = HashSet::new();
            let mut trace = vec![count];
            let mut cursor = [0u32; 256];
            let mut record = |s: super::super::Share| {
                let x = hex::decode(s.extranonce2).unwrap();
                let mut header = work.job.header(&work.extranonce1, &x);
                let lane = x[0] as usize;
                assert_eq!(cursor[lane], s.nonce);
                cursor[lane] += 1;
                header[76..].copy_from_slice(&s.nonce.to_le_bytes());
                assert!(seen.insert(header));
            };
            monitor.tick(now, 0);
            miner.set(Some(work.clone()));
            // Accelerated clock. Shorten three slices to simulate load, then
            // let the controller compare real completed work at equal durations.
            for step in 0..11 {
                let in_trial = monitor.trial.is_some();
                let ms = if (1..=3).contains(&step) {
                    300
                } else if in_trial {
                    450
                } else {
                    900
                };
                let start = Instant::now();
                while start.elapsed() < Duration::from_millis(ms) {
                    record(miner.shares.recv_timeout(Duration::from_secs(3))?);
                }
                now += Duration::from_secs(if in_trial { 5 } else { 10 });
                monitor.tick(now, miner.hashes.load(Ordering::Acquire));
                trace.push(miner.threads());
            }
            miner.set(None);
            while let Ok(s) = miner.shares.try_recv() {
                record(s);
            }
            assert_eq!(seen.len() as u64, miner.hashes.load(Ordering::Acquire));
            assert!(trace.contains(&(count - 2)));
            assert!(monitor.trial.is_none());
            println!(
                "{key} uninterrupted {trace:?}: {} unique headers",
                seen.len()
            );
        }
        Ok(())
    }

    #[test]
    fn fixed_workers_ignore_slowdown() -> anyhow::Result<()> {
        let miner = Miner::start(
            Params {
                n: 2048,
                r: 8,
                key: "BigCoin/yespower1.0",
            },
            4,
        )?;
        let mut monitor = miner.monitor();
        let start = Instant::now();
        for (step, hashes) in [0, 1000, 1200, 1400, 1600].into_iter().enumerate() {
            assert!(monitor
                .tick(start + Duration::from_secs(step as u64 * 10), hashes)
                .is_none());
        }
        assert_eq!(miner.threads(), 4);
        Ok(())
    }
}
