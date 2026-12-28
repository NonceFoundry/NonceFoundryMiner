"""Run from the repository root with a release build and one OpenCL GPU."""
import json
import pathlib
import socket
import subprocess
import tempfile
import threading
import time
import urllib.request
import os

def listener():
    s = socket.socket()
    s.bind(("127.0.0.1", 0))
    s.listen()
    s.settimeout(15)
    return s

def lines(conn):
    try:
        yield from conn.makefile("rb")
    except (ConnectionResetError, ConnectionAbortedError):
        return

def serve(s, gpu):
    conn, _ = s.accept()
    with conn:
        conn.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
        def send(**v):
            try:
                conn.sendall((json.dumps(v)+"\n").encode())
            except (ConnectionResetError,BrokenPipeError,ConnectionAbortedError):
                return
        seen = set()
        for line in lines(conn):
            msg = json.loads(line)
            i = msg["id"]
            if msg["method"] == "mining.subscribe":
                send(id=i, result=["qtmc/1","00000000",4,"PPLNS"] if gpu else [[], "01020304",4])
            elif msg["method"] == "mining.authorize":
                send(id=i, result=True)
                if gpu:
                    raw = bytes.fromhex(pathlib.Path("src/vector.txt").read_text().split()[0])[::-1]
                    send(method="mining.set_target",params=["0000000"+"f"*57])
                    send(method="mining.notify",params=["job",1,1,raw[23:55].hex(),raw[55:87].hex(),1797109352,raw[95:].hex(),True])
                else:
                    send(method="mining.set_difficulty",params=[0.0000001])
                    send(method="mining.notify",params=["job","00"*32,"00","00",[],"20000000","1e00ffff","01000000",True])
            elif msg["method"] == "mining.submit":
                nonce = tuple(msg["params"][2:])
                assert nonce not in seen
                seen.add(nonce)
                time.sleep(.007)
                reason = {1:[21,"Job not found",None],2:[23,"Low difficulty",None]}.get(len(seen))
                send(id=i, result=not reason, error=reason)
        return len(seen)

def local_test():
    from concurrent.futures import ThreadPoolExecutor
    with tempfile.TemporaryDirectory() as d, listener() as gpu, listener() as cpu, ThreadPoolExecutor(2) as pool:
        with listener() as api:
            port = api.getsockname()[1]
        cfg = {"watchdog":60,"api_port":port}
        futures = []
        for s,kind,coin,address in [(gpu,"gpu","QTMC","qtmc1"+"a"*40),(cpu,"cpu","VARV","big1qfj59xc4uzaynr2cef4l8kj5jcqef0vmc4tmkgz")]:
            cfg[kind] = dict(coin=coin,pool="stratum+tcp://127.0.0.1:"+str(s.getsockname()[1]),address=address,seconds=6,no_tune=True)
            futures.append(pool.submit(serve,s,kind=="gpu"))
        cfg["cpu"]["threads"]=2
        cfg["gpu"].update(devices="0",intensity=85)
        path=pathlib.Path(d)/"config.json"
        path.write_text(json.dumps(cfg))
        exe="target/release/noncefoundryminer"+(".exe" if os.name=="nt" else "")
        p=subprocess.Popen([exe,"--config",str(path)],stdout=subprocess.DEVNULL)
        try:
            start=time.monotonic()
            while p.poll() is None and time.monotonic()-start<14:
                time.sleep(.2)
                try:
                    with urllib.request.urlopen(f"http://127.0.0.1:{port}/stats",timeout=1) as r:
                        data=r.read()
                except OSError:
                    continue
                assert all(x["address"].encode() not in data for x in [cfg["gpu"],cfg["cpu"]])
                workers=json.loads(data)["workers"]
                if len(workers)==2 and all(w.get("accepted",0)>0 and w["stale"]==w["rejected"]==1 and w["avg_latency_ms"]>=5 and w["hps"]>0 for w in workers):
                    if min(w["uptime"] for w in workers)>=4:
                        assert all(w["restarts"]==0 for w in workers)
                        assert all(w["best_share"]>0 and len(w["avg_hps"])==3 for w in workers)
                        assert all(w["fee"]["fee_work"]==0 and w["fee"]["user_work"]>0 for w in workers)
                        for w in workers:
                            total = w["accepted"] + w["rejected"] + w["stale"]
                            assert abs(w["efficiency_pct"] - 100 * w["accepted"] / total) < 1e-8
                            assert w["pool_hps_15m"] is None and w["blocks_found"] is None
                        print(workers)
                        break
            else:
                raise AssertionError("Missing simultaneous share counters")
            assert p.wait(timeout=12)==0
        finally:
            if p.poll() is None:
                p.kill()
                p.wait()
        print("Unique submissions", [f.result() for f in futures])

if __name__=="__main__":
    local_test()
