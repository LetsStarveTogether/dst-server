"""Check channel selection without querying Klei or Quay."""

import json
from pathlib import Path

import pytest

from tools import image_versions


def test_invalid_build_list() -> None:
    with pytest.raises(TypeError, match="list"):
        image_versions.latest({"release": "123456"}, "release")


def test_only_rebuild_changed_images(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    monkeypatch.setenv("GITHUB_STEP_SUMMARY", str(tmp_path / "summary"))
    monkeypatch.setenv("IMAGE_REGISTRY", "quay.io/example")
    monkeypatch.setenv("IMAGE_NAME", "dst-server")
    monkeypatch.setenv("SOURCE_REVISION", "abc")
    monkeypatch.setenv("BUILD_TARGET", "both")
    monkeypatch.setenv("FORCE_BUILD", "false")
    monkeypatch.setattr(
        image_versions,
        "published",
        lambda image, version, channel, revision: (
            (image, version, channel, revision)
            == ("quay.io/example/dst-server:latest", "10", "release", "abc")
        ),
    )

    def selected() -> list[str]:
        image_versions.write_matrix({"release": ["9", "10"], "updatebeta": ["8"]})
        matrix = json.loads(capsys.readouterr().out.removeprefix("matrix="))
        return [item["version_tag"] for item in matrix]

    assert selected() == ["beta-8"]
    monkeypatch.setenv("BUILD_TARGET", "latest")
    assert selected() == []
    monkeypatch.setenv("FORCE_BUILD", "true")
    assert selected() == ["10"]
