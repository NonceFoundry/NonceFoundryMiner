# 2.4.0

- IMN is about 80% faster on the RX 9070 XT: 45.8 instead of 25.5 MH/s at stock clocks.
- IMN keeps its speed when the CPU is busy, for example with a CPU coin running alongside. On an RTX 3080 with every CPU core loaded it makes 56 instead of 48 MH/s. The batch size now follows the speed of the card.
- IMN is about 5% faster on NVIDIA cards held back by a low power limit.
- QTMC, ATHO and EPROOF are 7 to 11% faster on the RX 9070 XT: about 2010, 1940 and 1980 MH/s. NVIDIA gains 1 to 2%.
- GPU mining no longer slows down when a CPU coin runs alongside on every thread. CPU mining threads now run at a lower priority.
- VNM is several times faster with a new OpenCL kernel: 276 instead of 11 MH/s on the RTX 4080 SUPER and 215 instead of 61 MH/s on the RX 9070 XT. NVIDIA cards set to `cuda` use it as well.
- VNM picks its batch size by itself and no longer reconnects when it runs out of nonces.
- Added separate clock and power settings for NVIDIA and AMD on Linux and HiveOS, such as `nvidia-core=1750 nvidia-mem-offset=2000 amd-core=2000 amd-power=70`. Each card only gets the settings of its own brand.
- Clocks can also be set per GPU with `cclk`, `mclk`, `coff`, `moff` and `pl`, for example `cclk=1750,1650,2000`. `*` skips a GPU.
- `nvidia-default=1` and `amd-default=1` restore stock clocks before the other settings are applied.
- A rig now shows as one worker on the pool instead of one per GPU. Add `--worker-per-gpu` (HiveOS: `worker-per-gpu=1`) for the old names.
- A GPU stuck in its driver no longer blocks the miner. The other GPUs keep mining, and the stuck one is reported and shown at zero speed in HiveOS.
- HiveOS can restart the miner while a GPU is still stuck. Before, it stopped with "already running".
- IMN checks a GPU that stops finding valid shares and rebuilds its dataset if the results are wrong.
- Workers that ran for 30 minutes get all three watchdog restarts back.
- IMN, VNM, ATHO and EPROOF now carry the same 1% developer fee on other pools as the rest of the coins. NonceFoundry stays at 0%.
- IMN keeps its share counters when the pool connection drops.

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
