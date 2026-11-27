//! Native DST player snapshot binary framing, structured parser, and MapExplorer tail verifier.
//!
//! Empirical format verified across 2,000+ real DST player snapshots:
//! - `0` bytes: valid DST tombstone written when a player rerolls, despawns, or migrates shards.
//! - Non-empty:
//!   - Byte `0`: version `0x03`.
//!   - Bit 8 (`b[1] & 0x80`): width flag (`0` => 15-bit length in `b[1..3]`, `1` => 31-bit length
//!     in `b[1..5]`), stored as a little-endian integer shifted right by 1 bit in the bitstream.
//!   - Next `lua_len` bytes: Klei DataDumper Lua (`return {x=..., z=..., data={...}, ...}`).
//!   - Remaining bytes (`tail`): optional `MapExplorer` fog-of-war blob:
//!     - `b""` or `b"\x00"` or `b"\x01"` (no map data), or
//!     - `0x01` + BE `u16` session length + ASCII session ID + BE `u32` blob len
//!       + `[u32 LE ver=1, u32 LE hdr=16, u32 LE raw_len, u32 LE comp_len, zlib_stream]`.

use anyhow::{Context, Result, ensure};
use dst_worldgen::{extract_table_fields, parse_lua_json};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::klei::decompress_klei_zlib;

const PLAYER_FRAME_VERSION: u8 = 0x03;
const MAX_MAP_EXPLORER_RAW_BYTES: usize = 32 * 1024 * 1024;

/// Lifecycle state represented by a player snapshot file.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlayerSnapshotState {
    #[default]
    Active,
    /// Zero-byte tombstone written by DST on character reroll, despawn, or shard migration.
    Despawned,
}

/// Contents parsed from a single DST player snapshot file.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PlayerData {
    pub state: PlayerSnapshotState,
    pub character: Option<String>,
    pub position: Option<[f64; 3]>,
    /// Elapsed game days from the age component, excluding the one-based display counter.
    pub age_days: Option<f64>,
    pub health: Option<f64>,
    pub hunger: Option<f64>,
    pub sanity: Option<f64>,
    pub is_ghost: Option<bool>,
    pub has_map_explorer: bool,
    #[serde(default)]
    pub data: Option<Value>,
}

/// Save-contextual summary for one player under a shard session.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlayerSummary {
    pub userid: String,
    pub directory: String,
    pub shard: String,
    pub session: String,
    pub latest_snapshot_id: u64,
    pub snapshot_count: usize,
    #[serde(flatten)]
    pub player: PlayerData,
}

fn parse_player_frame(bytes: &[u8]) -> Result<(&[u8], &[u8])> {
    ensure!(
        bytes.len() <= dst_worldgen::MAX_SAVE_BYTES,
        "player snapshot exceeds save byte limit"
    );
    ensure!(
        bytes.len() >= 3,
        "truncated player snapshot header ({} bytes)",
        bytes.len()
    );
    ensure!(
        bytes[0] == PLAYER_FRAME_VERSION,
        "unsupported player snapshot frame version 0x{:02x}",
        bytes[0]
    );
    let b0 = ((bytes[1] & 0x7f) << 1) | (bytes[2] >> 7);
    let (body, lua_len) = if (bytes[1] & 0x80) != 0 {
        ensure!(bytes.len() >= 5, "truncated 31-bit player snapshot header");
        let b1 = ((bytes[2] & 0x7f) << 1) | (bytes[3] >> 7);
        let b2 = ((bytes[3] & 0x7f) << 1) | (bytes[4] >> 7);
        let b3 = bytes[4] & 0x7f;
        (&bytes[5..], u32::from_le_bytes([b0, b1, b2, b3]) as usize)
    } else {
        let b1 = bytes[2] & 0x7f;
        (&bytes[3..], usize::from(u16::from_le_bytes([b0, b1])))
    };
    body.split_at_checked(lua_len).with_context(|| {
        format!(
            "truncated player snapshot Lua payload (header declared {lua_len} bytes, file has {})",
            body.len()
        )
    })
}

