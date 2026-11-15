"""Describe native SDK release artifacts without requiring the SDK at build time."""

# ruff: file-ignore[implicit-namespace-package]
import argparse
import hashlib
import json
import re
import tomllib
import zipfile
from pathlib import Path


def sha256(path: Path) -> str:
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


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
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--revision")
    parser.add_argument("--artifact", type=Path, action="append", required=True)
    args = parser.parse_args()
    artifacts = {}
    for path in args.artifact:
        if path.name in artifacts or path.resolve() == args.output.resolve():
            parser.error(f"duplicate artifact or manifest self-reference: {path}")
        if path.suffix == ".whl":
            check_wheel_notices(path)
        artifacts[path.name] = {"sha256": sha256(path), "bytes": path.stat().st_size}
    root = Path(__file__).resolve().parents[1]
    cargo = tomllib.loads((root / "Cargo.toml").read_text(encoding="utf-8"))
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
