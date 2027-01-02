# VNM Groestl

Use a compatible direct Groestl Stratum endpoint and a VNM wallet template with .%WORKER_NAME%.
Veinium mainnet launches 2 January 2027 at 17:00 UTC. Mining opens once the node is synced. Check https://noncefoundry.online/vnm
PPLNS (default) stratum+tcp://noncefoundry.online:19501
SOLO stratum+tcp://noncefoundry.online:19502
Set Pool URL to choose the mode. Use stratum+ssl://host:port for TLS.
Extra config: coin=vnm devices=all
The same kernel runs on AMD and NVIDIA. `backend=` is not needed. Example: devices=0,2
Optional: backup=host:port retries=1 retry-pause=2 intensity=95
The batch size is automatic. `batch=` fixes it at a power of two from 65536 to 4194304. One worker per GPU. Watchdog: 60 seconds.
Compatible servers advertise submit_many for up to 128 shares per job. Legacy servers receive the strongest share only.
The developer fee is 0% on NonceFoundry and 1% on other pools.
