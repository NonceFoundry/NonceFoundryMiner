# NonceFoundry Miner v2.2.0

**ATHO**, **QTMC**, **VNM** and **EPROOF** on AMD & NVIDIA GPUs (OpenCL) · **VARV** and **BI3** on CPU (Yespower) · Windows x64 / Linux x86_64 · **0% dev fee on NonceFoundry, 1% elsewhere** (ATHO, VNM, EPROOF and unmatched Yespower profiles: 0%)

## Atho GPU mining

Run `start_ATHO` for PPLNS or `start_ATHO_SOLO` for SOLO. Paste your public ATHO address without a worker suffix. Add `--worker rig01` on the command line to track a rig across reconnects. Use 1–24 letters (A–Z, a–z), digits, underscores or hyphens. HiveOS uses the rig name. Payouts still go to the base address. ATHO uses one GPU per process with no miner fee. NVIDIA uses CUDA when available. Use `--backend opencl` to force OpenCL. Both backends require an OpenCL driver for device detection.

```text
noncefoundryminer --coin ATHO --pool tls://noncefoundry.online:19511 --address YOUR_ATHO_ADDRESS --mode PPLNS --device 0
```

Use `--mode SOLO` for solo mining. Add `--until-block` to exit after your first accepted block or `--shares 10` for a short test. Remote connections require TLS and the atho-nf/1 protocol. On HiveOS use `coin=atho mode=PPLNS devices=0` with that TLS URL. Use `--devices all` or a list such as `--devices 0,2` to launch a worker per GPU. The parallel client supports watchdog, backup pool, API and HiveOS statistics. Use a distinct TLS endpoint for the backup.

