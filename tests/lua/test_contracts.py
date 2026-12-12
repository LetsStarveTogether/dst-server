"""Native game callbacks, driver behavior and typed configuration contracts."""

# The SDK executable and Lua fixtures are trusted repository build outputs.
# ruff: file-ignore[suspicious-subprocess-import, subprocess-without-shell-equals-true]

import json
import os
import subprocess
from collections.abc import Callable
from pathlib import Path

import pytest


@pytest.mark.parametrize(
    "fixture",
    [
        "bootstrap_transport",
        "driver",
        "messages",
        "rust_recovery",
        "rust_load",
        "rust_player_guard",
        "voting",
    ],
)
def test_native_contract(
    lua: Callable[..., bytes], root: Path, scripts: Path, fixture: str
) -> None:
    output = lua(root / f"tests/lua/{fixture}_spec.lua", root, scripts)
    assert output.splitlines()[-1] == b"ok"


@pytest.mark.parametrize(
    "scenario",
    [
        "off",
        "delayed_configuration",
        "connections_install_failure",
        "optional_failure",
        "write_before",
        "write_after",
    ],
)
def test_runtime_publishes_ready(
    lua: Callable[..., bytes], root: Path, scripts: Path, scenario: str
) -> None:
    output = lua(root / "tests/lua/bootstrap_spec.lua", root, scripts, scenario)
    assert output.splitlines()[-1] == b"ok"


@pytest.mark.parametrize(
    "scenario",
    [
        "default",
        "load",
        "catalog",
        "invalid",
        "observer_failure",
        "recovery_observer_failure",
    ],
)
def test_bootstrap(
    lua: Callable[..., bytes], root: Path, scripts: Path, scenario: str
) -> None:
    output = lua(root / "tests/lua/rust_bootstrap_spec.lua", root, scripts, scenario)
    assert output.strip() == b"ok"


@pytest.mark.parametrize("mode", ["off", "statistics", "logs"])
def test_event_modes(
    lua: Callable[..., bytes], root: Path, scripts: Path, mode: str
) -> None:
    frames = lua(root / "tests/lua/event_contract.lua", root, scripts, mode)
    assert bool(frames) == (mode != "off")


def test_gameplay_burst(lua: Callable[..., bytes], root: Path, scripts: Path) -> None:
    assert (
        lua(root / "tests/lua/event_contract.lua", root, scripts, "both", "burst")
        == b"ok\n"
    )


@pytest.mark.parametrize("scenario", ["complete", "secondary"])
def test_votes(
    lua: Callable[..., bytes], root: Path, scripts: Path, scenario: str
) -> None:
    lua(root / "tests/lua/votes_spec.lua", root, scripts, scenario)


@pytest.mark.parametrize("contract", ["rpc", "announcement"])
def test_game_contracts(
    lua: Callable[..., bytes], root: Path, scripts: Path, contract: str
) -> None:
    lua(root / f"tests/lua/{contract}_contract.lua", root, scripts)


def test_vine_rescue(lua: Callable[..., bytes], root: Path, scripts: Path) -> None:
    assert lua(root / "tests/lua/lifecycle_contract.lua", root, scripts) == b"ok\n"


def test_settings_match_native_customization(
    lua: Callable[..., bytes], root: Path, scripts: Path, binary: Path
) -> None:
    contract = json.loads(lua(root / "tests/lua/customize_contract.lua", scripts))

    def validate(model: str, values: dict, *, valid: bool = True) -> dict:
        result = subprocess.run(
            [str(binary), "--json", "config", "validate", model, "-", "--resolved"],
            input=json.dumps(values).encode(),
            capture_output=True,
            check=False,
            timeout=30,
        )
        if valid:
            assert result.returncode == 0, (model, values, result.stderr)
            return json.loads(result.stdout)
        assert result.returncode == 1
        failure = json.loads(result.stderr)["error"]
        (field,) = values
        assert failure["code"] == "invalid", failure
        assert field in failure["message"], failure
        return {}

    beta = os.getenv("DST_IMAGE_CHANNEL") == "beta"
    for location, model in [("forest", "ForestOverrides"), ("cave", "CaveOverrides")]:
        defaults = validate(model, {})
        validate(model, defaults)
        options = contract["options"][location]
        misc = contract["misc"]
        native_fields = options.keys() | misc.keys()
        # Klei's beta branch can lag the release menu used by the SDK.
        if beta:
            assert native_fields <= defaults.keys()
        else:
            assert native_fields == defaults.keys()
        for name, native in options.items():
            assert defaults[name] == native["default"], (location, name)
        validate(model, {"day": "__unsupported__"}, valid=False)
        # Exercise every native choice through the public Rust parser.
        for index in range(max(len(native["values"]) for native in options.values())):
            values = {
                name: native["values"][index % len(native["values"])]
                for name, native in options.items()
            }
            # Beta exposes two camp frequencies outside the release preset.
            if beta and values.get("walrus") in {"rare", "uncommon"}:
                custom = {"walrus": values.pop("walrus")}
                assert validate("CustomWorldOverrides", custom) == custom
            assert validate(model, values) == defaults | values
        other = "cave" if location == "forest" else "forest"
        alternate = {name: entry["forest"] for name, entry in misc.items()}
        alternate["layout_mode"] = misc["layout_mode"][other]
        assert validate(model, alternate) == defaults | alternate
        for name, entry in misc.items():
            assert defaults[name] == entry[location], (location, name)
            if entry[location] is not None:
                validate(model, {name: None}, valid=False)
            validate(model, {name: {"unexpected": True}}, valid=False)
