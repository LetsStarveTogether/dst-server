# Native World Generation Parity

Run the [parity check](../tests/rust/native_parity.py) on Linux with the official dedicated server for build 768513.
Use a trusted installation with its matching scripts and a new output directory.
The SDK works in disposable offline clusters and publishes both sets of first saves under the output directory.

```bash
cargo build --release -p dst-server --bin dst-server
python3 tests/rust/native_parity.py \
    --binary target/release/dst-server \
    --install /install \
    --output "$(mktemp -d)/parity"
```

The default runs one case at a time.
Use `--concurrency 3` if the host has capacity for several independent game processes.
The [Podman acceptance suite](../tests/rust/native_acceptance.py) runs the same comparisons before its lifecycle checks.

## Inputs

Each case invokes both engines with the same shard roles, presets, overrides and explicit seeds at `at_generation`.
No saved output from a previous run serves as a reference.

- `defaults` omits the source and generates `Master` with seed 694927 and `Caves` with seed 4827569.
  Both maps must measure 425 × 425 tiles.
  The check compares every setting with the [client menu](../crates/dst-worldgen/src/vanilla/menu-768513.json)
  and the stock location defaults.
  The forest saves 201 settings and the secondary cave saves 134 because the master controls season lengths.
- `winter` changes only the starting season on the surface.
  The first saves must contain winter above ground and autumn underground.
  The running cave can synchronize with the master later.
- `two` uses the small forest and cave pair with directories `surface` and `world-2` for the portal and restart checks.
- Each row in [native_cases.json](../tests/worldgen/native_cases.json) starts from a small, roadless stock preset.
  These cases set only `worldgen_preset` so the game merges it with the explicit `leveldataoverride.lua`.
  Adding `settings_preset` would replace the level and enable the full menu.
  Each row has its own directory, including repeated seeds with different sizes, roads, resources or seasons.

## Evidence and Exit Status

The top-level `map-comparison.json` reports the overall result and each case status.
Each case directory also contains engine reports, logs and its own `map-comparison.json`.
Read the world records and their same-number `.meta` files again with the following command.

```bash
dst-server --json map compare-generated --details "$game_world" "$rust_world"
```

The comparator checks the complete world, including dimensions, all grids, topology, entities, indices, IDs and references.
The two session identifiers must match their directories.
Independent identifiers may differ only if no other world or companion record in the cluster references them.
The harness checks the actual seed, build, effective settings and `world_network.persistdata.seasons.season` in each save.
Both companion tables must be present and equal.
The CLI reports changed sections and prefabs in JSON even when the command itself succeeds.

A successful generation must have the same attempt and retry counts on both engines.
The two exhaustion cases require four numbered retries and a fifth rejection with no published snapshot.
Both engines must report the same build, shard, seed, preset, generation settings and final missing prefab.
The game log supplies the seed, level parameters and rejection for its first exhausted call.
Each CLI error retains the counts in `details.attempts_by_shard` and the rejection in `details.exhaustion_by_shard`.
The game can restart `GenerateNew` until the harness ends the run after 30 seconds.
Its log must account for every completed call and at most one unfinished call.
A timeout alone never establishes exhaustion.

| Exit | Status | Meaning |
| --- | --- | --- |
| 0 | `matched` | Every live comparison passed. |
| 1 | `mismatch` | A generation outcome, record or metadata check failed. |
| 2 | `unverified` | The environment or rejection evidence was unavailable, or the builds differed. |
