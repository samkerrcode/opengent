//! Artifacts built-in tools created (charts, canvases): fetched by the chat view to render
//! them, the artifact tools' status for Settings and the Tools menu, and the tokens a
//! canvas frame loads with.

use agent_core::artifacts::{self, ArtifactToolsStatus};
use agent_core::domain::{ArtifactId, ChatId};
use agent_core::storage::{artifacts as repo, Artifact};
use agent_core::Error;
use tauri::State;

use crate::canvas::{self, CanvasFrame, CanvasToken, CanvasTokens};
use crate::isolation::Isolation;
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

/// Starts a canvas when the user clicks Run preview: a frame URL with a token that loads only
/// this chat's canvas, for as long as the frame lives. Refused unless webview isolation is
/// enforced on this computer.
#[tauri::command]
pub async fn mint_canvas_token(
    state: State<'_, AppState>,
    isolation: State<'_, Isolation>,
    tokens: State<'_, CanvasTokens>,
    chat_id: ChatId,
    artifact_id: ArtifactId,
) -> Result<CanvasFrame, Error> {
    canvas::mint(
        &isolation,
        &tokens,
        &state.services.db,
        chat_id,
        artifact_id,
    )
    .await
}

/// Ends a canvas frame's access (Stop, or its card unmounting); the token never works
/// again. Unknown or malformed tokens are ignored.
#[tauri::command]
pub fn revoke_canvas_token(tokens: State<'_, CanvasTokens>, token: String) {
    if let Some(token) = CanvasToken::parse(&token) {
        tokens.revoke(&token);
    }
}

#[tauri::command]
pub fn get_artifact_tools_status(state: State<'_, AppState>) -> ArtifactToolsStatus {
    artifacts::status(&state.services.settings.get().artifacts)
}
