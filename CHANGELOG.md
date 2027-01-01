# 2.3.2

- Fixed IMN on NVIDIA cards that stopped with CL_INVALID_BUFFER_SIZE. The dataset is now split to fit the driver's buffer limit.
- IMN is about 10% faster on Radeon RX 9070 XT.
- AMD cards show their retail name instead of a chip code such as gfx1032.

# 2.3.1

- IMN builds its dataset on the GPU in seconds. It no longer needs 4.6 GB of RAM per card or a cache file on disk.
- Watchdog no longer restarts workers that are still preparing the dataset.
- If a card cannot build the dataset, workers take turns on the CPU and share one file.
- IMN keeps the dataset in GPU memory when the pool connection drops.
- HiveOS package installs under the right name and accepts options such as `--coin IMN`.

# 2.3.0

- Mine Internet Money (IMN) on OpenCL GPUs with separate PPLNS and SOLO launchers.
- Verify the NonceFoundry IMN mainnet genesis and check GPU results against the CPU.
- Cache the Hallmark dataset between runs and report IMN shares in HiveOS.
- Check release archives for local build paths before publishing.

# 2.2.0

- ATHO now picks up new blocks faster on pools with live notifications.
- Run any supported GPU coin alongside VARV or BI3, including on HiveOS.
- Set separate backup pools for CPU and GPU. Watchdog now detects stalled CPU workers.
- Benchmark all six coins with one command.

# 2.1.0

- Added Atho mining with TLS and automatic reconnect.
- Faster ATHO on Radeon RX 9070 series and CUDA support for NVIDIA.
- Added PPLNS and SOLO launchers and the ATHO `--until-block` option.

# 2.0.0

- Mine on CPU and GPU together, with separate speeds and share counts.
- Added VNM Groestl with OpenCL, CUDA and multi-GPU support. Use start_VNM for PPLNS or start_VNM_SOLO for SOLO.
- Added EPROOF GPU mining, automatic CPU tuning, GPU intensity controls and temperature limits.
- Added backup pools, worker restarts and a local stats API.
- No developer fee on NonceFoundry, VNM or EPROOF. QTMC, VARV and BI3 use 1% on other pools.

Veinium mainnet launches 2 January 2027 at 17:00 UTC. Mining opens once the node is synced. Check https://noncefoundry.online/vnm

VNM CUDA, physical multi-GPU rigs and HiveOS are experimental.
