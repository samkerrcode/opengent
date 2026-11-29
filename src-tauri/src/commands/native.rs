//! Built-in native tools: status, granted folders and the chat workspace. Folder paths only
//! ever come from the native folder picker; the webview names folders by alias.

use agent_core::domain::ChatId;
use agent_core::mcp::PermissionScope;
use agent_core::native::{
    load_config as load, store_config as store, NativeFolder, NativeToolsStatus, MAX_FOLDERS,
};
use agent_core::storage::chats as chats_repo;
use agent_core::Error;
use tauri::{AppHandle, Emitter, State};
use tauri_plugin_dialog::DialogExt;

use crate::state::AGENTS_CHANGED_EVENT;
use crate::AppState;

#[tauri::command]
pub fn get_native_tools_status(state: State<'_, AppState>) -> NativeToolsStatus {
    state
        .services
        .native
        .status(&state.services.settings.get().native_tools)
}

/// Read-modify-write of a scope's folders; returns the stored list. The change applies to
/// the scope's next run.
async fn update(
    app: &AppHandle,
    state: &AppState,
    scope: PermissionScope,
    edit: impl FnOnce(&mut Vec<NativeFolder>) -> Result<(), Error> + Send + 'static,
) -> Result<Vec<NativeFolder>, Error> {
    let folders = state
        .services
        .db
        .call(move |c| {
            let mut config = load(c, scope)?;
            edit(&mut config.folders)?;
            let folders = config.folders.clone();
            store(c, scope, config)?;
            Ok(folders)
        })
        .await?;
    if matches!(scope, PermissionScope::Agent(_)) {
        let _ = app.emit(AGENTS_CHANGED_EVENT, ());
    }
    Ok(folders)
}

#[tauri::command]
pub async fn list_native_folders(
    state: State<'_, AppState>,
    scope: PermissionScope,
) -> Result<Vec<NativeFolder>, Error> {
    state
        .services
        .db
        .call(move |c| load(c, scope).map(|c| c.folders))
        .await
}

/// Opens the native folder picker and grants the chosen folder read-only. Cancelling the
/// picker returns the list unchanged.
#[tauri::command]
pub async fn add_native_folder(
    app: AppHandle,
    state: State<'_, AppState>,
    scope: PermissionScope,
) -> Result<Vec<NativeFolder>, Error> {
    let existing = state
        .services
        .db
        .call(move |c| load(c, scope).map(|c| c.folders))
        .await?;
    if existing.len() >= MAX_FOLDERS {
        return Err(Error::InvalidInput(format!(
            "at most {MAX_FOLDERS} folders can be granted"
        )));
    }
    let dialog = app.clone();
    let picked = tauri::async_runtime::spawn_blocking(move || {
        dialog
            .dialog()
            .file()
            .set_title("Grant a folder to native tools")
            .blocking_pick_folder()
    })
    .await
    .map_err(|e| Error::Internal(e.to_string()))?;
    let Some(path) = picked.and_then(|p| p.into_path().ok()) else {
        return Ok(existing);
    };
    let native = state.services.native.clone();
    let folder = super::blocking(move || native.validate_grant(&path, &existing)).await?;
    update(&app, &state, scope, move |list| {
        if list
            .iter()
            .any(|f| f.path == folder.path || f.name.eq_ignore_ascii_case(&folder.name))
            || list.len() >= MAX_FOLDERS
        {
            return Err(Error::InvalidInput(
                "the folder list changed meanwhile; try again".into(),
            ));
        }
        list.push(folder);
        Ok(())
    })
    .await
}

fn find<'a>(list: &'a mut [NativeFolder], name: &str) -> Result<&'a mut NativeFolder, Error> {
    list.iter_mut()
        .find(|f| f.name == name)
        .ok_or_else(|| Error::NotFound(format!("folder @{name}")))
}

#[tauri::command]
pub async fn set_native_folder_writable(
    app: AppHandle,
    state: State<'_, AppState>,
    scope: PermissionScope,
    name: String,
    writable: bool,
) -> Result<Vec<NativeFolder>, Error> {
    update(&app, &state, scope, move |list| {
        find(list, &name)?.writable = writable;
        Ok(())
    })
    .await
}

#[tauri::command]
pub async fn remove_native_folder(
    app: AppHandle,
    state: State<'_, AppState>,
    scope: PermissionScope,
    name: String,
) -> Result<Vec<NativeFolder>, Error> {
    update(&app, &state, scope, move |list| {
        find(list, &name)?;
        list.retain(|f| f.name != name);
        Ok(())
    })
    .await
}

/// Shows the chat's workspace in the OS file manager (created if needed). Opened from Rust,
/// so the webview never handles the path.
#[tauri::command]
pub async fn open_workspace_folder(
    app: AppHandle,
    state: State<'_, AppState>,
    chat_id: ChatId,
) -> Result<(), Error> {
    state
        .services
        .db
        .call(move |c| chats_repo::get_summary(c, chat_id))
        .await?;
    let native = state.services.native.clone();
    let path = super::blocking(move || native.ensure_workspace(chat_id)).await?;
    use tauri_plugin_opener::OpenerExt;
    app.opener()
        .open_path(path.display().to_string(), None::<&str>)
        .map_err(|e| Error::Io(format!("couldn't open the workspace folder: {e}")))
}
