use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum LabelPosition {
    Right,
    Left,
    Top,
    Bottom,
    TopRight,
    TopLeft,
    BottomRight,
    BottomLeft,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Platform {
    pub name: String,
    /// Usable stopping length in metres.
    #[serde(default)]
    pub length_m: Option<f64>,
    /// NIMBY ids of the neighbouring stations a train may arrive from;
    /// empty means any. Stored, not enforced.
    #[serde(default)]
    pub arrive_from: Vec<String>,
}

pub fn default_platforms() -> Vec<Platform> {
    vec![
        Platform { name: "1".to_string(), length_m: None, arrive_from: Vec::new() },
        Platform { name: "2".to_string(), length_m: None, arrive_from: Vec::new() },
    ]
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StationNode {
    pub name: String,
    #[serde(default)]
    pub position: Option<(f64, f64)>,
    #[serde(default)]
    pub passing_loop: bool,
    #[serde(default = "default_platforms")]
    pub platforms: Vec<Platform>,
    #[serde(default)]
    pub label_position: Option<LabelPosition>,
    /// External ID for imported stations (e.g., NIMBY Rails hex ID)
    #[serde(default)]
    pub external_id: Option<String>,
    /// Real-world (longitude, latitude) in degrees, from an import, for
    /// the geographic layout.
    #[serde(default)]
    pub lonlat: Option<(f64, f64)>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_default_platforms() {
        let platforms = default_platforms();
        assert_eq!(platforms.len(), 2);
        assert_eq!(platforms[0].name, "1");
        assert_eq!(platforms[1].name, "2");
    }

    #[test]
    fn test_station_node_creation() {
        let station = StationNode {
            name: "Test Station".to_string(),
            position: Some((10.0, 20.0)),
            passing_loop: true,
            platforms: vec![Platform { name: "A".to_string(), length_m: None, arrive_from: Vec::new() }],
            label_position: None,
            external_id: None,
            lonlat: None,
        };

        assert_eq!(station.name, "Test Station");
        assert_eq!(station.position, Some((10.0, 20.0)));
        assert!(station.passing_loop);
        assert_eq!(station.platforms.len(), 1);
        assert_eq!(station.platforms[0].name, "A");
    }

    #[test]
    fn test_platform_creation() {
        let platform = Platform { name: "Platform 1".to_string(), length_m: None, arrive_from: Vec::new() };
        assert_eq!(platform.name, "Platform 1");
    }
}
