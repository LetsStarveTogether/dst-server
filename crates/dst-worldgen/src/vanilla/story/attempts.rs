use std::fmt;

use anyhow::{Context, Result};

use crate::vanilla::{
    LayoutSelection, StartingVariety, TaskSelection, TaskSet, WorldRng, layouts::assign_layouts,
    select_tasks,
};

/// Tasks and Level precede the first graph. GroundLayouts follows validation of the
/// successful attempt. Progress runs between expensive phases. An error stops the seed.
#[derive(Clone, Copy, Debug)]
pub enum GenerationCheckpoint<'a> {
    Tasks(&'a TaskSelection),
    Level(&'a LayoutSelection),
    /// Check `site` for placement. Entities have moved into the final world.
    GroundLayouts(&'a [super::GroundLayout]),
    Progress,
}

/// All native attempts for a seed were rejected. The final rejection remains the error's cause.
#[derive(Debug)]
pub struct GenerationExhausted {
    pub seed: u32,
    pub attempts: u8,
}

impl fmt::Display for GenerationExhausted {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "world generation rejected all five attempts for seed {}",
            self.seed
        )
    }
}

impl std::error::Error for GenerationExhausted {}

/// A vanilla check explicitly rejected this attempt and returned `nil` to GenerateNew.
#[derive(Debug)]
pub(in crate::vanilla) struct AttemptRejected(pub(in crate::vanilla) String);

impl fmt::Display for AttemptRejected {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for AttemptRejected {}

#[derive(Debug)]
struct CheckpointError(anyhow::Error);

impl fmt::Display for CheckpointError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.0, f)
    }
}

