//! Startup failures. An error returned from Tauri's `setup` hook becomes a panic, and on macOS
//! `setup` runs inside an `extern "C"` AppKit callback, so that panic aborts the process; a
//! release build has no terminal either way. Setup therefore never returns an error: it hands
//! it to [`fail`], which logs it, shows it in a native dialog and exits with code 1.

use std::fmt::Display;
use std::path::{Path, PathBuf};

use agent_core::config::product;
use tauri::AppHandle;
use tauri_plugin_dialog::{DialogExt, MessageDialogKind};

/// Exit code of a start that failed.
const EXIT_CODE: i32 = 1;

/// Why the app couldn't start: the error's display text (never a backtrace or `Debug` output)
/// and, when the data folder was already known, its path.
#[derive(Debug)]
pub struct StartupError {
    message: String,
    data_folder: Option<PathBuf>,
}

impl StartupError {
    pub fn new(error: impl Display) -> Self {
        Self {
            message: error.to_string(),
            data_folder: None,
        }
    }

    /// An error while opening what is stored in `folder` (database, settings, providers, MCP).
    pub fn in_folder(error: impl Display, folder: &Path) -> Self {
        Self {
            data_folder: Some(folder.to_path_buf()),
            ..Self::new(error)
        }
    }

    fn title() -> String {
        format!("{} couldn't start", product().display_name)
    }

    /// The dialog's body: the error, then the data folder on its own line.
    fn body(&self) -> String {
        match &self.data_folder {
            Some(folder) => format!("{}\n\nData folder: {}", self.message, folder.display()),
            None => self.message.clone(),
        }
    }
}

/// Logs `error`, shows it in a native dialog and exits with [`EXIT_CODE`] once the dialog is
/// closed. Call it from `setup` and return `Ok(())`: the dialog needs the event loop that runs
/// after `setup` returns (blocking on it from the main thread would deadlock), and the exit
/// goes through the event loop, so nothing panics or aborts.
pub fn fail(app: &AppHandle, error: StartupError) {
    tracing::error!(
        error = %error.message,
        data_folder = ?error.data_folder,
        "startup failed"
    );
    let handle = app.clone();
    app.dialog()
        .message(error.body())
        .title(StartupError::title())
        .kind(MessageDialogKind::Error)
        .show(move |_| handle.exit(EXIT_CODE));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn body_is_the_message_alone_without_a_folder() {
        let error = StartupError::new("settings.json is not valid JSON");
        assert_eq!(error.body(), "settings.json is not valid JSON");
    }

    #[test]
    fn body_names_the_data_folder_when_known() {
        let folder = Path::new("/tmp/og");
        let error = StartupError::in_folder("schema 8; this build knows 7", folder);
        assert_eq!(
            error.body(),
            format!(
                "schema 8; this build knows 7\n\nData folder: {}",
                folder.display()
            )
        );
    }

    #[test]
    fn title_names_the_product() {
        assert!(StartupError::title().starts_with(product().display_name));
    }
}
