//! The UI's transport in the desktop app: Tauri commands in place of HTTP, SSE and
//! download links. REST calls go through the same [`AppState::call`] the HTTP server uses.

use recursa_engine::app::{ApiError, AppState};
use serde::Deserialize;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tauri::async_runtime::JoinHandle;
use tauri::ipc::{Channel, InvokeResponseBody, Response};
#[cfg(desktop)]
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::{AppHandle, State, WebviewWindow};
#[cfg(desktop)]
use tauri::{Emitter, Manager};
use tauri_plugin_dialog::DialogExt;
#[cfg(not(windows))]
use tauri_plugin_dialog::{MessageDialogButtons, MessageDialogKind};
use tokio::sync::broadcast::error::RecvError;

#[cfg(desktop)]
use crate::MAIN;

type App<'a> = State<'a, Arc<AppState>>;

/// One REST call: same method, path and body as the HTTP API.
#[tauri::command]
pub async fn api(app: App<'_>, method: String, path: String, body: Option<Value>) -> Result<Response, ApiError> {
    #[cfg(debug_assertions)]
    let started = std::time::Instant::now();
    let result = app.call(&method, &path, body.unwrap_or_default()).await;
    #[cfg(debug_assertions)]
    eprintln!(
        "[ipc] {method} {path} → {} in {:.1} ms",
        result.as_ref().map_or_else(|e| e.status, |_| 200),
        started.elapsed().as_secs_f64() * 1e3
    );
    // The engine's JSON text goes to the UI as is, without being parsed again here.
    result.map(Response::new)
}

/// Live event forwarders, by channel id.
#[derive(Default)]
pub struct Streams(Mutex<HashMap<u32, JoinHandle<()>>>);

impl Streams {
    /// Stop every forwarder (the window that owned the channels is gone).
    #[cfg(desktop)]
    pub fn clear(&self) {
        for (_, task) in self.0.lock().unwrap().drain() {
            task.abort();
        }
    }
}

