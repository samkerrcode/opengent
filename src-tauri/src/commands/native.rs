//! Built-in native tools: status, granted folders, allowed network domains and the chat
//! workspace. Folder paths only ever come from the native folder picker; the webview names
//! folders by alias.

use agent_core::domain::ChatId;
use agent_core::mcp::PermissionScope;
use agent_core::native::git::FoundGitIdentity;
use agent_core::native::network;
use agent_core::native::{
    config_for_chat, load_config as load, store_config as store, NativeFileLocation, NativeFolder,
    NativeToolsConfig, NativeToolsStatus, MAX_FOLDERS,
};
use agent_core::settings::Settings;
use agent_core::storage::chats as chats_repo;
use agent_core::Error;
use tauri::{AppHandle, Emitter, State};
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons};

use crate::state::AGENTS_CHANGED_EVENT;
use crate::AppState;

/// Off the main thread: the first call may wait for the sandbox probe (test commands). It
/// never starts the network's: that is reported as pending until a command has needed it or
/// `check_command_network` was called.
#[tauri::command]
pub async fn get_native_tools_status(
    state: State<'_, AppState>,
) -> Result<NativeToolsStatus, Error> {
    let native = state.services.native.clone();
    let settings = state.services.settings.get().native_tools;
    super::blocking(move || Ok(native.status(&settings))).await
}

/// The status once it's known whether this computer's sandbox can hold commands to a proxy.
/// For Settings, which shows that: the first call runs the check (it can take seconds).
#[tauri::command]
pub async fn check_command_network(state: State<'_, AppState>) -> Result<NativeToolsStatus, Error> {
    let native = state.services.native.clone();
    let settings = state.services.settings.clone();
    super::blocking(move || {
        native.sandbox().network_available();
        // Read after the check, so a change made meanwhile isn't undone in the UI.
        Ok(native.status(&settings.get().native_tools))
    })
    .await
}

/// Turns running commands without a sandbox on or off (Settings → Native tools). Turning it
/// on must be confirmed in a native dialog, so a compromised webview can't give the model a
/// shell with the user's privileges; declining returns the settings unchanged. It's only
/// offered while this computer has no sandbox (not while one is enforced or failing its
/// check, when the opt-in doesn't apply). Turning it off needs no confirmation and
/// applies to running chats at their next call.
#[tauri::command]
pub async fn set_unsandboxed_commands(
    app: AppHandle,
    state: State<'_, AppState>,
    allow: bool,
) -> Result<Settings, Error> {
    let settings = state.services.settings.clone();
    if allow && !settings.get().native_tools.allow_unsandboxed_commands {
        let sandbox = state.services.native.sandbox().status();
        if sandbox.enforced {
            return Err(Error::InvalidInput(
                "commands already run in a sandbox on this computer".into(),
            ));
        }
        if sandbox.failed {
            return Err(Error::InvalidInput(
                "this computer has a sandbox, so commands never run without one; they're \
                 off until its check passes"
                    .into(),
            ));
        }
        let (tx, rx) = tokio::sync::oneshot::channel();
        app.dialog()
            .message(
                "Native tools will be able to run shell commands with your account's full \
                 permissions. No sandbox is available on this computer, so the workspace and \
                 folder limits and any network rules do not apply to these commands: a command \
                 can read, change or delete any of your files and reach the internet.\n\n\
                 Commands still ask for approval unless you allow them, and they stop when they \
                 time out or finish. Only turn this on if you will check what each command does.",
            )
            .title("Run commands without a sandbox?")
            .buttons(MessageDialogButtons::OkCancelCustom(
                "Allow unsandboxed commands".into(),
                "Cancel".into(),
            ))
            .show(move |ok| {
                let _ = tx.send(ok);
            });
        if !rx.await.unwrap_or(false) {
            return Ok(settings.get());
        }
    }
    super::blocking(move || settings.set_unsandboxed_commands(allow)).await
}

