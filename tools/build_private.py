"""Build and test without embedding local paths in distributed executables."""
import argparse
import os
from pathlib import Path
import subprocess
from release_privacy import check
from sync_version import sync

def build(root, features):
    root = Path(root).resolve()
    sync(root)
    env = os.environ.copy()
    home = Path.home()
    flags = env.get("CARGO_ENCODED_RUSTFLAGS")
    if flags is None:
        flags = "\x1f".join(env.pop("RUSTFLAGS", "").split())
    args = [flags] if flags else []
    # rustc applies the last matching prefix first.
    for folder, label in [(home, "user"), (Path(env.get("RUSTUP_HOME", home / ".rustup")), "rust"),
                          (Path(env.get("CARGO_HOME", home / ".cargo")), "cargo"), (Path(env.get("NFM_SOURCE_ROOT", root)), "source")]:
        for prefix in dict.fromkeys([str(folder.resolve()), folder.resolve().as_posix()]):
            args.append(f"--remap-path-prefix={prefix}=/build/{label}")
    if not root.is_relative_to(Path(env.get("NFM_SOURCE_ROOT", root)).resolve()):
        raise ValueError("NFM_SOURCE_ROOT must contain the source directory")
    env["CARGO_ENCODED_RUSTFLAGS"] = "\x1f".join(args)
    target = root / env.get("CARGO_TARGET_DIR", "target")
    for action in ("build", "test"):
        subprocess.run(["cargo", action, "--release", "--locked", *features], cwd=root, env=env, check=True)
        if action == "build":
            check(target / "release" / ("noncefoundryminer.exe" if os.name == "nt" else "noncefoundryminer"))

if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--root", type=Path, default=Path(__file__).resolve().parents[1])
    parser.add_argument("--no-default-features", action="store_true")
    options = parser.parse_args()
    build(options.root, ["--no-default-features"] if options.no_default_features else [])
