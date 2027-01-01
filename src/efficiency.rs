use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const FINE_DUTIES: &[u8] = &[69, 65, 60, 55, 50, 45, 60];
pub const COARSE_DUTIES: &[u8] = &[90, 75, 60, 100];

pub fn rest(start: Instant, percent: u8) {
    if percent == 100 {
        return;
    }
    std::thread::sleep(pause(start.elapsed(), percent));
}

fn pause(work: Duration, percent: u8) -> Duration {
    work.mul_f64((100 - percent) as f64 / percent as f64)
        .min(Duration::from_millis(250))
}

// Machine-readable intervals let an external board power meter align samples with actual work.
pub fn sweep<E>(
    single: Option<(usize, u8)>,
    default: usize,
    levels: &[u32],
    duties: &[u8],
    mut scan: impl FnMut(u64, usize) -> Result<(), E>,
) -> Result<(), E> {
    let stamp = || {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis()
    };

    let profiles = std::iter::once((default, 100))
        .chain(levels.iter().map(|b| (1usize << b, 100)))
        .chain(duties.iter().map(|&d| (default, d)));
    for (n, duty) in single
        .into_iter()
        .chain(profiles.filter(|_| single.is_none()))
    {
        let mut nonce = 0u64;
        while crate::power::tuning() {
            let t = Instant::now();
            scan(nonce, n)?;
            crate::power::finish(t, n, duty);
            nonce = (nonce + n as u64) & 0xffff_ffff;
        }
        let duty = crate::power::duty(duty);
        for warm in [true, false] {
            let start = Instant::now();
            let begin = stamp();
            let mut hashes = 0u64;
            let seconds = if warm {
                3
            } else if single.is_some() {
                15
            } else {
                8
            };
            while start.elapsed() < Duration::from_secs(seconds) {
                let t = Instant::now();
                scan(nonce, n)?;
                crate::power::finish(t, n, duty);
                hashes += n as u64;
                nonce = (nonce + n as u64) & 0xffff_ffff;
            }
            if !warm {
                println!(
                    "SAMPLE {begin} {} {n} {duty} {:.5}",
                    stamp(),
                    hashes as f64 / start.elapsed().as_secs_f64() / 1e6
                )
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn gpu_duty_accounts_for_active_time() {
        let ms = Duration::from_millis;
        assert_eq!(pause(ms(13), 65), ms(7));
        assert_eq!(pause(ms(13), 100), ms(0));
        assert_eq!(pause(ms(100), 10), ms(250));
    }

    #[test]
    fn single_measurement_uses_only_requested_profile() {
        let result = sweep(
            Some((1 << 24, 65)),
            1 << 18,
            &[19],
            &[60],
            |nonce, batch| {
                assert_eq!((nonce, batch), (0, 1 << 24));
                Err("stop")
            },
        );
        assert_eq!(result, Err("stop"));
    }
}
