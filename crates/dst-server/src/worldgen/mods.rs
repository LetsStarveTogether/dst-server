//! Freeze the native Mod inputs once, including installations that keep local Mods under install/mods.
use super::{FrozenSource, prepare::copy_optional};
use crate::{
    configuration::Cluster,
    files::{IniDocument, RoomLock, RoomReader, relative_components},
    lua,
    mods::{self, PreparedMods},
    settings::workshop_id,
};
use anyhow::{Result, bail, ensure};
use std::{collections::BTreeSet, fs, path::Path};
use tokio::time::{Instant, sleep_until};
use tokio_util::sync::CancellationToken;

fn installed(mods: &Path, name: &str) -> bool {
    mods.join(name).join("modinfo.lua").is_file()
        || name
            .strip_prefix("workshop-")
            .and_then(|id| workshop_id(id).ok())
            .is_some_and(|id| {
                mods.join(format!("ugc/content/322330/{id}/modinfo.lua"))
                    .is_file()
            })
}

pub(super) fn enabled(ini: &IniDocument) -> bool {
    ini.get("misc")
        .and_then(|section| section.get("mods_enabled"))
        .is_none_or(|v| !v.eq_ignore_ascii_case("false"))
}

pub(super) fn stage(
    install: &Path,
    source: &Path,
    cluster: &Cluster,
) -> Result<Option<BTreeSet<String>>> {
    let room = RoomReader::open(&cluster.directory)?;
    if !enabled(&room.read_ini("cluster.ini")?) {
        return Ok(None);
    }
    let mut names = BTreeSet::new();
    for shard in &cluster.shards {
        let Some(text) =
            room.read_optional_text(Path::new(&shard.name).join("modoverrides.lua"))?
        else {
            continue;
        };
        if let Ok(serde_json::Value::Object(entries)) = lua::parse_return_table(&text) {
            for (name, settings) in entries {
                if settings["enabled"] == true {
                    ensure!(
                        relative_components(Path::new(&name))?.len() == 1,
                        "invalid enabled Mod name"
                    );
                    names.insert(name);
                }
            }
        }
    }
    let input = install.join("mods");
    let target = cluster.directory.join("mods");
    if !source.join("mods").is_dir() && input.is_dir() {
        // A native installation can enable additional local Mods from executable Lua.
        copy_optional(&input.canonicalize()?, &target)?;
    }
    for name in &names {
        if !installed(&target, name) && input.join(name).join("modinfo.lua").is_file() {
            copy_optional(&input.join(name).canonicalize()?, &target.join(name))?;
        }
    }
    Ok(Some(names))
}

pub(super) async fn prepare(
    source: &FrozenSource,
    cancel: &CancellationToken,
    deadline: Instant,
) -> Result<()> {
    let Some(names) = &source.required_mods else {
        return Ok(());
    };
    let root = source.template.join("mods");
    let mut lock = RoomLock::try_acquire(&source.template)?;
    let proxy = mods::proxy_from_env()?;
    let mut prepared = PreparedMods::prepare(&mut lock, &source.updater, proxy.clone())?;
    let setup_path = source.template.join(mods::SETUP);
    let original = fs::read_to_string(&setup_path)?;
    let mut additions = String::new();
    for name in names.iter().filter(|name| !installed(&root, name)) {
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
    let cached = !prepared.setup.items.is_empty()
        && prepared.setup.collections.is_empty()
        && prepared
            .setup
            .items
            .iter()
            .all(|id| installed(&root, &format!("workshop-{id}")));
    if prepared.setup.has_code && !cached {
        let (send, receive) = tokio::sync::watch::channel(0);
        let update = prepared.update_cancellable(&|_| (), receive);
        tokio::pin!(update);
        tokio::select! {
            result = &mut update => { result?; },
            _ = async { tokio::select! { ()=cancel.cancelled()=>(), ()=sleep_until(deadline)=>() } } => {
                send.send_replace(1);
                let _=update.await;
                bail!("native Mod preparation cancelled or timed out");
            }
        }
    }
    if !additions.is_empty() {
        fs::write(setup_path, original)?;
    }
    for name in names {
        ensure!(
            installed(&root, name),
            "enabled Mod {name:?} was not materialized"
        );
    }
    Ok(())
}
