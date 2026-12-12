//! The display category is a map convention. Game compendium types alone cannot
//! identify entrances, generation sites or the two ends of a passage.
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::str::FromStr;
use std::sync::LazyLock;

use serde::{Deserialize, Serialize, de::IntoDeserializer};

use crate::{MapFields, RenderOptions};
use MapLayer::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum MapLayer {
    Default,
    Navigation,
    Ocean,
    Terrain,
    Roads,
    Connections,
    Raw,
    Resources,
    Items,
    Structures,
    Creatures,
    Landmarks,
    Bosses,
    Resurrection,
    Portals,
    Wormholes,
}

impl FromStr for MapLayer {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> anyhow::Result<Self> {
        Self::deserialize(s.into_deserializer()).map_err(serde::de::value::Error::into)
    }
}

// Aliases describe different stages of the same site. Keep the original names in saves.
pub(crate) fn site(prefab: &str) -> &str {
    match prefab {
        "multiplayer_portal_moonrock" | "multiplayer_portal_moonrock_constr" => {
            "multiplayer_portal"
        }
        "cave_entrance_open" => "cave_entrance",
        "beequeenhivegrown" => "beequeenhive",
        "minotaur_ruinsrespawner_inst" => "minotaur_spawner",
        "hermithouse_construction1"
        | "hermithouse_construction2"
        | "hermithouse_construction3"
        | "hermithouse2" => "hermithouse",
        "tentacle_pillar_hole" => "tentacle_pillar",
        "ancient_altar_spawner" => "ancient_altar",
        "ancient_altar_broken_spawner" => "ancient_altar_broken",
        _ => prefab,
    }
}

impl MapLayer {
    pub(crate) fn category(prefab: &str) -> Self {
        CATALOG.get(prefab).copied().unwrap_or(Raw)
    }

    fn includes(self, category: Self, name: &str) -> bool {
        match self {
            Navigation => matches!(category, Roads | Wormholes | Portals),
            Ocean => matches!(
                name,
                "hermit_island"
                    | "hermithouse"
                    | "monkeyisland_portal"
                    | "crabking_spawner"
                    | "oceanwhirlbigportal"
            ),
            Default => {
                Navigation.includes(category, name)
                    || Ocean.includes(category, name)
                    || matches!(
                        name,
                        "resurrectionstone"
                            | "pigking"
                            | "oasislake"
                            | "statueglommer"
                            | "walrus_camp"
                            | "moonbase"
                            | "beequeenhive"
                            | "dragonfly_spawner"
                            | "antlion_spawner"
                            | "atrium_gate"
                            | "sacred_chest"
                            | "archive_orchestrina_main"
                    )
            }
            _ => self == category,
        }
    }
}

fn matches_any(layers: &BTreeSet<MapLayer>, category: MapLayer, name: &str) -> bool {
    layers.iter().any(|l| l.includes(category, name))
}

impl RenderOptions {
    pub(crate) fn draws(&self, category: MapLayer, prefab: &str) -> bool {
        let name = site(prefab);
        (self.layers.as_ref().map_or_else(
            || Default.includes(category, name),
            |ls| matches_any(ls, category, name),
        ) || (!prefab.is_empty() && self.prefabs.contains(prefab)))
            && !matches_any(&self.exclude, category, name)
    }

    /// Add the input fields required by this preview without discarding explicitly requested data.
    pub fn select_fields(&self, fields: &mut MapFields) {
        fields.prefabs.extend(self.prefabs.iter().cloned());
        if let Some(layers) = &mut fields.layers {
            match &self.layers {
                Some(selected) => layers.extend(selected),
                None => {
                    layers.insert(Default);
                }
            }
        }
    }
}

impl MapFields {
    /// Retain only the terrain and tile dictionary.
    pub fn terrain() -> Self {
        Self {
            layers: Some(BTreeSet::new()),
            ..Self::default()
        }
    }

    pub(crate) fn want_hermit_island(&self) -> bool {
        self.topology
            || self
                .layers
                .as_ref()
                .is_none_or(|layers| matches_any(layers, Landmarks, "hermit_island"))
    }

