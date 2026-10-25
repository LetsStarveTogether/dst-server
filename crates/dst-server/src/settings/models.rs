// Fixed configuration fields and INI sections.

const MAX_SAFE_I64: i64 = crate::model::MAX_SAFE_INTEGER as i64;
const MIN_SAFE_I64: i64 = -MAX_SAFE_I64;

ini_model! { ClusterSettings {
    "MISC" {
        #[garde(range(min = 1, max = 2_147_483_647))]
        max_snapshots: u64 = 6,
        console_enabled: bool = true,
        use_alternate_gc: bool,
        mods_enabled: bool = true,
    }
    "SHARD" {
        shard_enabled: bool,
        #[garde(ipv4, pattern(crate::configuration::INI_VALUE))]
        bind_ip: String = "127.0.0.1".into(),
        #[garde(inner(inner(custom(master_host))))]
        master_ip: Option<String>,
        #[garde(range(min = 1_024, max = 65_535))]
        master_port: u64 = 10_888,
        #[garde(pattern(crate::configuration::INI_VALUE))]
        #[serde(serialize_with = "masked")]
        cluster_key: Option<String>,
    }
    "STEAM" {
        steam_group_only: bool,
        steam_group_id: u64,
        steam_group_admins: bool,
    }
    "NETWORK" {
        #[garde(length(chars, max = 80), pattern(crate::configuration::INI_VALUE))]
        cluster_name: Option<String>,
        #[garde(length(chars, max = 254), pattern(crate::configuration::INI_VALUE))]
        #[serde(serialize_with = "masked")]
        cluster_password: Option<String>,
        #[garde(length(chars, max = 254), pattern(crate::configuration::INI_VALUE))]
        cluster_description: String,
        #[garde(range(min = 1, max = 60))]
        tick_rate: u64 = 15,
        offline_cluster: bool,
        lan_only_cluster: bool,
        autosaver_enabled: bool = true,
        whitelist_slots: u64,
        cluster_language: ClusterLanguage,
        #[garde(range(max = 2_147_483_647))]
        connection_timeout: u64 = 8_000,
        internet_broadcasting_enabled: bool = true,
        #[garde(range(max = 2_147_483_647))]
        idle_timeout: u64 = 1_800,
        #[garde(pattern(crate::configuration::INI_VALUE))]
        override_dns: Option<String>,
    }
    "GAMEPLAY" {
        #[garde(range(min = 1, max = 64))]
        max_players: u64 = 16,
        pvp: bool,
        #[garde(length(chars, min = 1), pattern(crate::configuration::INI_VALUE))]
        game_mode: String = "survival".into(),
        pause_when_empty: bool,
        vote_enabled: bool = true,
    }
} when_present { master_ip, cluster_key, cluster_name, cluster_password, override_dns } }

ini_model! { ShardSettings {
    "SHARD" {
        is_master: bool = true,
        #[garde(pattern(crate::configuration::INI_VALUE))]
        name: Option<String>,
        #[garde(range(min = 1, max = 4_294_967_295))]
        id: Option<u64>,
        #[garde(ipv4, pattern(crate::configuration::INI_VALUE))]
        bind_ip: Option<String>,
        #[garde(inner(inner(custom(master_host))))]
        master_ip: Option<String>,
        #[garde(range(min = 1_024, max = 65_535))]
        master_port: Option<u64>,
        #[garde(pattern(crate::configuration::INI_VALUE))]
        #[serde(serialize_with = "masked")]
        cluster_key: Option<String>,
    }
    "STEAM" {
        #[garde(range(min = 1_024, max = 65_535))]
        master_server_port: u64 = 27_016,
    }
    "NETWORK" {
        #[garde(range(min = 1_024, max = 65_535))]
        server_port: u64 = 10_999,
    }
    "ACCOUNT" {
        encode_user_path: bool = true,
    }
} when_present { name, id, bind_ip, master_ip, master_port, cluster_key } }

sparse_model! {
    #[derive(Default)]
    ClusterConfig {
        required {
            #[garde(dive, length(min = 1))]
            shards: BTreeMap<String, ShardConfig>,
        }
        optional {
            #[garde(pattern("^[^\\x00\\r]*$"))]
            #[serde(serialize_with = "masked")]
            adminlist: String,
            #[garde(pattern("^[^\\x00\\r]*$"))]
            #[serde(serialize_with = "masked")]
            blocklist: String,
            #[garde(dive)]
            downloads: WorkshopDownloads,
            #[garde(dive)]
            mod_settings: ModSettings,
            #[garde(dive)]
            settings: ClusterSettings => for_cluster,
            #[garde(pattern("^[!-~]*$"))]
            #[serde(serialize_with = "masked")]
            token: String,
            #[garde(pattern("^[^\\x00\\r]*$"))]
            #[serde(serialize_with = "masked")]
            whitelist: String,
        }
        when_present { token, mod_settings, downloads, adminlist, whitelist, blocklist }
    }
}

sparse_model! {
    #[derive(Default)]
    ShardConfig {
        required {
            #[garde(dive)]
            settings: ShardSettings,
        }
        optional {
            #[garde(dive)]
            level: Option<LevelDataOverride>,
            #[garde(dive)]
            mods: ModOverrides,
            #[garde(dive)]
            world: Option<WorldgenOverride>,
        }
        when_present { world, level, mods }
    }
}

