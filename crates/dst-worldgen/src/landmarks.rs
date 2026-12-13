//! Logical landmarks span lifecycle variants. The saved prefab groups stay intact.
use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, Result, bail, ensure};

use crate::{Layer, Link, MapEntity, MapLayer, MapView, Point};

// The first name is the canonical one for layer selection and marker symbols.
pub(crate) fn variants(name: &str) -> Option<&'static [&'static str]> {
    const GROUPS: &[&[&str]] = &[
        &[
            "multiplayer_portal",
            "multiplayer_portal_moonrock",
            "multiplayer_portal_moonrock_constr",
        ],
        &["cave_entrance", "cave_entrance_open"],
        &["beequeenhive", "beequeenhivegrown"],
        &["minotaur_spawner", "minotaur_ruinsrespawner_inst"],
        &[
            "hermithouse",
            "hermithouse2",
            "hermithouse_construction1",
            "hermithouse_construction2",
            "hermithouse_construction3",
        ],
        &[
            "tentacle_pillar",
            "tentacle_pillar_hole",
            "tentacle_pillar_atrium",
        ],
        &["ancient_altar", "ancient_altar_spawner"],
        &["ancient_altar_broken", "ancient_altar_broken_spawner"],
    ];
    GROUPS.iter().copied().find(|group| group.contains(&name))
}

pub(crate) fn site(name: &str) -> &str {
    variants(name).map_or(name, |group| group[0])
}

#[derive(Default)]
pub(crate) struct MarkedSites<'a>(BTreeSet<(&'a str, [u64; 2])>);

impl<'a> MarkedSites<'a> {
    pub(crate) fn insert(&mut self, class: MapLayer, site: &'a str, entity: &MapEntity) -> bool {
        use MapLayer::*;
        !matches!(class, Portals | Wormholes | Bosses | Landmarks)
            || self.0.insert((site, entity.coordinate_key()))
    }
}

pub fn distance([x, z]: Point, [a, b]: Point) -> f64 {
    (x - a).hypot(z - b)
}

impl From<&MapEntity> for Point {
    fn from(entity: &MapEntity) -> Self {
        entity.position()
    }
}

fn check_radius(radius: f64) -> Result<()> {
    ensure!(
        radius.is_finite() && radius >= 0.,
        "expected a finite, nonnegative radius"
    );
    Ok(())
}

impl MapView {
    /// An empty group is available. A missing or unselected group cannot be queried.
    pub fn entities(&self, prefab: &str) -> Result<&[MapEntity]> {
        match self.entities.get(prefab) {
            Some(Layer::Present(items)) => Ok(items),
            _ => bail!("prefab {prefab:?} is unavailable in this map view"),
        }
    }

    pub fn count(&self, prefab: &str) -> Result<usize> {
        Ok(self.entities(prefab)?.len())
    }

    fn distances(
        &self,
        a: &str,
        b: &str,
    ) -> Result<impl Iterator<Item = (f64, &MapEntity, &MapEntity)>> {
        let same = a == b;
        let (a, b) = (self.entities(a)?, self.entities(b)?);
        Ok(a.iter().enumerate().flat_map(move |(i, x)| {
            let peers = if same { &b[i + 1..] } else { b };
            peers.iter().map(move |y| (x.distance_to(y), x, y))
        }))
    }

    /// The closest distinct instances of two exact prefabs, in argument order.
    pub fn nearest(&self, a: &str, b: &str) -> Result<Option<(&MapEntity, &MapEntity)>> {
        Ok(self
            .distances(a, b)?
            .min_by(|x, y| x.0.total_cmp(&y.0))
            .map(|(_, x, y)| (x, y)))
    }

    /// Does any pair of distinct instances lie within this world-space radius?
    pub fn near(&self, a: &str, b: &str, radius: f64) -> Result<bool> {
        check_radius(radius)?;
        Ok(self
            .distances(a, b)?
            .any(|(distance, _, _)| distance <= radius))
    }

    /// Include the center itself if it belongs to the group.
    pub fn count_within(
        &self,
        center: impl Into<Point>,
        prefab: &str,
        radius: f64,
    ) -> Result<usize> {
        check_radius(radius)?;
        let center = center.into();
        ensure!(
            center.into_iter().all(f64::is_finite),
            "expected finite center coordinates"
        );
        Ok(self
            .entities(prefab)?
            .iter()
            .filter(|p| distance(center, p.position()) <= radius)
            .count())
    }

    /// Both directions of each reciprocal passage in the selected prefab group.
    pub fn links(&self, prefab: &str) -> Result<Vec<(&MapEntity, &MapEntity)>> {
        Ok(MapEntity::reciprocal_links(self.entities(prefab)?.iter()).collect())
    }

