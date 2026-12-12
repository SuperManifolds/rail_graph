//! Whether two trains can pass each other at a station on single track.

use super::ConflictContext;

/// Why two trains cannot meet at a station.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum MeetProblem {
    /// The node is no passing loop, no station with two or more platforms
    /// and no junction next to an edge with two or more tracks.
    NoPassingPlace,
    /// Both trains stand at this platform.
    SharedPlatform(usize),
    /// A train is longer than this platform.
    PlatformTooShort(usize),
}

impl MeetProblem {
    /// The platform the problem is at, if it is at one.
    pub fn platform(self) -> Option<usize> {
        match self {
            Self::NoPassingPlace => None,
            Self::SharedPlatform(platform) | Self::PlatformTooShort(platform) => Some(platform),
        }
    }
}

/// Why trains of `line1` at `platform1` and `line2` at `platform2` cannot
/// meet at the node with display index `station_idx`, or `None` when they
/// can. A junction next to an edge with two or more tracks is a passing
/// place without platforms.
pub(super) fn problem(
    ctx: &ConflictContext,
    station_idx: usize,
    (line1, platform1): (uuid::Uuid, usize),
    (line2, platform2): (uuid::Uuid, usize),
) -> Option<MeetProblem> {
    let passing_junctions = &ctx.serializable_ctx.passing_junctions;
    if !passing_junctions.is_empty() && passing_junctions.contains(&station_idx) {
        return None;
    }
    let Some(station) = ctx
        .serializable_ctx
        .stations
        .get(&station_idx)
        .filter(|station| station.can_host_meet())
    else {
        return Some(MeetProblem::NoPassingPlace);
    };
    if platform1 == platform2 {
        return Some(MeetProblem::SharedPlatform(platform1));
    }
    let too_long = |line: uuid::Uuid, platform: usize| {
        let train = ctx.serializable_ctx.train_lengths_m.get(&line);
        let platform_length = station.platform_length_m(platform);
        matches!((train, platform_length), (Some(train), Some(platform)) if *train > platform)
    };
    [(line1, platform1), (line2, platform2)]
        .into_iter()
        .find(|&(line, platform)| too_long(line, platform))
        .map(|(_, platform)| MeetProblem::PlatformTooShort(platform))
}