#[cfg(test)]
fn encode_player_frame(lua: &[u8], tail: &[u8]) -> Result<Vec<u8>> {
    ensure!(
        lua.len() < (1usize << 31),
        "player snapshot Lua payload exceeds 31-bit length limit"
    );
    let mut out = Vec::with_capacity(5 + lua.len() + tail.len());
    out.push(PLAYER_FRAME_VERSION);
    if lua.len() < 32_768 {
        let [b0, b1] = (lua.len() as u16).to_le_bytes();
        out.push(b0 >> 1);
        out.push(((b0 & 1) << 7) | (b1 & 0x7f));
    } else {
        let [b0, b1, b2, b3] = (lua.len() as u32).to_le_bytes();
        out.push(0x80 | (b0 >> 1));
        out.push(((b0 & 1) << 7) | (b1 >> 1));
        out.push(((b1 & 1) << 7) | (b2 >> 1));
        out.push(((b2 & 1) << 7) | (b3 & 0x7f));
    }
    out.extend_from_slice(lua);
    out.extend_from_slice(tail);
    Ok(out)
}

/// Validate the trailing opaque `MapExplorer` section without modifying or interpreting its map.
/// Returns `Ok(true)` if compressed map data is present and valid, `Ok(false)` if empty/absent.
fn verify_map_explorer_tail(tail: &[u8]) -> Result<bool> {
    if matches!(tail, [] | [0]) {
        return Ok(false);
    }
    // Format: 0x01, [u16 BE session_len, session_bytes, u32 BE blob_len, klei_zlib_blob]+
    ensure!(
        tail[0] == 0x01,
        "unexpected MapExplorer tail marker 0x{:02x}",
        tail[0]
    );
    let mut records = &tail[1..];
    let mut found_any = false;
    // Some snapshots end with a single trailing 0x00 after records.
    while !matches!(records, [] | [0]) {
        let (sid_len, rest) = records
            .split_first_chunk()
            .context("truncated MapExplorer session length")?;
        let (sid, rest) = rest
            .split_at_checked(usize::from(u16::from_be_bytes(*sid_len)))
            .filter(|(sid, _)| !sid.is_empty())
            .context("truncated MapExplorer session record")?;
        let (blob_len, rest) = rest
            .split_first_chunk()
            .context("truncated MapExplorer session record")?;
        ensure!(
            sid.iter().all(u8::is_ascii_graphic),
            "invalid MapExplorer session identifier"
        );
        let (blob, next) = rest
            .split_at_checked(u32::from_be_bytes(*blob_len) as usize)
            .context("truncated MapExplorer compressed blob")?;
        records = next;
        if blob.is_empty() {
            continue;
        }
        decompress_klei_zlib(
            blob,
            MAX_MAP_EXPLORER_RAW_BYTES,
            "MapExplorer",
            false,
            &mut std::io::sink(),
        )?;
        found_any = true;
    }
    Ok(found_any)
}

/// Parse a standalone DST player snapshot file (recognizing 0-byte tombstones as `Despawned`).
pub fn parse_player(bytes: &[u8], include_raw: bool) -> crate::Result<PlayerData> {
    Ok(parse_player_inner(bytes, include_raw)?)
}

pub(crate) fn parse_player_inner(bytes: &[u8], include_raw: bool) -> Result<PlayerData> {
    if bytes.is_empty() {
        return Ok(PlayerData {
            state: PlayerSnapshotState::Despawned,
            ..PlayerData::default()
        });
    }
    let (lua, tail) = parse_player_frame(bytes)?;
    let has_map_explorer = verify_map_explorer_tail(tail)?;
    parse_player_lua(lua, has_map_explorer, include_raw).context("parse player Lua data")
}

fn component_fields<'a, const N: usize>(
    raw: Option<&'a [u8]>,
    names: [&str; N],
) -> Result<[Option<&'a [u8]>; N]> {
    match raw {
        Some(table @ [b'{', ..]) => extract_table_fields(table, names),
        _ => Ok([None; N]),
    }
}

