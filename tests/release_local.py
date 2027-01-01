"""Verify local release files and write checksums. No hardware required."""
from pathlib import Path
import hashlib
import json
import re
import tarfile
import sys
import zipfile

root = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(root / "tools"))
from release_privacy import check

if not __debug__:
    raise SystemExit("Release validation requires Python assertions")
target = root / "target"
version = re.search(r'^version = "([^"]+)"', (root / "Cargo.toml").read_text(), re.M)[1]
out = target / ("release-" + version)
out.mkdir(exist_ok=True)
verified = {}
sums = []
for platform, filename in [
    ("Windows", f"NonceFoundryMiner-{version}-Windows-x64.zip"),
    ("Linux", f"NonceFoundryMiner-{version}-Linux-x64.tar.gz"),
    ("HiveOS", f"noncefoundryminer-{version}-HiveOS.tar.gz"),
]:
    path = target / filename
    win = platform == "Windows"
    if win:
        with zipfile.ZipFile(path) as archive:
            assert archive.testzip() is None
            files = {name: archive.read(name) for name in archive.namelist()}
    else:
        with tarfile.open(path) as archive:
            files = {}
            folder = "NonceFoundry" if platform == "Linux" else "noncefoundryminer"
            for member in archive:
                if member.isdir():
                    continue
                name = Path(member.name).name
                assert member.isfile() and member.name == folder + "/" + name
                assert name not in files
                if name.endswith(".sh") or name == "noncefoundryminer":
                    assert member.mode & 0o111
                files[name] = archive.extractfile(member).read()
    for name in ["README.md", "LICENSE", "CHANGELOG.md", "THIRD-PARTY-NOTICES.txt"]:
        assert files[name] == (root / name).read_bytes(), name
    assert files["CHANGELOG.md"].splitlines()[0] == f"# {version}".encode()
    assert filename.encode() in files["README.md"] or platform == "Linux"
    base = target / "release" if win else target
    exe = "noncefoundryminer.exe" if win else "noncefoundryminer"
    assert files[exe] == (base / exe).read_bytes()
    for lib in ["athocu", "qtcu", "vnmcu"]:
        name = lib + ".dll" if win else "lib" + lib + ".so"
        assert files[name] == (base / name).read_bytes()
    if platform == "HiveOS":
        for name in ["h-run.sh", "h-config.sh", "h-stats.sh", "h-manifest.conf"]:
            assert files[name] == (root / "hive" / name).read_bytes()
        assert f"CUSTOM_VERSION={version}".encode() in files["h-manifest.conf"]
    else:
        assert json.loads(files["config.example.json"])["bench"] > 0
        ext = ".bat" if win else ".sh"
        assert "start_DUAL" + ext in files
        for coin in "IMN IMN_SOLO ATHO ATHO_SOLO VNM VNM_SOLO QTMC QTMC_SOLO VARV VARV_SOLO BI3 BI3_SOLO EPROOF EPROOF_SOLO".split():
            text = files["start_" + coin + ext].decode()
            assert "--coin " + coin.split("_")[0] in text
            if coin.startswith("IMN"):
                assert ("19462" if coin == "IMN_SOLO" else "19461") in text
                assert "--address" in text and "--watchdog 60" in text
                continue
            assert "--watchdog 60" in text and "--address" in text
            if coin == "VNM_SOLO":
                assert ":19502" in text
            if coin == "ATHO_SOLO":
                assert "--mode SOLO" in text
    check(path)
    data = path.read_bytes()
    verified[filename] = data
    sums.append(hashlib.sha256(data).hexdigest() + "  " + filename)
    print("Verified", filename)
manifest = ("\n".join(sums) + "\n").encode()
for name, data in verified.items():
    (out / name).write_bytes(data)
for folder in [out, target]:
    (folder / f"SHA256SUMS-{version}.txt").write_bytes(manifest)
print(out)
