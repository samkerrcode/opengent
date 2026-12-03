//! WebView2 hardening on the live webview: subframe navigation guard (wry hooks only the
//! top-level `NavigationStarting`), external URI schemes cancelled, renderer crash recovery,
//! the `RTC*` globals deleted in every frame, and a check that the browser process really
//! got the dead-end proxy arguments.

use tauri::Url;
use webview2_com::Microsoft::Web::WebView2::Win32::{
    ICoreWebView2, ICoreWebView2Controller, ICoreWebView2Frame, ICoreWebView2Frame2,
    ICoreWebView2Frame7, ICoreWebView2_18, ICoreWebView2_4, COREWEBVIEW2_PROCESS_FAILED_KIND,
    COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED,
    COREWEBVIEW2_PROCESS_FAILED_KIND_FRAME_RENDER_PROCESS_EXITED,
    COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED,
};
use webview2_com::{
    take_pwstr, AddScriptToExecuteOnDocumentCreatedCompletedHandler,
    FrameChildFrameCreatedEventHandler, FrameCreatedEventHandler,
    FrameNavigationStartingEventHandler, LaunchingExternalUriSchemeEventHandler,
    ProcessFailedEventHandler,
};
use windows::core::{Interface, HSTRING, PWSTR};
use windows::Wdk::System::Threading::{NtQueryInformationProcess, ProcessCommandLineInformation};
use windows::Win32::Foundation::{CloseHandle, E_FAIL, HANDLE, UNICODE_STRING};
use windows::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};

use super::{log_blocked, navigation_allowed, webview2_args, Isolation};

/// Deletes every WebRTC global. WebView2 runs document-created scripts in every frame,
/// including sandboxed and `srcdoc` children, and a sandboxed frame can't borrow a clean
/// constructor from another frame (they are cross-origin to each other). Applied to the app's
/// own frame too, matching macOS, where the preference covers the whole webview.
const REMOVE_WEBRTC: &str = r"(() => {
  for (const key of Object.getOwnPropertyNames(window)) {
    if (/^(webkit)?RTC/.test(key)) {
      try { delete window[key]; } catch (_) {}
    }
  }
})();";

/// Installs everything on the live webview and publishes the startup status. Runs on the
/// main thread, from `with_webview`.
pub fn install(
    controller: &ICoreWebView2Controller,
    dev_url: Option<Url>,
    expected_args: &str,
    isolation: Isolation,
) {
    // SAFETY: COM calls on the webview's own (main) thread.
    match unsafe { install_hooks(controller, dev_url, expected_args, &isolation) } {
        Ok(webview) => unsafe { remove_webrtc(&webview, isolation) },
        Err(reason) => isolation.publish(Err(reason)),
    }
}

unsafe fn install_hooks(
    controller: &ICoreWebView2Controller,
    dev_url: Option<Url>,
    expected_args: &str,
    isolation: &Isolation,
) -> Result<ICoreWebView2, String> {
    let webview = controller
        .CoreWebView2()
        .map_err(|e| format!("could not reach the WebView2 webview: {e}"))?;
    let mut token = 0i64;

    // Navigation guard on every subframe, nested ones included.
    let webview4: ICoreWebView2_4 = webview
        .cast()
        .map_err(|e| format!("this WebView2 runtime can't report new frames: {e}"))?;
    let isolation_ = isolation.clone();
    webview4
        .add_FrameCreated(
            &FrameCreatedEventHandler::create(Box::new(move |_, args| {
                if let Some(args) = args {
                    guard_frame(&args.Frame()?, dev_url.clone(), isolation_.clone());
                }
                Ok(())
            })),
            &mut token,
        )
        .map_err(|e| format!("could not hook frame creation: {e}"))?;

    // `mailto:` and other external handlers never launch from the webview.
    let webview18: ICoreWebView2_18 = webview
        .cast()
        .map_err(|e| format!("this WebView2 runtime can't intercept external schemes: {e}"))?;
    webview18
        .add_LaunchingExternalUriScheme(
            &LaunchingExternalUriSchemeEventHandler::create(Box::new(|_, args| {
                if let Some(args) = args {
                    args.SetCancel(true)?;
                    tracing::warn!("blocked an external URI scheme launch from the webview");
                }
                Ok(())
            })),
            &mut token,
        )
        .map_err(|e| format!("could not hook external scheme launches: {e}"))?;

    webview
        .add_ProcessFailed(
            &ProcessFailedEventHandler::create(Box::new(|sender, args| {
                let (Some(webview), Some(args)) = (sender, args) else {
                    return Ok(());
                };
                let mut kind = COREWEBVIEW2_PROCESS_FAILED_KIND::default();
                args.ProcessFailedKind(&mut kind)?;
                on_process_failed(&webview, kind);
                Ok(())
            })),
            &mut token,
        )
        .map_err(|e| format!("could not hook process failures: {e}"))?;

    let mut pid = 0u32;
    webview
        .BrowserProcessId(&mut pid)
        .map_err(|e| format!("could not find the WebView2 browser process: {e}"))?;
    let command_line = process_command_line(pid)
        .map_err(|e| format!("could not read the WebView2 browser process arguments: {e}"))?;
    webview2_args::verify_command_line(&command_line, expected_args)?;

    Ok(webview)
}

