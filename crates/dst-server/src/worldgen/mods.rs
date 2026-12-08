//! Freeze the native Mod inputs once, including installations that keep local Mods under install/mods.
use super::{
    FrozenSource,
    prepare::{copy_optional, copy_presets},
};
use crate::{
    configuration::Cluster,
    files::{IniDocument, RoomLock, RoomReader},
    lua,
    model::{Error, ErrorCode},
    mods::{self, PreparedMods},
    settings::{ModSettings, WorkshopDownloads, validate_mod_name, workshop_id},
};
use anyhow::{Result, bail, ensure};
use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
};
use tokio::time::{Instant, sleep_until};
use tokio_util::sync::CancellationToken;

fn installed(room: &RoomReader, name: &str) -> Result<Option<PathBuf>> {
    let direct = Path::new("mods").join(name);
    let cache = name
        .strip_prefix("workshop-")
        .map(|id| PathBuf::from(format!("mods/ugc/content/322330/{id}")));
    for path in std::iter::once(direct).chain(cache) {
        if room.has_file(&path.join("modinfo.lua"))? {
            return Ok(Some(path));
        }
    }
    Ok(None)
}

pub(super) fn enabled(ini: &IniDocument) -> bool {
    ini.get("misc")
        .and_then(|section| section.get("mods_enabled"))
        .is_none_or(|v| !v.eq_ignore_ascii_case("false"))
}

// Only direct, top-level literals are known before DST runs modsettings.lua.
fn forced_mods(text: &str) -> Result<(BTreeSet<String>, bool)> {
    let ast = lua::parse_script(text)?;
    let mut names = BTreeSet::new();
    for (function, name) in lua::top_level_string_calls(&ast, true)? {
        if function == "ForceEnableMod" {
            names.insert(workshop_id(&name).map_or(name, |id| format!("workshop-{id}")));
        }
    }
    if names.is_empty() {
        return Ok((names, ModSettings::parse(text).is_err()));
    }
    ModSettings::from_value(serde_json::json!({"force_enabled": names}))?;
    Ok((names, true))
}

fn shard_mods(text: &str, names: &mut BTreeSet<String>) -> Result<bool> {
    let Ok(serde_json::Value::Object(entries)) = lua::parse_return_table(text) else {
        return Ok(true);
    };
    let mut modded = false;
    for (name, settings) in entries {
        if settings["enabled"] == true {
            validate_mod_name(&name)?;
            names.insert(name);
            modded = true;
        }
    }
    Ok(modded)
}

pub(super) struct RequiredMods {
    names: BTreeSet<String>,
    setup_cached: bool,
}

pub(super) fn stage(
    install: &Path,
    source: &RoomReader,
    cluster: &Cluster,
) -> Result<Option<RequiredMods>> {
    let room = RoomReader::open(&cluster.directory)?;
    let mods_enabled = enabled(&room.read_ini("cluster.ini")?);
    if mods_enabled && source.entry_type(Path::new("mods"))?.is_none() {
        // A native installation can enable additional local Mods from executable Lua.
        copy_optional(&install.join("mods"), &cluster.directory.join("mods"))?;
    }
    let (mut names, global_mods) =
        if mods_enabled && let Some(text) = room.read_optional_text("mods/modsettings.lua")? {
            forced_mods(&text)?
        } else {
            Default::default()
        };
    for shard in &cluster.shards {
        let mut modded = global_mods;
        if mods_enabled
            && let Some(text) =
                room.read_optional_text(Path::new(&shard.name).join("modoverrides.lua"))?
        {
            modded |= shard_mods(&text, &mut names)?;
        }
        copy_presets(source, &room, &shard.name, modded)?;
    }
    if !mods_enabled {
        return Ok(None);
    }
    let input = RoomReader::open(install)?;
    let stage_mod = |name: &str| -> Result<bool> {
        if installed(&room, name)?.is_some() {
            return Ok(true);
        }
        let Some(path) = installed(&input, name)? else {
            return Ok(false);
        };
        copy_optional(&install.join(&path), &cluster.directory.join(&path))?;
        room.has_file(&path.join("modinfo.lua"))
    };
    for name in &names {
        stage_mod(name)?;
    }
    // Executable Lua and collections can request additional downloads at runtime.
    let mut setup_cached = false;
    if let Some(text) = room.read_optional_text(mods::SETUP)?
        && let Ok(setup) = WorkshopDownloads::parse(&text)
    {
        let items = setup.data().items();
        setup_cached = !items.is_empty() && setup.data().collections().is_empty();
        for id in items {
            setup_cached &= stage_mod(&format!("workshop-{id}"))?;
        }
    }
    Ok(Some(RequiredMods {
        names,
        setup_cached,
    }))
}

pub(super) async fn prepare(
    source: &FrozenSource,
    cancel: &CancellationToken,
    deadline: Instant,
) -> Result<()> {
    let Some(required) = &source.required_mods else {
        return Ok(());
    };
    let mut lock = RoomLock::try_acquire(&source.template)?;
    let proxy = mods::proxy_from_env()?;
    let mut prepared = PreparedMods::prepare(&mut lock, &source.updater, proxy.clone())?;
    let setup_path = source.template.join(mods::SETUP);
    let original = fs::read_to_string(&setup_path)?;
    let mut additions = String::new();
    for name in &required.names {
        if installed(&lock, name)?.is_some() {
            continue;
        }
        let Some(id) = name
            .strip_prefix("workshop-")
            .and_then(|id| workshop_id(id).ok())
        else {
            bail!("enabled local Mod {name:?} is missing from the source room and installation");
        };
        if !prepared.setup.items.contains(&id) {
            additions.push_str(&format!("\nServerModSetup(\"{id}\")"));
        }
    }
    if !additions.is_empty() {
        // Prepend declarations so raw setup scripts may still have a final return.
        fs::write(&setup_path, format!("{additions}\n{original}"))?;
        prepared = PreparedMods::prepare(&mut lock, &source.updater, proxy)?;
    }
    if prepared.setup.has_code && (!required.setup_cached || !additions.is_empty()) {
        let (send, receive) = tokio::sync::watch::channel(0);
        let update = prepared.update_cancellable(&|_| (), receive);
        tokio::pin!(update);
        let interrupted = tokio::select! {
            biased;
            () = cancel.cancelled() => Some(Error::new(ErrorCode::Unknown, "native Mod preparation cancelled")),
            () = sleep_until(deadline) => Some(super::timed_out()),
            result = &mut update => { result?; None }
        };
        if let Some(reason) = interrupted {
            send.send_replace(1);
            return Err(mods::interruption(reason, update.await).into());
        }
    }
    if !additions.is_empty() {
        fs::write(setup_path, original)?;
    }
    for name in &required.names {
        ensure!(
            installed(&lock, name)?.is_some(),
            "enabled Mod {name:?} was not materialized"
        );
    }
    Ok(())
}
