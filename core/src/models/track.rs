use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum TrackDirection {
    Bidirectional,
    Forward,    // From source to target only
    Backward,   // From target to source only
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Track {
    pub direction: TrackDirection,
}

/// A track section. Deserialization reads both the current layout and the
/// one older files used (see [`TrackSegmentVisitor`]).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TrackSegment {
    pub tracks: Vec<Track>,
    pub distance: Option<f64>,
    /// Default platform index when arriving at the source station (traveling backward on edge)
    pub default_platform_source: Option<usize>,
    /// Default platform index when arriving at the target station (traveling forward on edge)
    pub default_platform_target: Option<usize>,
    /// Block boundaries (path signals) inside the edge.
    pub blocks: Vec<BlockBoundary>,
    /// Compass bearing, in degrees clockwise from north, of the track where
    /// it leaves the source node towards the target, when an import knows
    /// the track geometry.
    pub source_bearing_deg: Option<f64>,
    /// Compass bearing of the track where it leaves the target node towards
    /// the source.
    pub target_bearing_deg: Option<f64>,
}

/// The fields of a [`TrackSegment`] written as a map, by name.
#[derive(Deserialize)]
struct NamedTrackSegment {
    tracks: Vec<Track>,
    #[serde(default)]
    distance: Option<f64>,
    #[serde(default)]
    default_platform_source: Option<usize>,
    #[serde(default)]
    default_platform_target: Option<usize>,
    #[serde(default)]
    blocks: Vec<BlockBoundary>,
    #[serde(default)]
    source_bearing_deg: Option<f64>,
    #[serde(default)]
    target_bearing_deg: Option<f64>,
}

impl From<NamedTrackSegment> for TrackSegment {
    fn from(named: NamedTrackSegment) -> Self {
        Self {
            tracks: named.tracks,
            distance: named.distance,
            default_platform_source: named.default_platform_source,
            default_platform_target: named.default_platform_target,
            blocks: named.blocks,
            source_bearing_deg: named.source_bearing_deg,
            target_bearing_deg: named.target_bearing_deg,
        }
    }
}

/// One of the optional number fields of a positional [`TrackSegment`].
enum Slot {
    Empty,
    Integer(usize),
    Float(f64),
}

impl<'de> Deserialize<'de> for Slot {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(SlotVisitor)
    }
}

struct SlotVisitor;

impl<'de> serde::de::Visitor<'de> for SlotVisitor {
    type Value = Slot;

    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("nil, an unsigned integer or a float")
    }

    fn visit_unit<E: serde::de::Error>(self) -> Result<Slot, E> {
        Ok(Slot::Empty)
    }

    fn visit_none<E: serde::de::Error>(self) -> Result<Slot, E> {
        Ok(Slot::Empty)
    }

    fn visit_some<D: serde::Deserializer<'de>>(self, deserializer: D) -> Result<Slot, D::Error> {
        deserializer.deserialize_any(self)
    }

    fn visit_u64<E: serde::de::Error>(self, value: u64) -> Result<Slot, E> {
        usize::try_from(value).map(Slot::Integer).map_err(E::custom)
    }

    fn visit_i64<E: serde::de::Error>(self, value: i64) -> Result<Slot, E> {
        usize::try_from(value).map(Slot::Integer).map_err(E::custom)
    }

    fn visit_f64<E: serde::de::Error>(self, value: f64) -> Result<Slot, E> {
        Ok(Slot::Float(value))
    }
}

impl Slot {
    fn distance<E: serde::de::Error>(self) -> Result<Option<f64>, E> {
        match self {
            Self::Empty => Ok(None),
            Self::Float(km) => Ok(Some(km)),
            Self::Integer(_) => Err(E::custom("a track distance is a float")),
        }
    }

    fn platform<E: serde::de::Error>(self) -> Result<Option<usize>, E> {
        match self {
            Self::Empty => Ok(None),
            Self::Integer(platform) => Ok(Some(platform)),
            Self::Float(_) => Err(E::custom("a default platform is an integer")),
        }
    }
}

/// Reads a [`TrackSegment`] from a map of named fields, or from the
/// positional array project files hold: `[tracks, distance,
/// default_platform_source, default_platform_target, blocks,
/// source_bearing_deg, target_bearing_deg]`.
///
/// Files written before every field was always written left out the
/// optional fields that were unset, so later values moved forward: the
/// array is `[tracks]`, then the distance when set, then whichever default
/// platforms were set. A distance is always written as a float and a
/// platform as an integer, so an integer second element is a platform and
/// the distance was unset. When only one platform follows, nothing tells
/// whether it was the source or the target platform; it is read as the
/// source platform, as the positional reading also gives.
struct TrackSegmentVisitor;

