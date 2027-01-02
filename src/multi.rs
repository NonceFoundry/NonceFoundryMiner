use super::{gpu::Work, RANGE};
use anyhow::{ensure, Context, Result};
use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;

pub fn select(spec: &str, count: usize) -> Result<Vec<usize>> {
    ensure!(count > 0, "No AMD or NVIDIA GPUs detected");
    if spec == "all" {
        return Ok((0..count).collect());
    }
    let mut ids = Vec::new();
    for token in spec.split(',') {
        ensure!(
            token.bytes().all(|b| b.is_ascii_digit()),
            "Invalid GPU list"
        );
        let id = token.parse::<usize>().context("Invalid GPU number")?;
        ensure!(id < count, "GPU {id} unavailable, use --list");
        ensure!(!ids.contains(&id), "Duplicate GPU {id}");
        ids.push(id);
    }
    Ok(ids)
}

/// Set by --worker-per-gpu. Otherwise every card logs in under the same name.
pub static WORKER_PER_GPU: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn one_worker() -> bool {
    !WORKER_PER_GPU.load(std::sync::atomic::Ordering::Relaxed)
}

pub fn worker(base: &str, id: usize) -> Result<String> {
    ensure!(!base.is_empty() && base.is_ascii(), "Invalid worker");
    if one_worker() {
        return Ok(base[..base.len().min(32)].into());
    }
    named(base, id)
}

pub fn named(base: &str, id: usize) -> Result<String> {
    let suffix = format!("_{id}");
    Ok(format!(
        "{}{}",
        &base[..base.len().min(32 - suffix.len())],
        suffix
    ))
}

type Key = (Work, u64);
#[derive(Default)]
struct Ledger {
    offsets: HashMap<Key, u64>,
    order: VecDeque<Key>,
}

#[derive(Default)]
pub struct Allocator {
    ledger: Mutex<Ledger>,
    pub origin: std::sync::OnceLock<u64>,
    pub board: Option<std::sync::Arc<crate::rig::Board>>,
}
impl Allocator {
    pub fn with_board(board: std::sync::Arc<crate::rig::Board>) -> Self {
        Self {
            ledger: Mutex::default(),
            origin: Default::default(),
            board: Some(board),
        }
    }
    // Pool work IDs may differ across connections even when the header is identical.
    pub fn claim(
        &self,
        work: Work,
        prefix: u64,
        limit: u64,
        batch: usize,
        budget: u64,
    ) -> Result<Option<(u64, usize)>> {
        if self.board.is_some() && crate::control::scheduler::enabled(){
            return crate::control::scheduler::claim(work,prefix,limit,batch,budget);
        }
        let mut ledger = self
            .ledger
            .lock()
            .map_err(|_| anyhow::anyhow!("GPU allocator unavailable"))?;
        let key = (work, prefix);
        if !ledger.offsets.contains_key(&key) {
            if ledger.order.len() >= 16384 {
                if let Some(old) = ledger.order.pop_front() {
                    ledger.offsets.remove(&old);
                }
            }
            ledger.order.push_back(key);
        }
        let offset = ledger.offsets.entry(key).or_default();
        let size = chunk(*offset, limit, batch, budget);
        if size == 0 {
            return Ok(None);
        }
        let base = prefix | *offset;
        *offset += size as u64;
        Ok(Some((base, size)))
    }
}

pub fn chunk(offset: u64, limit: u64, batch: usize, budget: u64) -> usize {
    let n = limit
        .saturating_sub(offset)
        .min(RANGE - offset % RANGE)
        .min(batch as u64)
        .min(budget);
    if n == 0 {
        0
    } else {
        1usize << n.ilog2()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn indices() {
        assert_eq!(select("all", 3).unwrap(), [0, 1, 2]);
        assert_eq!(select("2,0", 3).unwrap(), [2, 0]);
        for bad in ["0,00", "0,3", "", "-1", "1,", "all,1"] {
            assert!(select(bad, 3).is_err());
        }
        assert!(select("all", 0).is_err());
        assert_eq!(
            named(&"x".repeat(32), 12).unwrap(),
            format!("{}_12", "x".repeat(29))
        );
    }
    #[test]
    fn renamed_work_keeps_offset() {
        let a = Allocator::default();
        let same = Work::Qtmc([1; 127]);
        let prefix = 123u64 << 32;
        assert_eq!(
            a.claim(same, prefix, RANGE, 256, 256).unwrap(),
            Some((prefix, 256))
        );
        assert_eq!(
            a.claim(same, prefix, RANGE, 512, 512).unwrap(),
            Some((prefix + 256, 512))
        );
        assert_eq!(
            a.claim(Work::Qtmc([2; 127]), prefix, RANGE, 256, 256)
                .unwrap(),
            Some((prefix, 256))
        );
    }
    #[test]
    fn shared_prefix() {
        let alloc = Allocator::default();
        let job = Work::Qtmc([7; 127]);
        let prefix = 0xff00_0000_0000_0000;
        let mut all = std::thread::scope(|s| {
            let jobs: Vec<_> = [64, 128, 256, 512]
                .into_iter()
                .map(|batch| {
                    let alloc = &alloc;
                    s.spawn(move || {
                        let mut spans = Vec::new();
                        while let Some((base, n)) =
                            alloc.claim(job, prefix, 65536, batch, 379).unwrap()
                        {
                            assert!(n.is_power_of_two() && n <= batch && n <= 379);
                            spans.push((base, n));
                        }
                        spans
                    })
                })
                .collect();
            jobs.into_iter()
                .flat_map(|t| t.join().unwrap())
                .collect::<Vec<_>>()
        });
        all.sort();
        let mut cursor = prefix;
        for (start, n) in all {
            assert_eq!(cursor, start);
            cursor += n as u64;
        }
        assert_eq!(cursor, prefix + 65536);
        assert_eq!(
            alloc.claim(job, 0, RANGE, 256, 256).unwrap(),
            Some((0, 256))
        );
        assert_eq!(chunk(RANGE - 32, 1 << 40, 512, 512), 32);
        assert_eq!(chunk(0, RANGE, 512, 0), 0);
    }
}
