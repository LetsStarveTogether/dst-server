"""Check native presets, custom catalogs and LST defaults in the wheel and CLI."""

import asyncio
import json
import sys
from pathlib import Path
from tempfile import TemporaryDirectory

sys.path.insert(0, str(Path(__file__).resolve().parent))
from _check_helpers import assert_raises, run_cli, write_executable
from check_host import SYSTEMCTL
from dst_server import Host, RoomId
from dst_server.settings import Catalog, Room, build_template, fleet_room, room_numbers

TEST_TOKEN = "test-catalog-token"  # ruff: ignore[hardcoded-password-string]
DEFINITION = {
    "templates": [
        {"name": "demo", "parts": ["FOREST_CAVES"], "rooms": [[7, 7]]},
    ],
    "schedules": [
        {
            "rooms": [[7, 7]],
            "label": "night",
            "window": {"start": "22:45", "end": "06:10"},
        },
    ],
}


def check_catalog() -> None:
    native = Catalog()
    assert not native.room_numbers()
    assert not native.template_names()
    with assert_raises(ValueError):
        native.fleet_room(7)
    cluster = native.preset("FOREST_CAVES").build(
        token=TEST_TOKEN, settings={"cluster_name": "Forest 299"}
    )
    standalone = Room(number=299, cluster=cluster)
    info = standalone.public_info()
    assert info["name"] == "Forest 299"
    assert info["template"] is None
    assert set(info["shards"]) == {"forest", "cave"}

    catalog = Catalog(DEFINITION)
    assert catalog.room_numbers() == [7]
    assert catalog.room_schedule(7) == {
        "label": "night",
        "start": "22:45",
        "end": "06:10",
    }
    room = catalog.fleet_room(7)
    info = room.public_info("play.example.org")
    assert info["name"] == catalog.room_name(7)
    assert info["shards"]["forest"]["connect_code"] is None
    for independent in (standalone, room):
        settings = independent.cluster.dump(defaults=True)["settings"]
        assert settings["steam_group_id"] == 0
        assert settings["cluster_description"] == ""
        assert independent.get("/deployment/environment") == {}

    lst = Catalog.lst()
    assert lst.room_numbers() == room_numbers()
    community = build_template("pure_endless", number=299).dump()
    assert community == lst.build_template("pure_endless", number=299).dump()
    assert community["settings"]["steam_group_id"] > 0
    assigned = fleet_room(7)
    assert assigned.dump() == lst.fleet_room(7).dump()
    assert "OTEL_EXPORTER_OTLP_ENDPOINT" in assigned.get("/deployment/environment")

    assert RoomId("east", 7) != RoomId("west", 7)
    for number in (-1, 300, True, 7.0, "007"):
        with assert_raises(ValueError):
            RoomId("east", number)  # ty: ignore[invalid-argument-type]


def check_cli(directory: Path, executable: str) -> None:
    path = directory / "example.json"
    path.write_text(json.dumps(DEFINITION))
    token = directory / "token"
    token.write_text(TEST_TOKEN)
    base = [executable, "--json"]
    options = ["--catalog", str(path)]
    defaults = run_cli([*base, "template", "list"], check=True)
    assert json.loads(defaults.stdout) == Catalog.lst().template_names()
    names = run_cli([*base, "template", "list", *options], check=True)
    assert json.loads(names.stdout) == ["demo"]
    built = run_cli(
        [*base, "template", "build", "demo", *options, "--token-file", str(token)],
        check=True,
    )
    assert "steam_group_id" not in json.loads(built.stdout)["settings"]
    systemctl = write_executable(directory, "systemctl", SYSTEMCTL)
    root, units = directory / "rooms", directory / "units"
    command = [
        *base,
        "host",
        "--root",
        str(root),
        "--quadlet-dir",
        str(units),
        "--systemctl",
        str(systemctl),
        "fleet",
        *options,
        "--all",
        "--token-file",
        str(token),
    ]
    deployed = run_cli(command, check=True)
    assert TEST_TOKEN not in deployed.stdout
    host = Host(root, units, systemctl=systemctl)
    assert host.rooms.numbers() == [7]
    assert host.rooms.load(7).get("/deployment/environment") == {}
    info = asyncio.run(host.public_info(7, "play.example.org"))
    master = info["shards"]["forest"]
    assert info["schedule"] == [DEFINITION["schedules"][0]["window"]]
    assert master["game_port"] is not None
    assert (
        master["connect_code"]
        == f"c_connect('play.example.org', {master['game_port']})"
    )
    assert TEST_TOKEN not in repr(info)


if __name__ == "__main__":
    check_catalog()
    with TemporaryDirectory() as temp:
        check_cli(Path(temp), sys.argv[1])
