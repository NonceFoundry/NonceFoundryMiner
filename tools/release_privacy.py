"""Fail closed on developer paths in a binary or release archive."""
import argparse
from contextlib import contextmanager
import tempfile
from pathlib import Path
import re
import tarfile
import zipfile

HOME = re.compile(rb"(?:[a-z]:/+|/+)(?:users|home|documents and settings)/+[^/\x00\r\n]{1,255}/|/root/[a-z0-9._-]+/", re.I)

def check_bytes(data):
    # Embedded source paths may be narrow strings, UTF-16LE or UTF-16BE.
    plain = data.replace(b"\0", b"").replace(b"\\", b"/").lower()
    if HOME.search(plain + b"/"):
        raise ValueError("private home path detected")
    for folder in (Path.home(), Path(__file__).resolve().parents[1]):
        prefix = folder.as_posix().encode().lower().rstrip(b"/")
        if len(prefix) > 3 and prefix + b"/" in plain:
            raise ValueError("local build path detected")

def check(path):
    path = Path(path)
    if path.name.lower().endswith(".zip"):
        with zipfile.ZipFile(path) as z:
            check_bytes(z.comment)
            for entry in z.infolist():
                check_bytes(b"/" + entry.filename.encode() + b"\n" + entry.comment + b"\n" + entry.extra)
                check_bytes(z.read(entry))
    elif path.name.lower().endswith((".tar.gz", ".tgz", ".tar")):
        with tarfile.open(path) as z:
            for entry in z:
                if not (entry.isfile() or entry.isdir()):
                    raise ValueError("unexpected archive link or special file")
                check_bytes(b"/" + entry.name.encode())
                check_bytes(str(entry.pax_headers).encode())
                if entry.uname not in ("", "root") or entry.gname not in ("", "root"):
                    raise ValueError("non-anonymous tar owner or group")
                if entry.isfile():
                    check_bytes(z.extractfile(entry).read())
    else:
        check_bytes(path.read_bytes())

@contextmanager
def staging(destination):
    with tempfile.TemporaryDirectory(dir=destination.parent) as tmp:
        candidate = Path(tmp) / destination.name
        yield candidate
        check(candidate)
        candidate.replace(destination)

if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("files", nargs="+", type=Path)
    for artifact in parser.parse_args().files:
        check(artifact)
        print("Privacy check passed:", artifact.name)
