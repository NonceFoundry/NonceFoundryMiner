use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Value};

pub const IMN: &str = "noncefoundry.online:19461";

fn primary(name: &str) -> Option<&'static str> {
    if name.eq_ignore_ascii_case("imn") {
        Some(IMN)
    } else {
        crate::coin_by_name(name).map(|coin| coin.default_pool)
    }
}

fn endpoint(name: &str, mode: &str, pool: Option<&str>) -> Result<String> {
    ensure!(matches!(mode, "SOLO" | "PPLNS"), "Expected PPLNS or SOLO");
    let base = primary(name).context("Choose a supported coin for --mode")?;
    if name.eq_ignore_ascii_case("atho") {
        return Ok(pool.unwrap_or(base).to_string());
    }
    let (host, port) = base.rsplit_once(':').context("Missing pool port")?;
    let port = port.parse::<u16>()? + u16::from(mode == "SOLO");
    if let Some(url) = pool {
        let addr = url.split_once("://").map_or(url, |(_, addr)| addr);
        ensure!(addr.eq_ignore_ascii_case(&format!("noncefoundry.online:{port}")),
            "For {mode} use noncefoundry.online:{port}. For a custom pool omit --mode and use its own port");
        return Ok(url.to_string());
    }
    Ok(format!("{host}:{port}"))
}

pub fn catalog() -> Vec<Value> {
    crate::pool::COINS.iter().map(|c| (c.symbol,c.cpu(),c.default_pool))
        .chain([("imn",false,IMN)]).map(|(name,cpu,pool)| {
            let protocol = match name {
                "atho"=>"atho-nf/1", "qtmc"=>"qtmc/1", "eproof"=>"http", _=>"stratum+tcp"
            };
            json!({"symbol":name,"cpu":cpu,"pool":pool,"solo_pool":endpoint(name,"SOLO",None).unwrap(),
                "protocol":protocol,"modes":["PPLNS","SOLO"],"requires_pool":false})
        }).collect()
}

pub fn section(row: &mut Value, bench: bool) -> Result<()> {
    let name = row["coin"].as_str().unwrap_or("").to_ascii_lowercase();
    let Some(obj) = row.as_object_mut() else {
        bail!("Expected a coin configuration")
    };
    if let Some(mode) = obj.remove("mode") {
        let mode = mode.as_str().context("Expected mode")?.to_ascii_uppercase();
        let pool = endpoint(
            &name,
            &mode,
            obj.get("pool")
                .map(|v| v.as_str().context("Expected pool URL"))
                .transpose()?,
        )?;
        if name != "atho" {
            if let Some(backup)=obj.get("backup_pool").and_then(Value::as_str) {
                if backup.split_once("://").map_or(backup,|(_,v)|v).to_ascii_lowercase().starts_with("noncefoundry.online:") {
                    endpoint(&name,&mode,Some(backup))?;
                }
            }
        }
        if name == "atho" {
            obj.insert("mode".into(), json!(mode));
        } else if !bench {
            obj.insert("pool".into(), json!(pool));
        }
    }
    if name == "imn" && !bench {
        obj.entry("pool").or_insert(json!(IMN));
    }
    Ok(())
}