    fn site_groups<'a>(&self, name: &'a str) -> Result<(&'a str, Vec<&[MapEntity]>)> {
        let single = [name];
        let names = variants(name).unwrap_or(&single);
        let groups = names
            .iter()
            .map(|n| self.entities(n))
            .collect::<Result<_>>()?;
        Ok((names[0], groups))
    }

    /// World positions across all lifecycle variants. Ordinary prefabs keep every instance.
    pub fn sites(&self, name: &str) -> Result<Vec<Point>> {
        if name == "hermit_island" {
            return Ok(vec![
                self.hermit_island
                    .context("hermit_island is unavailable in this map view")?,
            ]);
        }
        let (name, groups) = self.site_groups(name)?;
        let class = MapLayer::category(name);
        let mut marked = MarkedSites::default();
        Ok(groups
            .into_iter()
            .flatten()
            .filter(|entity| marked.insert(class, name, entity))
            .map(MapEntity::position)
            .collect())
    }

    /// Each reciprocal passage once, including endpoints in different lifecycle states.
    pub fn passages(&self, name: &str) -> Result<Vec<Link>> {
        Ok(passage_pairs([self.site_groups(name)?])
            .into_iter()
            .map(|(_, a, b)| [a.position(), b.position()])
            .collect())
    }
}

impl MapEntity {
    /// Both directions in input order, restricted to the supplied group.
    fn reciprocal_links<'a>(
        entities: impl Iterator<Item = &'a Self> + Clone,
    ) -> impl Iterator<Item = (&'a Self, &'a Self)> {
        let by_id: BTreeMap<_, _> = entities.clone().filter_map(|e| Some((e.id?, e))).collect();
        entities.filter_map(move |entry| {
            let exit = *by_id.get(&entry.target?)?;
            entry.paired_with(exit).then_some((entry, exit))
        })
    }
}

pub(crate) fn passage_pairs<'a>(
    groups: impl IntoIterator<Item = (&'a str, Vec<&'a [MapEntity]>)>,
) -> Vec<(&'a str, &'a MapEntity, &'a MapEntity)> {
    // Startup reassigns IDs. Orient and number pairs by world position.
    let order =
        |a: &MapEntity, b: &MapEntity| a.x.total_cmp(&b.x).then_with(|| a.z.total_cmp(&b.z));
    let mut pairs = Vec::new();
    for (name, groups) in groups {
        for (a, b) in MapEntity::reciprocal_links(groups.into_iter().flatten()) {
            if order(a, b).then_with(|| a.id.cmp(&b.id)).is_lt() {
                pairs.push((name, a, b));
            }
        }
    }
    pairs.sort_by(|(n, a, b), (m, c, d)| order(a, c).then_with(|| order(b, d)).then(n.cmp(m)));
    pairs.dedup_by(|(n, a, b), (m, c, d)| {
        n == m && a.position() == c.position() && b.position() == d.position()
    });
    pairs
}

#[test]
fn logical_sites_keep_raw_instances_and_pair_across_states() -> anyhow::Result<()> {
    use crate::{ImageFormat, RenderOptions};
    let group = |rows: &[(f64, u64, u64)]| {
        Layer::Present(
            rows.iter()
                .map(|&(x, id, target)| MapEntity {
                    x,
                    z: 0.,
                    id: Some(id),
                    target: Some(target),
                })
                .collect(),
        )
    };
    let pillar = "tentacle_pillar";
    let hole = "tentacle_pillar_hole";
    let mut map = MapView {
        width: 8,
        height: 2,
        tiles: vec![2; 16],
        hermit_island: Some([1., 2.]),
        entities: [
            ("tentacle_pillar_atrium".into(), group(&[])),
            (pillar.into(), group(&[(8., 1, 2)])),
            (hole.into(), group(&[(-4., 2, 1), (8., 3, 4), (-12., 5, 1)])),
            ("wormhole".into(), group(&[(12., 4, 3)])),
            ("grass".into(), group(&[(2., 6, 0), (2., 7, 0)])),
        ]
        .into(),
        ..Default::default()
    };
    assert_eq!(map.sites("hermit_island")?, [[1., 2.]]);
    assert_eq!(map.count(hole)?, 3);
    assert!(map.links(pillar)?.is_empty());
    assert_eq!(map.sites(hole)?, [[8., 0.], [-4., 0.], [-12., 0.]]);
    assert_eq!(map.passages(pillar)?, [[[-4., 0.], [8., 0.]]]);
    let options = RenderOptions {
        layers: Some([super::MapLayer::Connections].into()),
        ..Default::default()
    };
    let svg = String::from_utf8(map.render(ImageFormat::Svg, &options)?)?;
    assert_eq!(svg.matches("<polyline").count(), 1);
    assert_eq!(map.sites("grass")?.len(), 2);
    assert_eq!(map.nearest(hole, pillar)?.unwrap().0.id, Some(3));
    assert!(map.nearest(pillar, pillar)?.is_none());
    let (a, b) = map.nearest("grass", "grass")?.unwrap();
    assert_ne!(a.id, b.id);
    assert!(map.near("grass", "grass", 0.)?);
    map.entities.insert(hole.into(), Layer::Missing);
    assert!(map.sites(pillar).is_err());
    assert!(map.passages(pillar).is_err());
    Ok(())
}
