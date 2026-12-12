//! Whether two trains can pass each other at a station on single track.

use super::ConflictContext;

/// Tracks an edge needs for a train to wait on it clear of another.
const MIN_PASSING_TRACKS: usize = 2;

/// Why two trains cannot meet at a station.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum MeetProblem {
    /// The node is no passing loop, no station with two or more platforms
    /// and no junction where a meeting train uses an edge with two or more
    /// tracks.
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
/// can. `edges` are the edges either train arrives over or departs onto at
/// that node. A junction is a passing place without platforms when one of
/// those edges has two or more tracks: a train can wait there clear of the
/// other.
pub(super) fn problem(
    ctx: &ConflictContext,
    station_idx: usize,
    (line1, platform1): (uuid::Uuid, usize),
    (line2, platform2): (uuid::Uuid, usize),
    edges: impl IntoIterator<Item = usize>,
) -> Option<MeetProblem> {
    if is_passing_junction(ctx, station_idx, edges) {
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

/// Whether the node with display index `station_idx` is a junction next to
/// an edge with two or more tracks and one of `edges` is such an edge.
fn is_passing_junction(
    ctx: &ConflictContext,
    station_idx: usize,
    edges: impl IntoIterator<Item = usize>,
) -> bool {
    let serializable = &ctx.serializable_ctx;
    serializable.passing_junctions.contains(&station_idx)
        && edges.into_iter().any(|edge| {
            serializable
                .edge_info
                .get(&edge)
                .is_some_and(|&(_, tracks)| tracks >= MIN_PASSING_TRACKS)
        })
}
