//! Optional clock and power settings, kept apart for NVIDIA and AMD.
//!
//! Each worker sets only its own card, found by PCI bus. NVIDIA goes through NVML, which does
//! not know AMD cards, and AMD through the files of the amdgpu driver. Nothing is touched
//! unless it was asked for. Settings stay until they are changed or the rig restarts.

use anyhow::{ensure, Context, Result};
use std::collections::BTreeMap;
use std::sync::Mutex;

#[cfg(any(target_os = "linux", test))]
type Values = BTreeMap<String, i32>;
static WANTED: Mutex<BTreeMap<String, String>> = Mutex::new(BTreeMap::new());
const ENV: &str = "NFM_CLOCKS";

/// Settings of one brand: one value for all its cards, or a list in PCI order.
/// With the widest range accepted. The card's own limits are checked as well.
const BRAND: [(&str, i32, i32); 11] = [
    ("nvidia-default", 1, 1),
    ("nvidia-core", 200, 3500),
    ("nvidia-mem", 400, 16000),
    ("nvidia-core-offset", -1000, 1000),
    ("nvidia-mem-offset", -4000, 6000),
    ("nvidia-power", 30, 1000),
    ("amd-default", 1, 1),
    ("amd-core", 300, 3500),
    ("amd-mem", 300, 3000),
    ("amd-voltage-offset", -300, 0),
    ("amd-power", 15, 1000),
];
/// Settings by GPU number, under the names other miners use. The first value is for GPU 0.
/// They win over the brand's. A GPU without a value is left alone, so that one number
/// cannot reach a card of the other brand by accident.
const CARD: [(&str, &str); 5] = [("cclk", "core"), ("mclk", "mem"), ("coff", "core-offset"), ("moff", "mem-offset"), ("pl", "power")];

pub fn option(name: &str) -> bool {
    BRAND.iter().any(|(key, ..)| *key == name) || CARD.iter().any(|(key, _)| *key == name)
}

#[cfg(any(target_os = "linux", test))]
/// The value at a place in a list, where "*" leaves a card alone.
fn pick(list: &str, place: usize) -> Option<i32> {
    list.split(',').nth(place)?.parse().ok()
}

pub fn set(name: &str, value: &str) -> Result<()> {
    let brand = BRAND.iter().find(|(key, ..)| *key == name);
    let setting = CARD.iter().find(|(key, _)| *key == name).map(|(_, setting)| *setting);
    ensure!(brand.is_some() || setting.is_some(), "Unknown clock option {name}");
    for item in value.split(',').filter(|item| *item != "*") {
        let number: i32 = item.parse().with_context(|| format!("{name} expects whole numbers, with * to skip a GPU"))?;
        let fits = |(_, low, high): &(&str, i32, i32)| (*low..=*high).contains(&number);
        let allowed = match (brand, setting) {
            (Some(range), _) => fits(range),
            (_, Some(setting)) => BRAND.iter().filter(|(key, ..)| key.split_once('-').is_some_and(|(_, s)| s == setting)).any(fits),
            _ => false,
        };
        ensure!(allowed, "{name} {number} is out of range");
    }
    ensure!(cfg!(target_os = "linux") || cfg!(test), "{name} works on Linux and HiveOS only");
    WANTED.lock().unwrap().insert(name.into(), value.into());
    Ok(())
}

/// For the environment of a worker.
pub fn export() -> Option<(&'static str, String)> {
    let wanted = WANTED.lock().unwrap();
    (!wanted.is_empty()).then(|| (ENV, wanted.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join(" ")))
}

/// What to set on one card. `place` is its position among the cards of its brand.
#[cfg(any(target_os = "linux", test))]
fn for_card(all: &BTreeMap<String, String>, nvidia: bool, place: Option<usize>, id: usize) -> Result<Values> {
    let prefix = if nvidia { "nvidia-" } else { "amd-" };
    let mut values = Values::new();
    for (key, list) in all {
        let Some(setting) = key.strip_prefix(prefix) else { continue };
        let place = if list.contains(',') { place.context("its place among the cards is unknown")? } else { 0 };
        if let Some(value) = pick(list, place) {
            values.insert(setting.into(), value);
        }
    }
    for (key, setting) in CARD {
        if let Some(value) = all.get(key).and_then(|list| pick(list, id)) {
            values.insert(setting.into(), value);
        }
    }
    Ok(values)
}