    pub(crate) fn for_view(&self) -> Cow<'_, Self> {
        if self.layers.as_ref().is_some_and(BTreeSet::is_empty) {
            return Cow::Borrowed(self);
        }
        let wants = |class, name| {
            self.layers.as_ref().is_none_or(|layers| {
                matches_any(layers, class, site(name))
                    || (class == Wormholes && layers.contains(&Connections))
            })
        };
        let mut fields = self.clone();
        fields.roads |= wants(Roads, "");
        if wants(Wormholes, "tentacle_pillar") {
            fields.prefabs.insert("atrium_fence".into());
        }
        fields.prefabs.extend(
            CATALOG
                .iter()
                .filter(|&(&name, &class)| wants(class, name))
                .map(|(&name, _)| name.to_owned()),
        );
        Cow::Owned(fields)
    }
}

static CATALOG: LazyLock<BTreeMap<&'static str, MapLayer>> = LazyLock::new(|| {
    GROUPS
        .iter()
        .flat_map(|&(class, names)| {
            names
                .split_ascii_whitespace()
                .map(move |name| (name, class))
        })
        .collect()
});

const GROUPS: &[(MapLayer, &str)] = &[
    (
        Portals,
        "cave_entrance cave_entrance_open cave_entrance_ruins cave_exit multiplayer_portal
        multiplayer_portal_moonrock multiplayer_portal_moonrock_constr oceanwhirlbigportal
        oceanwhirlbigportalexit",
    ),
    (
        Wormholes,
        "tentacle_pillar tentacle_pillar_atrium tentacle_pillar_hole wormhole wormhole_MARKER",
    ),
    (Resurrection, "resurrectionstone"),
    (
        Landmarks,
        "ancient_altar ancient_altar_broken ancient_altar_broken_spawner ancient_altar_spawner
        archive_orchestrina_main archive_portal archive_switch_base atrium_gate balatro_machine
        charlie_stage_post critterlab hermithouse hermithouse2 hermithouse_construction1
        hermithouse_construction2 hermithouse_construction3 junk_pile_big monkeyisland_portal
        monkeyqueen moon_altar_rock_glass moon_altar_rock_idol moon_altar_rock_seed
        moon_fissure_plugged moonbase oasislake pigking sacred_chest statueglommer terrariumchest
        vault_lobby_exit vault_teleporter walrus_camp",
    ),
    (
        Bosses,
        "antlion_spawner batbosscave beequeenhive beequeenhivegrown crabking_spawner
        daywalkerspawningground dragonfly_spawner klaus_sack leif minotaur_ruinsrespawner_inst
        minotaur_spawner moose_nesting_ground toadstool_cap",
    ),
    (
        Structures,
        "archive_chandelier archive_cookpot archive_lockbox_dispencer archive_moon_statue
        archive_orchestrina_small archive_pillar archive_rune_statue archive_security_desk
        archive_switch atrium_fence atrium_light atrium_statue atrium_statue_facing basalt batcave
        beebox beebox_hermit beehive boat boat_cannon boat_otterden boat_pirate brokenwall_ruins
        catcoonden charlie_lecturn cookpot daywalker_pillar dock_woodposts dropperweb dustmothden
        fence_junk firepit gargoyle_houndatk gargoyle_hounddeath gargoyle_werepighowl gravestone
        homesign houndmound icebox insanityrock lightning_rod marblepillar meatrack
        meatrack_hermit mermhead mermhouse molehill monkeybarrel monkeybarrel_spawner monkeyhut
        monkeypillar moonglass_wobster_den moonspiderden nightmarelight oceanvine_cocoon otterden
        pandoraschest pighead pighouse pigtorch pirate_flag_pole rabbithole rabbithouse
        researchlab researchlab2 researchlab3 researchlab4 ruins_chair ruins_rubble_chair
        ruins_rubble_table ruins_rubble_vase ruins_statue_head ruins_statue_head_nogem
        ruins_statue_head_nogem_spawner ruins_statue_head_spawner ruins_statue_mage
        ruins_statue_mage_nogem ruins_statue_mage_nogem_spawner ruins_statue_mage_spawner
        ruins_table ruins_vase sanityrock sculpture_bishop sculpture_bishopbody sculpture_knight
        sculpture_knightbody sculpture_rook sculpture_rookbody sewing_mannequin sign slurtlehole
        spiderden spiderhole statue_marble statue_marble_muse statue_marble_pawn statueharp
        statuemaxwell sunkenchest tallbirdnest tent treasurechest vault_chandelier
        vault_chandelier_broken vault_chandelier_decor vault_pillar vault_rune wall_hay wall_ruins
        wall_ruins_2 wall_stone wall_stone_2 wall_wood wasphive winterometer wobster_den",
    ),
    (
        Resources,
        "ancient_husk archive_centipede_husk atrium_overgrowth atrium_rubble bananabush berrybush
        berrybush2 berrybush_juicy blue_mushroom boatfragment03 boatfragment04 boatfragment05
        bullkelp_beachedroot bullkelp_plant burnt_marsh_bush cactus carrat_planted carrot_planted
        cave_banana_tree cave_fern cave_fern_withered cave_hole cave_vent_rock cavein_boulder
        cavelight cavelight_atrium cavelight_small cavelight_tiny cavelightmoon
        cavelightmoon_small cavelightmoon_tiny chessjunk1 chessjunk2 chessjunk3 chessjunk_spawner
        dead_sea_bones deciduoustree deciduoustree_stump driftwood_small1 driftwood_small2
        driftwood_tall evergreen evergreen_normal evergreen_short evergreen_sparse evergreen_stump
        evergreen_tall fissure fissure_lower flower flower_cave flower_cave_double
        flower_cave_double_withered flower_cave_triple flower_cave_triple_withered
        flower_cave_withered flower_evil flower_rose grass green_mushroom grotto_moonglass_1
        grotto_moonglass_2 grotto_moonglass_3 grotto_moonglass_4 grotto_pool_big grotto_pool_small
        grotto_waterfall_big grotto_waterfall_small1 grotto_waterfall_small2 hedgehound_bush
        hotspring houndbone junk_pile lava_pond lichen lightflier_flower livingtree
        mandrake_planted marbletree marsh_bush marsh_tree mast_broken monkeyisland_portal_debris
        monkeytail moon_fissure moon_tree moon_tree_normal moon_tree_short moon_tree_tall
        moonglass_rock moonglass_stalactite1 moonglass_stalactite2 moonglass_stalactite3
        moonrock_pieces mound mushtree_medium mushtree_moon mushtree_small mushtree_tall
        mushtree_tall_stump oasis_cactus oceantree oceanvine palmconetree palmconetree_normal
        palmconetree_short palmconetree_tall pillar_algae pillar_atrium pillar_cave
        pillar_cave_flintless pillar_cave_rock pillar_ruins pillar_stalactite pond pond_cave
        pond_mos red_mushroom reeds rock1 rock2 rock_avocado_bush rock_flintless
        rock_flintless_low rock_flintless_med rock_ice rock_moon rubble1 rubble2 saltstack sapling
        sapling_moon scorched_skeleton seastack shell_cluster skeleton skeleton_notplayer_1
        skeleton_notplayer_2 stalagmite stalagmite_low stalagmite_med stalagmite_tall
        stalagmite_tall_full stalagmite_tall_low stalagmite_tall_med tree_rock1 tree_rock2
        tumbleweed twiggy_normal twiggy_tall twiggytree underwater_salvageable watertree_pillar
        watertree_root wormlight_plant",
    ),
    (
        Creatures,
        "bat bee beefalo bishop bishop_nightmare bishop_nightmare_spawner bunnyman butterfly crow
        daywalker deer firehound fruitdragon grassgekko hermitcrab hound icehound knight
        knight_nightmare knight_nightmare_spawner lightcrab lightninggoat merm minotaur mole
        pigguard pigman rabbit rocky rook rook_nightmare rook_nightmare_spawner slurper
        slurper_spawner spider spider_warrior stagehand stageusher tallbird tentacle trap_starfish
        wanderingtrader waterplant worm",
    ),
    (
        Items,
        "amulet armorgrass armormarble armorwood ash axe backpack bandage batbat bathbomb batwing
        beardhair bedroll_straw beefalohat beefalowool beehat beemine birdtrap blowdart_fire
        blowdart_pipe blowdart_sleep bluegem blueprint boards boneshard boomerang bugnet bushhat
        cane chester_eyebone chum cookbook cookingrecipecard cutgrass cutstone driftwood_log
        farm_plow_item featherhat fireflies firestaff fishingrod flint footballhat gears
        goldenpickaxe goldnugget greengem guano gunpowder hambat hammer houndstooth hutch_fishbowl
        icestaff lantern log marble mask_ancient_architecthat mask_ancient_handmaidhat
        mask_ancient_masonhat messagebottle minerhat molehat moon_tree_blossom moonglass
        moonglassaxe moonrocknugget nightstick nightsword oar oar_driftwood
        oceanfishingbobber_ball oceanfishingbobber_crow oceanfishingbobber_oval
        oceanfishingbobber_robin oceanfishinglure_hermit_heavy oceanfishinglure_hermit_snow
        oceanfishinglure_spinner_blue oceanfishinglure_spinner_green oceanfishinglure_spinner_red
        oceanfishinglure_spoon_blue oceanfishinglure_spoon_green oceanfishinglure_spoon_red
        oceanfishingrod onemanband orangegem panflute pickaxe pigskin pitchfork plantregistryhat
        playbill_the_doll playing_card poop raincoat rainhat redgem reflectivevest rocks rope
        ruins_bowl ruins_chipbowl ruins_plate sculpture_bishophead sculpture_knighthead
        sculpture_rooknose seeds shovel silk singingshell_octave3 singingshell_octave4
        singingshell_octave5 spear spoiled_fish spoiled_fish_small spoiled_food stinger
        storage_robot strawhat sweatervest tacklecontainer thulecite thulecite_pieces tophat torch
        trap trinket_1 trinket_3 trinket_8 trunkvest_summer trunkvest_winter twigs vaultrelic_bowl
        vaultrelic_planter vaultrelic_vase winterhat yellowgem",
    ),
    (
        Raw,
        "ancient_altar_broken_ruinsrespawner_inst ancient_altar_ruinsrespawner_inst
        archive_ambient_sfx archive_lockbox_dispencer_temp archive_security_waypoint
        atriummarker_gate_center bishop_nightmare_ruinsrespawner_inst burntground
        burntground_faded buzzardspawner cave_vent_mite_spawner chessjunk_ruinsrespawner_inst
        cookiecutter_spawner deerspawningground dock_tile_registrator gelblobspawningground
        hermitcrab_lure_marker hermitcrab_marker hermitcrab_marker_fishing
        knight_nightmare_ruinsrespawner_inst lunar_island_rock1 lunar_island_rock2
        lunar_island_rocks meteorspawner monkeybarrel_ruinsrespawner_inst monkeyisland_center
        monkeyisland_direction monkeyisland_dockgen_safeareacenter moon_altar_astral_marker_1
        moon_altar_astral_marker_2 moon_tree_blossom_worldgen mushgnome_spawner
        oceanfish_shoalspawner oceanvine_deco rabbitkinghorn_container rockyherd
        rook_nightmare_ruinsrespawner_inst ruins_statue_head_nogem_ruinsrespawner_inst
        ruins_statue_head_ruinsrespawner_inst ruins_statue_mage_nogem_ruinsrespawner_inst
        ruins_statue_mage_ruinsrespawner_inst scorchedground seastack_spawner_rough
        seastack_spawner_swell shadow_container shadowthrall_centipede_spawner
        slurper_ruinsrespawner_inst spawnpoint_master spawnpoint_multiplayer
        statueharp_hedgespawner tumbleweedspawner vault_ground_pattern_fx vaultmarker_lobby_center
        vaultmarker_lobby_to_archive vaultmarker_lobby_to_vault vaultmarker_vault_center
        vaultmarker_vault_east vaultmarker_vault_north vaultmarker_vault_south
        vaultmarker_vault_west wagstaff_machinery_marker waterplant_spawner_rough
        wobster_den_spawner_shore worm_ruinsrespawner_inst worm_spawner",
    ),
];
