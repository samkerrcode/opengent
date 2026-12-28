//! Tauri host: owns the long-lived application state and exposes a small, validated command
//! surface to the webview. All privileged work (network, secrets, files) happens here or in
//! `agent-core`, never in the frontend.

mod canvas;
mod commands;
#[cfg(feature = "isolation-harness")]
mod harness;
mod isolation;
mod scheduler;
mod startup;
mod state;
mod window;

use tauri::{DragDropEvent, Emitter, Manager, WindowEvent};
use tracing_subscriber::EnvFilter;

use startup::StartupError;
pub use state::AppState;
use state::{CANVAS_FRAMES_RESET_EVENT, OPEN_SETTINGS_EVENT};

const SETTINGS_MENU_ID: &str = "settings";

/// Adds "Settings…" (⌘,) to the app menu, between About and Services.
#[cfg(target_os = "macos")]
fn install_menu(app: &tauri::App) -> tauri::Result<()> {
    use tauri::menu::{Menu, MenuItem, MenuItemKind, PredefinedMenuItem};
    let menu = Menu::default(app.handle())?;
    if let Some(MenuItemKind::Submenu(app_menu)) = menu.items()?.into_iter().next() {
        let settings = MenuItem::with_id(
            app,
            SETTINGS_MENU_ID,
            "Settings…",
            true,
            Some("CmdOrCtrl+,"),
        )?;
        if app_menu.items()?.len() >= 2 {
            let separator = PredefinedMenuItem::separator(app.handle())?;
            app_menu.insert_items(&[&settings, &separator], 2)?;
        } else {
            app_menu.append_items(&[&settings])?;
        }
    }
    app.set_menu(menu)?;
    Ok(())
}

pub fn run() {
    init_tracing();

    let builder = tauri::Builder::default();
    // On Windows the same recovery is hooked on the live webview (`isolation`).
    #[cfg(target_os = "macos")]
    let builder =
        builder.on_web_content_process_terminate(isolation::on_content_process_terminated);
    builder
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        // Canvases, for sandboxed frames only (`canvas`); the main CSP's `frame-src` allows
        // this scheme alone, in this platform's form (`tauri.<platform>.conf.json`).
        .register_asynchronous_uri_scheme_protocol(canvas::SCHEME, canvas::handle)
        // Never returns an error: Tauri would panic on it (an abort on macOS) and the user
        // would see nothing. `startup::fail` shows it and exits instead.
        .setup(|app| {
            if let Err(error) = start(app) {
                startup::fail(app.handle(), error);
            }
            Ok(())
        })
        .invoke_handler(handler(tauri::generate_handler![
            commands::get_app_info,
            commands::get_isolation_status,
            commands::get_settings,
            commands::update_settings,
            commands::start_run,
            commands::cancel_run,
            commands::probe_secret_store,
            commands::list_providers,
            commands::list_provider_kinds,
            commands::save_provider,
            commands::delete_provider,
            commands::get_active_selection,
            commands::set_active_selection,
            commands::test_provider,
            commands::list_chats,
            commands::search_chats,
            commands::create_chat,
            commands::get_chat,
            commands::rename_chat,
            commands::delete_chat,
            commands::pick_attachments,
            commands::attachment_data_url,
            commands::get_model_capabilities,
            commands::list_mcp_servers,
            commands::save_mcp_server,
            commands::delete_mcp_server,
            commands::set_mcp_server_enabled,
            commands::reconnect_mcp_server,
            commands::mcp_sign_in,
            commands::mcp_cancel_sign_in,
            commands::mcp_sign_out,
            commands::set_mcp_tool_policy,
            commands::set_mcp_default_policy,
            commands::reset_mcp_tool_policies,
            commands::set_mcp_instructions,
            commands::list_tool_permissions,
            commands::set_chat_server_enabled,
            commands::set_chat_tool_policy,
            commands::reset_chat_tool_permissions,
            commands::set_agent_server_access,
            commands::get_tool_settings,
            commands::set_tool_settings,
            commands::resolve_tool_approval,
            commands::resolve_tool_ask,
            commands::get_native_tools_status,
            commands::set_unsandboxed_commands,
            commands::set_name_lookups,
            commands::read_git_identity,
            commands::get_artifact_tools_status,
            commands::get_artifact,
            commands::mint_canvas_token,
            commands::revoke_canvas_token,
            commands::export_canvas,
            commands::list_native_folders,
            commands::add_native_folder,
            commands::set_native_folder_writable,
            commands::remove_native_folder,
            commands::list_native_domains,
            commands::add_native_domain,
            commands::remove_native_domain,
            commands::open_workspace_folder,
            commands::native_file_location,
            commands::reveal_native_file,
            commands::list_agents,
            commands::save_agent,
            commands::delete_agent,
            commands::list_schedules,
            commands::save_schedule,
            commands::set_schedule_enabled,
            commands::delete_schedule,
            commands::run_schedule_now,
        ]))
        .on_menu_event(|app, event| {
            if event.id() == SETTINGS_MENU_ID {
                let _ = app.emit(OPEN_SETTINGS_EVENT, ());
            }
        })
        // Native drag-and-drop: with `dragDropEnabled` on (the default), HTML5 drops never
        // reach the webview — the OS drop lands here instead. Imported in Rust so file
        // paths never come from the webview; the result is emitted for the chat store.
        .on_window_event(|window, event| {
            if let WindowEvent::DragDrop(DragDropEvent::Drop { paths, .. }) = event {
                if window.label() == window::MAIN_LABEL {
                    commands::handle_dropped_paths(window.app_handle(), paths);
                }
            }
        })
        .build(context())
        .expect("error while building the desktop application")
        .run(|app, event| {
            if let tauri::RunEvent::Exit = event {
                // Stop every MCP server (and its process tree) before teardown.
                if let Some(state) = app.try_state::<AppState>() {
                    state.services.mcp.shutdown();
                    state.services.native.sandbox().shutdown();
                }
            }
        });
}