impl<'de> serde::de::Visitor<'de> for TrackSegmentVisitor {
    type Value = TrackSegment;

    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("a track segment")
    }

    fn visit_map<A: serde::de::MapAccess<'de>>(self, map: A) -> Result<TrackSegment, A::Error> {
        let named =
            NamedTrackSegment::deserialize(serde::de::value::MapAccessDeserializer::new(map))?;
        Ok(named.into())
    }

    fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Result<TrackSegment, A::Error> {
        use serde::de::Error;

        let tracks: Vec<Track> = seq
            .next_element()?
            .ok_or_else(|| A::Error::invalid_length(0, &self))?;
        let mut slots = Vec::with_capacity(3);
        while slots.len() < 3 {
            match seq.next_element::<Slot>()? {
                Some(slot) => slots.push(slot),
                None => break,
            }
        }
        let blocks: Vec<BlockBoundary> = seq.next_element()?.unwrap_or_default();
        let source_bearing_deg = seq.next_element::<Option<f64>>()?.flatten();
        let target_bearing_deg = seq.next_element::<Option<f64>>()?.flatten();
        let mut slots = slots.into_iter();
        let distance = match slots.next() {
            Some(Slot::Integer(platform)) => {
                return Ok(TrackSegment {
                    tracks,
                    distance: None,
                    default_platform_source: Some(platform),
                    default_platform_target: slots
                        .next()
                        .map(Slot::platform)
                        .transpose()?
                        .flatten(),
                    blocks,
                    source_bearing_deg,
                    target_bearing_deg,
                });
            }
            Some(slot) => slot.distance()?,
            None => None,
        };
        Ok(TrackSegment {
            tracks,
            distance,
            default_platform_source: slots.next().map(Slot::platform).transpose()?.flatten(),
            default_platform_target: slots.next().map(Slot::platform).transpose()?.flatten(),
            blocks,
            source_bearing_deg,
            target_bearing_deg,
        })
    }
}

impl<'de> Deserialize<'de> for TrackSegment {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        const FIELDS: &[&str] = &[
            "tracks",
            "distance",
            "default_platform_source",
            "default_platform_target",
            "blocks",
            "source_bearing_deg",
            "target_bearing_deg",
        ];
        deserializer.deserialize_struct("TrackSegment", FIELDS, TrackSegmentVisitor)
    }
}

/// Which travel direction a block signal governs, relative to the edge.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum BlockDirection {
    /// From the edge's source to its target.
    Forward,
    /// From the edge's target to its source.
    Backward,
    Both,
}

/// A block boundary on one track of an edge.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BlockBoundary {
    /// Distance from the edge's source node, in km.
    pub at_km: f64,
    /// Index into the edge's tracks.
    pub track: usize,
    pub direction: BlockDirection,
    #[serde(default)]
    pub signal_id: Option<String>,
}

impl TrackSegment {
    #[must_use]
    pub fn new_single_track() -> Self {
        Self {
            tracks: vec![Track { direction: TrackDirection::Bidirectional }],
            distance: None,
            default_platform_source: None,
            default_platform_target: None,
            blocks: Vec::new(),
            source_bearing_deg: None,
            target_bearing_deg: None,
        }
    }

    #[must_use]
    pub fn new_double_track() -> Self {
        Self {
            tracks: vec![
                Track { direction: TrackDirection::Forward },
                Track { direction: TrackDirection::Backward },
            ],
            distance: None,
            default_platform_source: None,
            default_platform_target: None,
            blocks: Vec::new(),
            source_bearing_deg: None,
            target_bearing_deg: None,
        }
    }

    /// Get the default platform for arriving at the source station (traveling backward)
    #[must_use]
    pub fn get_default_platform_at_source(&self) -> Option<usize> {
        self.default_platform_source
    }

