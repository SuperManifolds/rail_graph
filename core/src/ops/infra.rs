//! Infrastructure ops (inventory I4-I26).

use serde::{Deserialize, Serialize};

use super::ObjectId;

/// One field of a station.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "field", content = "value", rename_all = "snake_case")]
pub enum StationField {
    Name(String),
    PassingLoop(bool),
    /// Platform names in order.
    Platforms(Vec<String>),
}

/// One row of a batch station add.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct BatchStation {
    pub name: String,
    pub distance: Option<f64>,
    #[serde(default)]
    pub passing_loop: bool,
}

/// Which end of an edge a default platform applies to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum EdgeEnd {
    Source,
    Target,
}

/// A routing rule through a junction.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct RoutingRuleSpec {
    pub from_edge: ObjectId,
    pub to_edge: ObjectId,
    pub allowed: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "op")]
pub enum InfraOp {
    AddStation {
        name: String,
        #[serde(default)]
        passing_loop: bool,
        platforms: Vec<String>,
        position: Option<(f64, f64)>,
        connect_to: Option<ObjectId>,
        split_edge: Option<ObjectId>,
    },
    AddStationsBatch {
        stations: Vec<BatchStation>,
        platforms: Vec<String>,
        tracks: usize,
        connect_to: Option<ObjectId>,
    },
    AddTrack {
        a: ObjectId,
        b: ObjectId,
        tracks: usize,
        distance: Option<f64>,
    },
    /// Split `edge` with a junction at fraction `at` (0 to 1) of its length.
    InsertJunctionOnEdge {
        edge: ObjectId,
        at: f64,
    },
    EditStation {
        node: ObjectId,
        field: StationField,
    },
    SetTrackDefaultPlatform {
        edge: ObjectId,
        end: EdgeEnd,
        platform: Option<usize>,
    },
    DeleteStation {
        node: ObjectId,
    },
    EditTrack {
        edge: ObjectId,
        tracks: Option<usize>,
        distance: Option<f64>,
    },
    DeleteTrack {
        edge: ObjectId,
    },
    EditJunction {
        node: ObjectId,
        name: Option<String>,
        routing_rules: Option<Vec<RoutingRuleSpec>>,
    },
    DeleteJunction {
        node: ObjectId,
    },
    AddPlatformToNodes {
        nodes: Vec<ObjectId>,
    },
    RemovePlatformFromNodes {
        nodes: Vec<ObjectId>,
    },
    AddTrackBetween {
        nodes: Vec<ObjectId>,
    },
    RemoveTrackBetween {
        nodes: Vec<ObjectId>,
    },
    DeleteNodes {
        nodes: Vec<ObjectId>,
    },
}
