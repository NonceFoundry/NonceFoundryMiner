use super::*;
use crate::{gpu::Work, multi::Allocator};
use std::sync::{mpsc, OnceLock};

// The supervisor owns the nonce ledger across device restarts.
const REQUEST: &str = "@nfm-span ";
const REPLY: &str = "span ";
type Span = Option<(u64, usize)>;
static INBOX: OnceLock<Mutex<mpsc::Receiver<Span>>> = OnceLock::new();
static PIPE: OnceLock<mpsc::Sender<Span>> = OnceLock::new();
pub(crate) fn enabled() -> bool {
    INBOX.get().is_some()
}
pub(super) fn init() {
    let (tx, rx) = mpsc::channel();
    PIPE.set(tx).unwrap();
    INBOX.set(Mutex::new(rx)).unwrap();
}
pub(super) fn response(line: &str) -> bool {
    if let Some(raw) = line.strip_prefix(REPLY) {
        if let (Ok(span), Some(tx)) = (serde_json::from_str::<Span>(raw), PIPE.get()) {
            let _ = tx.send(span);
        }
        true
    } else {
        false
    }
}
pub(crate) fn claim(
    work: Work,
    prefix: u64,
    limit: u64,
    batch: usize,
    budget: u64,
) -> Result<Span> {
    let rx = INBOX
        .get()
        .context("Missing scheduler")?
        .lock()
        .map_err(|_| anyhow::anyhow!("Lost scheduler"))?;
    let data = match work {
        Work::Qtmc(v) => hex::encode(v),
        Work::Eproof(v) => hex::encode(v),
    };
    println!("{REQUEST}{}", json!([data, prefix, limit, batch, budget]));
    Ok(rx.recv_timeout(Duration::from_secs(10))?)
}
fn allocate(ledger: &Allocator, raw: &str) -> Result<Span> {
    let (data, prefix, limit, batch, budget): (String, u64, u64, usize, u64) =
        serde_json::from_str(raw)?;
    let bytes = hex::decode(data)?;
    let work = match bytes.len() {
        127 if limit == 1 << 32 => Work::Qtmc(bytes.try_into().unwrap()),
        160 if limit == 1 << 40 => Work::Eproof(bytes.try_into().unwrap()),
        _ => bail!("Invalid work"),
    };
    ensure!(
        prefix & (limit - 1) == 0 && batch.is_power_of_two() && batch <= 1 << 26,
        "Invalid span"
    );
    let span = ledger.claim(work, prefix, limit, batch, budget)?;
    if limit == 1 << 40 {
        use std::hash::{BuildHasher, Hasher};
        let origin = *ledger.origin.get_or_init(|| {
            std::hash::RandomState::new().build_hasher().finish() & (0xff << 32)
        });
        return Ok(span.map(|(base, n)| (prefix | (base.wrapping_add(origin) & (limit - 1)), n)));
    }
    Ok(span)
}
pub(super) fn dispatch(line: &str, ledger: &Allocator, to: &mpsc::Sender<String>) -> bool {
    if let Some(raw) = line.strip_prefix(REQUEST) {
        if let Ok(span) = allocate(ledger, raw) {
            let _ = to.send(format!("{REPLY}{}", json!(span)));
        }
        true
    } else {
        false
    }
}