fn parse_player_lua(
    lua_bytes: &[u8],
    has_map_explorer: bool,
    include_raw: bool,
) -> Result<PlayerData> {
    let [prefab, x, y, z, ghost, data] =
        extract_table_fields(lua_bytes, ["prefab", "x", "y", "z", "is_ghost", "data"])?;
    let [age_data, health, hunger, sanity, is_ghost] =
        component_fields(data, ["age", "health", "hunger", "sanity", "is_ghost"])?;
    let value = |raw: Option<&[u8]>| parse_lua_json(raw.unwrap_or(b"nil"));
    let stat = |table, key| -> Result<Option<f64>> {
        let [field] = component_fields(table, [key])?;
        Ok(value(field)?.as_f64())
    };
    let position = match (value(x)?.as_f64(), value(z)?.as_f64()) {
        (Some(x), Some(z)) => Some([x, value(y)?.as_f64().unwrap_or_default(), z]),
        _ => None,
    };

    Ok(PlayerData {
        state: PlayerSnapshotState::Active,
        character: value(prefab)?.as_str().map(str::to_owned),
        position,
        age_days: stat(age_data, "age")?.map(|seconds| seconds / 480.0),
        health: stat(health, "health")?,
        hunger: stat(hunger, "hunger")?,
        sanity: stat(sanity, "current")?,
        is_ghost: parse_lua_json(is_ghost.or(ghost).unwrap_or(b"false"))?.as_bool(),
        has_map_explorer,
        data: include_raw
            .then(|| parse_lua_json(lua_bytes))
            .transpose()
            .context("convert full player data to JSON")?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrips_both_15bit_and_31bit_player_frames() {
        let small = br#"return {x=12.5,z=-34.25,age=3,prefab="wendy",data={health={health=150},hunger={hunger=120},sanity={current=180}}}"#;
        let framed = encode_player_frame(small, &[0x01]).unwrap();
        assert_eq!(framed.len(), 3 + small.len() + 1);
        let parsed = parse_player(&framed, true).unwrap();
        assert_eq!(parsed.state, PlayerSnapshotState::Active);
        assert_eq!(parsed.is_ghost, Some(false));
        assert_eq!(parsed.character.as_deref(), Some("wendy"));
        assert_eq!(parsed.position, Some([12.5, 0.0, -34.25]));
        assert_eq!(parsed.age_days, None);
        assert_eq!(parsed.health, Some(150.0));
        assert!(parsed.data.is_some());

        // > 32768 bytes forces 5-byte 31-bit header.
        let mut large = String::from(r#"return {x=1,z=2,prefab="wilson",data={pad=""#);
        large.extend(std::iter::repeat_n('a', 40_000));
        large.push_str(r#""}}"#);
        let framed_large = encode_player_frame(large.as_bytes(), &[0x01]).unwrap();
        assert_eq!(framed_large[1] & 0x80, 0x80);
        let (lua, tail) = parse_player_frame(&framed_large).unwrap();
        assert_eq!(lua, large.as_bytes());
        assert_eq!(tail, &[0x01]);
    }

    #[test]
    fn map_explorer_checks_every_record_before_the_optional_terminator() -> Result<()> {
        // Session ID followed by a Klei frame containing zlib-compressed "map".
        let record = b"\0\x02ID\0\0\0\x1b\
            \x01\0\0\0\x10\0\0\0\x03\0\0\0\x0b\0\0\0\
            \x78\x9c\xcb\x4d\x2c\0\0\x02\x7c\x01\x3f";
        let tail = [b"\x01".as_slice(), record, record, b"\0"].concat();
        let mut frame = encode_player_frame(b"return {}", &tail)?;
        assert!(parse_player_inner(&frame, false)?.has_map_explorer);
        frame.truncate(frame.len() - 2);
        let error = parse_player_inner(&frame, false).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("truncated MapExplorer compressed blob")
        );
        Ok(())
    }

    #[test]
    fn summary_skips_opaque_mod_data_but_raw_must_be_representable() -> Result<()> {
        for opaque in [
            b"{[1]=1,['1']=2}".as_slice(),
            b"'\xff'",
            b"loadstring('mod')",
        ] {
            let lua = [
                b"return {prefab='wendy',x=2,z=3,age=2,data={age={age=720},health={health=100,mod="
                    .as_slice(),
                opaque,
                b"},hunger={hunger=80},sanity={current=50},is_ghost=false,mod=",
                opaque,
                b"}};\0",
            ]
            .concat();
            let frame = encode_player_frame(&lua, &[])?;
            let summary = parse_player_inner(&frame, false)?;
            assert_eq!(summary.character.as_deref(), Some("wendy"));
            assert_eq!(summary.position, Some([2.0, 0.0, 3.0]));
            assert_eq!(summary.age_days, Some(1.5));
            assert_eq!(summary.health, Some(100.0));
            assert_eq!(summary.hunger, Some(80.0));
            assert_eq!(summary.sanity, Some(50.0));
            assert_eq!(summary.is_ghost, Some(false));
            assert!(summary.data.is_none());
            let error = parse_player_inner(&frame, true).unwrap_err();
            assert!(format!("{error:#}").contains("convert full player data to JSON"));
        }
        Ok(())
    }

    #[test]
    fn zero_byte_player_snapshot_is_valid_despawned_tombstone() {
        let parsed = parse_player(&[], false).unwrap();
        assert_eq!(parsed.state, PlayerSnapshotState::Despawned);
        assert_eq!(parsed.is_ghost, None);
        assert!(parsed.character.is_none());
    }
}
