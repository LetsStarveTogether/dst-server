use super::*;
use crate::Road;

fn islands() -> MapView {
    MapView {
        width: 5,
        height: 3,
        tiles: [2, 2, 201, 2, 2].repeat(3),
        tile_names: [(2, "ROAD".into()), (201, "OCEAN_COASTAL".into())].into(),
        roads: Layer::Present(
            [(
                1,
                Road {
                    weight: 1.,
                    points: vec![[-10., -6.], [0., -3.]],
                },
            )]
            .into(),
        ),
        ..Default::default()
    }
}

#[test]
fn measurement_and_connectivity_use_tile_centres() -> Result<()> {
    let map = islands();
    let grid = map.grid_shape()?;
    let start = grid.tile_to_world([0, 0])?;
    assert_eq!(start, [-10., -6.]);
    assert_eq!(grid.world_to_tile([-8., -4.])?, [1, 1]);
    assert!(grid.world_to_tile([8., 0.]).is_err());
    assert!(map.tile_at([f64::NAN, 0.]).is_err());

    let land = map.land()?;
    assert_eq!(land, map.terrain(&["ROAD"])?);
    assert_eq!(
        map.road_region()?.tiles().collect::<Vec<_>>(),
        [[0, 0], [1, 0], [2, 0], [2, 1], [3, 1]]
    );
    assert_eq!(land.components().len(), 2);
    assert_eq!(land.component(start)?.area(), 6);
    assert_eq!(land.component([-2., 0.])?.area(), 0);
    assert_eq!(
        land.largest_square(),
        Some(Square {
            tile: [0, 0],
            side: 2
        })
    );
    let all = land.union(&map.ocean()?)?;
    assert_eq!(all.difference(&all.boundary())?.area(), 3);
    let one = MapView {
        width: 1,
        height: 1,
        tiles: vec![2],
        ..Default::default()
    }
    .land()?;
    assert_eq!(one.components()[0].area, 1);
    assert!(land.union(&one).is_err());
    Ok(())
}

#[test]
fn a_road_ending_at_a_tile_corner_covers_both_endpoints_in_either_direction() -> Result<()> {
    let mut map = islands();
    for (start, end, expected) in [
        ([-2., -6.], [-4., -4.], vec![[2, 0], [2, 1]]),
        ([-8.1, 1.1], [-8., -4.], vec![[0, 1], [1, 1], [0, 2]]),
    ] {
        for points in [vec![start, end], vec![end, start]] {
            map.roads = Layer::Present([(0, Road { weight: 1., points })].into());
            assert_eq!(map.road_region()?.tiles().collect::<Vec<_>>(), expected);
        }
    }
    Ok(())
}

#[test]
fn walking_uses_only_open_tiles_and_supplied_crossings() -> Result<()> {
    let map = islands();
    let land = map.land()?;
    let start = [-10., -6.];
    let end = [6., 2.];
    let targets = map.points(&[end])?;
    assert_eq!(targets.distances().at(start)?, Some(16f64.hypot(8.)));
    assert_eq!(targets.walking(&land, &[])?.at(start)?, None);
    let linked = targets.walking(&land, &[[[2., -6.], [-6., -6.]]])?;
    assert_eq!(linked.at(start)?, Some(16.));
    assert!(linked.within(16., 16.)?.contains(start)?);
    assert_eq!(linked.within(0., f64::INFINITY)?, land);
    assert_eq!(map.ocean()?.walking(&land, &[])?.at(start)?, None);
    assert_eq!(map.points(&[])?.distances().at(end)?, None);
    Ok(())
}

#[test]
fn all_limits_and_the_total_share_one_candidate() -> Result<()> {
    let map = islands();
    let left = map.points(&[[-10., -2.]])?.distances();
    let right = map.points(&[[6., -2.]])?.distances();
    let goals = [(&left, 1.), (&right, 2.)];
    let overlap = left.within(0., 8.)?.intersection(&right.within(0., 8.)?)?;
    assert_eq!(overlap.area(), 1);
    assert!(overlap.intersection(&map.land()?)?.best(&goals)?.is_none());
    let feasible = left.within(0., 12.)?.intersection(&map.land()?)?;
    assert_eq!(
        feasible.best(&goals)?,
        Some(LocationScore {
            point: [2., -2.],
            distances: vec![12., 4.],
            total: 20.,
        })
    );
    assert!(feasible.best(&[(&left, f64::NAN)]).is_err());
    Ok(())
}