sparse_model! {
    fields
    /// Presets are patches. An omitted field inherits from the preceding preset.
    #[derive(Debug, Default)]
    RoomPreset {
        required {}
        optional {
            #[garde(dive)]
            mods: ModOverrides,
            #[garde(dive)]
            settings: ClusterSettings,
            #[garde(dive)]
            shards: BTreeMap<String, ShardConfig>,
        }
    }
}

impl Resolve for RoomPreset {
    fn resolved(&self) -> Value {
        self.to_value()
    }
}

impl ClusterSettings {
    pub(super) fn for_shards(mut self, multi: bool) -> Self {
        if multi {
            self.shard_enabled.get_or_insert(true);
        }
        self
    }
    fn for_cluster(self, cluster: &ClusterConfig) -> Self {
        self.for_shards(cluster.shards.len() > 1)
    }
}

sparse_model! {
    #[derive(Default)]
    ModOverride {
        required {}
        optional {
            #[garde(dive)]
            configuration_options: Option<BTreeMap<String, LuaValue>>,
            enabled: Option<bool>,
        }
    }
}

sparse_model! {
    #[derive(Default)]
    ModOverrides {
        required {}
        optional {
            client_mods_disabled: Option<bool>,
            #[garde(dive)]
            entries: BTreeMap<String, ModOverride>,
        }
    }
}

sparse_model! {
    #[derive(Default)]
    ModSettings {
        required {}
        optional {
            debug_print: bool,
            disable_local_mod_warning: bool,
            disable_mod_disabling: bool,
            #[garde(inner(inner(length(chars, min = 1))), custom(unique))]
            force_enabled: Vec<String>,
            mod_errors: bool,
        }
    }
}

sparse_model! {
    #[derive(Default)]
    WorkshopDownloads {
        required {}
        optional {
            #[garde(inner(inner(range(min = 1))), custom(unique))]
            collections: Vec<u64>,
            #[garde(inner(inner(range(min = 1))), custom(unique))]
            items: Vec<u64>,
        }
    }
}

sparse_model! {
    #[derive(Default)]
    WorldgenOverride {
        required {}
        optional {
            enabled: bool = true,
            #[garde(dive)]
            overrides: WorldValues,
            #[garde(length(chars, min = 1))]
            settings_preset: Option<String>,
            #[garde(length(chars, min = 1))]
            worldgen_preset: Option<String>,
        }
        when_present { overrides, settings_preset, worldgen_preset }
    }
}

sparse_model! {
    LevelDataOverride {
        required {
            #[garde(length(chars, min = 1))]
            id: String,
            name: String,
            desc: String,
            #[garde(length(chars, min = 1))]
            location: String,
            #[garde(dive)]
            overrides: WorldValues,
        }
        optional {
            #[garde(inner(inner(length(min = 2), inner(range(min = MIN_SAFE_I64, max = MAX_SAFE_I64)))))]
            background_node_range: Option<Vec<i64>>,
            #[garde(length(chars, min = 1))]
            baseid: Option<String>,
            #[garde(length(chars, min = 1))]
            blocker_blank_room_name: Option<String>,
            custom_settings_desc: Option<String>,
            #[garde(length(chars, min = 1))]
            custom_settings_id: Option<String>,
            custom_settings_name: Option<String>,
            custom_worldgen_desc: Option<String>,
            #[garde(length(chars, min = 1))]
            custom_worldgen_id: Option<String>,
            custom_worldgen_name: Option<String>,
            hideinfrontend: Option<bool>,
            hideminimap: Option<bool>,
            #[garde(range(min = MIN_SAFE_I64, max = MAX_SAFE_I64))]
            max_playlist_position: Option<i64>,
            #[garde(range(min = MIN_SAFE_I64, max = MAX_SAFE_I64))]
            min_playlist_position: Option<i64>,
            #[garde(range(max = crate::model::MAX_SAFE_INTEGER))]
            numrandom_set_pieces: Option<u64>,
            #[garde(inner(inner(inner(length(chars, min = 1)))))]
            ordered_story_setpieces: Option<Vec<String>>,
            override_level_string: Option<bool>,
            #[garde(dive)]
            override_triggers: Option<BTreeMap<String, LuaValue>>,
            #[garde(length(chars, min = 1))]
            playstyle: Option<String>,
            #[garde(inner(inner(inner(length(chars, min = 1)))))]
            random_set_pieces: Option<Vec<String>>,
            #[garde(inner(inner(inner(length(chars, min = 1)))))]
            required_prefabs: Option<Vec<String>>,
            #[garde(inner(inner(inner(length(chars, min = 1)))))]
            required_setpieces: Option<Vec<String>>,
            #[garde(length(chars, min = 1))]
            settings_baseid: Option<String>,
            settings_desc: Option<String>,
            #[garde(length(chars, min = 1))]
            settings_id: Option<String>,
            settings_name: Option<String>,
            #[garde(dive)]
            substitutes: Option<BTreeMap<String, LuaValue>>,
            #[garde(range(min = 1, max = crate::model::MAX_SAFE_INTEGER))]
            version: Option<u64>,
            #[garde(length(chars, min = 1))]
            worldgen_baseid: Option<String>,
            worldgen_desc: Option<String>,
            #[garde(length(chars, min = 1))]
            worldgen_id: Option<String>,
            worldgen_name: Option<String>,
        }
    }
}
