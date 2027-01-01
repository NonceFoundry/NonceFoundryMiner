use opencl3::device::Device;
use std::{
    sync::Mutex,
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug, PartialEq, clap::ValueEnum)]
pub enum Profile {
    Performance,
    Eco,
    Balanced,
    Auto,
}

#[cfg(windows)]
fn watts() -> Option<f64> {
    extern "C" {
        fn nfm_board_watts() -> f64;
    }
    // Called only on the GPU work thread, under METER's lock.
    let w = unsafe { nfm_board_watts() };
    (w.is_finite() && w > 0.).then_some(w)
}
#[cfg(not(windows))]
fn watts() -> Option<f64> {
    None
}

// Drop to the lightest load after the full-speed reference, then ramp up.
// Testing 86% directly after 100% can inherit the previous boost state.
const STEPS: [u8; 9] = [100, 63, 69, 72, 76, 80, 86, 90, 94];
const BALANCED_STEPS: [u8; 7] = [100, 63, 76, 80, 86, 90, 94];
fn steps(p: Profile) -> &'static [u8] {
    if p == Profile::Balanced {
        &BALANCED_STEPS
    } else {
        &STEPS
    }
}
#[derive(Clone, Copy)]
struct Reading {
    duty: u8,
    mh: f64,
    w: f64,
}
impl Reading {
    fn text(self) -> String {
        format!(
            "{}% | {:.2} MH/s | {:.1} W | {:.4} MH/s/W",
            self.duty,
            self.mh,
            self.w,
            self.mh / self.w
        )
    }
}
fn best(rows: &[Reading], balanced: bool) -> Option<Reading> {
    let peak = rows.iter().map(|r| r.mh).fold(0., f64::max);
    rows.iter()
        .copied()
        .filter(|r| !balanced || r.mh >= peak * 0.8)
        .max_by(|a, b| (a.mh / a.w).total_cmp(&(b.mh / b.w)))
}
struct Meter {
    profile: Option<Profile>,
    rows: Vec<Reading>,
    duty: u8,
    last: Instant,
    started: Instant,
    hashes: u64,
    sum: f64,
    count: u32,
    settling: bool,
    display: String,
    updated: Instant,
    failed: u32,
    verbose: bool,
    selected: Option<Profile>,
    verifying: bool,
    rejected: Vec<u8>,
}
static METER: Mutex<Option<Meter>> = Mutex::new(None);
pub fn start(dev: &Device, profile: Option<Profile>, manual: u8, verbose: bool) {
    let tune = profile.filter(|p| matches!(p, Profile::Balanced | Profile::Auto));
    let mut slot = METER.lock().unwrap();
    *slot = None;
    if dev.vendor_id().ok() != Some(0x1002) || watts().is_none() {
        if tune.is_some() {
            eprintln!("Board power unavailable. Keeping full speed.");
        }
        return;
    }
    let now = Instant::now();
    *slot = Some(Meter {
        profile: tune,
        rows: vec![],
        duty: if tune.is_some() { STEPS[0] } else { manual },
        last: now,
        started: now,
        hashes: 0,
        sum: 0.,
        count: 0,
        settling: true,
        display: String::new(),
        updated: now,
        failed: 0,
        verbose,
        selected: None,
        verifying: false,
        rejected: Vec::new(),
    });
    if let Some(mode) = tune {
        println!("GPU calibration | {mode:?} | board power and hashrate");
    }
}
fn fit(text: &str, width: usize) -> String {
    if text.len() <= width {
        return text.to_owned();
    }
    let mut parts = text.rsplit(" | ");
    match (parts.next(), parts.next()) {
        (Some(eff), Some(watts)) => format!("{watts} | {eff}"),
        _ => text.to_owned(),
    }
}
pub fn status(width: usize) -> String {
    METER
        .lock()
        .unwrap()
        .as_ref()
        .filter(|m| m.updated.elapsed() < Duration::from_secs(8))
        .map(|m| fit(&m.display, width))
        .unwrap_or_default()
}
pub fn tuning() -> bool {
    METER
        .lock()
        .unwrap()
        .as_ref()
        .is_some_and(|m| m.profile.is_some() || m.verifying)
}
pub fn duty(default: u8) -> u8 {
    METER
        .lock()
        .unwrap()
        .as_ref()
        .filter(|m| m.profile.is_some() || !m.rows.is_empty())
        .map_or(default, |m| m.duty)
}
pub fn finish(start: Instant, n: usize, default: u8) {
    let duty = duty(default);
    crate::efficiency::rest(start, duty);
    let mut slot = METER.lock().unwrap();
    let Some(m) = slot.as_mut() else { return };
    let now = Instant::now();
    if start.saturating_duration_since(m.last) > Duration::from_secs(1) {
        m.reset(start, true);
    }
    m.hashes += n as u64;
    if now.duration_since(m.last) < Duration::from_millis(240) {
        return;
    }
    m.last = now;
    let Some(w) = watts() else {
        m.failed += 1;
        if m.failed >= 5 {
            eprintln!("Board sensor lost. Returning to configured duty.");
            *slot = None;
        }
        return;
    };
    m.failed = 0;
    let sec = now.duration_since(m.started).as_secs_f64();
    if m.settling {
        if sec
            >= if m.profile.is_some() && duty == STEPS[1] {
                3.5
            } else {
                1.8
            }
        {
            m.reset(now, false);
        }
        return;
    }
    m.sum += w;
    m.count += 1;
    let window = if m.verifying {
        6.0
    } else if m.profile.is_some() {
        4.0
    } else {
        3.0
    };
    if sec < window {
        return;
    }
    let r = Reading {
        duty,
        mh: m.hashes as f64 / sec / 1e6,
        w: m.sum / m.count as f64,
    };
    m.updated = now;
    m.display = match (m.profile, m.selected) {
        (Some(p), _) => format!(
            "{p:?} {}/{} | {}",
            m.rows.len() + 1,
            steps(p).len(),
            r.text()
        ),
        (_, Some(p)) => format!("{p:?} | {}", r.text()),
        _ => r.text(),
    };
    if m.verbose {
        println!("[GPU] {}", m.display);
    }
    if let Some(p) = m.profile {
        m.rows.push(r);
        if let Some(next) = steps(p).get(m.rows.len()) {
            m.duty = *next;
        } else {
            let chosen = best(&m.rows, p == Profile::Balanced).unwrap();
            m.duty = chosen.duty;
            m.profile = None;
            m.selected = Some(p);
            m.verifying = chosen.duty != 100;
            m.display = format!("{p:?} | {}", chosen.text());
            if m.verbose {
                let label = if m.verifying { "Checking" } else { "Selected" };
                println!("[{label}] {}", m.display);
            }
        }
        m.reset(now, true);
    } else if m.verifying {
        m.verifying = false;
        let mode = m.selected.unwrap();
        let mut confirmed = verify(&m.rows, r, mode);
        if confirmed.duty != r.duty {
            m.rejected.push(r.duty);
            if let Some(next) = alternate(&m.rows, &m.rejected, mode) {
                m.verifying = true;
                confirmed = next;
            }
        }
        m.duty = confirmed.duty;
        m.display = format!("{mode:?} | {}", confirmed.text());
        if m.verbose {
            let label = if m.verifying { "Checking" } else { "Selected" };
            println!("[{label}] {}", m.display);
        }
        m.reset(now, true);
    } else {
        m.reset(now, false);
    }
}
fn alternate(rows: &[Reading], rejected: &[u8], mode: Profile) -> Option<Reading> {
    if rejected.len() >= 3 {
        return None;
    }
    let peak = rows.iter().map(|r| r.mh).fold(0., f64::max);
    let remaining: Vec<_> = rows
        .iter()
        .copied()
        .filter(|r| {
            !rejected.contains(&r.duty) && (mode != Profile::Balanced || r.mh >= peak * 0.8)
        })
        .collect();
    best(&remaining, false).filter(|r| r.duty != 100 && r.mh / r.w > rows[0].mh / rows[0].w)
}
// Recheck after the card settles. A brief boost transition can distort the first sample.
fn verify(rows: &[Reading], actual: Reading, mode: Profile) -> Reading {
    let reference = rows[0];
    let peak = rows.iter().map(|r| r.mh).fold(0., f64::max);
    if actual.mh / actual.w <= reference.mh / reference.w
        || (mode == Profile::Balanced && actual.mh < 0.8 * peak)
    {
        reference
    } else {
        actual
    }
}
impl Meter {
    fn reset(&mut self, now: Instant, settling: bool) {
        self.started = now;
        self.last = now;
        self.hashes = 0;
        self.sum = 0.;
        self.count = 0;
        self.settling = settling;
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn discard_transient_savings() {
        let base = Reading {
            duty: 100,
            mh: 38.7,
            w: 316.5,
        };
        let hot = Reading {
            duty: 90,
            mh: 34.3,
            w: 316.3,
        };
        let slow = Reading {
            duty: 86,
            mh: 30.,
            w: 174.,
        };
        assert_eq!(verify(&[base], hot, Profile::Auto).duty, 100);
        assert_eq!(verify(&[base], slow, Profile::Balanced).duty, 100);
        assert_eq!(verify(&[base], slow, Profile::Auto).duty, 86);
    }
    #[test]
    fn retry_only_eligible_profiles() {
        let rows = [
            Reading {
                duty: 100,
                mh: 38.75,
                w: 316.4,
            },
            Reading {
                duty: 80,
                mh: 27.79,
                w: 164.4,
            },
            Reading {
                duty: 86,
                mh: 30.03,
                w: 173.7,
            },
        ];
        assert_eq!(alternate(&rows, &[86], Profile::Auto).unwrap().duty, 80);
        assert!(alternate(&rows, &[86], Profile::Balanced).is_none());
        assert!(alternate(&rows, &[86, 80], Profile::Auto).is_none());
    }
    #[test]
    fn narrow_console_keeps_units() {
        let line = fit("Balanced | 86% | 19.35 MH/s | 161.4 W | 0.1199 MH/s/W", 46);
        assert_eq!(line, "161.4 W | 0.1199 MH/s/W");
    }
    #[test]
    fn balanced_preserves_speed() {
        let rows = [
            Reading {
                duty: 100,
                mh: 100.,
                w: 250.,
            },
            Reading {
                duty: 86,
                mh: 80.,
                w: 150.,
            },
            Reading {
                duty: 63,
                mh: 60.,
                w: 80.,
            },
        ];
        assert_eq!(best(&rows, true).unwrap().duty, 86);
        assert_eq!(best(&rows, false).unwrap().duty, 63);
        assert!(best(&[], false).is_none());
    }
}
