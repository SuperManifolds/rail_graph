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

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TrackSegment {
    pub tracks: Vec<Track>,
    #[serde(default)]
    pub distance: Option<f64>,
    /// Default platform index when arriving at the source station (traveling backward on edge)
    #[serde(default)]
    pub default_platform_source: Option<usize>,
    /// Default platform index when arriving at the target station (traveling forward on edge)
    #[serde(default)]
    pub default_platform_target: Option<usize>,
    /// Block boundaries (path signals) inside the edge.
    #[serde(default)]
    pub blocks: Vec<BlockBoundary>,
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

    #[test]
    fn test_track_segment_with_distance() {
        let segment = TrackSegment {
            tracks: vec![Track { direction: TrackDirection::Bidirectional }],
            distance: Some(100.5),
            default_platform_source: None,
            default_platform_target: None,
            blocks: Vec::new(),
        };
        assert_eq!(segment.tracks.len(), 1);
        assert_eq!(segment.distance, Some(100.5));
    }
}
