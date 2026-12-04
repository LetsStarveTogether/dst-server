"""Describe native SDK release artifacts without requiring the SDK at build time."""

# Build/test commands pass trusted repository paths as separate arguments.
# ruff: file-ignore[implicit-namespace-package, suspicious-subprocess-import, subprocess-without-shell-equals-true, start-process-with-partial-path]
import argparse
import hashlib
import json
import re
import subprocess
import tomllib
import zipfile
from pathlib import Path


def sha256(path: Path) -> str:
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def revision(path: Path) -> str | None:
    result = subprocess.run(
        ["git", "-C", str(path), "rev-parse", "HEAD"],
        check=False,
        capture_output=True,
        text=True,
    )
    return result.stdout.strip() if result.returncode == 0 else None


def check_wheel_notices(path: Path) -> None:
    with zipfile.ZipFile(path) as wheel:
        names = wheel.namelist()
        metadata = next(
            (
                name
                for name in names
                if name.endswith(
                    ".dist-info/licenses/licenses/third-party/manifest.json"
                )
            ),
            None,
        )
        if metadata is None:
            message = f"missing bundled library license notice manifest: {path}"
            raise ValueError(message)
        directory = metadata.removesuffix("manifest.json")
        libraries = json.loads(wheel.read(metadata))
        for name in names:
            if not Path(name).parent.name.endswith(".libs") or name.endswith("/"):
                continue
            library = re.sub(r"(?:-[0-9a-f]+)?\.so(?:\..*)?$", "", Path(name).name)
            notices = libraries.get(library, {}).get("notices", [])
            if not notices:
                message = f"bundled library has no license notices: {name}"
                raise ValueError(message)
            for notice in notices:
                member = directory + notice
                if member not in names or not wheel.read(member).strip():
                    message = f"missing license notice for {name}: {notice}"
                    raise ValueError(message)


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--root", type=Path, default=Path(__file__).resolve().parents[1]
    )
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--revision")
    parser.add_argument("--game-version")
    parser.add_argument("--beta", action="store_true")
    parser.add_argument("--artifact", type=Path, action="append", default=[])
    args = parser.parse_args()
    if args.game_version and not (
        args.game_version.isascii() and args.game_version.isdigit()
    ):
        parser.error("game version must contain ASCII digits")
    root = args.root.resolve()
    cargo = tomllib.loads((root / "Cargo.toml").read_text(encoding="utf-8"))
    artifacts = {}
    for path in args.artifact:
        if path.name in artifacts or path.resolve() == args.output.resolve():
            parser.error(f"duplicate artifact or manifest self-reference: {path}")
        if path.suffix == ".whl":
            check_wheel_notices(path)
        artifacts[path.name] = {"sha256": sha256(path), "bytes": path.stat().st_size}
    manifest = {
        "sdk": {
            "version": cargo["workspace"]["package"]["version"],
            "revision": args.revision or revision(root),
        },
        "native_game": {
            "steam_app_id": 343050,
            "installed_version": args.game_version or None,
            "channel": "beta" if args.beta else "release",
        },
        "artifacts": artifacts,
    }
    args.output.parent.mkdir(parents=True, exist_ok=True)
    args.output.write_text(
        json.dumps(manifest, ensure_ascii=False, indent=2) + "\n", encoding="utf-8"
    )


if __name__ == "__main__":
    main()