[NonceFoundry ATHO](https://noncefoundry.online/atho) charges 1.5% for the last 63 PPLNS shares or 1% for SOLO. Payouts follow 200 confirmations.

Choose a coin with `--coin VARV` or `--coin BI3`. The same option accepts QTMC, ATHO, VNM and EPROOF. You can also use `-a`: `qtmc`, `eproof`, `varv`, `bi3`, or `yespower` with your own parameters.

Run `noncefoundryminer --diagnostics` to list CPU features, OpenCL devices and CUDA library presence. This does not benchmark or verify the CUDA driver. Use `--check-config config.json` to check settings and local GPU selection offline. Pool access and payout eligibility are not tested.

QTMC ships with CUDA kernels for RTX 20, 30, 40 and 50 series cards and an OpenCL fallback. Smaller live batches let the miner switch jobs sooner. The network reader runs during GPU work and shares go out before intensity delays.

## Quick start

Extract the archive and run the start file for your coin. On Windows use `start_QTMC.bat`, on Linux use `./start_QTMC.sh`. Enter your public payout address when prompted. Edit the launcher to change your worker or pool. For a single GPU use `--device 0` on the command line.

## VNM Groestl

Veinium mainnet launches 2 January 2027 at 17:00 UTC. Mining opens once the node is synced. Check https://noncefoundry.online/vnm

| Mode | Stratum URL | Windows | Linux |
| --- | --- | --- | --- |
| PPLNS | `stratum+tcp://noncefoundry.online:19501` | `start_VNM.bat` | `./start_VNM.sh` |
| SOLO | `stratum+tcp://noncefoundry.online:19502` | `start_VNM_SOLO.bat` | `./start_VNM_SOLO.sh` |

Enter your public VNM mainnet address. The launchers retry while the pool is locked. To use another compatible pool, edit POOL in the launcher. On HiveOS set Pool URL and use `coin=vnm devices=all backend=opencl`. VNM and ATHO can run alongside VARV or BI3 in HiveOS dual mode.

`--coin vnm --pool stratum+tcp://noncefoundry.online:19501 --address YOUR_VNM_ADDRESS --backend opencl --devices all --batch 262144 --watchdog 60`

Use `--backend cuda` for NVIDIA. Each GPU opens a separate session. The server must issue distinct extranonces, set_target and a fresh notify after each submission. Servers advertising submit_many accept up to 128 results per job. Other servers receive the strongest result. Use `stratum+ssl://host:port` for TLS. Plain TCP is unencrypted.

## Dual mining and monitoring

Run `noncefoundryminer --config config.example.json` for a 12-second offline test. Copy the file to `config.json` for your own settings. Remove `bench` and add both public payout addresses before mining. The included start files enable a 60-second watchdog for the six built-in coins.

For live mining, remove `bench` and set a public payout address in each section. Omit a section to use one device type. All six coins use their default endpoint unless you set `pool`. VNM defaults to PPLNS on port 19501. Never enter private keys.

```json
{
  "api_port": 4067,
  "watchdog": 60,
  "gpu": {"coin": "QTMC", "address": "YOUR_QTMC_ADDRESS", "worker": "rig01", "devices": "all", "intensity": 90},
  "cpu": {"coin": "VARV", "address": "YOUR_VARV_ADDRESS", "worker": "cpu01", "threads": 4}
}
```

- Choose QTMC, ATHO, VNM or EPROOF for GPU and VARV or BI3 for CPU. CPU and GPU workers report separately. HiveOS dual mode is described below.
- Use `--devices 2,0 --intensity 85,60` for separate GPU duty cycles in selection order. A single percentage applies to all selected cards. Values range from 1 to 100. This inserts delays between batches and does not set a power limit.
- `--watchdog 60` restarts a failed or silent worker up to three times. The minimum timeout is 30 seconds. Startup allows at least 180 seconds before the first heartbeat. With the watchdog enabled each GPU has its own process. Restarts reset worker counters but retain pause, intensity adjustments and the remaining time limit. Press Ctrl+C to stop.
- `--api-port 4067` enables read-only `GET http://127.0.0.1:4067/stats`. Each worker reports speed in H/s. Mining results include accepted, rejected and stale counts, the last and mean share response times in milliseconds, and available GPU sensor readings. Stale counts use pool replies, including Stratum code 21. Developer replies are excluded. API and watchdog are off unless configured.
- `--bench-all 15 --no-tune` benchmarks QTMC, EPROOF, VARV, BI3, VNM and ATHO in sequence, 15 seconds each. No wallet or pool connection is needed. Use `--coin SYMBOL --bench 15` for one coin.

## Console and monitoring

Use `--interactive` or set `"interactive": true`. Type a key and press Enter.

| Key | Action |
| --- | --- |
| S / G | All workers / GPUs only |
| P | Pause or resume CPU and GPU |
| + / - | Adjust GPU duty by five percentage points |
| B | Measure active speeds for ten seconds |
| R | Reconnect to the primary pool |
| H / Q | Help / quit |

Use `--intensity auto` to start at 90%. Every five active samples the miner compares throughput and temperature, backs off near the stop temperature and drops a step if the speed gain is below 1%. Without a temperature reading it holds the current setting. `--temp-stop 82,85 --temp-resume 72,75` applies in device selection order. The maximum stop temperature is 85 C. In JSON use `temp_stop`, `temp_resume` and `failback` inside the worker section.

Set `"pool_stats": true` or pass `--pool-stats` to request wallet statistics once per minute while mining on NonceFoundry. The request sends your public payout address over HTTPS. Pool speed is per worker. Pending, available and latest confirmed payout are wallet values, so do not sum them across cards. The pool/local ratio appears after 15 minutes. Missing values are unavailable. Local API clients and log readers can see this information.

- **Blocks Found** counts distinct blocks attributed to this worker since pool monitoring started, including orphans. Switching mode or leaving the pool resets the count. Use unique worker names across machines.
- **Pool 15m** shows the pool's rolling hashrate. GPU totals require data for every card. Both pool fields show -- when monitoring is off or data is unavailable.
- **Best Share** is the highest difficulty submitted this session. **Efficiency** is the accepted percentage of accepted, rejected and stale shares. MH/s/W measures GPU energy efficiency.
- The API reports blocks_found, pool_hps_15m and efficiency_pct per worker. Unavailable values are null.

`avg_hps` lists 1, 5 and 15 minute speeds, using elapsed time until each window fills. Best share is the highest estimated work of a submitted user candidate, including rejected candidates. The measured fee is developer work divided by eligible user and developer work. Exempt work is counted separately. Incomplete cycles may show less than 1%.

`--watchdog 60` also detects a CPU or GPU worker reporting zero speed during active work. Waiting for a job, cooling and manual pauses do not count as zero-speed failures. Use `--log-file miner.log --log-mb 5` to keep worker output and statistics with three rotated backups. In JSON use `log_file` and `log_mb` at the top level.

## Multiple GPUs

QTMC uses all detected AMD and NVIDIA GPUs by default. Each NVIDIA card compares OpenCL, CUDA and CUDA precompute separately. Keep the CUDA library beside the miner. The OpenCL driver is required for discovery. EPROOF and AMD cards use OpenCL.

- Automatic GPU intensity saves stable settings per device, driver, coin and temperature limits. QTMC tuning compares OpenCL, including two fused theta variants, with available CUDA kernels. NVIDIA tuning profiles are checked at startup. Use `--retune` to benchmark again.
- The miner polls GPU sensors once per second. During mining each GPU pauses at 85 C and resumes at 75 C or below. This requires temperature readings from the driver.
- Set `NFM_CONTROL_DIR` to a local folder before launch. Create `gpu-0.pause` there to pause GPU 0 and remove it to resume. Use the GPU number from `--list`.
- List cards with `--list`. Select one with `--device 0` or several with `--devices 0,2`.
- Use `--bench 30 --devices all` for simultaneous per-card and total rates.
- Each card gets a separate pool connection and a worker suffix when multiple cards are selected. HiveOS uses `devices=all` or `devices=0,2`.

## Windows quick start

You can start the miner from Command Prompt (CMD) or PowerShell. Both run the same unsigned Windows executable. If you prefer to review and compile the code yourself, see [Build from source](#build-from-source).

### 1. Check the ZIP before extracting it

Download the Windows ZIP from the release. In File Explorer, open the folder containing the ZIP, type `cmd` in the address bar and press Enter. Run this command for **v2.2.0**.

~~~bat
certutil -hashfile NonceFoundryMiner-2.2.0-Windows-x64.zip SHA256
~~~

Compare the result with the Windows ZIP entry in SHA256SUMS-2.2.0.txt. Ignore letter case. If the values differ, stop. A match confirms the file matches the release checksum. It does not establish that the software is safe.

### 2. Choose a GPU

Install your AMD or NVIDIA driver with OpenCL support. Extract the ZIP, open the folder containing `noncefoundryminer.exe` and type `cmd` in the address bar again. List your GPUs and note the device number.

~~~bat
.\noncefoundryminer.exe --list
~~~

### 3. Start mining

Open [Getting Started](https://noncefoundry.online/qtmc/start#setup), choose PPLNS or SOLO, enter your **public** QTMC address and worker name, then select Windows and your GPU number. Choose **Copy command**, paste into CMD and press Enter. Never enter a private key or recovery phrase.

To edit a command by hand, replace `YOUR_QTMC_ADDRESS`, `rig01` and the device number below. Both ports use TLS by default.

**PPLNS · shared rewards · port 3443**

~~~bat
.\noncefoundryminer.exe -a qtmc --pool noncefoundry.online:3443 --address YOUR_QTMC_ADDRESS --worker rig01 --device 0
~~~

**SOLO · reward goes to the block finder after the pool fee · port 3444**

~~~bat
.\noncefoundryminer.exe -a qtmc --pool noncefoundry.online:3444 --address YOUR_QTMC_ADDRESS --worker rig01 --device 0
~~~

Look for **ACCEPT** in the terminal. Check your [miner dashboard](https://noncefoundry.online/qtmc/miner) using your public address. Press **Ctrl+C** to stop.

Optional checks before mining

~~~bat
.\noncefoundryminer.exe --test
.\noncefoundryminer.exe --bench 30
~~~

## EPROOF on GPU

EPROOF (Eonproof) uses SHA3-256. Create a wallet with the official [Eonproof software](https://github.com/eonproof-com/eonproof/releases/latest) and use its public address, which starts with `ep`. Setup help is on [EPROOF Getting Started](https://noncefoundry.online/eproof/start#setup).

**EPROOF · PPLNS 19441 / SOLO 19442**

~~~bat
.\noncefoundryminer.exe -a eproof --pool noncefoundry.online:19441 --address YOUR_EPROOF_ADDRESS --worker rig01 --device 0
~~~

- Check the kernel and your speed first with `-a eproof --test` and `-a eproof --bench 30`.
- The miner speaks the HTTP protocol of the official Eonproof pool software, so other compatible pools work too. The connection is not encrypted.
- ATHO, VNM and EPROOF have no developer fee on any pool.

## VARV and BI3 on CPU

Yespower is a CPU algorithm, so VARV and BI3 run on processor threads. No GPU or OpenCL driver is needed. Get a public address from the VARV or BI3 wallet, then open [VARV Getting Started](https://noncefoundry.online/varv/start#setup) or [BI3 Getting Started](https://noncefoundry.online/bi3/start#setup).

**VARV · PPLNS 19421 / SOLO 19422**

~~~bat
.\noncefoundryminer.exe -a varv --address YOUR_VARV_ADDRESS --worker rig01 -o noncefoundry.online:19421
~~~

**BI3 · PPLNS 19431 / SOLO 19432**

~~~bat
.\noncefoundryminer.exe -a bi3 --address YOUR_BI3_ADDRESS --worker rig01 -o noncefoundry.online:19431
~~~

- VARV and BI3 tune automatically. Up to 16 logical CPUs, the miner tries every thread count. Larger systems use L3-based candidates. It retests the top three and prefers fewer threads within 2% of the fastest. Windows can also test one hardware thread per physical core.
- During automatic VARV and BI3 mining, three consecutive 10-second samples more than 10% below the running baseline trigger a live test. The miner tries nearby thread counts on current work, checks the original count again and requires a repeatable gain above 3%. Live changes stay in memory. Fixed thread counts and `--no-tune` disable this check.
- The miner saves a local profile for each CPU and algorithm. Startup checks the saved speed and retunes below 90%. Use `--retune` to start fresh, `--threads N` to set a fixed count or `--no-tune` for a cache-based estimate. Try `noncefoundryminer --coin BI3 --bench 30` offline.
- Check speed and hashing first with `-a varv --test` and `-a bi3 --bench 30`.
- Yespower pools use plain TCP by default. Use `stratum+ssl://` only if the pool offers TLS.
- Other Yespower coins: `-a yespower --param-n 2048 --param-r 32 --param-key KEY -o HOST:PORT --address LOGIN`. On external pools, 1% of completed work goes to VARV for N=2048, r=8 or BI3 for N=2048, r=32. Only developer work uses the destination coin’s personalization string. Other custom profiles have no developer fee.

## HiveOS custom miner

For dual mode use a GPU wallet and pool as primary. Example extra arguments:

```text
coin=qtmc dual=varv cpu-wallet=YOUR_VARV_ADDRESS threads=4 intensity=auto
```

Use `dual=bi3` for BI3 and `cpu-pool=HOST:PORT` to override the secondary pool. GPU and CPU rates are separate in `hs` and `hs2`. Set `backup=HOST:PORT` for the GPU and `cpu-backup=HOST:PORT` for the CPU. ATHO requires `tls://HOST:PORT`. Both workers use `retries=1 retry-pause=5 failback=120` by default. HiveOS uses a 60-second watchdog for single mode and 90 seconds for dual. Set `watchdog=0` to disable it or choose at least 30 seconds. Set GPU temperature limits with `temp-stop=85 temp-resume=75`.

1. Add your public wallet address for the coin. Create a Flight Sheet and select that wallet.
2. Set **Pool** to **Configure in miner** and **Miner** to **Custom**. Open **Setup Miner Config**.
3. Use [the HiveOS archive](https://github.com/NonceFoundry/NonceFoundryMiner/releases/download/v2.2.0/noncefoundryminer-2.2.0-HiveOS.tar.gz) in **Installation URL**.

| Field | Value |
| --- | --- |
| Miner name | `noncefoundryminer` |
| Hash algorithm | `atho`, `vnm`, `qtmc`, `eproof`, `varv` or `bi3`. Set the same coin in Extra config. |
| Wallet and worker template | `%WAL%.%WORKER_NAME%` |
| Pool URL | ATHO `tls://noncefoundry.online:19511`, VNM `noncefoundry.online:19501` / `19502`, QTMC `noncefoundry.online:3443` / `3444`, EPROOF `stratum+tcp://noncefoundry.online:19441` / `19442`, VARV `stratum+tcp://noncefoundry.online:19421` / `19422`, BI3 `stratum+tcp://noncefoundry.online:19431` / `19432` |
| Pass | `x` |
| Extra config arguments | ATHO `coin=atho mode=PPLNS`. VNM `coin=vnm backend=opencl`. QTMC: blank for all GPUs. EPROOF: `algo=eproof`. VARV: `algo=varv`. BI3: `algo=bi3`. |

4. Save the Flight Sheet and apply it to the rig. Multi-GPU workers use suffixes such as `_0`. Check the accepted share count in the miner log.

For VARV or BI3 the rig runs one CPU process. Add `threads=8` to set the thread count, for example `coin=BI3 threads=8` or `algo=bi3 threads=8`. Use `devices=0,2` to select GPU indices 0 and 2. For QTMC and EPROOF, add `--no-tune` for faster startup or `--portable` for generic OpenCL. Example: `devices=0,2 --no-tune`.

HiveOS integration is experimental. The scripts were tested with simulated devices. Physical HiveOS rigs are unverified. Requires glibc 2.31+, jq and AMD or NVIDIA OpenCL drivers.

## Linux and troubleshooting

Extract the Linux archive and run `./NonceFoundry/noncefoundryminer --list`. CLI options match Windows. By default all supported GPUs are selected. Use `--devices 0,2` for a subset or `--device 0` for one card.

- No platforms or devices: check the vendor OpenCL driver and the OpenCL ICD loader.
- No accepted shares: check your wallet, pool and worker. For QTMC, use a qtmc/1 pool with a 32-bit prefix, mining.set_target and mining.notify. TLS is the default. Use stratum+tcp://host:port only for unencrypted connections.
- NVIDIA tuning compares kernels and work groups at startup. Compare `--bench 30 --no-tune` with `--bench 30` on the same GPU. Use `--preview` for an offline dashboard example.
- The miner skips developer work on `noncefoundry.online` and its subdomains, including PPLNS and SOLO. On other hosts, including IP addresses, 1% of hashes per completed cycle go to NonceFoundry PPLNS for the same coin (QTMC over TLS on 3443, VARV on 19421, BI3 on 19431), even when you mine SOLO. Custom Yespower follows the profile mapping above. ATHO, VNM and EPROOF have no developer fee. Your own work stays on your selected pool. CPU work is counted in hashes, including slow sessions. A failed or stalled fee connection returns to your pool without collecting missed work later. QTMC also checks the PPLNS mode at login. Pool fees are separate.

## Nonce prefetch

Compatible QTMC pools can assign more work on the same block template. At 75% of each range the miner requests one more prefix. A new job cancels queued work. Look for `Nonce prefetch enabled` at startup. Pools without the extension keep the standard qtmc/1 flow.

## Console

Use `-o HOST:PORT` to select a pool. Set `NO_COLOR=1` for line-based output. Use `--print-time SECONDS` to change the hash rate log interval from its default of 10 seconds.

### CPU acceleration

On x86-64 the miner detects AVX2 and SHA-NI independently. Check the startup line for the active paths. Use `--portable` to disable both for comparison. Each configuration has its own tuning profile. On Windows, set `$env:CC="C:/Program Files/LLVM/bin/clang-cl.exe"` before building to use an installed LLVM compiler.

### Windows CPU tuning

Automatic tuning compares Windows scheduling with a placement that fills performance cores first, then other physical cores and finally SMT siblings. It tests the top three thread counts with fixed placement. On hybrid CPUs, BI3 also tries the performance cores alone and a profile that leaves the first one free. To keep one, it must beat the selected Windows profile by more than 3% twice, with the order reversed on confirmation. Compare these offline runs before fixing a profile.

~~~bat
noncefoundryminer.exe --coin VARV --cpu-affinity physical --bench 60
noncefoundryminer.exe --coin BI3 --cpu-affinity performance --bench 60
noncefoundryminer.exe --coin BI3 --cpu-affinity performance --huge-pages --bench 60
~~~

`physical` selects one logical CPU per physical core. `performance` selects one per core in the fastest class reported by Windows. You can also pass a hexadecimal mask like `0x55`. Manual affinity disables automatic thread tuning and uses one thread per selected CPU. Add `--threads N` to use only the first N selected CPUs. Manual affinity supports one Windows processor group.

`--huge-pages` tries large pages for Yespower scratch memory. It uses the existing Lock pages in memory right and falls back to regular memory if unavailable. The benchmark reports how many threads used large pages. On systems with 2 MiB pages allow about 4 MiB per VARV thread or 10 MiB per BI3 thread. No system policy change is required to run with regular memory.

### Backup pools

Add `--backup-pool HOST:PORT` once per backup, in priority order. Use the same coin, protocol and payout address format on each server. Your public address and worker name go to each server you use.

~~~text
-o primary.example:3443 --backup-pool backup.example:3443 --retries 1 --retry-pause 5
~~~

By default the miner retries once, waiting five seconds between attempts. Set `--retries 0` to skip retries on the same server. After the last backup it tries the primary again. On a backup, the miner checks the primary protocol every 120 seconds and switches back after a valid response. Use `--failback 0` to stay on the backup or set an interval of at least five seconds. On HiveOS add `backup=backup.example:3443 retries=1 retry-pause=5` to Extra config arguments. The developer fee follows the active pool. Specify `stratum+ssl://` on each TLS endpoint for CPU coins.


## Build from source

Install Git and stable Rust. On Windows, install Visual Studio Build Tools with Desktop development with C++. On Linux, install gcc, make and perl. Clone the tagged release.

Review the code and dependencies before running Cargo. When ready, test and build.

~~~sh
cargo test --locked
cargo build --release --locked
~~~

On Windows, run `cd target\release` and use the same commands as above. On Linux, run `./target/release/noncefoundryminer --list` from the repository root and use that executable path in your launch command.

Build without the miner developer fee (pool fees still apply): `cargo build --release --locked --no-default-features`. For CUDA, install the CUDA toolkit and use `cuda\build-windows.cmd` on Windows or `sh cuda/build-linux.sh` on Linux. Package the Linux build with `python3 cuda/package-linux-x64.py` or `bash hive/package.sh`.

[Apache 2.0](LICENSE)
