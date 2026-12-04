use serde_json::Value;
use sha2::{Digest, Sha256};

use super::{LayoutEntity, PrefabSwaps, WorldRng, prepare_authored_layout};
use crate::vanilla::tests::hex;

fn record(hash: &mut Sha256, entity: &LayoutEntity, xy: [f64; 2]) {
    hash.update(entity.prefab);
    hash.update([0]);
    for value in xy {
        hash.update(value.to_le_bytes());
    }
    let mut properties = Value::Object(entity.properties.clone());
    properties.sort_all_objects();
    hash.update(properties.to_string());
    hash.update([0]);
}

#[test]
fn original_ocean_prefabs_are_reused_across_placements() {
    // Build 763928's map/object_layout.lua, seed 317 reset before compiling each definition.
    // The same prefab list was then passed twice to ReserveAndPlaceLayout at (7, 11).
    let swaps = PrefabSwaps {
        grass: "regular grass",
        twigs: "regular twigs",
        berries: "regular berries",
    };
    let mut hash = Sha256::new();
    for name in [
        "BrinePool1",
        "BrinePool2",
        "BrinePool3",
        "Waterlogged1",
        "HermitcrabIsland",
        "MonkeyIsland",
        "MonkeyIslandSmall",
        "OceanWhirlBigPortal",
        "BullkelpFarmSmall",
        "BullkelpFarmMedium",
        "CrabKing",
        "AbandonedBoat1",
        "AbandonedBoat2",
        "OceanMonument",
    ] {
        let mut rng = WorldRng::seeded(317);
        let draft = prepare_authored_layout(name, &swaps, &mut rng).unwrap();
        hash.update(name);
        hash.update([0]);
        hash.update(draft.side().to_le_bytes());
        hash.update([
            draft.spec.start_mask,
            draft.spec.fill_mask,
            draft.spec.layout_position,
        ]);
        for entity in &draft.entities {
            record(&mut hash, entity, entity.offset);
        }
        hash.update(rng.clone().next_word().to_le_bytes());
        for _ in 0..2 {
            let placed = draft.positioned(&mut rng).unwrap();
            let size = placed.side as i32;
            for (index, &tile) in placed
                .tiles
                .iter()
                .enumerate()
                .filter(|(_, tile)| **tile != 0)
            {
                hash.update((8 + index as i32 / size).to_le_bytes());
                hash.update((12 + index as i32 % size).to_le_bytes());
                hash.update(tile.to_le_bytes());
            }
            for entity in &placed.entities {
                record(&mut hash, entity, placed.tile_position([7, 11], entity));
            }
            hash.update(rng.clone().next_word().to_le_bytes());
        }
    }
    assert_eq!(
        hex(&hash.finalize()),
        "4b324b6ccf0ce80fece5c121bd1e8fcca503cff253a3579e5fe1cd26dad6411b"
    );
}
