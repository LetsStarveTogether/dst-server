//! Quadlet unit parsing, escaping, drop-in inspection, and symlink-safe reads.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Read};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};

use super::{LIMIT, OWNER, PUBLISHED_PORTS_ENV, SYSTEMD_UNIT_ENV};

pub(super) type Fields = BTreeMap<(String, String), Vec<String>>;

pub(super) fn managed_fields(path: &Path, source: &str) -> Result<(String, Fields)> {
    ensure!(
        source.lines().next() == Some(OWNER),
        "unrelated Quadlet file: {}",
        path.display()
    );
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.strip_suffix(".container"))
        .context("expected a .container unit")?;
    let fields = parse_sections(source)
        .with_context(|| format!("invalid Quadlet syntax in {}", path.display()))?;
    Ok((name.to_owned(), fields))
}

pub(super) fn room_mounts(fields: &Fields) -> Result<(PathBuf, Option<String>)> {
    let volumes = fields
        .get(&("Container".into(), "Volume".into()))
        .context("missing cluster volume")?;
    let [worlds, mods] = volumes.as_slice() else {
        bail!("expected cluster and shared Mods volumes");
    };
    let volume = volume_unescape(worlds)?;
    let (cluster, suffix) = volume
        .split_once(":/cluster")
        .context("invalid cluster volume")?;
    ensure!(
        volume_unescape(mods)? == format!("{cluster}/mods:/install/mods{suffix}"),
        "invalid shared Mods volume"
    );
    let idmap = if suffix.is_empty() {
        None
    } else {
        Some(
            suffix
                .strip_prefix(":idmap=")
                .context("unsupported volume options")?
                .to_owned(),
        )
    };
    Ok((cluster.into(), idmap))
}

pub(super) fn check_room_directory(cluster: &Path, directory: &Path, path: &Path) -> Result<()> {
    ensure!(
        cluster == std::path::absolute(directory)?,
        "{}: Container.Volume must mount the selected room directory",
        path.display()
    );
    Ok(())
}

pub(super) fn validate_room_volumes(
    required: &[String],
    volumes: &[(String, PathBuf)],
    reset: &Path,
) -> Result<()> {
    let mut mounted = [false; 2];
    for (volume, path) in volumes {
        // A one-field Volume creates an anonymous volume at that destination.
        let literal = volume_unescape(volume.split(':').nth(1).unwrap_or(volume))
            .with_context(|| format!("invalid Container.Volume in {}", path.display()))?;
        let destination = Path::new(&literal);
        validate_directory_path(destination)
            .with_context(|| format!("invalid Container.Volume in {}", path.display()))?;
        for (index, target) in ["/cluster", "/install/mods"].iter().enumerate() {
            if destination == Path::new(target) {
                ensure!(
                    !mounted[index] && *volume == required[index],
                    "drop-in overrides the managed {target} volume (Container.Volume): {}",
                    path.display()
                );
                mounted[index] = true;
            }
        }
    }
    ensure!(
        mounted == [true; 2],
        "drop-in removes a managed room volume (Container.Volume): {}",
        reset.display()
    );
    Ok(())
}

