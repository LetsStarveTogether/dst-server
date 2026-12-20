"""Describe native SDK release artifacts without requiring the SDK at build time."""

# Inspect our build outputs with binutils without executing them.
# ruff: file-ignore[implicit-namespace-package, suspicious-subprocess-import, subprocess-without-shell-equals-true, start-process-with-partial-path]
import argparse
import hashlib
import json
import os
import re
import subprocess
import tempfile
import tomllib
import zipfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
SYSTEM_LIBRARIES = {"ld-linux-x86-64.so.2", "libc.so.6", "libm.so.6", "libgcc_s.so.1"}


def sha256(path: Path) -> str:
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def check_binary(path: Path) -> None:
    dynamic = subprocess.check_output(
        ["readelf", "-dW", "--", path], text=True, env=os.environ | {"LC_ALL": "C"}
    )
    needed = set(re.findall(r"\(NEEDED\).*?\[([^]]+)\]", dynamic))
    if "libc.so.6" not in needed:
        message = f"{path.name} is missing the expected glibc dependency"
        raise ValueError(message)
    if extra := needed - SYSTEM_LIBRARIES:
        message = f"{path.name} depends on external libraries: {sorted(extra)}"
        raise ValueError(message)


def check_wheel(path: Path) -> None:
    with zipfile.ZipFile(path) as wheel, tempfile.TemporaryDirectory() as tmp:
        libraries = [
            name for name in wheel.namelist() if re.search(r"\.so(?:\.|$)", name)
        ]
        if len(libraries) != 1 or not libraries[0].startswith("dst_server/_native."):
            message = f"expected only the native extension in {path}: {libraries}"
            raise ValueError(message)
        check_binary(Path(wheel.extract(libraries[0], tmp)))
        notices = (ROOT / "licenses/THIRD-PARTY.txt").read_bytes()
        if not notices.strip() or not any(
            name.endswith(".dist-info/licenses/licenses/THIRD-PARTY.txt")
            and wheel.read(name) == notices
            for name in wheel.namelist()
        ):
            message = f"missing or stale native library notices in {path}"
            raise ValueError(message)


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--revision")
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--artifact", type=Path, action="append", required=True)
    args = parser.parse_args()
    check_binary(args.binary)
    artifacts = {}
    for path in [args.binary, *args.artifact]:
        if path.name in artifacts or path.resolve() == args.output.resolve():
            parser.error(f"duplicate artifact or manifest self-reference: {path}")
        if path.suffix == ".whl":
            check_wheel(path)
        artifacts[path.name] = {"sha256": sha256(path), "bytes": path.stat().st_size}
    cargo = tomllib.loads((ROOT / "Cargo.toml").read_text(encoding="utf-8"))
    manifest = {
        "sdk": {
            "version": cargo["workspace"]["package"]["version"],
            "revision": args.revision,
        },
        "artifacts": artifacts,
    }
    args.output.parent.mkdir(parents=True, exist_ok=True)
    args.output.write_text(
        json.dumps(manifest, ensure_ascii=False, indent=2) + "\n", encoding="utf-8"
    )


if __name__ == "__main__":
    main()
