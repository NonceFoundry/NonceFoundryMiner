# VNM Groestl

Use a compatible direct Groestl Stratum endpoint and a VNM wallet template with .%WORKER_NAME%.
Veinium mainnet launches 2 January 2027 at 17:00 UTC. Mining opens once the node is synced. Check https://noncefoundry.online/vnm
PPLNS (default) stratum+tcp://noncefoundry.online:19501
SOLO stratum+tcp://noncefoundry.online:19502
Set Pool URL to choose the mode. Use stratum+ssl://host:port for TLS.
Extra config: coin=vnm devices=all backend=opencl batch=262144
For NVIDIA use backend=cuda. Device IDs follow the selected backend. Example: devices=0,2
Optional: backup=host:port retries=1 retry-pause=2 intensity=95
Batch sizes: 65536 (default), 131072 or 262144. One worker per GPU. Watchdog: 60 seconds.
Compatible servers advertise submit_many for up to 128 shares per job. Legacy servers receive the strongest share only.
No VNM developer fee.
