//! Stable object ids for the agent API and ops.
//!
//! Graph nodes and edges are named by petgraph index plus a generation, because
//! `StableGraph` reuses freed index slots. Lines, views and folders carry UUIDs.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use uuid::Uuid;

const NODE_PREFIX: &str = "node";
const EDGE_PREFIX: &str = "edge";
const LINE_PREFIX: &str = "line";
const VIEW_PREFIX: &str = "view";
const FOLDER_PREFIX: &str = "folder";
const PROJECT_PREFIX: &str = "project";
const DEPARTURE_PREFIX: &str = "departure";

/// Id of a project object, written `node:12@3`, `edge:57@1`, `line:<uuid>`,
/// `view:<uuid>`, `folder:<uuid>` or `departure:<uuid>` (a line's manual
/// departure), or of a saved project, `project:<uuid>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ObjectId {
    /// Graph node index and generation.
    Node(u32, u32),
    /// Graph edge index and generation.
    Edge(u32, u32),
    Line(Uuid),
    View(Uuid),
    Folder(Uuid),
    /// A saved project file.
    Project(Uuid),
    /// A manual departure of a line.
    Departure(Uuid),
}

impl ObjectId {
    /// The kind prefix (`node`, `edge`, `line`, `view`, `folder`, `project`,
    /// `departure`).
    #[must_use]
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Node(..) => NODE_PREFIX,
            Self::Edge(..) => EDGE_PREFIX,
            Self::Line(_) => LINE_PREFIX,
            Self::View(_) => VIEW_PREFIX,
            Self::Folder(_) => FOLDER_PREFIX,
            Self::Project(_) => PROJECT_PREFIX,
            Self::Departure(_) => DEPARTURE_PREFIX,
        }
    }
}

impl fmt::Display for ObjectId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Node(index, generation) => write!(f, "{NODE_PREFIX}:{index}@{generation}"),
            Self::Edge(index, generation) => write!(f, "{EDGE_PREFIX}:{index}@{generation}"),
            Self::Line(id) => write!(f, "{LINE_PREFIX}:{id}"),
            Self::View(id) => write!(f, "{VIEW_PREFIX}:{id}"),
            Self::Folder(id) => write!(f, "{FOLDER_PREFIX}:{id}"),
            Self::Project(id) => write!(f, "{PROJECT_PREFIX}:{id}"),
            Self::Departure(id) => write!(f, "{DEPARTURE_PREFIX}:{id}"),
        }
    }
}

/// Why a string is not an [`ObjectId`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObjectIdParseError(String);

impl fmt::Display for ObjectIdParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "invalid object id: {}", self.0)
    }
}

impl std::error::Error for ObjectIdParseError {}

fn parse_indexed(text: &str, rest: &str) -> Result<(u32, u32), ObjectIdParseError> {
    let error = || ObjectIdParseError(format!("'{text}' (expected <kind>:<index>@<generation>)"));
    let (index, generation) = rest.split_once('@').ok_or_else(error)?;
    let index = index.parse().map_err(|_| error())?;
    let generation = generation.parse().map_err(|_| error())?;
    Ok((index, generation))
}

fn parse_uuid(text: &str, rest: &str) -> Result<Uuid, ObjectIdParseError> {
    Uuid::parse_str(rest)
        .map_err(|_| ObjectIdParseError(format!("'{text}' (expected <kind>:<uuid>)")))
}

impl FromStr for ObjectId {
    type Err = ObjectIdParseError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let (kind, rest) = text
            .split_once(':')
            .ok_or_else(|| ObjectIdParseError(format!("'{text}' (missing kind prefix)")))?;
        match kind {
            NODE_PREFIX => parse_indexed(text, rest).map(|(i, g)| Self::Node(i, g)),
            EDGE_PREFIX => parse_indexed(text, rest).map(|(i, g)| Self::Edge(i, g)),
            LINE_PREFIX => parse_uuid(text, rest).map(Self::Line),
            VIEW_PREFIX => parse_uuid(text, rest).map(Self::View),
            FOLDER_PREFIX => parse_uuid(text, rest).map(Self::Folder),
            PROJECT_PREFIX => parse_uuid(text, rest).map(Self::Project),
            DEPARTURE_PREFIX => parse_uuid(text, rest).map(Self::Departure),
            _ => Err(ObjectIdParseError(format!(
                "'{text}' (unknown kind '{kind}')"
            ))),
        }
    }
}

impl Serialize for ObjectId {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for ObjectId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        text.parse().map_err(serde::de::Error::custom)
    }
}

#[cfg(feature = "schema")]
impl schemars::JsonSchema for ObjectId {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        "ObjectId".into()
    }

    fn json_schema(_generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
        schemars::json_schema!({
            "type": "string",
            "pattern": "^((node|edge):[0-9]+@[0-9]+|(line|view|folder|project|departure):[0-9a-fA-F-]{36})$",
            "description": "Object id: node:<index>@<generation>, edge:<index>@<generation>, line:<uuid>, view:<uuid>, folder:<uuid>, departure:<uuid> or project:<uuid>. Read tools return current ids."
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_and_parse_round_trip() {
        let uuid = Uuid::new_v4();
        let ids = [
            ObjectId::Node(12, 3),
            ObjectId::Edge(57, 1),
            ObjectId::Line(uuid),
            ObjectId::View(uuid),
            ObjectId::Folder(uuid),
            ObjectId::Project(uuid),
        ];
        for id in ids {
            let text = id.to_string();
            assert_eq!(text.parse::<ObjectId>(), Ok(id), "{text}");
        }
        assert_eq!(ObjectId::Node(12, 3).to_string(), "node:12@3");
        assert_eq!(ObjectId::Edge(57, 1).to_string(), "edge:57@1");
        assert_eq!(ObjectId::Line(uuid).to_string(), format!("line:{uuid}"));
    }

    #[test]
    fn rejects_malformed_ids() {
        for text in [
            "",
            "node",
            "node:12",
            "node:a@1",
            "node:1@b",
            "edge:-1@0",
            "line:not-a-uuid",
            "station:1@1",
            "node:1@2@3",
        ] {
            assert!(
                text.parse::<ObjectId>().is_err(),
                "{text} should be rejected"
            );
        }
    }

    #[test]
    fn serializes_as_string() {
        let json = serde_json::to_string(&ObjectId::Node(4, 2)).expect("serialize");
        assert_eq!(json, "\"node:4@2\"");
        let back: ObjectId = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(back, ObjectId::Node(4, 2));
        assert!(serde_json::from_str::<ObjectId>("\"node:4\"").is_err());
    }
}
