# Setup and options

## Pool settings

Use `noncefoundry.online` with the port below. Check the [pool page](https://noncefoundry.online/) for network availability and payout terms.

| Coin | PPLNS | SOLO | Connection |
| --- | ---: | ---: | --- |
| IMN | 19461 | 19462 | Hallmark Stratum TCP |
| QTMC | 3443 | 3444 | TLS by default |
| ATHO | 19511 | 19511 | TLS, select the mode with `--mode PPLNS` or `--mode SOLO` |
| VNM | 19501 | 19502 | Direct Groestl Stratum |
| EPROOF | 19441 | 19442 | Eonproof HTTP |
| VARV | 19421 | 19422 | Yespower Stratum |
| BI3 | 19431 | 19432 | Yespower Stratum |

For ATHO, use `--pool tls://noncefoundry.online:19511`. Keep the worker name separate from the wallet address. Use up to 24 letters, digits, underscores or hyphens. All seven coins include separate SOLO start files. Use --mode SOLO or --mode PPLNS with the default pool, or set mode in each JSON section.

For a backup, add `--backup-pool HOST:PORT --retries 1 --retry-pause 5`. The miner checks the primary every 120 seconds. Set `--failback 0` to stay on the backup. ATHO requires TLS for backups too. For other Stratum pools, use `stratum+ssl://` when the server supports TLS.

## Command line

Replace the address and pool in these examples. On Windows, use `.\noncefoundryminer.exe` instead of `./noncefoundryminer`.

```sh
./noncefoundryminer --coin QTMC --address YOUR_QTMC_ADDRESS --worker rig01 --devices 0,2
./noncefoundryminer --coin VARV --address YOUR_VARV_ADDRESS --pool noncefoundry.online:19421
```

| Option | Use |
| --- | --- |
| `--list` | Show GPU indices |
| `--devices 0,2 --intensity 95,80` | Set GPU duty cycles in device order |
| `--temp-stop 85 --temp-resume 75` | Pause and resume each GPU at these temperatures in °C |
| `--threads 4` | Use a fixed CPU thread count instead of automatic tuning |
| `--retune` | Rebuild the CPU tuning profile |
| `--worker-per-gpu` | Show every card as its own worker on the pool (HiveOS: `worker-per-gpu=1`) |
| `--nvidia-core 1750` `--nvidia-core-offset 255` `--nvidia-mem-offset 2000` `--nvidia-power 200` | Clocks and power limit for NVIDIA cards only (Linux, root) |
| `--amd-core 2000` `--amd-mem 930` `--amd-voltage-offset -50` `--amd-power 70` | The same for AMD RDNA cards only (Linux, root) |
| `--nvidia-core 1750,*,1650` | A list sets the cards of one brand in PCI order, `*` skips a card |
| `--cclk 1750,1650,2000` `--mclk` `--coff` `--moff` `--pl` | Core and memory clock, core and memory offset (NVIDIA) and power limit in watts by GPU number, starting at 0 |
| `--nvidia-default 1` `--amd-default 1` | Restore stock clocks first, for example when HiveOS set one clock for every card |
| `--watchdog 60` | Restart a failed or stalled worker up to three times |
| `--api-port 4067` | Read local stats at http://127.0.0.1:4067/stats |
| `--pool-stats` | Request worker and wallet stats from NonceFoundry once a minute |
| `--interactive` | Press H and Enter for controls |
| `--help` | List command-line options |

For custom Yespower, use `-a yespower --param-n N --param-r R --param-key KEY --pool HOST:PORT --address LOGIN`. On external pools the 1% developer fee goes to VARV for 2048/8 or BI3 for 2048/32. Other parameter pairs have no developer fee.

## Dual mining

The supplied example runs a 12-second benchmark. For live mining, save a configuration like this as `config.json` and replace both addresses.

```json
{
  "watchdog": 60,
  "gpu": { "coin": "QTMC", "address": "YOUR_QTMC_ADDRESS", "devices": "all" },
  "cpu": { "coin": "VARV", "address": "YOUR_VARV_ADDRESS", "threads": 4 }
}
```

Each section accepts its own `pool` and `backup_pool`. Run `--check-config config.json` to check the settings without mining. Start with `--config config.json`.

## HiveOS

Choose **Custom** in the Flight Sheet and paste the HiveOS archive URL from the [release](https://github.com/NonceFoundry/NonceFoundryMiner/releases/tag/v2.4.0) into **Installation URL**.

| Field | QTMC example |
| --- | --- |
| Miner name | `noncefoundryminer` |
| Hash algorithm | `qtmc` |
| Wallet and worker template | `%WAL%.%WORKER_NAME%` |
| Pool URL | `noncefoundry.online:3443` |
| Pass | `x` |
| Extra config arguments | `coin=qtmc devices=all` |

For dual mining, append `dual=varv cpu-wallet=YOUR_VARV_ADDRESS threads=4`. Set `backup=` and `cpu-backup=` separately. For ATHO, use `coin=atho mode=PPLNS` and the TLS URL above.

HiveOS and VNM CUDA support are experimental. GPU mining requires the appropriate driver. ATHO uses OpenCL for device detection even with CUDA.

## Offline checks

```sh
./noncefoundryminer --diagnostics
./noncefoundryminer --coin BI3 --bench 30
./noncefoundryminer --bench-all 15 --no-tune
```

Benchmarks use your hardware without connecting to a pool. Verify downloads against the SHA256 file before running them.

## Build from source

Install Python 3.9+, stable Rust and the Visual Studio C++ Build Tools on Windows, or GCC, Make and Perl on Linux.

```sh
python tools/build_private.py
```

For a build without the developer fee, use `python tools/build_private.py --no-default-features`. For CUDA libraries, install the CUDA toolkit and run `cuda\build-windows.cmd` or `sh cuda/build-linux.sh`.

The build script remaps local paths, checks the executable and runs the release tests.
Use Python 3 on Linux. Bare Cargo commands skip this protection.
The package scripts check each archive before replacing the output.
For a new release, change the version in `Cargo.toml` and add a changelog heading. The build and `hive/package.sh` update the HiveOS scripts, links and filenames.
Run `python tests/release_local.py` on the three packages before publishing checksums.
To check an individual executable or archive, run `python tools/release_privacy.py FILE`.

## Internet Money (IMN)

Use an OpenCL GPU with at least 6 GB of memory. The card builds the dataset at every start, which usually takes seconds. If it cannot, the CPU does it once and keeps the result in `imoney-cache`. That takes longer and needs 5 GB of free disk space.

    noncefoundryminer --coin IMN --pool noncefoundry.online:19461 --address YOUR_IMN_ADDRESS --worker rig01 --device 0

Use port 19461 for PPLNS or 19462 for SOLO. Run **noncefoundryminer --coin IMN --list-devices** to find the GPU index.

In HiveOS use **%WAL%.%WORKER_NAME%**, the pool host and port above, and **coin=imn devices=0**. For multiple GPUs use devices=0,2 or devices=all. You can also add dual=varv or dual=bi3 and a CPU wallet. IMN uses --power for the GPU duty cycle and --intensity 10 through 24 for the batch exponent. Without it the batch size follows the speed of the card. IMN backups use TCP and must serve the same network. Timed runs stop on disconnect. Automatic failover is for continuous mining.