/// Hooks one frame's navigations, and the frames it creates. A frame that can't be hooked
/// makes isolation unavailable from then on: it already exists and can't be stopped here.
fn guard_frame(frame: &ICoreWebView2Frame, dev_url: Option<Url>, isolation: Isolation) {
    // SAFETY: COM calls on the webview's thread, inside its event callback.
    if let Err(err) = unsafe { try_guard_frame(frame, dev_url, isolation.clone()) } {
        isolation.revoke(format!("a frame could not be guarded: {err}"));
    }
}

unsafe fn try_guard_frame(
    frame: &ICoreWebView2Frame,
    dev_url: Option<Url>,
    isolation: Isolation,
) -> windows::core::Result<()> {
    let mut token = 0i64;
    let frame2: ICoreWebView2Frame2 = frame.cast()?;
    let guard_dev_url = dev_url.clone();
    frame2.add_NavigationStarting(
        &FrameNavigationStartingEventHandler::create(Box::new(move |_, args| {
            let Some(args) = args else { return Ok(()) };
            let mut uri = PWSTR::null();
            args.Uri(&mut uri)?;
            let uri = take_pwstr(uri);
            match Url::parse(&uri) {
                Ok(url) if navigation_allowed(&url, guard_dev_url.as_ref()) => {}
                Ok(url) => {
                    log_blocked(&url);
                    args.SetCancel(true)?;
                }
                Err(_) => {
                    tracing::warn!("blocked a frame navigation to an unparsable URL");
                    args.SetCancel(true)?;
                }
            }
            Ok(())
        })),
        &mut token,
    )?;
    let frame7: ICoreWebView2Frame7 = frame.cast()?;
    frame7.add_FrameCreated(
        &FrameChildFrameCreatedEventHandler::create(Box::new(move |_, args| {
            if let Some(args) = args {
                guard_frame(&args.Frame()?, dev_url.clone(), isolation.clone());
            }
            Ok(())
        })),
        &mut token,
    )
}

/// Reloads the app page when its renderer died; every canvas went with it, and the reloaded
/// page starts none on its own. A frame's own renderer exiting leaves the app page intact.
unsafe fn on_process_failed(webview: &ICoreWebView2, kind: COREWEBVIEW2_PROCESS_FAILED_KIND) {
    match kind {
        COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED => {
            tracing::warn!("web content process ended; reloading the app page");
            if let Err(err) = webview.Reload() {
                tracing::error!(error = %err, "could not reload the app page");
            }
        }
        COREWEBVIEW2_PROCESS_FAILED_KIND_FRAME_RENDER_PROCESS_EXITED => {
            tracing::warn!("a frame's web content process ended; the app page is unaffected");
        }
        COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED => {
            tracing::error!("the WebView2 browser process ended; restart the app");
        }
        other => tracing::warn!(kind = other.0, "a WebView2 process failed"),
    }
}

/// Adds [`REMOVE_WEBRTC`] and publishes the startup status once WebView2 confirms it.
unsafe fn remove_webrtc(webview: &ICoreWebView2, isolation: Isolation) {
    let on_added = isolation.clone();
    let handler =
        AddScriptToExecuteOnDocumentCreatedCompletedHandler::create(Box::new(move |result, _| {
            on_added.publish(
                result.map_err(|e| format!("could not install the WebRTC removal script: {e}")),
            );
            Ok(())
        }));
    if let Err(err) =
        webview.AddScriptToExecuteOnDocumentCreated(&HSTRING::from(REMOVE_WEBRTC), &handler)
    {
        isolation.publish(Err(format!(
            "could not install the WebRTC removal script: {err}"
        )));
    }
}

/// The command line of another process of the same user (`ProcessCommandLineInformation`,
/// Windows 8.1+).
unsafe fn process_command_line(pid: u32) -> windows::core::Result<String> {
    struct Handle(HANDLE);
    impl Drop for Handle {
        fn drop(&mut self) {
            // SAFETY: the handle came from `OpenProcess` and is closed once.
            let _ = unsafe { CloseHandle(self.0) };
        }
    }
    let process = Handle(OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid)?);

    let mut needed = 0u32;
    // Sizing call: fails with STATUS_INFO_LENGTH_MISMATCH and reports the size.
    let sizing = NtQueryInformationProcess(
        process.0,
        ProcessCommandLineInformation,
        std::ptr::null_mut(),
        0,
        &mut needed,
    );
    if (needed as usize) < size_of::<UNICODE_STRING>() {
        sizing.ok()?;
        return Err(windows::core::Error::new(
            E_FAIL,
            "no command line size reported",
        ));
    }
    // u64 elements keep the buffer aligned for the UNICODE_STRING header.
    let mut buffer = vec![0u64; (needed as usize).div_ceil(size_of::<u64>())];
    NtQueryInformationProcess(
        process.0,
        ProcessCommandLineInformation,
        buffer.as_mut_ptr().cast(),
        (buffer.len() * size_of::<u64>()) as u32,
        &mut needed,
    )
    .ok()?;
    let header = &*buffer.as_ptr().cast::<UNICODE_STRING>();
    if header.Buffer.is_null() {
        return Ok(String::new());
    }
    let units = std::slice::from_raw_parts(header.Buffer.0, usize::from(header.Length) / 2);
    Ok(String::from_utf16_lossy(units))
}