/// The name and email in the user's own git settings, for Settings → Native tools →
/// Commands to fill in; nothing is saved. Read by the host (`git config --global`), never
/// in a sandbox, and only these two values.
#[tauri::command]
pub async fn read_git_identity() -> Result<FoundGitIdentity, Error> {
    agent_core::native::git::read_user_identity()
        .await
        .map_err(Error::InvalidInput)
}

/// Lets sandboxed commands have network where the sandbox can't also stop them looking up
/// domain names (Windows), or stops it (Settings → Native tools). Turning it on must be
/// confirmed in a native dialog, like unsandboxed commands; declining returns the settings
/// unchanged. Only offered where the sandbox has that limit. Turning it off needs no
/// confirmation and applies from the next command.
#[tauri::command]
pub async fn set_name_lookups(
    app: AppHandle,
    state: State<'_, AppState>,
    allow: bool,
) -> Result<Settings, Error> {
    let settings = state.services.settings.clone();
    if allow && !settings.get().native_tools.allow_name_lookups {
        let native = state.services.native.clone();
        let needed = super::blocking(move || {
            let sandbox = native.sandbox();
            Ok(sandbox.network_available() && sandbox.network_resolves_names())
        })
        .await?;
        if !needed {
            return Err(Error::InvalidInput(
                "commands' network doesn't need this on this computer".into(),
            ));
        }
        let (tx, rx) = tokio::sync::oneshot::channel();
        app.dialog()
            .message(
                "Sandboxed commands will be able to use the network through the app's proxy, \
                 which reaches only the domains you allow. On this computer the sandbox can't \
                 also stop them from looking up domain names: a command can look up any name, \
                 even one it may not connect to.\n\n\
                 A lookup can carry a little data to whoever runs that name's DNS server, so a \
                 command could pass small amounts of your data (such as the contents of a file \
                 in its workspace) to a server it can't otherwise reach.\n\n\
                 Devices on a private network (home or work) can also connect to a server a \
                 command starts, if Windows Firewall allows that program, so a command could \
                 offer your files to them.\n\n\
                 Only turn this on if you will check what each command does, or trust the \
                 model you use with the files your chats can read.",
            )
            .title("Allow network for sandboxed commands?")
            .buttons(MessageDialogButtons::OkCancelCustom(
                "Allow network".into(),
                "Cancel".into(),
            ))
            .show(move |ok| {
                let _ = tx.send(ok);
            });
        if !rx.await.unwrap_or(false) {
            return Ok(settings.get());
        }
    }
    super::blocking(move || settings.set_name_lookups(allow)).await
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

/// After a scope's allowed domains changed: an agent's are part of the agent. Commands read
/// the list when they start.
fn domains_changed(app: &AppHandle, scope: PermissionScope) {
    if matches!(scope, PermissionScope::Agent(_)) {
        let _ = app.emit(AGENTS_CHANGED_EVENT, ());
    }
}

#[tauri::command]
pub async fn list_native_domains(
    state: State<'_, AppState>,
    scope: PermissionScope,
) -> Result<Vec<String>, Error> {
    state
        .services
        .db
        .call(move |c| network::domains(c, scope))
        .await
}

/// Adds a domain in any spelling a user might paste (`https://Example.com/x` is stored as
/// `example.com`); a bad entry is refused with the reason.
#[tauri::command]
pub async fn add_native_domain(
    app: AppHandle,
    state: State<'_, AppState>,
    scope: PermissionScope,
    domain: String,
) -> Result<Vec<String>, Error> {
    let domains = state
        .services
        .db
        .call(move |c| network::add_domain(c, scope, &domain))
        .await?;
    domains_changed(&app, scope);
    Ok(domains)
}

#[tauri::command]
pub async fn remove_native_domain(
    app: AppHandle,
    state: State<'_, AppState>,
    scope: PermissionScope,
    domain: String,
) -> Result<Vec<String>, Error> {
    let domains = state
        .services
        .db
        .call(move |c| network::remove_domain(c, scope, &domain))
        .await?;
    domains_changed(&app, scope);
    Ok(domains)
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

/// Switches a granted folder between read-only and read-write. Turning write access on must
/// be confirmed in a native dialog, so a compromised webview can't let the model write to a
/// user's folder silently; declining returns the list unchanged. Turning it off needs no
/// confirmation.
#[tauri::command]
pub async fn set_native_folder_writable(
    app: AppHandle,
    state: State<'_, AppState>,
    scope: PermissionScope,
    name: String,
    writable: bool,
) -> Result<Vec<NativeFolder>, Error> {
    let mut confirmed_path = None;
    if writable {
        let lookup = name.clone();
        let (existing, path) = state
            .services
            .db
            .call(move |c| {
                let mut folders = load(c, scope)?.folders;
                let path = find(&mut folders, &lookup)?.path.clone();
                Ok((folders, path))
            })
            .await?;
        if existing.iter().any(|f| f.name == name && f.writable) {
            return Ok(existing);
        }
        let (tx, rx) = tokio::sync::oneshot::channel();
        app.dialog()
            .message(format!(
                "Native tools will be able to create, change and replace files in:\n\n{path}\n\n\
                 Only allow this for a folder whose files you are willing to have changed."
            ))
            .title("Allow writing to this folder?")
            .buttons(MessageDialogButtons::OkCancelCustom(
                "Allow writing".into(),
                "Cancel".into(),
            ))
            .show(move |ok| {
                let _ = tx.send(ok);
            });
        if !rx.await.unwrap_or(false) {
            return Ok(existing);
        }
        confirmed_path = Some(path);
    }
    update(&app, &state, scope, move |list| {
        let folder = find(list, &name)?;
        // The confirmation named one folder; don't apply it to a different one granted
        // under the same alias while the dialog was open.
        if confirmed_path.is_some_and(|p| p != folder.path) {
            return Err(Error::InvalidInput(
                "the folder list changed meanwhile; try again".into(),
            ));
        }
        folder.writable = writable;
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

/// The chat's run-scope folders (agent's or chat's), loaded fresh for each lookup.
async fn scope_config(state: &AppState, chat_id: ChatId) -> Result<NativeToolsConfig, Error> {
    state
        .services
        .db
        .call(move |c| config_for_chat(c, chat_id))
        .await
}

/// Where a native tool call's `path` argument lives now, for its tool card. Resolved exactly
/// like the tools resolve it (workspace + current grants, canonical containment); `None`
/// when the file, workspace or grant is gone. Never sent to the model.
#[tauri::command]
pub async fn native_file_location(
    state: State<'_, AppState>,
    chat_id: ChatId,
    path: String,
) -> Result<Option<NativeFileLocation>, Error> {
    let config = scope_config(&state, chat_id).await?;
    let native = state.services.native.clone();
    super::blocking(move || Ok(native.locate(chat_id, &config, &path))).await
}

/// Shows a native tool call's file in the OS file manager. The path is re-resolved here, so
/// the webview can't ask to reveal anything a tool couldn't have touched.
#[tauri::command]
pub async fn reveal_native_file(
    app: AppHandle,
    state: State<'_, AppState>,
    chat_id: ChatId,
    path: String,
) -> Result<(), Error> {
    let config = scope_config(&state, chat_id).await?;
    let native = state.services.native.clone();
    let file = super::blocking(move || {
        native
            .resolve_existing(chat_id, &config, &path)
            .ok_or_else(|| Error::NotFound("that file is no longer available".into()))
    })
    .await?;
    use tauri_plugin_opener::OpenerExt;
    app.opener()
        .reveal_item_in_dir(file)
        .map_err(|e| Error::Io(format!("couldn't show the file: {e}")))
}
