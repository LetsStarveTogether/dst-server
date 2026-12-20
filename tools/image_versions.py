"""Resolve the current DST release or select the game images to build in CI."""

# CI reads the public build list and inspects the configured Quay repository.
# ruff: file-ignore[implicit-namespace-package, print, suspicious-subprocess-import, subprocess-without-shell-equals-true, start-process-with-partial-path]
import argparse
import json
import os
import subprocess
from datetime import UTC, datetime
from pathlib import Path
from urllib.request import urlopen

BUILDS_URL = "https://s3.amazonaws.com/dstbuilds/builds.json"


def latest(builds: dict, branch: str) -> str:
    entries = builds[branch]
    if not isinstance(entries, list):
        msg = f"Expected a list of builds for {branch}"
        raise TypeError(msg)
    values = (str(value) for value in entries)
    version = max((int(v) for v in values if v.isascii() and v.isdigit()), default=None)
    if version is None:
        msg = f"No numeric version for {branch}"
        raise ValueError(msg)
    return str(version)


def published(image: str, version: str, channel: str, revision: str) -> bool:
    result = subprocess.run(
        ["skopeo", "inspect", "--no-tags", f"docker://{image}"],
        capture_output=True,
        check=False,
    )
    if result.returncode:
        return False
    labels = json.loads(result.stdout).get("Labels") or {}
    return (
        labels.get("org.opencontainers.image.version") == version
        and labels.get("io.github.letsstarvetogether.dst.channel") == channel
        and labels.get("org.opencontainers.image.revision") == revision
    )


def write_matrix(builds: dict) -> None:
    target = os.environ["BUILD_TARGET"]
    force = os.environ["FORCE_BUILD"] == "true"
    repository = f"{os.environ['IMAGE_REGISTRY']}/{os.environ['IMAGE_NAME']}"
    revision = os.environ["SOURCE_REVISION"]
    created = datetime.now(UTC).isoformat()
    images = []
    summary = []
    for tag, branch in (("latest", "release"), ("beta", "updatebeta")):
        if target not in {"both", tag}:
            continue
        version = latest(builds, branch)
        beta = tag == "beta"
        channel = "beta" if beta else "release"
        if not force and published(f"{repository}:{tag}", version, channel, revision):
            summary.append(f"Skip {tag} {version}")
            continue
        summary.append(f"Build {tag} {version}")
        images.append({
            "image_tag": tag,
            "version": version,
            "version_tag": f"beta-{version}" if beta else version,
            "beta": "1" if beta else "",
            "channel": channel,
            "created": created,
        })

    if not summary:
        msg = f"Unknown image target {target!r}"
        raise ValueError(msg)
    with Path(os.environ["GITHUB_STEP_SUMMARY"]).open("a", encoding="utf-8") as stream:
        print(*summary, sep="\n", file=stream)
    print(f"matrix={json.dumps(images)}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--matrix", action="store_true", help="Write the Actions image matrix"
    )
    args = parser.parse_args()
    with urlopen(BUILDS_URL, timeout=30) as response:
        builds = json.load(response)
    if args.matrix:
        write_matrix(builds)
    else:
        print(latest(builds, "release"))
