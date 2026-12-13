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

/// One train at a meet: its line, its platform and the platforms it may
/// use instead when that one is taken.
#[derive(Debug, Clone, Copy)]
pub(super) struct MeetTrain<'a> {
    pub line: uuid::Uuid,
    pub platform: usize,
    pub alternatives: &'a [usize],
}

impl MeetTrain<'_> {
    /// Its platform, then its alternatives.
    fn candidates(&self) -> impl Iterator<Item = usize> + '_ {
        std::iter::once(self.platform).chain(self.alternatives.iter().copied())
    }
}

/// Why `train1` and `train2` cannot meet at the node with display index
/// `station_idx`, or `None` when they can. They can when each has a
/// platform among its own and its alternatives that differs from the
/// other's and, when the context checks platform lengths, is long enough.
/// `edges` are the edges either train arrives over or departs onto at that
/// node. A junction is a passing place without platforms when one of those
/// edges has two or more tracks: a train can wait there clear of the other.
pub(super) fn problem(
    ctx: &ConflictContext,
    station_idx: usize,
    train1: MeetTrain,
    train2: MeetTrain,
    edges: impl IntoIterator<Item = usize>,
) -> Option<MeetProblem> {
    if is_passing_junction(ctx, station_idx, edges) {
        return None;
    }
    let Some(station) = ctx
        .index
        .station(station_idx)
        .filter(|station| station.can_host_meet())
    else {
        return Some(MeetProblem::NoPassingPlace);
    };
    let too_long = |line: uuid::Uuid, platform: usize| {
        let train = ctx.serializable_ctx.train_lengths_m.get(&line);
        let platform_length = station.platform_length_m(platform);
        ctx.serializable_ctx.check_platform_length
            && matches!((train, platform_length), (Some(train), Some(platform)) if *train > platform)
    };
    let mut first_too_short = None;
    for platform1 in train1.candidates() {
        for platform2 in train2.candidates().filter(|&platform2| platform2 != platform1) {
            let short = [(train1.line, platform1), (train2.line, platform2)]
                .into_iter()
                .find(|&(line, platform)| too_long(line, platform));
            match short {
                None => return None,
                Some((_, platform)) => {
                    first_too_short.get_or_insert(MeetProblem::PlatformTooShort(platform));
                }
            }
        }
    }
    Some(first_too_short.unwrap_or(MeetProblem::SharedPlatform(train1.platform)))
}

/// Whether the node with display index `station_idx` is a junction next to
/// an edge with two or more tracks and one of `edges` is such an edge.
fn is_passing_junction(
    ctx: &ConflictContext,
    station_idx: usize,
    edges: impl IntoIterator<Item = usize>,
) -> bool {
    ctx.index.is_passing_junction(station_idx)
        && edges
            .into_iter()
            .any(|edge| ctx.index.track_count(edge) >= MIN_PASSING_TRACKS)
}
