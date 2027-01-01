"""Copy the version in Cargo.toml to the docs, lockfile and HiveOS scripts."""
from pathlib import Path
import re
import sys

V = r"\d+\.\d+\.\d+"


def sync(root):
    root = Path(root)
    version = re.search(rf'^version = "({V})"', (root / "Cargo.toml").read_text(encoding="utf-8"), re.M)[1]
    links = [
        (rf"(NonceFoundryMiner/releases/(?:download|tag)/v){V}", rf"\g<1>{version}"),
        (rf"(NonceFoundryMiner-){V}(-(?:Windows|Linux)-x64)", rf"\g<1>{version}\g<2>"),
        (rf"(SHA256SUMS-){V}(\.txt)", rf"\g<1>{version}\g<2>"),
        # HiveOS reads the miner name and version from this filename, so it has no suffix.
        (rf"noncefoundryminer-{V}(?:-HiveOS)?\.tar\.gz", f"noncefoundryminer-{version}.tar.gz"),
    ]
    rules = {
        "README.md": [(rf"^(\*\*v){V}(\*\*)", rf"\g<1>{version}\g<2>"), *links],
        "docs/setup.md": links,
        "Cargo.lock": [(rf'(name = "noncefoundryminer"\r?\nversion = "){V}"', rf'\g<1>{version}"')],
        "hive/h-manifest.conf": [(rf"^(CUSTOM_VERSION=){V}", rf"\g<1>{version}")],
        "hive/h-stats.sh": [(rf'(ver:"){V}"', rf'\g<1>{version}"')],
    }
    for name, edits in rules.items():
        path = root / name
        old = path.read_bytes().decode("utf-8")
        new = old
        for i, (pattern, value) in enumerate(edits):
            new, count = re.subn(pattern, value, new, flags=re.M)
            if not count and name != "docs/setup.md":
                raise SystemExit(f"{name}: version pattern {i + 1} not found")
        if new != old:
            path.write_bytes(new.encode("utf-8"))
            print("Updated", name, file=sys.stderr)
    return version


if __name__ == "__main__":
    print(sync(Path(__file__).resolve().parents[1]))