fn value<'a>(args: &'a [String], keys: &[&str]) -> Option<&'a str> {
    args.windows(2)
        .rev()
        .find(|pair| keys.contains(&pair[0].as_str()))
        .map(|pair| pair[1].as_str())
}
pub(super) fn atho(args:&[String])->bool {
    value(args,&["--coin","--algo","-a"]).is_some_and(|s|s.eq_ignore_ascii_case("atho"))
}
pub(super) fn imn_multi(args: &[String]) -> bool {
    value(args,&["--coin","--algo","-a"]).is_some_and(|s|s.eq_ignore_ascii_case("imn"))
        && args.iter().any(|a|a=="--devices")
}
pub(super) fn separate(args:&[String])->bool {atho(args)||vnm(args)}
pub(super) fn vnm(args:&[String])->bool {
    value(args,&["--coin","--algo","-a"]).is_some_and(|s|s.eq_ignore_ascii_case("vnm"))
}
pub(super) fn count_for(args:&[String])->Result<usize>{
    if vnm(args) && value(args,&["--backend"])==Some("cuda"){return crate::vnm::cuda_count()}
    if imn_multi(args) {return crate::imn::device_count();}

    Ok(crate::gpu::devices()?.len())
}
fn split(args: Vec<String>, count: usize) -> Result<Vec<Vec<String>>> {
    split_named(args, count, crate::multi::one_worker())
}
fn split_named(args: Vec<String>, count: usize, one: bool) -> Result<Vec<Vec<String>>> {
    if imn_multi(&args) {
        ensure!(!args.iter().any(|a| a=="--device"),"Specify GPU selection only once");
    }
    let ids = crate::multi::select(
        value(&args, &["--device", "--devices"]).unwrap_or("all"),
        count,
    )?;
    let ids = if imn_multi(&args) && value(&args,&["--devices"])==Some("all") {
        crate::imn::eligible_devices()?
    } else { ids };
    let n = ids.len();
    let high = value(&args, &["--temp-stop"]).unwrap_or("85");
    let low = value(&args, &["--temp-resume"]).unwrap_or("75");
    crate::monitor::limits(high, low, n)?;
    if let Some(v) = value(&args, &["--intensity"]).filter(|s| *s != "auto") {
        intensity(v, n)?;
    }
    if n == 1 && !separate(&args) && !imn_multi(&args) {
        return Ok(vec![args]);
    }
    let worker = value(&args, &["--worker"]).unwrap_or("gpu");
    let mut jobs = vec![];
    for (i, id) in ids.into_iter().enumerate() {
        let mut a = vec![];
        let mut iter = args.iter();
        while let Some(k) = iter.next() {
            match k.as_str() {
                "--devices" | "--device" | "--worker" => {
                    iter.next().context("Missing device or worker")?;
                }
                "--temp-stop" | "--temp-resume" | "--intensity" => {
                    let val = iter.next().context("Missing GPU option")?;
                    a.extend([
                        k.clone(),
                        if val.contains(',') {
                            val.split(',').nth(i).context("GPU list length")?.to_owned()
                        } else {
                            val.clone()
                        },
                    ]);
                }
                "--eco" | "--no-cache" | "--benchmark" | "--measure" | "--efficiency-test" | "--no-tune" | "--retune" | "--portable" | "--serial" | "--until-block" => a.push(k.clone()),
                _ => {
                    a.push(k.clone());
                    a.push(iter.next().context("Missing value")?.clone());
                }
            }
        }
        a.extend([
            "--device".into(),
            id.to_string(),
            "--worker".into(),
            if n==1 || one {worker.to_owned()} else if atho(&args) {
                ensure!(worker.is_ascii() && !worker.is_empty() && worker.len()<=24,"Invalid ATHO worker");
                let suffix=format!("_{id}");
                format!("{}{}", &worker[..worker.len().min(24-suffix.len())],suffix)
            } else {crate::multi::named(worker, id)?},
        ]);
        jobs.push(a);
    }
    Ok(jobs)
}
pub(super) fn gpu_job(args: &[String]) -> bool {
    let name = value(args, &["--coin", "-a", "--algo"]).unwrap_or("qtmc");
    (imn_multi(args) || crate::coin_by_name(name).is_some_and(|c| !c.cpu()))
        && !args
            .iter()
            .any(|a| matches!(a.as_str(), "--list" | "--preview" | "--test"))
}
pub(super) fn expand(jobs: Vec<Vec<String>>) -> Result<Vec<Vec<String>>> {
    let mut all = vec![];
    for args in jobs {
        if gpu_job(&args) {
            let count = count_for(&args)?;
            all.extend(split(args, count)?);
        } else {
            all.push(args)
        }
    }
    Ok(all)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn split_preserves_order() {
        let v=split_named("--devices 3,1 --temp-stop 83,81 --temp-resume 71 --intensity 95,77 --worker rig --coin qtmc".split_whitespace().map(str::to_string).collect(),4,false).unwrap();
        assert_eq!(v.len(), 2);
        assert_eq!(value(&v[1], &["--worker"]), Some("rig_1"));
        assert_eq!(value(&v[0], &["--intensity"]), Some("95"));
        assert_eq!(value(&v[1], &["--temp-stop"]), Some("81"));
    }
    #[test]
    fn eproof_preserves_prefix_across_wrap() {
        let l = Allocator::default();
        l.origin.set(255 << 32).unwrap();
        let prefix = 0xabcdef0000000000u64;
        let raw = json!(["00".repeat(160), prefix, 1u64 << 40, 1 << 26, 1 << 26]).to_string();
        for i in 0..=64u64 {
            let (base, n) = allocate(&l, &raw).unwrap().unwrap();
            assert_eq!(base, prefix | (((255u64 << 32) + (i << 26)) & ((1 << 40)-1)));
            assert_eq!(n, 1 << 26);
        }
    }
    #[test]
    fn imn_devices() {
        let args="--coin imn --devices 2,0 --worker rig --pool noncefoundry.online:19462 --power 92".split_whitespace().map(String::from).collect();
        let jobs=split_named(args,3,false).unwrap();
        assert_eq!(jobs.len(),2);
        for (row,id) in jobs.iter().zip(["2","0"]) {
            assert_eq!(value(row,&["--device"]),Some(id));
            assert_eq!(value(row,&["--worker"]).unwrap(),format!("rig_{id}"));
            assert_eq!(value(row,&["--power"]),Some("92"));
        }
    }
    #[test]
    fn one_worker_for_all_cards() {
        for coin in ["imn","qtmc","vnm","atho"] {
            let args=format!("--coin {coin} --devices 0,2 --worker rig").split_whitespace().map(String::from).collect();
            let jobs=split_named(args,3,true).unwrap();
            assert_eq!(jobs.len(),2);
            assert!(jobs.iter().all(|row|value(row,&["--worker"])==Some("rig")));
        }
    }
    #[test]
    fn atho_devices(){
        let args="--coin atho --devices 2,0 --mode SOLO --worker abcdefghijklmnopqrstuvwx --intensity 95,85 --until-block".split_whitespace().map(String::from).collect();
        let jobs=split_named(args,3,false).unwrap();
        assert_eq!(jobs.len(),2);
        for (i,row) in jobs.iter().enumerate(){
            assert_eq!(value(row,&["--worker"]).unwrap(),format!("abcdefghijklmnopqrstuv_{}",[2,0][i]));
            assert_eq!(value(row,&["--intensity"]),Some(["95","85"][i]));
            assert!(row.contains(&"--until-block".to_owned()));
        }
    }
    #[test]
    fn vnm_devices(){
        let jobs=|spec:&str,n|split_named(vec!["--coin".into(),"vnm".into(),"--devices".into(),spec.into(),"--backend".into(),"cuda".into()],n,false);
        for n in [1,2,4,8]{
            let rows=jobs("all",n).unwrap();
            assert_eq!(rows.len(),n);
            for (i,row) in rows.iter().enumerate(){
                assert_eq!(value(row,&["--device"]).unwrap().parse::<usize>().unwrap(),i);
                assert_eq!(value(row,&["--backend"]),Some("cuda"));
                if n>1 { assert_eq!(value(row,&["--worker"]).unwrap(),format!("gpu_{i}")); }
            }
        }
        assert!(jobs("1,1",2).is_err());
        assert!(jobs("2",2).is_err());
    }
    #[test]
    fn ledger_survives_workers() {
        let l = Allocator::default();
        let raw = json!(["00".repeat(127), 0, 1u64 << 32, 4096, 4096]).to_string();
        for i in 0..4 {
            assert_eq!(allocate(&l, &raw).unwrap(), Some((4096 * i, 4096)));
        }
    }
}