/// PCI buses of the cards a driver runs, in order.
#[cfg(target_os = "linux")]
fn buses(driver: &str) -> Vec<u32> {
    let mut all: Vec<u32> = std::fs::read_dir(format!("/sys/bus/pci/drivers/{driver}")).into_iter().flatten().flatten()
        .filter_map(|d| {
            let name = d.file_name();
            let mut parts = name.to_str()?.split([':', '.']);
            let bus = u32::from_str_radix(parts.nth(1)?, 16).ok()?;
            // Function 0 is the card itself
            (parts.nth(1)? == "0").then_some(bus)
        })
        .collect();
    all.sort_unstable();
    all.dedup();
    all
}

/// Sets one card. Called once per card and run; a failure is reported and mining goes on.
#[cfg(target_os = "linux")]
pub fn apply(id: usize, bus: Option<u32>, nvidia: bool) {
    static DONE: Mutex<std::collections::BTreeSet<usize>> = Mutex::new(std::collections::BTreeSet::new());
    let mut all = WANTED.lock().unwrap().clone();
    if let Ok(given) = std::env::var(ENV) {
        all.extend(given.split(' ').filter_map(|s| s.split_once('=')).map(|(k, v)| (k.to_owned(), v.to_owned())));
    }
    if all.is_empty() || !DONE.lock().unwrap().insert(id) {
        return;
    }
    let result = bus.context("its PCI bus is unknown").and_then(|bus| {
        let place = buses(if nvidia { "nvidia" } else { "amdgpu" }).iter().position(|b| *b == bus);
        let wanted = for_card(&all, nvidia, place, id)?;
        if wanted.is_empty() {
            return Ok(String::new());
        }
        if nvidia { nvml::apply(bus, &wanted) } else { amd::apply(&amd::find(bus)?, &wanted) }
    });
    match result {
        Ok(done) if done.is_empty() => {}
        Ok(done) => println!("[+] GPU {id} {} settings: {done}", if nvidia { "NVIDIA" } else { "AMD" }),
        Err(e) => eprintln!("[-] GPU {id} settings not applied: {e:#}"),
    }
}
#[cfg(not(target_os = "linux"))]
pub fn apply(_id: usize, _bus: Option<u32>, _nvidia: bool) {}

#[cfg(target_os = "linux")]
mod nvml {
    use super::*;
    use dlopen2::raw::Library;
    use std::ffi::{c_char, c_void, CString};
    type Dev = *mut c_void;

    fn check(code: i32, what: &str) -> Result<()> {
        ensure!(code == 0, "{what}: {}", match code {
            2 => "not accepted by the driver".to_owned(),
            3 => "not supported by this card".to_owned(),
            4 => "needs root".to_owned(),
            6 => "card not found".to_owned(),
            n => format!("NVML error {n}"),
        });
        Ok(())
    }

