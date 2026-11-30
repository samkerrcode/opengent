//! Artifacts built-in tools created (charts): fetched by the chat view to render them, and
//! the artifact tools' status for Settings and the Tools menu.

use agent_core::artifacts::{self, ArtifactToolsStatus};
use agent_core::domain::{ArtifactId, ChatId};
use agent_core::storage::{artifacts as repo, Artifact};
use agent_core::Error;
use tauri::State;

use crate::AppState;

#[tauri::command]
pub async fn get_artifact(
    state: State<'_, AppState>,
    chat_id: ChatId,
    id: ArtifactId,
) -> Result<Artifact, Error> {
    state
        .services
        .db
        .call(move |c| repo::get(c, chat_id, id))
        .await
}

#[tauri::command]
pub fn get_artifact_tools_status(state: State<'_, AppState>) -> ArtifactToolsStatus {
    artifacts::status(&state.services.settings.get().artifacts)
}