pub fn normalize(mut args: Vec<String>) -> Result<Vec<String>> {
    if args.iter().any(|a| {
        matches!(
            a.as_str(),
            "--config"
                | "--check-config"
                | "--help"
                | "-h"
                | "--list"
                | "--version"
                | "--list-coins"
        )
    }) {
        return Ok(args);
    }
    let mut mode = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--mode" => {
                ensure!(mode.is_none(), "Specify mode only once");
                mode = Some(
                    args.get(i + 1)
                        .context("Missing mode")?
                        .to_ascii_uppercase(),
                );
                args.drain(i..i + 2);
                continue;
            }
            "-u" | "--user" | "--wallet" => args[i] = "--address".into(),
            "-o" | "--url" => args[i] = "--pool".into(),

            "-w" => args[i] = "--worker".into(),
            "--run-seconds" => args[i] = "--seconds".into(),
            "--benchmark-seconds" => args[i] = "--bench".into(),
            _ => {}
        }
        i += 1;
    }
    let name = args
        .windows(2)
        .find(|a| matches!(a[0].as_str(), "--coin" | "-a" | "--algo"))
        .map_or("qtmc", |a| &a[1])
        .to_ascii_lowercase();
    let is_imn = name == "imn";
    let pools: Vec<_> = args
        .windows(2)
        .filter(|a| a[0] == "--pool" || (is_imn && matches!(a[0].as_str(), "--stratum" | "-s")))
        .map(|a| a[1].clone())
        .collect();
    ensure!(pools.len() <= 1, "Use --backup-pool for a second endpoint");
    if let Some(mode) = mode {
        ensure!(!args.iter().any(|a| a == "--node"), "Mode requires a pool");
        let pool = endpoint(&name, &mode, pools.first().map(String::as_str))?;
        if name == "atho" {
            args.extend(["--mode".into(), mode.clone()]);
        } else if pools.is_empty() {
            args.extend(["--pool".into(), pool]);
        }
        for pair in args.windows(2).filter(|p| p[0] == "--backup-pool") {
            if name != "atho" && pair[1].to_ascii_lowercase().contains("noncefoundry.online:") {
                endpoint(&name, &mode, Some(&pair[1]))?;
            }
        }
    }
    if is_imn {
        if let Some(i) = args.iter().position(|a| a == "--test") {
            args.splice(i..=i, ["--bench".to_string(), "3".into()]);
        }
        if pools.is_empty()
            && !args.iter().any(|a| {
                matches!(
                    a.as_str(),
                    "--pool"
                        | "--node"
                        | "-n"
                        | "--benchmark"
                        | "--bench"
                        | "--measure"
                        | "--efficiency-test"
                        | "--list-devices"
                        | "--preview"
                )
            })
            && args.iter().any(|a| a == "--address")
        {
            args.extend(["--pool".into(), IMN.into()]);
        }
    }
    if let Some(i) = args.iter().position(|a| a == "--address") {
        let addr = args.get(i + 1).context("Missing address")?.clone();
        if let Some((wallet, worker)) = addr.split_once('.') {
            if primary(&name).is_some() {
                ensure!(
                    !wallet.is_empty()
                        && !worker.is_empty()
                        && !args.iter().any(|a| a == "--worker"),
                    "Use one worker name"
                );
                args[i + 1] = wallet.into();
                args.extend(["--worker".into(), worker.into()]);
            }
        }
    }
    Ok(args)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cli_and_json_agree() {
        for (name, port) in [
            ("qtmc", 3443),
            ("atho", 19511),
            ("imn", 19461),
            ("vnm", 19501),
            ("bi3", 19431),
            ("varv", 19421),
            ("eproof", 19441),
        ] {
            for mode in ["solo", "pplns"] {
                let cli = normalize(
                    format!("-a {name} -u wallet.rig --mode {mode}")
                        .split_whitespace()
                        .map(String::from)
                        .collect(),
                )
                .unwrap();
                let mut row = json!({"coin":name,"mode":mode});
                section(&mut row, false).unwrap();
                assert!(cli.windows(2).any(|p| p == ["--worker", "rig"]));
                if name == "atho" {
                    assert_eq!(row["mode"], mode.to_ascii_uppercase());
                    continue;
                }
                let url = row["pool"].as_str().unwrap();
                assert!(url.ends_with(&(port + i32::from(mode == "solo")).to_string()));
                assert!(cli.windows(2).any(|p| p == ["--pool", url]));
            }
        }
    }
    #[test]
    fn mode_conflicts_fail_closed() {
        for args in [
            "--coin IMN --pool noncefoundry.online:19461 --mode SOLO",
            "--coin VARV --mode typo",
            "--coin BI3 --mode solo -o example.com:3333",
            "--coin ATHO --mode solo --mode pplns",
        ] {
            assert!(normalize(args.split_whitespace().map(String::from).collect()).is_err());
        }
    }
}