    pub fn apply(bus: u32, wanted: &Values) -> Result<String> {
        let path = std::env::var("NFM_NVML").unwrap_or_else(|_| "libnvidia-ml.so.1".into());
        let lib = Library::open(path).context("NVML is not available")?;
        let mut done = vec![];
        // SAFETY: the signatures are those of nvml.h, and the library outlives every call
        unsafe {
            let init: unsafe extern "C" fn() -> i32 = lib.symbol("nvmlInit_v2")?;
            let find: unsafe extern "C" fn(*const c_char, *mut Dev) -> i32 = lib.symbol("nvmlDeviceGetHandleByPciBusId_v2")?;
            check(init(), "NVML")?;
            let mut dev: Dev = std::ptr::null_mut();
            let place = CString::new(format!("00000000:{bus:02X}:00.0"))?;
            check(find(place.as_ptr(), &mut dev), "card")?;
            if wanted.contains_key("default") {
                for name in ["nvmlDeviceResetGpuLockedClocks", "nvmlDeviceResetMemoryLockedClocks"] {
                    let reset: Result<unsafe extern "C" fn(Dev) -> i32, _> = lib.symbol(name);
                    if let Ok(reset) = reset {
                        let _ = reset(dev);
                    }
                }
                // Cards that take no offset have none to remove
                for name in ["nvmlDeviceSetGpcClkVfOffset", "nvmlDeviceSetMemClkVfOffset"] {
                    let set: Result<unsafe extern "C" fn(Dev, i32) -> i32, _> = lib.symbol(name);
                    if let Ok(set) = set {
                        let _ = set(dev, 0);
                    }
                }
                let stock: unsafe extern "C" fn(Dev, *mut u32) -> i32 = lib.symbol("nvmlDeviceGetPowerManagementDefaultLimit")?;
                let set: unsafe extern "C" fn(Dev, u32) -> i32 = lib.symbol("nvmlDeviceSetPowerManagementLimit")?;
                let mut limit = 0;
                if stock(dev, &mut limit) == 0 {
                    check(set(dev, limit), "default power")?;
                }
                done.push("defaults restored".into());
            }
            if let Some(&watts) = wanted.get("power") {
                let limits: unsafe extern "C" fn(Dev, *mut u32, *mut u32) -> i32 = lib.symbol("nvmlDeviceGetPowerManagementLimitConstraints")?;
                let set: unsafe extern "C" fn(Dev, u32) -> i32 = lib.symbol("nvmlDeviceSetPowerManagementLimit")?;
                let (mut low, mut high) = (0, 0);
                check(limits(dev, &mut low, &mut high), "power")?;
                let value = watts as u32 * 1000;
                ensure!((low..=high).contains(&value), "power must be {}..{} W on this card", low.div_ceil(1000), high / 1000);
                check(set(dev, value), "power")?;
                done.push(format!("power {watts} W"));
            }
            if let Some(&mhz) = wanted.get("core") {
                let set: unsafe extern "C" fn(Dev, u32, u32) -> i32 = lib.symbol("nvmlDeviceSetGpuLockedClocks")?;
                check(set(dev, mhz as u32, mhz as u32), "core")?;
                done.push(format!("core {mhz} MHz"));
            }
            if let Some(&mhz) = wanted.get("mem") {
                let set: unsafe extern "C" fn(Dev, u32, u32) -> i32 = lib.symbol("nvmlDeviceSetMemoryLockedClocks")?;
                check(set(dev, mhz as u32, mhz as u32), "memory")?;
                done.push(format!("memory {mhz} MHz"));
            }
            for (key, label, range, set) in [
                ("core-offset", "core offset", "nvmlDeviceGetGpcClkMinMaxVfOffset", "nvmlDeviceSetGpcClkVfOffset"),
                ("mem-offset", "memory offset", "nvmlDeviceGetMemClkMinMaxVfOffset", "nvmlDeviceSetMemClkVfOffset"),
            ] {
                let Some(&mhz) = wanted.get(key) else { continue };
                let set: unsafe extern "C" fn(Dev, i32) -> i32 = lib.symbol(set).with_context(|| format!("{label} needs a newer NVIDIA driver"))?;
                let range: Result<unsafe extern "C" fn(Dev, *mut i32, *mut i32) -> i32, _> = lib.symbol(range);
                let (mut low, mut high) = (0, 0);
                if range.is_ok_and(|range| range(dev, &mut low, &mut high) == 0) {
                    ensure!((low..=high).contains(&mhz), "{label} must be {low}..{high} on this card");
                }
                check(set(dev, mhz), label)?;
                done.push(format!("{label} {mhz:+} MHz"));
            }
        }
        Ok(done.join(", "))
    }
}

#[cfg(any(target_os = "linux", test))]
mod amd {
    use super::*;
    use std::path::Path;

    #[cfg(target_os = "linux")]
    pub fn find(bus: u32) -> Result<std::path::PathBuf> {
        std::fs::read_dir("/sys/bus/pci/drivers/amdgpu")?
            .flatten()
            .find(|d| {
                let name = d.file_name();
                name.to_str().and_then(|s| s.split(':').nth(1)).is_some_and(|id| u32::from_str_radix(id, 16) == Ok(bus))
            })
            .map(|d| d.path())
            .context("card not found")
    }

    fn put(path: &Path, text: &str) -> Result<()> {
        let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        // The driver acts on each write, so a command must arrive in one piece
        std::fs::OpenOptions::new().write(true).open(path)
            .and_then(|mut f| std::io::Write::write_all(&mut f, text.as_bytes()))
            .with_context(|| format!("{name} refused {text:?}"))
    }

    /// The range the driver allows, such as "SCLK:     500Mhz       2900Mhz".
    pub fn range(table: &str, key: &str) -> Option<(i32, i32)> {
        let line = table.split("OD_RANGE:").nth(1)?.lines().find(|l| l.trim().starts_with(key))?;
        let mut numbers = line.split(':').nth(1)?.split_whitespace()
            .filter_map(|s| s.trim_end_matches(|c: char| c.is_ascii_alphabetic()).parse().ok());
        Some((numbers.next()?, numbers.next()?))
    }

