use super::*;
use crate::{gpu, multi, pool::Pool};
use std::path::Path;

pub(super) fn validate(p: &Plan, check_devices: bool) -> Result<()> {
    ensure!(
        p.watch == 0 || p.watch >= 30,
        "Watchdog must be 0 or at least 30 seconds"
    );
    ensure!(
        (1..=1024).contains(&p.log_mb.unwrap_or(5)),
        "log_mb must be 1..1024"
    );
    if let Some(path) = &p.log {
        ensure!(
            path.extension().is_some_and(|s| s == "log") && !path.is_dir(),
            "Expected a .log file"
        );
        if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
            ensure!(dir.is_dir(), "Log directory missing");
        }
    } else {
        ensure!(p.log_mb.is_none(), "log_mb requires log_file");
    }
    for args in &p.jobs {
        let get = |key: &str| args.windows(2).find(|a| a[0] == key).map(|a| a[1].as_str());
        if args.get(1).is_some_and(|a|a=="imn") {
            if let Some(spec) = get("--devices") {
                if spec=="all" && check_devices {crate::imn::eligible_devices()?;}
                multi::select(spec, if check_devices {crate::imn::device_count()?} else {256})?;
                continue;
            }
            if check_devices {crate::imn::check_device(get("--device").unwrap_or("0").parse()?)?;}
            continue;
        }
        let coin = crate::coin_by_name(&args[1]).context("Unknown coin")?;
        ensure!(
            !(get("--bench").is_some() && get("--seconds").is_some()),
            "Use bench or seconds"
        );
        if coin.symbol=="vnm" {
            if let Some(url)=get("--pool"){crate::vnm::endpoint(url)?;}
            if let Some(b)=get("--backup-pool"){crate::vnm::endpoint(b)?;}
        }
        if let Some(w) = get("--worker") {
            ensure!(
                (1..=32).contains(&w.len())
                    && w.bytes()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_')),
                "Invalid worker"
            );
        }
        if coin.symbol=="atho" {
            if let Some(w)=get("--worker"){ensure!(w.len()<=24,"ATHO worker too long");}
            if let Some(b)=get("--backup-pool"){
                ensure!(b.starts_with("tls://"),"ATHO backup requires TLS");
                ensure!(!crate::atho::endpoint(b)?.same_endpoint(&crate::atho::endpoint(get("--pool").unwrap_or(coin.default_pool))?),"Duplicate backup");
            }
        } else if let Some(url) = get("--backup-pool") {
            let primary = Pool::parse_with(get("--pool").unwrap_or(coin.default_pool), coin.tls())?;
            let other = Pool::parse_with(url, coin.tls())?;
            ensure!(
                !primary.same_endpoint(&other),
                "Backup duplicates primary"
            );
        }
        if !coin.cpu() {
            let spec = get("--devices").unwrap_or("all");
            let n = if check_devices {
                let count = scheduler::count_for(args)?;
                multi::select(spec, count)?.len()
            } else if spec == "all" {
                ["--intensity", "--temp-stop", "--temp-resume"]
                    .iter()
                    .filter_map(|k| get(k))
                    .map(|v| v.split(',').count())
                    .max()
                    .unwrap_or(1)
            } else {
                multi::select(spec, usize::MAX)?.len()
            };
            if let Some(v) = get("--intensity").filter(|s| *s != "auto") {
                intensity(v, n)?;
            }
            crate::monitor::limits(
                get("--temp-stop").unwrap_or("85"),
                get("--temp-resume").unwrap_or("75"),
                n,
            )?;
        }
    }
    Ok(())
}

pub(super) fn load(path: &Path) -> Result<Plan> {
    let raw = std::fs::read_to_string(path).context("Cannot read configuration")?;
    let v: Value = serde_json::from_str(raw.trim_start_matches('\u{feff}'))
        .map_err(|e| anyhow::anyhow!("Invalid JSON at line {}, column {}", e.line(), e.column()))?;
    let p = config(v)?;
    validate(&p, false)?;
    Ok(p)
}
pub(super) fn diagnostics() {
    let devices = gpu::devices();
    let cards: Vec<Value> =
        devices
            .as_ref()
            .map(|list| {
                list.iter().enumerate().map(|(i,d)|json!({
 "gpu":i,"name":gpu::label(d).ok(),"bus":gpu::bus(d),"driver":d.driver_version().ok(),
 "memory_mib":d.global_mem_size().ok().map(|n|n>>20),"opencl":d.version().ok()
 })).collect()
            })
            .unwrap_or_default();
    let library = std::env::current_exe().ok().map(|p| {
        p.with_file_name(if cfg!(windows) {
            "qtcu.dll"
        } else {
            "libqtcu.so"
        })
    });
    let info = json!({"version":env!("CARGO_PKG_VERSION"),"os":std::env::consts::OS,"arch":std::env::consts::ARCH,
 "cpu_threads":crate::cpu::default_threads(),"avx2":std::is_x86_feature_detected!("avx2"),"sha":std::is_x86_feature_detected!("sha"),
 "opencl_enumerated":devices.is_ok(),"gpus":cards,"cuda_build":cfg!(feature="cuda"),"cuda_library_present":library.is_some_and(|p|p.is_file()),
 "dev_fee_build":cfg!(feature="dev-fee")});
    println!("{}", serde_json::to_string_pretty(&info).unwrap());
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn dual_coin_matrix() {
        for gpu in ["atho","vnm","qtmc","eproof"] {
            for cpu in ["varv","bi3"] {
                let p=config(json!({"bench":5,"watchdog":60,"gpu":{"coin":gpu,"devices":"0,2","intensity":"85,90","temp_stop":82,"temp_resume":72},"cpu":{"coin":cpu,"threads":2}})).unwrap();
                validate(&p,false).unwrap();
                assert_eq!(p.jobs.len(),2);
            }
        }
    }
    #[test]
    fn invalid_settings() {
        for v in [
            json!({"bench":2,"gpu":{"coin":"atho","backup_pool":"tls://NONCEFOUNDRY.online:19511"}}),
            json!({"bench":2,"gpu":{"coin":"atho","backup_pool":"backup.invalid:444"}}),
            json!({"bench":2,"gpu":{"coin":"vnm","backup_pool":"noncefoundry.online:19501"}}),
            json!({"watchdog":1,"bench":3,"cpu":{"coin":"varv"}}),
            json!({"bench":2,"gpu":{"coin":"QTMC","devices":"1,1"}}),
            json!({"bench":2,"gpu":{"coin":"QTMC","devices":"1,2","intensity":"90,80,70"}}),
            json!({"bench":2,"gpu":{"coin":"QTMC","temp_stop":86}}),
            json!({"bench":2,"gpu":{"coin":"QTMC","temp_stop":74,"temp_resume":74}}),
            json!({"bench":2,"cpu":{"coin":"varv","backup_pool":"noncefoundry.online:19421"}}),
        ] {
            assert!(config(v).and_then(|p| validate(&p, false)).is_err());
        }
    }
}
