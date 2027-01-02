# NonceFoundry Miner

**v2.4.0** · [Windows x64][win] · [Linux x64][linux] · [HiveOS][hive] · [SHA256][sha]

| Hardware | Coins |
| --- | --- |
| AMD or NVIDIA GPU | IMN, QTMC, ATHO, VNM, EPROOF |
| CPU | VARV, BI3, custom Yespower |

Extract the archive and run the start file for your coin, such as `start_QTMC.bat` or `./start_QTMC.sh`. Enter your public wallet address when prompted.

## Quick start

Use your public address for the coin you selected. Never enter a seed phrase or a private key.

    noncefoundryminer --coin IMN --mode PPLNS -u YOUR_ADDRESS.rig01 --devices 0
    noncefoundryminer --coin QTMC --mode SOLO -u YOUR_ADDRESS.rig01 --devices 0
    noncefoundryminer --coin VARV --mode PPLNS -u YOUR_ADDRESS.cpu01 --threads 4

Replace the ticker with any supported coin. Use GPU options for GPU coins and thread counts for CPU coins. On Linux prefix the command with ./ and on PowerShell use .\noncefoundryminer.exe.

The default launcher uses PPLNS. Choose the file ending in _SOLO for solo mining. For custom pools set -o HOST:PORT and omit --mode unless the protocol uses an explicit mode (ATHO).

Use --list-coins for both ports, --list for GPU IDs, --bench 15 for an offline test and --api-port 4067 for local stats. IMN prepares a 4.6 GB dataset in GPU memory at every start.

## Examples

Open a terminal in the extracted folder. Copy one command at a time. Press `Ctrl+C` to stop.

<details open>
<summary><b>Windows</b></summary>

List available GPUs

```powershell
.\noncefoundryminer.exe --list
```

Mine QTMC on GPU 0 at 90% intensity

```powershell
.\noncefoundryminer.exe --coin QTMC --device 0 --intensity 90
```

Mine VARV with four CPU threads

```powershell
.\noncefoundryminer.exe --coin VARV --threads 4
```

Start Internet Money with **start_IMN** (PPLNS) or **start_IMN_SOLO** (SOLO). Enter your public IMN address and worker name.

Mine ATHO solo

```powershell
.\start_ATHO_SOLO.bat
```

Test QTMC and VARV together for 12 seconds without a wallet

```powershell
.\noncefoundryminer.exe --config config.example.json
```

</details>

<details>
<summary><b>Linux</b></summary>

List available GPUs

```sh
./noncefoundryminer --list
```

Mine QTMC on GPU 0 at 90% intensity

```sh
./noncefoundryminer --coin QTMC --device 0 --intensity 90
```

Mine VARV with four CPU threads

```sh
./noncefoundryminer --coin VARV --threads 4
```

Start Internet Money with **start_IMN** (PPLNS) or **start_IMN_SOLO** (SOLO). Enter your public IMN address and worker name.

Mine ATHO solo

```sh
./start_ATHO_SOLO.sh
```

Test QTMC and VARV together for 12 seconds without a wallet

```sh
./noncefoundryminer --config config.example.json
```

</details>

<details>
<summary><b>HiveOS</b></summary>

For a QTMC Flight Sheet, paste this into **Extra config arguments** to run GPUs 0 and 1 at 90% intensity.

```text
coin=qtmc devices=0,1 intensity=90 watchdog=60
```

To add CPU mining, replace `YOUR_VARV_ADDRESS` with your public VARV address and use this line instead.

```text
coin=qtmc devices=0,1 intensity=90 dual=varv cpu-wallet=YOUR_VARV_ADDRESS threads=4
```

</details>

**Developer fee** is 0% on [NonceFoundry](https://noncefoundry.online/). On other pools it is 1%: the miner works that share of the time on NonceFoundry PPLNS for the developer. The dashboard shows when it does, and your mining continues if the fee pool is unreachable. Custom Yespower carries the fee only when its parameters match VARV or BI3. Pool fees are separate.

[Setup](https://github.com/NonceFoundry/NonceFoundryMiner/blob/main/docs/setup.md) · [Dual mining](https://github.com/NonceFoundry/NonceFoundryMiner/blob/main/docs/setup.md#dual-mining) · [HiveOS setup](https://github.com/NonceFoundry/NonceFoundryMiner/blob/main/docs/setup.md#hiveos) · [Changelog](CHANGELOG.md)

[win]: https://github.com/NonceFoundry/NonceFoundryMiner/releases/download/v2.4.0/NonceFoundryMiner-2.4.0-Windows-x64.zip
[linux]: https://github.com/NonceFoundry/NonceFoundryMiner/releases/download/v2.4.0/NonceFoundryMiner-2.4.0-Linux-x64.tar.gz
[hive]: https://github.com/NonceFoundry/NonceFoundryMiner/releases/download/v2.4.0/noncefoundryminer-2.4.0.tar.gz
[sha]: https://github.com/NonceFoundry/NonceFoundryMiner/releases/download/v2.4.0/SHA256SUMS-2.4.0.txt