    /// Get the default platform for arriving at the target station (traveling forward)
    #[must_use]
    pub fn get_default_platform_at_target(&self) -> Option<usize> {
        self.default_platform_target
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_track_direction_equality() {
        assert_eq!(TrackDirection::Bidirectional, TrackDirection::Bidirectional);
        assert_eq!(TrackDirection::Forward, TrackDirection::Forward);
        assert_eq!(TrackDirection::Backward, TrackDirection::Backward);
        assert_ne!(TrackDirection::Forward, TrackDirection::Backward);
    }

    #[test]
    fn test_track_creation() {
        let track = Track { direction: TrackDirection::Bidirectional };
        assert_eq!(track.direction, TrackDirection::Bidirectional);
    }

    #[test]
    fn test_new_single_track() {
        let segment = TrackSegment::new_single_track();
        assert_eq!(segment.tracks.len(), 1);
        assert_eq!(segment.tracks[0].direction, TrackDirection::Bidirectional);
        assert_eq!(segment.distance, None);
    }

    #[test]
    fn test_new_double_track() {
        let segment = TrackSegment::new_double_track();
        assert_eq!(segment.tracks.len(), 2);
        assert_eq!(segment.tracks[0].direction, TrackDirection::Forward);
        assert_eq!(segment.tracks[1].direction, TrackDirection::Backward);
        assert_eq!(segment.distance, None);
    }

    /// `TrackSegment` as older files wrote it: unset optional fields were
    /// left out of the array.
    #[derive(Serialize)]
    struct OldTrackSegment {
        tracks: Vec<Track>,
        #[serde(skip_serializing_if = "Option::is_none")]
        distance: Option<f64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        default_platform_source: Option<usize>,
        #[serde(skip_serializing_if = "Option::is_none")]
        default_platform_target: Option<usize>,
    }

    fn load_old(
        distance: Option<f64>,
        source: Option<usize>,
        target: Option<usize>,
    ) -> TrackSegment {
        let old = OldTrackSegment {
            tracks: TrackSegment::new_double_track().tracks,
            distance,
            default_platform_source: source,
            default_platform_target: target,
        };
        let bytes = rmp_serde::to_vec(&old).expect("encode");
        rmp_serde::from_slice(&bytes).expect("an old track segment loads")
    }

    fn fields(segment: &TrackSegment) -> (Option<f64>, Option<usize>, Option<usize>) {
        (
            segment.distance,
            segment.default_platform_source,
            segment.default_platform_target,
        )
    }

    #[test]
    fn old_files_without_a_distance_load_their_platforms_as_platforms() {
        assert_eq!(
            fields(&load_old(None, Some(0), Some(2))),
            (None, Some(0), Some(2))
        );
        assert_eq!(
            fields(&load_old(None, Some(1), None)),
            (None, Some(1), None)
        );
        // Only one platform written: it loads as the source platform.
        assert_eq!(
            fields(&load_old(None, None, Some(1))),
            (None, Some(1), None)
        );
        assert_eq!(
            fields(&load_old(Some(4.5), None, Some(1))),
            (Some(4.5), Some(1), None)
        );
        assert_eq!(
            fields(&load_old(Some(4.5), Some(0), Some(1))),
            (Some(4.5), Some(0), Some(1))
        );
        assert_eq!(
            fields(&load_old(Some(4.5), None, None)),
            (Some(4.5), None, None)
        );
        assert_eq!(fields(&load_old(None, None, None)), (None, None, None));
        assert_eq!(
            load_old(None, None, None).tracks,
            TrackSegment::new_double_track().tracks
        );
    }

    #[test]
    fn track_segments_round_trip_as_arrays_and_maps() {
        let segment = TrackSegment {
            default_platform_target: Some(1),
            target_bearing_deg: Some(272.5),
            blocks: vec![BlockBoundary {
                at_km: 3.1,
                track: 1,
                direction: BlockDirection::Backward,
                signal_id: None,
            }],
            ..TrackSegment::new_double_track()
        };
        let bytes = rmp_serde::to_vec(&segment).expect("encode");
        assert_eq!(
            rmp_serde::from_slice::<TrackSegment>(&bytes).expect("decode"),
            segment
        );
        let named = rmp_serde::to_vec_named(&segment).expect("encode named");
        assert_eq!(
            rmp_serde::from_slice::<TrackSegment>(&named).expect("decode named"),
            segment
        );
        let json = serde_json::to_string(&segment).expect("json");
        assert_eq!(
            serde_json::from_str::<TrackSegment>(&json).expect("from json"),
            segment
        );
    }

    #[test]
    fn test_track_segment_with_distance() {
        let segment = TrackSegment {
            tracks: vec![Track { direction: TrackDirection::Bidirectional }],
            distance: Some(100.5),
            default_platform_source: None,
            default_platform_target: None,
            blocks: Vec::new(),
            source_bearing_deg: None,
            target_bearing_deg: None,
        };
        assert_eq!(segment.tracks.len(), 1);
        assert_eq!(segment.distance, Some(100.5));
    }
}
