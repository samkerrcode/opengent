//! Artifacts: structured results built-in tools create and the app shows (charts and
//! canvases). A tool validates its input to a small typed spec, the spec is stored in the
//! `artifacts` table (`storage::artifacts`), and the tool result carries a text part for the
//! model plus an `{"type": "artifact", id, kind, version, title}` part the UI renders from
//! storage. Providers never see the artifact part (`domain::tool_result_text` skips it).

pub mod canvas;
pub mod chart;
pub(crate) mod tool;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use ts_rs::TS;

pub use canvas::CanvasSpec;
pub use chart::{ChartPoint, ChartSeries, ChartSource, ChartSpec, ChartType, ChartX};
pub(crate) use tool::{migrate_renamed_names, migrate_renamed_policies};
pub use tool::{SHOW_CANVAS, SHOW_CHART};

use crate::domain::ArtifactId;
use crate::mcp::ToolInfo;
use crate::native::ARTIFACTS_SERVER_ID;
use crate::settings::ArtifactSettings;

/// Name of the typed result part that references a stored artifact.
pub const ARTIFACT_PART: &str = "artifact";
/// Display name of the artifact tools' group.
pub const ARTIFACTS_DISPLAY_NAME: &str = "Artifacts";
/// Characters of any artifact's title.
pub const MAX_TITLE_CHARS: usize = 120;

/// A stored artifact's content, tagged by kind.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", content = "spec", rename_all = "snake_case")]
#[ts(export)]
pub enum ArtifactPayload {
    Chart(ChartSpec),
    Canvas(CanvasSpec),
}

impl ArtifactPayload {
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Chart(_) => "chart",
            Self::Canvas(_) => "canvas",
        }
    }

    pub fn version(&self) -> u32 {
        match self {
            Self::Chart(_) => chart::CHART_VERSION,
            Self::Canvas(_) => canvas::CANVAS_VERSION,
        }
    }

    pub fn title(&self) -> &str {
        match self {
            Self::Chart(c) => &c.title,
            Self::Canvas(c) => &c.title,
        }
    }
}

/// The result part pointing at a stored artifact.
pub fn artifact_part(id: ArtifactId, payload: &ArtifactPayload) -> Value {
    json!({
        "type": ARTIFACT_PART,
        "id": id,
        "kind": payload.kind(),
        "version": payload.version(),
        "title": payload.title(),
    })
}

/// What the Tools menu and Settings show about the artifact tools.
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct ArtifactToolsStatus {
    /// Turned on in Settings → Artifacts.
    pub enabled: bool,
    pub server_id: String,
    pub name: String,
    /// Each tool with its policy from Settings (`Block` = disabled for every chat and agent).
    pub tools: Vec<ToolInfo>,
}

pub fn status(settings: &ArtifactSettings) -> ArtifactToolsStatus {
    ArtifactToolsStatus {
        enabled: settings.enabled,
        server_id: ARTIFACTS_SERVER_ID.into(),
        name: ARTIFACTS_DISPLAY_NAME.into(),
        tools: tool::TOOLS
            .iter()
            .map(|t| ToolInfo {
                name: t.name.into(),
                exposed: t.name.into(),
                title: Some(t.title.into()),
                description: Some(t.description.into()),
                policy: settings.policy(t.name),
                access: t.access,
                changed: false,
            })
            .collect(),
    }
}