    pub fn apply(dir: &Path, wanted: &Values) -> Result<String> {
        let mut done = vec![];
        ensure!(["core-offset", "mem-offset"].iter().all(|k| !wanted.contains_key(*k)), "clock offsets are for NVIDIA cards");
        let hwmon = std::fs::read_dir(dir.join("hwmon")).ok().and_then(|all| all.flatten().map(|d| d.path())
            .find(|d| d.join("power1_cap").exists()));
        if wanted.contains_key("default") {
            let file = dir.join("pp_od_clk_voltage");
            // Without it clocks cannot have been changed
            if std::fs::read_to_string(&file).is_ok_and(|table| !table.trim().is_empty()) {
                put(&file, "r\n")?;
                put(&file, "c\n")?;
            }
            put(&dir.join("power_dpm_force_performance_level"), "auto")?;
            if let Some((hwmon, stock)) = hwmon.as_ref().and_then(|d| Some((d, std::fs::read_to_string(d.join("power1_cap_default")).ok()?))) {
                put(&hwmon.join("power1_cap"), stock.trim())?;
            }
            done.push("defaults restored".into());
        }
        if let Some(&watts) = wanted.get("power") {
            let hwmon = hwmon.as_ref().context("power cannot be set on this card")?;
            let read = |name: &str| std::fs::read_to_string(hwmon.join(name)).ok()?.trim().parse::<i64>().ok();
            let value = i64::from(watts) * 1_000_000;
            let (low, high) = (read("power1_cap_min").unwrap_or(0), read("power1_cap_max").context("power limit unknown")?);
            ensure!((low..=high).contains(&value), "power must be {}..{} W on this card", low / 1_000_000, high / 1_000_000);
            put(&hwmon.join("power1_cap"), &value.to_string())?;
            done.push(format!("power {watts} W"));
        }
        if ["core", "mem", "voltage-offset"].iter().all(|k| !wanted.contains_key(*k)) {
            return Ok(done.join(", "));
        }
        let file = dir.join("pp_od_clk_voltage");
        let table = std::fs::read_to_string(&file).context("clocks are locked, enable amdgpu overdrive")?;
        // Polaris and Vega list a voltage per state and take different commands
        ensure!(table.contains("OD_RANGE:") && !table.split("OD_RANGE:").next().unwrap_or("").lines()
            .any(|l| l.contains("Hz") && l.to_ascii_lowercase().contains("mv")),
            "clocks can be set on RDNA cards only, use the HiveOS settings for this one");
        let mut commands = vec![];
        for (key, command, name) in [("core", "s 1", "SCLK"), ("mem", "m 1", "MCLK")] {
            let Some(&mhz) = wanted.get(key) else { continue };
            let (low, high) = range(&table, name).with_context(|| format!("{key} cannot be set on this card"))?;
            ensure!((low..=high).contains(&mhz), "{key} must be {low}..{high} MHz on this card");
            commands.push(format!("{command} {mhz}"));
            done.push(format!("{} {mhz} MHz", if key == "mem" { "memory" } else { key }));
        }
        if let Some(&mv) = wanted.get("voltage-offset") {
            ensure!(table.contains("OD_VDDGFX_OFFSET"), "voltage offset cannot be set on this card");
            commands.push(format!("vo {mv}"));
            done.push(format!("voltage {mv:+} mV"));
        }
        put(&dir.join("power_dpm_force_performance_level"), "manual")?;
        for command in commands.iter().map(String::as_str).chain(["c"]) {
            put(&file, &format!("{command}\n"))?;
        }
        Ok(done.join(", "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const RX6600: &str = "OD_SCLK:\n0: 500Mhz\n1: 2684Mhz\nOD_MCLK:\n0: 97Mhz\n1: 875MHz\nOD_VDDGFX_OFFSET:\n0mV\nOD_RANGE:\nSCLK:     500Mhz       2850Mhz\nMCLK:     674Mhz        950Mhz\n";

    fn card(table: &str) -> std::path::PathBuf {
        static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("nfm-clocks-{}-{n}", std::process::id()));
        std::fs::create_dir_all(dir.join("hwmon/hwmon3")).unwrap();
        for (name, text) in [("pp_od_clk_voltage", table), ("power_dpm_force_performance_level", "auto"),
            ("hwmon/hwmon3/power1_cap", "100000000"), ("hwmon/hwmon3/power1_cap_max", "120000000"), ("hwmon/hwmon3/power1_cap_min", "0"), ("hwmon/hwmon3/power1_cap_default", "100000000")] {
            std::fs::write(dir.join(name), text).unwrap();
        }
        dir
    }
    fn values(text: &str) -> Values {
        text.split(' ').map(|s| s.split_once('=').unwrap()).map(|(k, v)| (k.into(), v.parse().unwrap())).collect()
    }
    fn texts(text: &str) -> BTreeMap<String, String> {
        text.split(' ').map(|s| s.split_once('=').unwrap()).map(|(k, v)| (k.into(), v.into())).collect()
    }

    #[test]
    fn brands_stay_apart() {
        let all = texts("nvidia-core=1750 nvidia-mem-offset=2000 amd-core=2000 amd-power=70 amd-default=1");
        assert_eq!(for_card(&all, true, Some(0), 0).unwrap(), values("core=1750 mem-offset=2000"));
        assert_eq!(for_card(&all, true, None, 1).unwrap(), values("core=1750 mem-offset=2000"));
        assert_eq!(for_card(&all, false, Some(0), 2).unwrap(), values("core=2000 power=70 default=1"));
        assert!(for_card(&texts("nvidia-core=1750"), false, Some(0), 0).unwrap().is_empty());
    }
    #[test]
    fn lists_reach_the_right_card() {
        // Two NVIDIA cards, GPU 0 and 1, and an AMD card, GPU 2
        let all = texts("nvidia-core=1750,*,1500 nvidia-power=220");
        assert_eq!(for_card(&all, true, Some(0), 0).unwrap(), values("core=1750 power=220"));
        assert_eq!(for_card(&all, true, Some(1), 1).unwrap(), values("power=220"));
        assert!(for_card(&all, true, None, 1).is_err());
        let all = texts("cclk=1750,1650,2000 moff=2000,1500 pl=*,*,70 nvidia-core=1000");
        assert_eq!(for_card(&all, true, Some(1), 1).unwrap(), values("core=1650 mem-offset=1500"));
        assert_eq!(for_card(&all, false, Some(0), 2).unwrap(), values("core=2000 power=70"));
        // One number is for GPU 0 and never spreads to the others
        assert!(for_card(&texts("cclk=1750"), false, Some(0), 2).unwrap().is_empty());
    }
    #[test]
    fn values_are_checked() {
        for (key, value) in [("nvidia-core", "99999"), ("nvidia-core", "x"), ("nvidia-core", "1750,"), ("amd-voltage-offset", "50"),
            ("amd-fan", "50"), ("nvidia-power", "0"), ("cclk", "1750,9999"), ("amd-default", "0")] {
            assert!(set(key, value).is_err(), "{key} {value}");
        }
    }
    /// Needs a stand-in for NVML, given in NFM_NVML.
    #[cfg(target_os = "linux")]
    #[test]
    #[ignore]
    fn nvidia_settings_reach_one_card() {
        let all = values("default=1 core=1750 core-offset=255 mem-offset=2000 power=200");
        assert_eq!(nvml::apply(10, &all).unwrap(), "defaults restored, power 200 W, core 1750 MHz, core offset +255 MHz, memory offset +2000 MHz");
        assert!(nvml::apply(3, &all).is_err());
        assert!(nvml::apply(10, &values("power=400")).is_err());
    }
    #[test]
    fn amd_settings_follow_the_card_limits() {
        assert_eq!(amd::range(RX6600, "MCLK"), Some((674, 950)));
        let dir = card(RX6600);
        assert_eq!(amd::apply(&dir, &values("core=2000 mem=930 voltage-offset=-50 power=70")).unwrap(),
            "power 70 W, core 2000 MHz, memory 930 MHz, voltage -50 mV");
        assert!(std::fs::read_to_string(dir.join("hwmon/hwmon3/power1_cap")).unwrap().starts_with("70000000"));
        assert!(std::fs::read_to_string(dir.join("power_dpm_force_performance_level")).unwrap().starts_with("manual"));
        assert_eq!(amd::apply(&dir, &values("default=1")).unwrap(), "defaults restored");
        assert!(std::fs::read_to_string(dir.join("power_dpm_force_performance_level")).unwrap().starts_with("auto"));
        assert!(std::fs::read_to_string(dir.join("hwmon/hwmon3/power1_cap")).unwrap().starts_with("100000000"));
        for bad in ["mem=1200", "power=200", "core-offset=255"] {
            let dir = card(RX6600);
            assert!(amd::apply(&dir, &values(bad)).is_err());
            assert_eq!(std::fs::read_to_string(dir.join("pp_od_clk_voltage")).unwrap(), RX6600);
            let _ = std::fs::remove_dir_all(dir);
        }
        let polaris = card("OD_SCLK:\n0: 300MHz 750mV\nOD_MCLK:\n0: 300MHz 750mV\nOD_RANGE:\nSCLK: 300MHz 2000MHz\n");
        assert!(amd::apply(&polaris, &values("core=1200")).is_err());
        let _ = std::fs::remove_dir_all(dir);
        let _ = std::fs::remove_dir_all(polaris);
    }
}
