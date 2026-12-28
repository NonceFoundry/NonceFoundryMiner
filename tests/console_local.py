"""Exercise the release binary without accessing external pools."""
from dual_local import listener
import json, os, subprocess, tempfile, time, urllib.request
from pathlib import Path

exe = "target/release/noncefoundryminer" + (".exe" if os.name=="nt" else "")
wallet = "big1qfj59xc4uzaynr2cef4l8kj5jcqef0vmc4tmkgz"

def authorize(server, probe=False):
    conn,_=server.accept()
    conn.settimeout(4)
    f=conn.makefile("rb")
    assert json.loads(f.readline())["method"]=="mining.subscribe"
    conn.sendall(b'{"id":1,"result":[[],"01020304",4]}\n')
    assert json.loads(f.readline())["method"]=="mining.authorize"
    conn.sendall(b'{"id":2,"result":false}\n' if probe else b'{"id":2,"result":true}\n')
    return conn

def recovery():
    with listener() as main, listener() as backup:
        p=subprocess.Popen([exe,"--coin","VARV","--address",wallet,"--threads","1",
          "--pool","127.0.0.1:"+str(main.getsockname()[1]),"--backup-pool","127.0.0.1:"+str(backup.getsockname()[1]),
          "--interactive","--retries","0","--retry-pause","1","--failback","5","--seconds","25"],stdin=subprocess.PIPE,stdout=subprocess.DEVNULL)
        try:
            main.accept()[0].close()
            with authorize(backup) as b:
                authorize(main,True).close()
                import select
                assert not select.select([b],[],[],0.5)[0], "Backup dropped on failed authorization"
                with authorize(main):
                    p.stdin.write(b'r\n');p.stdin.flush()
                    authorize(main).close()
            print("Backup, primary recovery and manual reconnect OK")
        finally:
            p.communicate(b'q\n',timeout=6)

def keys(crash=False):
    with listener() as api:
        port=api.getsockname()[1]
    with tempfile.TemporaryDirectory() as d:
        cfg=json.loads(Path("config.example.json").read_text())
        cfg.update(api_port=port,bench=30,log_file=d+"/test.log")
        cfg["gpu"]["devices"]="0"
        if crash:
            cfg["gpu"]["intensity"]=85
            cfg["bench"]=45
        path=Path(d)/"config.json"
        path.write_text(json.dumps(cfg))
        with open(d+"/stdout","w") as out:
            p=subprocess.Popen([exe,"--config",str(path)],stdin=subprocess.PIPE,stdout=out)
            def send(line):
                p.stdin.write((line+"\n").encode());p.stdin.flush()
            def wait_for(pred):
                start=time.monotonic()
                while time.monotonic()-start<9:
                    time.sleep(.2)
                    try:
                        with urllib.request.urlopen(f"http://127.0.0.1:{port}/stats",timeout=1) as r:
                            w={v["kind"]:v for v in json.load(r)["workers"]}
                    except OSError:continue
                    if len(w)==2 and pred(w):return w
                raise AssertionError("Workers did not reach expected state")
            try:
                first=wait_for(lambda w:all(x['hps']>0 for x in w.values()))
                send("s");send("g");send("-")
                wait_for(lambda w:w["GPU"]["intensity"]<first["GPU"]["intensity"])
                send("p")
                wait_for(lambda w:all(x["state"]=="Paused" for x in w.values()))
                if crash:
                    assert os.name=="nt"
                    import psutil
                    children=psutil.Process(p.pid).children()
                    cards=[c for c in children if c.name().lower()=="noncefoundryminer.exe"
                           and "--intensity" in c.cmdline() and "--bench" in c.cmdline()]
                    assert len(cards)==1,[c.cmdline() for c in children]
                    cards[0].kill()
                    w=wait_for(lambda w:w["GPU"]["restarts"]==1 and w["GPU"]["state"]=="Paused")
                    assert w["GPU"]["intensity"]==80 and w["CPU"]["restarts"]==0,w
                    print("Watchdog restored paused GPU at 80%, CPU uninterrupted")
                send("p");send("+");send("h")
                wait_for(lambda w:all(x["hps"]>0 for x in w.values()))
                send("b");time.sleep(10.7)
                send("q");assert p.wait(timeout=5)==0
                assert "Live benchmark" in Path(d+"/stdout").read_text(encoding="utf8")
                assert Path(d+"/test.log").stat().st_size>0
                print("Interactive controls, dual mode, API and log OK")
            finally:
                if p.poll() is None:p.communicate(b"q\n",timeout=6)

if __name__=="__main__":
    recovery()
    keys(crash=os.name=="nt")
