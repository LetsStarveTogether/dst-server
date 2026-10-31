use super::*;

/// Decode the static Lua fields in `Room.data`, including unknown Mod fields.
pub fn parse_room_data(source: &str) -> Result<Map<String, Value>> {
    if source.len() > lua::MAX_SOURCE_BYTES {
        return Err(Error::new(
            ErrorCode::Overflow,
            "Klei room data exceeds the Lua byte limit",
        ));
    }
    let source = source.trim();
    // Let the Lua parser handle leading comments, including long bracket comments.
    if (source.starts_with("return") || source.starts_with("--"))
        && !source.ends_with('\0')
        && let Ok(Value::Object(fields)) = lua::parse_return_table(source)
    {
        return Ok(fields);
    }
    if (source.starts_with('{') || source.starts_with("--"))
        && let Ok(Value::Object(fields)) = lua::parse_literal(source)
    {
        return Ok(fields);
    }
    // A trailing Lua line comment must end before the added closing brace.
    match lua::parse_literal(&format!("{{{source}\n}}")) {
        Ok(Value::Object(fields)) => Ok(fields),
        _ => Err(Error::new(
            ErrorCode::Protocol,
            "Klei room data must contain static Lua fields",
        )),
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoomProgressStatus {
    #[default]
    Missing,
    Parsed,
    /// Invalid Lua or a malformed day count. Other valid fields remain available.
    Invalid,
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomProgress {
    pub status: RoomProgressStatus,
    pub season: Option<String>,
    pub day: Option<u64>,
    pub dayselapsedinseason: Option<u64>,
    pub daysleftinseason: Option<u64>,
    /// The raw days-left value remains available when DST reports a constant season.
    pub constant_season: Option<bool>,
}

/// Read advertised counts as nonnegative integers, preserving the lobby's season name.
pub fn parse_room_progress(data: Option<&str>, season: Option<&str>) -> RoomProgress {
    let mut progress = RoomProgress {
        season: season.map(str::to_owned),
        ..Default::default()
    };
    let Some(data) = data.filter(|source| !source.trim().is_empty()) else {
        return progress;
    };
    let Ok(fields) = parse_room_data(data) else {
        progress.status = RoomProgressStatus::Invalid;
        return progress;
    };
    progress.status = RoomProgressStatus::Parsed;
    let mut days = |key: &str| {
        let count = fields.get(key)?.as_u64();
        if count.is_none() {
            progress.status = RoomProgressStatus::Invalid;
        }
        count
    };
    progress.day = days("day");
    progress.dayselapsedinseason = days("dayselapsedinseason");
    progress.daysleftinseason = days("daysleftinseason");
    progress.constant_season = match progress.daysleftinseason {
        Some(0..=9_999) => Some(false),
        Some(10_000) => Some(true),
        Some(_) => {
            progress.daysleftinseason = None;
            progress.status = RoomProgressStatus::Invalid;
            None
        }
        None => None,
    };
    progress
}

impl Room {
    pub fn progress(&self) -> RoomProgress {
        parse_room_progress(self.data.as_deref(), self.lobby.season.as_deref())
    }
}

/// Build numbers and page markers from the first page of Klei announcements.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VersionAnnouncements {
    pub max_release: Option<u64>,
    pub max_test: Option<u64>,
    pub marked_current: Vec<Version>,
}

impl From<Vec<Version>> for VersionAnnouncements {
    fn from(versions: Vec<Version>) -> Self {
        let maximum = |kind| {
            versions
                .iter()
                .filter(|version| version.kind == kind)
                .map(|version| version.number)
                .max()
        };
        Self {
            max_release: maximum(VersionType::Release),
            max_test: maximum(VersionType::Test),
            marked_current: versions
                .into_iter()
                .filter(|v| v.is_current_release)
                .collect(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VersionSummary {
    pub branch: String,
    pub build: Outcome<u64>,
    pub announcements: Outcome<VersionAnnouncements>,
}

impl KleiClient {
    /// Query the official branch and announcements independently, retaining each error.
    pub async fn get_version_summary(&self) -> Result<VersionSummary> {
        self.get_version_summary_with(VersionOptions::default())
            .await
    }

    pub async fn get_version_summary_with(
        &self,
        options: VersionOptions,
    ) -> Result<VersionSummary> {
        let (branch, timeout) = self.version_options(options)?;
        let (build, versions) = tokio::join!(
            self.latest_build(&branch, timeout),
            self.get_versions_with(RequestOptions {
                timeout: Some(timeout)
            }),
        );
        Ok(VersionSummary {
            branch,
            build: build.into(),
            announcements: versions.map(VersionAnnouncements::from).into(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn room_data_retains_unknown_fields_in_all_wire_forms() -> Result<()> {
        let fields = "day=9,daysleftinseason=4,mod={list={true,'冬'}}";
        for source in [
            format!("return-- lobby\n{{{fields}}}"),
            format!("-- lobby\nreturn {{{fields}}}"),
            format!("--[=[ lobby ]=] {{{fields}}}"),
            format!("-- lobby\n{fields} -- end"),
            format!("{{{fields}}}"),
            format!("{fields} -- end"),
        ] {
            assert_eq!(
                parse_room_data(&source)?["mod"],
                json!({"list":[true,"冬"]})
            );
            let progress = parse_room_progress(Some(&source), Some("mod_winter"));
            assert_eq!(progress.status, RoomProgressStatus::Parsed);
            assert_eq!(progress.season.as_deref(), Some("mod_winter"));
            assert_eq!(progress.day, Some(9));
            assert_eq!(progress.dayselapsedinseason, None);
            assert_eq!(progress.daysleftinseason, Some(4));
            assert_eq!(progress.constant_season, Some(false));
        }
        Ok(())
    }

    #[test]
    fn progress_distinguishes_zero_constant_missing_and_invalid_counts() {
        for data in [None, Some(" \n")] {
            let progress = parse_room_progress(data, Some("dry"));
            assert_eq!(progress.status, RoomProgressStatus::Missing);
            assert_eq!(progress.season.as_deref(), Some("dry"));
            assert_eq!(progress.day, None);
            assert_eq!(progress.constant_season, None);
        }
        let progress = parse_room_progress(
            Some("day=0,dayselapsedinseason=0,daysleftinseason=10000"),
            None,
        );
        assert_eq!(progress.day, Some(0));
        assert_eq!(progress.dayselapsedinseason, Some(0));
        assert_eq!(progress.daysleftinseason, Some(10_000));
        assert_eq!(progress.constant_season, Some(true));
        for value in ["'9'", "-1", "1e3", "1.5", "true", "{9}"] {
            let source = format!("day={value},daysleftinseason=0");
            let progress = parse_room_progress(Some(&source), None);
            assert_eq!(progress.status, RoomProgressStatus::Invalid);
            assert_eq!(progress.day, None);
            assert_eq!(progress.daysleftinseason, Some(0));
            assert_eq!(progress.constant_season, Some(false));
        }
        let progress = parse_room_progress(Some("day=10001,daysleftinseason=10001"), None);
        assert_eq!(progress.status, RoomProgressStatus::Invalid);
        assert_eq!(progress.day, Some(10_001));
        assert_eq!(progress.daysleftinseason, None);
        assert_eq!(progress.constant_season, None);
    }

    #[test]
    fn invalid_lua_cannot_supply_a_day() {
        for source in [
            "return {day=9,mod=require('untrusted')}",
            "-- lobby\nreturn {day=compute()}",
            "return {day=9}\0",
            "day=9,day=10",
            "return {day=9}; print('untrusted')",
            "{day=9",
            "return {9}",
            "day=9007199254740992",
        ] {
            assert_eq!(
                parse_room_data(source).unwrap_err().code,
                ErrorCode::Protocol
            );
            let progress = parse_room_progress(Some(source), None);
            assert_eq!(progress.status, RoomProgressStatus::Invalid);
            assert_eq!(progress.day, None);
        }
    }

    #[test]
    fn announcement_maxima_are_independent_of_page_order_and_markers() {
        let row = |number, kind, is_current_release| Version {
            number,
            kind,
            date: NaiveDate::from_ymd_opt(2026, 6, 11).unwrap(),
            url: format!("https://example.test/{number}"),
            row_id: None,
            release_id: None,
            is_current_release,
            is_hotfix: false,
        };
        let marked = row(10, VersionType::Release, true);
        let summary = VersionAnnouncements::from(vec![
            marked.clone(),
            row(14, VersionType::Test, false),
            row(12, VersionType::Release, false),
        ]);
        assert_eq!(summary.max_release, Some(12));
        assert_eq!(summary.max_test, Some(14));
        assert_eq!(summary.marked_current, [marked]);
        let only_test = VersionAnnouncements::from(vec![row(14, VersionType::Test, false)]);
        assert_eq!(only_test.max_release, None);
        assert!(only_test.marked_current.is_empty());
    }
}