pub(super) fn check_attempt(
    visit: &dyn Fn(GenerationCheckpoint<'_>) -> Result<()>,
    point: GenerationCheckpoint<'_>,
) -> Result<()> {
    // A caller can return an earlier native rejection. Keep its provenance through this attempt.
    visit(point).map_err(|error| anyhow::Error::msg(CheckpointError(error)))
}

pub(in crate::vanilla) fn run_attempts<T>(
    seed: u32,
    task_set: TaskSet,
    starting_variety: StartingVariety,
    visit: &impl Fn(GenerationCheckpoint<'_>) -> Result<()>,
    mut run: impl FnMut(&LayoutSelection, u8, &mut WorldRng) -> Result<T>,
) -> Result<(u8, T)> {
    let mut rng = WorldRng::for_world(seed);
    // GenerateNew chooses the level's tasks and set pieces once; the retry loop replaces the map.
    let tasks = select_tasks(seed, task_set, starting_variety, &mut rng)?;
    visit(GenerationCheckpoint::Tasks(&tasks))?;
    let level = assign_layouts(tasks, task_set, &mut rng)?;
    visit(GenerationCheckpoint::Level(&level))?;
    let mut attempt = 1;
    loop {
        visit(GenerationCheckpoint::Progress)?;
        let result = run(&level, attempt, &mut rng);
        match result {
            Err(error) if error.is::<AttemptRejected>() => {
                if attempt == 5 {
                    return Err(error).context(GenerationExhausted {
                        seed,
                        attempts: attempt,
                    });
                }
                attempt += 1;
            }
            Err(error) => {
                return Err(error
                    .downcast::<CheckpointError>()
                    .map_or_else(|e| e, |e| e.0));
            }
            Ok(value) => return Ok((attempt, value)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vanilla::{
        story::{ground, story_from_level, terrain},
        tests::SMALL_SURFACE,
    };

    #[test]
    fn declining_the_selected_level_stops_before_the_first_native_attempt() {
        let result: Result<(u8, ())> = run_attempts(
            12346,
            TaskSet::Cave,
            StartingVariety::Default,
            &|point| {
                if matches!(point, GenerationCheckpoint::Tasks(_)) {
                    return Ok(());
                }
                let GenerationCheckpoint::Level(level) = point else {
                    panic!("attempt began")
                };
                assert_eq!(level.seed, 12346);
                assert!(!level.tasks.is_empty());
                Err(std::io::Error::other("skip this layout").into())
            },
            |_, _, _| panic!("rejected seed started a story"),
        );
        assert!(result.unwrap_err().is::<std::io::Error>());
    }

    #[test]
    fn stopping_after_a_rejected_attempt_never_starts_the_next_attempt() {
        let attempts = std::cell::Cell::new(0);
        let result: Result<(u8, ())> = run_attempts(
            12346,
            TaskSet::Forest,
            StartingVariety::Default,
            &|_| {
                anyhow::ensure!(attempts.get() == 0, "stop");
                Ok(())
            },
            |_, _, _| {
                attempts.set(attempts.get() + 1);
                Err(AttemptRejected("native retry".into()).into())
            },
        );
        assert_eq!(result.unwrap_err().to_string(), "stop");
        assert_eq!(attempts.get(), 1);
    }

    #[test]
    fn callback_can_return_an_earlier_native_rejection_without_retrying() {
        let calls = std::cell::Cell::new(0);
        let result = super::super::surface_world_checked(
            35,
            "0000000000000000",
            &Default::default(),
            |point| {
                if matches!(point, GenerationCheckpoint::GroundLayouts(_)) {
                    calls.set(calls.get() + 1);
                    return Err(AttemptRejected("earlier world".into())).context("earlier seed");
                }
                Ok(())
            },
        );
        let error = result.err().expect("the checkpoint stopped this seed");
        assert_eq!(calls.get(), 1);
        assert_eq!(error.to_string(), "earlier seed");
        assert!(error.is::<AttemptRejected>());
    }

    #[test]
    fn timing_out_during_cave_layout_stops_the_attempt() {
        let calls = std::cell::Cell::new(0);
        let result = super::super::cave_world_checked(
            10_541,
            "0000000000000000",
            &Default::default(),
            |point| {
                if matches!(point, GenerationCheckpoint::Progress) {
                    calls.set(calls.get() + 1);
                    // This seed finishes in one attempt with only six phase checks.
                    if calls.get() == 10 {
                        return Err(std::io::Error::from(std::io::ErrorKind::TimedOut).into());
                    }
                }
                Ok(())
            },
        );
        let error = result.err().expect("the layout stopped this seed");
        assert_eq!(calls.get(), 10);
        assert_eq!(
            error.downcast::<std::io::Error>().unwrap().kind(),
            std::io::ErrorKind::TimedOut
        );
    }

    #[test]
    fn resumes_after_the_native_minimum_room_area_failure() -> Result<()> {
        // Build 763928 rejects Magic meadow:COVE_0:Blank on the first attempt.
        let levels_seen = std::cell::Cell::new(0);
        let (attempts, (side, position)) = run_attempts(
            678_731_173,
            TaskSet::Forest,
            StartingVariety::Default,
            &|point| {
                if matches!(point, GenerationCheckpoint::Level(_)) {
                    levels_seen.set(levels_seen.get() + 1);
                }
                Ok(())
            },
            |level, _, rng| {
                let story = story_from_level(level, &SMALL_SURFACE, rng)?;
                terrain::with_story(&story, rng, &|| Ok(()), |connected, _, terrain, rng| {
                    let mut map = terrain.bake(story.seed, rng);
                    ground::place(connected, terrain, &mut map, rng, 1, false)?;
                    let site = connected
                        .mainland_sites
                        .iter()
                        .find(|s| s.id == "Make a pick:0:Forest")
                        .unwrap();
                    Ok((map.side, [site.x as f32, site.y as f32]))
                })
            },
        )?;
        assert_eq!(levels_seen.get(), 1);
        assert_eq!(attempts, 2);
        assert_eq!(side, 337);
        assert_eq!(position, [11.314_864, 45.040_15]);
        Ok(())
    }
}