/// The app's command handler; with the dev-only `isolation-harness` feature, `harness_*`
/// commands are routed to the harness first.
fn handler(
    app: impl Fn(tauri::ipc::Invoke) -> bool + Send + Sync + 'static,
) -> impl Fn(tauri::ipc::Invoke) -> bool + Send + Sync + 'static {
    #[cfg(feature = "isolation-harness")]
    return harness::handler(app);
    #[cfg(not(feature = "isolation-harness"))]
    app
}

/// Opens the app's state and its main window. On an error nothing has been managed yet and no
/// window is left open; the caller reports it (see `startup`).
fn start(app: &mut tauri::App) -> Result<(), StartupError> {
    #[cfg(feature = "isolation-harness")]
    harness::require_scratch_data_root()?;
    #[cfg(target_os = "macos")]
    install_menu(app).map_err(StartupError::new)?;
    let isolation = isolation::Isolation::default();
    app.manage(isolation.clone());
    let tokens = canvas::CanvasTokens::new(isolation.clone());
    app.manage(tokens.clone());
    // Tell the UI to unload its running canvas. Hooks can run inside a webview
    // callback on the main thread, so the emit is posted from another task.
    let handle = app.handle().clone();
    isolation.on_frames_reset(move || {
        let handle = handle.clone();
        tauri::async_runtime::spawn(async move {
            if let Err(e) = handle.emit(CANVAS_FRAMES_RESET_EVENT, ()) {
                tracing::warn!("couldn't tell the UI its canvas frames were reset: {e}");
            }
        });
    });
    // Before the window: a data folder that can't be opened leaves no webview behind.
    let state = AppState::initialize(app.handle())?;
    let window = window::create_main(app, &isolation).map_err(StartupError::new)?;
    // A canvas that never yields can hang the app page on macOS (its frame shares the page's
    // process); while one runs, the page is watched and restarted if it stops answering.
    isolation::watch_for_hangs(&window, move || tokens.any_granted());
    #[cfg(feature = "isolation-harness")]
    harness::start(app.handle());
    // Before the window is first shown, so it never paints in the wrong theme.
    window::apply_theme(app.handle(), state.services.settings.get().appearance.theme);
    window::fit_and_show(app);
    tracing::info!(
        product = agent_core::config::product().display_name,
        data_root = %state.data_root.path().display(),
        secret_backend = state.secrets.backend(),
        "application state initialized"
    );
    // Bring up enabled MCP servers in the background; status flows via mcp-changed.
    state.services.mcp.autoconnect();
    // Only now that startup can't fail: what this starts is cleaned up on exit through the
    // managed state.
    state
        .services
        .native
        .warm_network(&state.services.settings.get().native_tools);
    app.manage(state);
    // Agent schedules: catch up on runs missed while closed/asleep, then keep ticking.
    scheduler::spawn(app.handle().clone());
    Ok(())
}

/// The app's compiled-in context: `tauri.conf.json` merged with this platform's
/// `tauri.<platform>.conf.json`, and the frontend assets.
pub(crate) fn context() -> tauri::Context<tauri::Wry> {
    tauri::generate_context!()
}

fn init_tracing() {
    let filter = EnvFilter::try_from_env(agent_core::config::log_env_var())
        .unwrap_or_else(|_| EnvFilter::new("info,agent_core=debug"));
    #[cfg(feature = "isolation-harness")]
    return harness::init_tracing(filter);
    #[cfg(not(feature = "isolation-harness"))]
    // Secrets never reach tracing fields; see agent_core::secrets.
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(true)
        .init();
}
