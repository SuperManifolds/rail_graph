//! Legend ops (inventory P8-P10). Legend toggles are not undoable.

use serde::{Deserialize, Serialize};

use super::{FieldSet, OpOutcome};
use crate::models::{Project, SpacingMode};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "op")]
pub enum LegendOp {
    SetShowConflicts { show: bool },
    SetShowLineBlocks { show: bool },
    SetSpacingMode { mode: SpacingMode },
}

impl LegendOp {
    /// Every variant name, in declaration order. [`Self::name`] matches
    /// exhaustively, and the agent API's parity test checks this list
    /// against the schema.
    pub const VARIANTS: &'static [&'static str] = &[
        "SetShowConflicts",
        "SetShowLineBlocks",
        "SetSpacingMode",
    ];

    /// The variant name, as in the `op` tag.
    #[must_use]
    pub fn name(&self) -> &'static str {
        match self {
            Self::SetShowConflicts { .. } => "SetShowConflicts",
            Self::SetShowLineBlocks { .. } => "SetShowLineBlocks",
            Self::SetSpacingMode { .. } => "SetSpacingMode",
        }
    }
}

pub(super) fn apply(project: &mut Project, op: &LegendOp) -> OpOutcome {
    let legend = &mut project.legend;
    match op {
        LegendOp::SetShowConflicts { show } => legend.show_conflicts = *show,
        LegendOp::SetShowLineBlocks { show } => legend.show_line_blocks = *show,
        LegendOp::SetSpacingMode { mode } => legend.spacing_mode = *mode,
    }
    OpOutcome {
        undoable: false,
        ..OpOutcome::changed(FieldSet::LEGEND)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legend_ops_are_not_undoable() {
        let mut project = Project::empty();
        let outcome =
            apply(&mut project, &LegendOp::SetShowConflicts { show: false });
        assert!(!project.legend.show_conflicts);
        assert!(!outcome.undoable);
        assert_eq!(outcome.changed, FieldSet::LEGEND);
    }
}