/// Follow a live run: a snapshot, then every event, with the same `seq` semantics as SSE.
/// Async so the snapshot (the whole run so far) is serialized off the main thread.
#[tauri::command]
pub async fn subscribe(app: App<'_>, streams: State<'_, Streams>, run_id: String, on_event: Channel) -> Result<u32, ApiError> {
    let h = app.run_handle(&run_id).ok_or_else(|| ApiError::new(404, "Run is not live."))?;
    let (mut rx, snapshot) = h.subscribe();
    drop(h);
    let id = on_event.id();
    let task = tauri::async_runtime::spawn(async move {
        let mut msg = snapshot;
        // A failed send means the webview is gone.
        while on_event.send(InvokeResponseBody::Json(msg)).is_ok() {
            msg = match rx.recv().await {
                Ok(s) => s.to_string(),
                // A lagging client gets told to resync from a fresh snapshot.
                Err(RecvError::Lagged(_)) => r#"{"type":"resync"}"#.into(),
                // The run was evicted from memory: the UI fetches it instead.
                Err(RecvError::Closed) => {
                    let _ = on_event.send(InvokeResponseBody::Json(r#"{"type":"end"}"#.into()));
                    break;
                }
            };
        }
    });
    if let Some(old) = streams.0.lock().unwrap().insert(id, task) {
        old.abort();
    }
    Ok(id)
}

#[tauri::command]
pub fn unsubscribe(streams: State<'_, Streams>, id: u32) {
    if let Some(task) = streams.0.lock().unwrap().remove(&id) {
        task.abort();
    }
}

/// Ask before something destructive. WKWebView has no `window.confirm`, so this is a
/// native alert sheet instead, on the window that asks.
#[cfg(not(windows))]
#[tauri::command]
pub async fn confirm(window: WebviewWindow, message: String, ok: String) -> bool {
    let dialog = window
        .dialog()
        .message(message)
        .kind(MessageDialogKind::Warning)
        .buttons(MessageDialogButtons::OkCancelCustom(ok, "Cancel".into()));
    #[cfg(desktop)]
    let dialog = dialog.parent(&window);
    let (tx, rx) = tokio::sync::oneshot::channel();
    dialog.show(move |yes| {
        let _ = tx.send(yes);
    });
    rx.await.unwrap_or(false)
}

/// Windows makes the first button the default, so Cancel goes first and Enter deletes nothing. The dialog plugin can't
/// be used for that: it reports Escape as a press of the second button.
#[cfg(windows)]
#[tauri::command]
pub async fn confirm(window: WebviewWindow, message: String, ok: String) -> bool {
    let answer = rfd::AsyncMessageDialog::new()
        .set_title("Recursa")
        .set_description(message)
        .set_level(rfd::MessageLevel::Warning)
        .set_buttons(rfd::MessageButtons::OkCancelCustom("Cancel".into(), ok.clone()))
        .set_parent(&window)
        .show()
        .await;
    answer == rfd::MessageDialogResult::Custom(ok)
}

/// Save a run through the native save panel. Returns the file name, or null if cancelled.
#[tauri::command]
pub async fn export_run(handle: AppHandle, app: App<'_>, id: String, format: String) -> Result<Option<String>, ApiError> {
    #[cfg(mobile)]
    {
        let _ = (handle, app, id, format);
        Err(ApiError::new(501, "Export isn't available on this platform yet."))
    }
    #[cfg(desktop)]
    {
        let csv = format == "csv";
        let x = app.export(&id, csv).ok_or_else(|| ApiError::new(404, "No such run."))?;
        export_dialog(handle, csv, x).await
    }
}

#[cfg(desktop)]
async fn export_dialog(handle: AppHandle, csv: bool, x: recursa_engine::app::Export) -> Result<Option<String>, ApiError> {
    let (label, ext) = if csv { ("CSV", "csv") } else { ("JSON", "json") };
    let mut dialog = handle.dialog().file().set_file_name(&x.filename).add_filter(label, &[ext]);
    if let Some(w) = handle.get_webview_window(MAIN) {
        dialog = dialog.set_parent(&w);
    }
    let (tx, rx) = tokio::sync::oneshot::channel();
    dialog.save_file(move |p| {
        let _ = tx.send(p);
    });
    let Some(path) = rx.await.ok().flatten() else { return Ok(None) };
    let path = path.into_path().map_err(|e| ApiError::new(500, e.to_string()))?;
    std::fs::write(&path, x.body).map_err(|e| ApiError::new(500, format!("Couldn't save the file: {e}.")))?;
    Ok(Some(path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()))
}

/// A system notification: a run finished while Recursa was in the background.
#[tauri::command]
pub fn notify(handle: AppHandle, title: String, body: String) {
    use tauri_plugin_notification::NotificationExt;
    if let Err(e) = handle.notification().builder().title(title).body(body).show() {
        eprintln!("Couldn't show a notification: {e}");
    }
}

/// Async, and handed to the event loop: a synchronous command runs inside the webview's message callback on the
/// main thread, where a window built on Windows never finishes.
#[cfg(desktop)]
#[tauri::command]
pub async fn open_settings(handle: AppHandle, section: Option<String>) {
    let app = handle.clone();
    let _ = handle.run_on_main_thread(move || {
        crate::shell::hide_panel(&app);
        crate::shell::show_settings(&app, section.as_deref());
    });
}

#[cfg(mobile)]
#[tauri::command]
pub fn open_settings(_handle: AppHandle, _section: Option<String>) {}

/// Open the main window from the panel, on `route` (a path of lowercase letters, digits, `/` and `-`) when given.
#[cfg(desktop)]
#[tauri::command]
pub async fn open_main(handle: AppHandle, route: Option<String>) {
    let route =
        route.filter(|r| r.starts_with('/') && r.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'/' || b == b'-'));
    let app = handle.clone();
    let _ = handle.run_on_main_thread(move || {
        crate::shell::hide_panel(&app);
        if app.get_webview_window(MAIN).is_some() {
            crate::shell::show_main(&app, None);
            if let Some(r) = &route {
                let _ = app.emit_to(MAIN, "recursa:menu", format!("go:{r}"));
            }
        } else {
            crate::shell::show_main(&app, route.as_deref());
        }
    });
}

#[cfg(mobile)]
#[tauri::command]
pub fn open_main(_handle: AppHandle, _route: Option<String>) {}

/// A shortcut the page handles where the window has no menu bar (Windows) for a command the app carries out itself:
/// only `settings` and `fullscreen`, run as the menu item would.
#[cfg(desktop)]
#[tauri::command]
pub async fn menu_command(handle: AppHandle, id: String) {
    if matches!(id.as_str(), "settings" | "fullscreen") {
        let app = handle.clone();
        let _ = handle.run_on_main_thread(move || crate::shell::on_menu(&app, &id));
    }
}

#[cfg(mobile)]
#[tauri::command]
pub fn menu_command(_handle: AppHandle, _id: String) {}

#[cfg(desktop)]
#[tauri::command]
pub fn quit(handle: AppHandle) {
    handle.exit(0);
}

#[cfg(mobile)]
#[tauri::command]
pub fn quit(_handle: AppHandle) {}

/// The panel's Escape: hide it.
#[cfg(desktop)]
#[tauri::command]
pub fn hide_panel(handle: AppHandle) {
    crate::shell::hide_panel(&handle);
}

#[cfg(mobile)]
#[tauri::command]
pub fn hide_panel(_handle: AppHandle) {}

/// The panel's page reports the height its content needs, in CSS px.
#[cfg(desktop)]
#[tauri::command]
pub fn fit_panel(handle: AppHandle, height: f64) {
    crate::shell::fit_panel(&handle, height);
}

#[cfg(mobile)]
#[tauri::command]
pub fn fit_panel(_handle: AppHandle, _height: f64) {}

/// The window takes the theme picked in Settings (`None` follows the system), so its native glass
/// matches what the page draws on it.
#[cfg(desktop)]
#[tauri::command]
pub fn set_theme(window: tauri::WebviewWindow, theme: Option<String>) {
    let _ = window.set_theme(match theme.as_deref() {
        Some("light") => Some(tauri::Theme::Light),
        Some("dark") => Some(tauri::Theme::Dark),
        _ => None,
    });
}

#[cfg(mobile)]
#[tauri::command]
pub fn set_theme(_theme: Option<String>) {}

#[cfg(desktop)]
#[tauri::command]
pub fn get_login(handle: AppHandle) -> bool {
    crate::shell::login_enabled(&handle)
}

#[cfg(mobile)]
#[tauri::command]
pub fn get_login(_handle: AppHandle) -> bool {
    false
}

#[cfg(desktop)]
#[tauri::command]
pub fn set_login(handle: AppHandle, enabled: bool) -> Result<bool, String> {
    crate::shell::set_login(&handle, enabled)
}

#[cfg(mobile)]
#[tauri::command]
pub fn set_login(_handle: AppHandle, _enabled: bool) -> Result<bool, String> {
    Err("Launch at login isn't available on iOS.".into())
}

#[derive(Deserialize)]
#[cfg_attr(mobile, allow(dead_code))]
pub(crate) struct MenuEntry {
    id: String,
    label: String,
    enabled: bool,
}

/// Pop up a native menu at the pointer. A pick comes back to the window as an
/// `recursa:context` event carrying "<seq>:<id>"; dismissing it sends nothing.
#[cfg(desktop)]
#[tauri::command]
pub fn context_menu(window: WebviewWindow, seq: u32, items: Vec<MenuEntry>) -> Result<(), String> {
    let app = window.app_handle();
    let menu = Menu::new(app).map_err(|e| e.to_string())?;
    for i in items {
        let r = if i.id == "-" {
            menu.append(&PredefinedMenuItem::separator(app).map_err(|e| e.to_string())?)
        } else {
            let item =
                MenuItem::with_id(app, format!("ctx:{seq}:{}", i.id), i.label, i.enabled, None::<&str>).map_err(|e| e.to_string())?;
            menu.append(&item)
        };
        r.map_err(|e| e.to_string())?;
    }
    window.popup_menu(&menu).map_err(|e| e.to_string())
}

#[cfg(mobile)]
#[tauri::command]
pub fn context_menu(_window: WebviewWindow, _seq: u32, _items: Vec<MenuEntry>) -> Result<(), String> {
    Err("Native menus aren't available here.".into())
}

/// Put text on the general pasteboard. A pick from a native menu isn't a user gesture
/// the WebView accepts for its own clipboard API.
#[tauri::command]
pub fn copy_text(app: tauri::AppHandle, text: String) -> Result<(), String> {
    use tauri_plugin_clipboard_manager::ClipboardExt;
    app.clipboard().write_text(text).map_err(|e| e.to_string())
}
