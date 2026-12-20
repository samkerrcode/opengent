//! Artifacts built-in tools created (charts, canvases): fetched by the chat view to render
//! them, the artifact tools' status for Settings and the Tools menu, and the tokens a
//! canvas frame loads with, and exporting a canvas as a file.

use agent_core::artifacts::{self, ArtifactToolsStatus};
use agent_core::domain::{ArtifactId, ChatId};
use agent_core::storage::{artifacts as repo, Artifact};
use agent_core::Error;
use tauri::{AppHandle, State};
use tauri_plugin_dialog::DialogExt;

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

/// Saves a canvas as an `.html` file (Export… on its card). The page is read from storage,
/// never taken from the webview, and must be this chat's canvas. The path comes only from
/// the native save dialog, which asks before replacing a file; the webview never sees it.
/// Resolves to whether a file was saved (false only when the dialog was cancelled). Works whether
/// or not isolation is enforced: exporting runs nothing.
#[tauri::command]
pub async fn export_canvas(
    app: AppHandle,
    state: State<'_, AppState>,
    chat_id: ChatId,
    artifact_id: ArtifactId,
) -> Result<bool, Error> {
    let export = canvas::export::load(&state.services.db, chat_id, artifact_id).await?;
    let dialog = app.clone();
    let file_name = export.file_name;
    let picked = tauri::async_runtime::spawn_blocking(move || {
        dialog
            .dialog()
            .file()
            .set_title("Export canvas")
            .set_file_name(file_name)
            .add_filter("HTML page", &["html", "htm"])
            .blocking_save_file()
    })
    .await
    .map_err(|e| Error::Internal(e.to_string()))?;
    let Some(picked) = picked else {
        return Ok(false);
    };
    // Not cancelled, but not a place a file can be written either. The location isn't named.
    let path = picked.into_path().map_err(|_| {
        Error::InvalidInput("the chosen location isn't a file on this computer".into())
    })?;
    let html = export.html;
    super::blocking(move || canvas::export::write(&path, &html)).await?;
    tracing::debug!(chat = %chat_id, artifact = %artifact_id, "exported a canvas");
    Ok(true)
}

#[tauri::command]
pub fn get_artifact_tools_status(state: State<'_, AppState>) -> ArtifactToolsStatus {
    artifacts::status(&state.services.settings.get().artifacts)
}