pub(super) fn valid_environment_name(value: &str) -> bool {
    let mut bytes = value.bytes();
    bytes
        .next()
        .is_some_and(|byte| byte.is_ascii_alphabetic() || byte == b'_')
        && bytes.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

pub(super) fn literal(value: &str) -> Result<()> {
    ensure!(
        !value
            .chars()
            .any(|character| matches!(character, '\0' | '\r' | '\n')),
        "unit value contains NUL or a newline"
    );
    Ok(())
}

pub(super) fn token(value: &str) -> Result<()> {
    literal(value)?;
    ensure!(
        !value.is_empty() && !value.chars().any(char::is_whitespace),
        "unit token is empty or contains whitespace"
    );
    Ok(())
}

pub(super) fn escape(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('%', "%%")
        .replace('$', "$$")
}

// Quadlet reads Volume as a raw value, then quotes it for systemd itself.
// Doubling backslashes here would mount a different host path.
pub(super) fn volume_escape(value: &str) -> String {
    value.replace('%', "%%").replace('$', "$$")
}

fn volume_unescape(value: &str) -> Result<String> {
    let mut chars = value.chars();
    let mut decoded = String::new();
    while let Some(character) = chars.next() {
        if matches!(character, '$' | '%') {
            ensure!(
                chars.next() == Some(character),
                "dynamic volume expansion is unsupported"
            );
        }
        decoded.push(character);
    }
    literal(&decoded)?;
    Ok(decoded)
}

pub(super) fn quote(value: &str) -> String {
    format!("\"{}\"", escape(value).replace('"', "\\\""))
}

pub(super) fn unquote(value: &str) -> Result<String> {
    let mut chars = value
        .strip_prefix('"')
        .and_then(|value| value.strip_suffix('"'))
        .context("expected a quoted literal")?
        .chars();
    let mut result = String::new();
    while let Some(character) = chars.next() {
        match character {
            '\\' => {
                let next = chars.next().context("unfinished unit escape")?;
                ensure!(matches!(next, '\\' | '"'), "unsupported unit escape");
                result.push(next);
            }
            '$' | '%' => {
                ensure!(
                    chars.next() == Some(character),
                    "dynamic unit expansion is unsupported"
                );
                result.push(character);
            }
            '"' => bail!("unescaped quote in unit value"),
            _ => result.push(character),
        }
    }
    literal(&result)?;
    Ok(result)
}

pub fn escape_unit_name(value: &str) -> Result<String> {
    literal(value)?;
    ensure!(!value.is_empty(), "unit name is empty");
    let mut name = String::new();
    for (index, byte) in value.bytes().enumerate() {
        if (byte.is_ascii_alphanumeric() || b":_.-".contains(&byte))
            && !(index == 0 && byte == b'.')
        {
            name.push(char::from(byte));
        } else {
            name.push_str(&format!("\\x{byte:02x}"));
        }
    }
    validate_unit_name(&name)?;
    Ok(name)
}

pub(super) fn validate_unit_name(value: &str) -> Result<()> {
    ensure!(
        !value.is_empty() && value.len() <= 240 && !value.starts_with('.'),
        "unsafe or too long unit name"
    );
    let mut bytes = value.bytes();
    while let Some(byte) = bytes.next() {
        if byte == b'\\' {
            ensure!(bytes.next() == Some(b'x'), "invalid unit escape");
            let high = bytes.next().context("invalid unit escape")?;
            let low = bytes.next().context("invalid unit escape")?;
            ensure!(
                high.is_ascii_hexdigit()
                    && low.is_ascii_hexdigit()
                    && (high != b'0' || low != b'0'),
                "invalid unit escape"
            );
        } else {
            ensure!(
                byte.is_ascii_alphanumeric() || b":_.-".contains(&byte),
                "invalid unit name"
            );
        }
    }
    Ok(())
}

pub(super) fn visit_fields(source: &str, mut field: impl FnMut(&str, &str, &str)) -> Result<()> {
    let mut section = String::new();
    let mut continued = String::new();
    let mut lines = source.lines().map(str::trim).peekable();
    while let Some(line) = lines.next() {
        if line.is_empty() || line.starts_with(['#', ';']) {
            continue;
        }
        // Quadlet concatenates trimmed lines at each trailing backslash.
        let line = if let Some(prefix) = line.strip_suffix('\\') {
            if lines.peek().is_some() {
                continued.push_str(prefix);
                continue;
            }
            prefix
        } else {
            line
        };
        let line = if continued.is_empty() {
            line
        } else {
            continued.push_str(line);
            &continued
        };
        if let Some(group) = line
            .strip_prefix('[')
            .and_then(|line| line.strip_suffix(']'))
        {
            section.clear();
            section.push_str(group);
        } else {
            let (key, value) = line.split_once('=').context("invalid Quadlet line")?;
            ensure!(
                !section.is_empty() && !key.trim().is_empty(),
                "invalid Quadlet assignment"
            );
            field(&section, key.trim(), value.trim());
        }
        continued.clear();
    }
    Ok(())
}

pub(super) fn parse_sections(source: &str) -> Result<Fields> {
    let mut result: Fields = BTreeMap::new();
    visit_fields(source, |section, key, value| {
        // systemd applies TimeoutSec to the stop timeout at this position in the unit.
        if section == "Service" && key == "TimeoutSec" {
            result
                .entry((section.into(), "TimeoutStopSec".into()))
                .or_default()
                .push(value.into());
        }
        result
            .entry((section.into(), key.into()))
            .or_default()
            .push(value.into());
    })?;
    Ok(result)
}

pub(super) fn unit_environment(fields: &Fields) -> Result<BTreeMap<String, String>> {
    let mut values = BTreeMap::new();
    for value in fields
        .get(&("Container".into(), "Environment".into()))
        .into_iter()
        .flatten()
    {
        if value == SYSTEMD_UNIT_ENV {
            continue;
        }
        let assignment = unquote(value)?;
        let (name, value) = assignment
            .split_once('=')
            .context("invalid environment assignment")?;
        ensure!(
            values.insert(name.into(), value.into()).is_none(),
            "duplicate environment variable"
        );
    }
    Ok(values)
}

pub(super) fn changed_environment(old: Option<&Fields>, new: &Fields) -> Result<BTreeSet<String>> {
    let old = old.map(unit_environment).transpose()?.unwrap_or_default();
    let new = unit_environment(new)?;
    Ok(old
        .keys()
        .chain(new.keys())
        .filter(|name| old.get(*name) != new.get(*name))
        .cloned()
        .collect())
}

pub(super) fn validate_dropin_environment(value: &str, changed: &BTreeSet<String>) -> Result<()> {
    ensure!(!value.is_empty(), "cannot reset the managed environment");
    // Quadlet accepts several assignments on a line. Only their names are owned here.
    let mut quote = None;
    let mut escaped = false;
    let words = value.split(|ch: char| {
        if std::mem::take(&mut escaped) {
            return false;
        }
        match ch {
            '\\' => escaped = true,
            _ if quote == Some(ch) => quote = None,
            '\'' | '"' if quote.is_none() => quote = Some(ch),
            _ => return quote.is_none() && ch.is_ascii_whitespace(),
        }
        false
    });
    for word in words.filter(|word| !word.is_empty()) {
        let assignment = word.split_once('=');
        let name = assignment
            .map_or(word, |(name, _)| name)
            .trim_matches(['\'', '"']);
        ensure!(
            valid_environment_name(name),
            "expected a literal environment name"
        );
        ensure!(
            name != PUBLISHED_PORTS_ENV
                && (name != SYSTEMD_UNIT_ENV || assignment.is_none())
                && !changed.contains(name),
            "cannot override {name}"
        );
    }
    ensure!(
        quote.is_none() && !escaped,
        "incomplete environment assignment"
    );
    Ok(())
}

pub(super) fn dropins(directory: &Path, name: &str, extension: &str) -> Result<Vec<PathBuf>> {
    let mut directories = vec![directory.join(format!("{extension}.d"))];
    for (index, character) in name.char_indices() {
        if character == '-' {
            directories.push(directory.join(format!("{}.{extension}.d", &name[..=index])));
        }
    }
    directories.push(directory.join(format!("{name}.{extension}.d")));
    let mut files = BTreeMap::new();
    for directory in directories {
        if !directory.try_exists()? {
            continue;
        }
        validate_real_directory(&directory)?;
        for entry in fs::read_dir(directory)? {
            let entry = entry?;
            if entry
                .path()
                .extension()
                .is_some_and(|extension| extension == "conf")
            {
                files.insert(entry.file_name(), entry.path());
            }
        }
    }
    Ok(files.into_values().collect())
}

pub(crate) fn validate_directory_path(path: &Path) -> Result<()> {
    ensure!(
        path.is_absolute()
            && !path
                .components()
                .any(|component| matches!(component, Component::ParentDir | Component::CurDir)),
        "directory must be an absolute path without traversal"
    );
    literal(path.to_str().context("directory is not UTF-8")?)?;
    Ok(())
}

pub(crate) fn validate_real_directory(path: &Path) -> Result<()> {
    validate_directory_path(path)?;
    let mut current = PathBuf::new();
    for component in path.components() {
        current.push(component);
        ensure!(
            fs::symlink_metadata(&current)?.file_type().is_dir(),
            "directory contains a symlink or is not a directory: {}",
            current.display()
        );
    }
    Ok(())
}

fn open_regular(path: &Path) -> Result<File> {
    validate_real_directory(path.parent().context("file needs parent")?)?;
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(path)
        .with_context(|| format!("open {}", path.display()))?;
    ensure!(
        file.metadata()?.is_file(),
        "{} must be a regular file",
        path.display()
    );
    Ok(file)
}

pub(crate) fn has_owner_marker(path: &Path) -> Result<bool> {
    let file = match open_regular(path) {
        Ok(file) => file,
        Err(error)
            if error
                .downcast_ref::<std::io::Error>()
                .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound) =>
        {
            return Ok(false);
        }
        Err(error) => return Err(error),
    };
    // The remainder can be invalid UTF-8 or too large to parse. It is still a managed room.
    let mut first = Vec::new();
    BufReader::new(file.take(OWNER.len() as u64 + 2)).read_until(b'\n', &mut first)?;
    Ok(std::str::from_utf8(&first)
        .ok()
        .and_then(|line| line.lines().next())
        == Some(OWNER))
}

pub(crate) fn read_regular(path: &Path) -> Result<String> {
    let file = open_regular(path)?;
    let bytes = crate::files::read_bounded_file(
        &file,
        LIMIT,
        &format!("{} exceeds size limit", path.display()),
    )?;
    String::from_utf8(bytes).with_context(|| format!("read {}", path.display()))
}
