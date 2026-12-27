//! Native chrome: the main window, the app menu, the menu-bar item and launch at login.
//!
//! Closing the window destroys its WebView but keeps the process (and so monitoring)
//! alive in the menu bar. Reopening builds a fresh window; all state lives in the engine.

use recursa_engine::app::AppState;
use std::sync::Arc;
#[cfg(not(target_os = "macos"))]
use tauri::menu::PredefinedMenuItem;
#[cfg(not(windows))]
use tauri::menu::{AboutMetadata, Submenu, SubmenuBuilder};
use tauri::menu::{CheckMenuItem, Menu, MenuItem};
use tauri::tray::TrayIconBuilder;
use tauri::webview::NewWindowResponse;
use tauri::{AppHandle, Emitter, Manager, Url, WebviewUrl, WebviewWindow, WebviewWindowBuilder, Wry};
use tauri_plugin_autostart::ManagerExt;

use crate::MAIN;
pub const SETTINGS: &str = "settings";
/// The menu-bar popover on macOS and the tray popover on Windows: monitoring at a glance (on macOS in place of a menu).
pub const PANEL: &str = "panel";

/// Menu items whose state mirrors the engine or the system.
struct Toggles {
    // Only the tray menu has a Monitoring item; on macOS the panel shows it.
    #[cfg(not(target_os = "macos"))]
    monitor: CheckMenuItem<Wry>,
    login: Vec<CheckMenuItem<Wry>>,
}

/// Build the menus and the menu-bar item, then open the window unless launched hidden.
pub fn install(app: &AppHandle, hidden: bool) -> tauri::Result<()> {
    let login_app = CheckMenuItem::with_id(app, "login", "Open at Login", true, false, None::<&str>)?;
    // Windows has no menu bar: it would be an opaque band over the translucent toolbar. The page carries the shortcuts.
    #[cfg(not(windows))]
    app.set_menu(app_menu(app, &login_app)?)?;
    // macOS: a template glyph in the menu bar; a click of either button opens the monitoring panel. Elsewhere a right click
    // opens the menu, and a left click opens the monitoring panel on Windows and the window on Linux. Windows shows the
    // same glyph, white or black for the taskbar; a Linux panel may be either, so it gets the colour icon.
    let tray = TrayIconBuilder::with_id("recursa").tooltip("Recursa");
    // The glyph is set once the item exists (below).
    #[cfg(target_os = "macos")]
    let tray = tray.on_tray_icon_event(|tray, event| {
        use tauri::tray::{MouseButtonState, TrayIconEvent};
        if let TrayIconEvent::Click { button_state: MouseButtonState::Up, rect, .. } = event {
            toggle_panel(tray.app_handle(), rect);
        }
    });
    #[cfg(not(target_os = "macos"))]
    let (tray, toggles) = {
        let login_tray = CheckMenuItem::with_id(app, "login", "Open at Login", true, false, None::<&str>)?;
        let monitor = CheckMenuItem::with_id(app, "monitor", "Monitoring", true, false, None::<&str>)?;
        let tray_menu = Menu::with_items(
            app,
            &[
                &MenuItem::with_id(app, "open", "Open Recursa", true, None::<&str>)?,
                &PredefinedMenuItem::separator(app)?,
                &monitor,
                &login_tray,
                &PredefinedMenuItem::separator(app)?,
                &PredefinedMenuItem::quit(app, Some("Exit"))?,
            ],
        )?;
        let tray = tray.menu(&tray_menu).show_menu_on_left_click(false);
        #[cfg(windows)]
        let icon = taskbar::glyph(taskbar::is_light())?;
        #[cfg(not(windows))]
        let icon = tauri::image::Image::from_bytes(include_bytes!("../icons/32x32.png"))?;
        let tray = tray.icon(icon).on_tray_icon_event(|tray, event| {
            use tauri::tray::{MouseButton, MouseButtonState, TrayIconEvent};
            match event {
                TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, rect, .. } => {
                    #[cfg(windows)]
                    toggle_panel(tray.app_handle(), rect);
                    #[cfg(not(windows))]
                    {
                        let _ = rect;
                        show_main(tray.app_handle(), None);
                    }
                }
                // A double click opens the window, as a tray icon does on Windows. The first click put the panel up:
                // it goes, and the second click's release, which arrives after this, must not bring it back.
                #[cfg(windows)]
                TrayIconEvent::DoubleClick { button: MouseButton::Left, .. } => {
                    hide_panel(tray.app_handle());
                    show_main(tray.app_handle(), None);
                    // Stamped once the window is up: building a closed window takes longer than the guard, and the
                    // second release is only handled after this returns.
                    *PANEL_BLURRED.lock().unwrap() = Some(std::time::Instant::now());
                }
                _ => {}
            }
        });
        (tray, Toggles { monitor, login: vec![login_app, login_tray] })
    };
    #[cfg(target_os = "macos")]
    let toggles = Toggles { login: vec![login_app] };
    let _tray = tray.build(app)?;
    #[cfg(windows)]
    taskbar::follow(_tray.clone());
    // A template glyph drawn at 18 pt: the image is 36 px for Retina, and an icon given without its density is drawn a
    // point per pixel (capped at the menu bar's 22 pt).
    #[cfg(target_os = "macos")]
    {
        let glyph = tauri::image::Image::from_bytes(include_bytes!("../icons/tray.png"))?;
        let set = tray_icon::Icon::from_rgba_with_scale(glyph.rgba().to_vec(), glyph.width(), glyph.height(), 2.0)
            .map_err(|e| e.to_string())
            .and_then(|icon| match _tray.with_inner_tray_icon(move |t| t.set_icon_templated(Some(icon))) {
                Ok(r) => r.map_err(|e| e.to_string()),
                Err(e) => Err(e.to_string()),
            });
        if let Err(e) = set {
            eprintln!("Couldn't set the menu-bar icon: {e}");
        }
    }
    app.manage(toggles);
    sync_menus(app);
    // Keep the menus and the UI in step with monitoring, whoever changed it.
    let state = app.state::<Arc<AppState>>();
    let mut changes = state.monitor.subscribe();
    let mut ntp = state.ntp_monitor.subscribe();
    let mut border = state.border_monitor.subscribe();
    let handle = app.clone();
    tauri::async_runtime::spawn(async move {
        loop {
            // The Time and Peering monitors are set from Settings too.
            let changed = tokio::select! {
                r = changes.changed() => r,
                r = ntp.changed() => r,
                r = border.changed() => r,
            };
            if changed.is_err() {
                break;
            }
            sync_menus(&handle);
            // Both the main window and Settings show the monitoring state.
            let _ = handle.emit("recursa:monitor", ());
        }
    });
    // The network changed: the UI reads the environment again.
    let mut network = state.network.subscribe();
    let handle = app.clone();
    tauri::async_runtime::spawn(async move {
        while network.changed().await.is_ok() {
            let _ = handle.emit("recursa:network", ());
        }
    });
    app.on_menu_event(|app, event| on_menu(app, event.id().as_ref()));
    #[cfg(target_os = "macos")]
    watch_system_appearance(app);

    if hidden {
        set_dock(app, false);
    } else {
        show_main(app, None);
    }
    Ok(())
}

/// Not built on Windows, where the page carries these accelerators itself: change a non-Mac one here and in
/// `MENU_SHORTCUTS` (web/src/lib/keys.ts).
#[cfg(not(windows))]
fn app_menu(app: &AppHandle, login: &CheckMenuItem<Wry>) -> tauri::Result<Menu<Wry>> {
    let about = AboutMetadata {
        name: Some("Recursa".into()),
        version: Some(format!("{} (build {})", env!("CARGO_PKG_VERSION"), recursa_engine::BUILD)),
        comments: Some("Find the fastest, best-placed DNS resolver for your network.".into()),
        copyright: Some("Copyright © 2026 Brian Morisette".into()),
        // macOS shows credits under the copyright line, and no comments, so the tagline goes here too.
        credits: Some("Find the fastest, best-placed DNS resolver for your network.\n\nFree software under the GNU General Public License, version 3 or later, with no warranty. License and third-party notices: Settings › About.".into()),
        license: Some("GPL-3.0-or-later".into()),
        ..Default::default()
    };
    let item = |id: &str, text: &str, accel: Option<&str>| MenuItem::with_id(app, id, text, true, accel);
    // The view and panel shortcuts, in the terms keys.ts labels them: ⌥⌘ and ⌃⌘ on a Mac; off a Mac Ctrl+Alt is
    // AltGr on many layouts, so the views take Ctrl+Shift and the sidebar Ctrl+Alt.
    let (view_mod, sidebar) =
        if cfg!(target_os = "macos") { ("Alt+CmdOrCtrl", "Ctrl+CmdOrCtrl+S") } else { ("CmdOrCtrl+Shift", "CmdOrCtrl+Alt+S") };
    let view_accel = |key: &str| format!("{view_mod}+{key}");
    // ⌘⌫ is the Finder's delete key; Ctrl+Backspace deletes a word in every Windows text field, so no key there.
    let delete_key = if cfg!(target_os = "macos") { Some("CmdOrCtrl+Backspace") } else { None };
    let recursa = SubmenuBuilder::new(app, "Recursa")
        .about(Some(about))
        .separator()
        .item(&item("settings", "Settings…", Some("CmdOrCtrl+,"))?)
        .item(login)
        .separator();
    // The application-menu items only macOS has; on Windows muda would drop all but Hide and leave the separators.
    #[cfg(target_os = "macos")]
    let recursa = recursa.services().separator().hide().hide_others().show_all().separator();
    let recursa = recursa.quit().build()?;
    let file = SubmenuBuilder::new(app, "File")
        .item(&item("go:/", "New Benchmark", Some("CmdOrCtrl+N"))?)
        .item(&item("run:start", "Start Benchmark", Some("CmdOrCtrl+Enter"))?)
        .item(&item("run:stop", "Stop Benchmark", Some("CmdOrCtrl+."))?)
        .separator()
        .item(&item("export:csv", "Export Samples as CSV…", Some("CmdOrCtrl+Shift+E"))?)
        .item(&item("export:json", "Export Run as JSON…", None)?)
        .separator()
        .item(&item("run:save", "Save Run", Some("CmdOrCtrl+S"))?)
        .item(&item("run:delete", "Delete Run…", delete_key)?)
        .item(&item("runs:clear", "Clear All Runs…", None)?)
        .separator()
        .close_window()
        .build()?;
    // Clipboard items are macOS menu entries; WebView2 handles those keys itself and muda has no Windows versions.
    let edit = SubmenuBuilder::new(app, "Edit");
    #[cfg(target_os = "macos")]
    let edit = edit.undo().redo().separator().cut().copy().paste().select_all().separator();
    let edit = edit.item(&item("find", "Filter…", Some("CmdOrCtrl+F"))?).build()?;
    let view = SubmenuBuilder::new(app, "View")
        .item(&item("go:/", "Benchmark", Some("CmdOrCtrl+1"))?)
        .item(&item("go:/resolvers", "Resolvers", Some("CmdOrCtrl+2"))?)
        .item(&item("go:/reliability", "Reliability", Some("CmdOrCtrl+3"))?)
        .item(&item("go:/method", "Method", Some("CmdOrCtrl+4"))?)
        .item(&item("go:/time", "Time", Some("CmdOrCtrl+5"))?)
        .item(&item("go:/network", "Peering", Some("CmdOrCtrl+6"))?)
        .separator()
        .item(&item("view:overview", "Results Overview", Some(view_accel("1").as_str()))?)
        .item(&item("view:latency", "Latency", Some(view_accel("2").as_str()))?)
        .item(&item("view:path", "Path", Some(view_accel("3").as_str()))?)
        .item(&item("view:cdn", "CDN Mapping", Some(view_accel("4").as_str()))?)
        .item(&item("view:caps", "Capabilities", Some(view_accel("5").as_str()))?)
        .item(&item("view:numbers", "Numbers", Some(view_accel("6").as_str()))?)
        .separator()
        .item(&item("toggle:sidebar", "Toggle Sidebar", Some(sidebar))?)
        .item(&item("toggle:inspector", "Toggle Inspector", Some(view_accel("I").as_str()))?)
        .separator();
    // The predefined Full Screen item acts only on macOS; elsewhere the window toggles it itself.
    #[cfg(target_os = "macos")]
    let view = view.fullscreen();
    #[cfg(not(target_os = "macos"))]
    let view = view.item(&item("fullscreen", "Full Screen", Some("F11"))?);
    let view = view.build()?;
    let window: Submenu<Wry> = SubmenuBuilder::new(app, "Window").minimize().maximize().build()?;
    #[cfg(target_os = "macos")]
    window.set_as_windows_menu_for_nsapp()?;
    Menu::with_items(app, &[&recursa, &file, &edit, &view, &window])
}

pub fn on_menu(app: &AppHandle, id: &str) {
    match id {
        "open" => show_main(app, None),
        #[cfg(not(target_os = "macos"))]
        "monitor" => toggle_monitor(app),
        "login" => toggle_login(app),
        "settings" => show_settings(app, None),
        #[cfg(not(target_os = "macos"))]
        "fullscreen" => {
            if let Some(w) = app.get_webview_window(MAIN) {
                let full = !w.is_fullscreen().unwrap_or(false);
                // The menu bar would stay drawn over a full-screen window; F11 still works while it is hidden.
                #[cfg(not(windows))]
                let _ = if full { w.hide_menu() } else { w.show_menu() };
                let _ = w.set_fullscreen(full);
            }
        }
        // A pick from a context menu the UI asked for (see ipc::context_menu).
        _ if id.starts_with("ctx:") => {
            let _ = app.emit_to(MAIN, "recursa:context", &id[4..]);
        }
        // Everything else happens in the UI; a fresh window opens on the route itself.
        _ => {
            if app.get_webview_window(MAIN).is_some() {
                show_main(app, None);
                let _ = app.emit_to(MAIN, "recursa:menu", id);
            } else {
                show_main(app, id.strip_prefix("go:"));
            }
        }
    }
}

/// Open the Settings window (⌘,), on `section` (a pane id the page knows) when given: one at a time, brought forward if already open.
pub fn show_settings(app: &AppHandle, section: Option<&str>) {
    // A pane id is a short slug; anything else from IPC is ignored rather than spliced into a URL.
    let section =
        section.filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_'));
    if let Some(w) = app.get_webview_window(SETTINGS) {
        if let Some(s) = section {
            let _ = w.eval(format!("location.hash = '{s}'"));
        }
        let _ = w.show();
        let _ = w.set_focus();
        return;
    }
    let url = match section {
        Some(s) => format!("settings#{s}"),
        None => "settings".into(),
    };
    // A sectioned window, sized so no pane scrolls at the default size; it may be resized, not maximized.
    let b = WebviewWindowBuilder::new(app, SETTINGS, WebviewUrl::App(url.into()))
        .title("Settings")
        .inner_size(720.0, 500.0)
        .min_inner_size(640.0, 440.0)
        .resizable(true)
        .minimizable(false)
        .maximizable(false)
        // Its outside links (the GPL) open in the default browser, as the main window's do.
        .on_navigation(keep_inside(app))
        .on_new_window(new_window_to_browser);
    // On macOS 26 and later the section list is on Liquid Glass, which runs to the top of the window under the
    // traffic lights; the page draws its own ground beside it.
    #[cfg(target_os = "macos")]
    let b = if crate::chrome::has_glass() {
        b.transparent(true).initialization_script(GLASS_SCRIPT).title_bar_style(tauri::TitleBarStyle::Overlay).hidden_title(true)
    } else {
        b
    };
    // On Windows 11 from build 22523 the same page sits on the system's Acrylic; its native title bar stays, cleared so
    // the Acrylic runs up through it. Hidden until then, or the accent colour shows while the WebView is built.
    #[cfg(windows)]
    let b = if has_glass() {
        b.transparent(true).background_color(CLEAR).initialization_script(GLASS_SCRIPT).effects(acrylic()).visible(false)
    } else {
        b
    };
    match b.build() {
        Ok(w) => {
            #[cfg(target_os = "macos")]
            crate::chrome::glass(&w, 0.0);
            #[cfg(windows)]
            {
                taskbar::dress(&w);
                if has_glass() {
                    clear_accent(&w, true);
                    let _ = w.show();
                }
            }
            // Off macOS the app menu lands on every new window; a dialog has no use for it. Windows has none.
            #[cfg(not(any(target_os = "macos", windows)))]
            let _ = w.remove_menu();
            let _ = w.set_focus();
        }
        Err(e) => eprintln!("Couldn't open Settings: {e}"),
    }
}

/// Bring the window forward, creating it (optionally on `route`) if it was closed.
pub fn show_main(app: &AppHandle, route: Option<&str>) {
    set_dock(app, true);
    if let Some(w) = app.get_webview_window(MAIN) {
        let _ = w.unminimize();
        let _ = w.show();
        let _ = w.set_focus();
        return;
    }
    match build_main(app, route.unwrap_or("/")) {
        Ok(w) => {
            let _ = w.set_focus();
        }
        Err(e) => eprintln!("Couldn't open the window: {e}"),
    }
}

fn build_main(app: &AppHandle, route: &str) -> tauri::Result<WebviewWindow> {
    let url = WebviewUrl::App(route.trim_start_matches('/').into());
    let b = WebviewWindowBuilder::new(app, MAIN, url)
        .title("Recursa")
        .inner_size(1280.0, 860.0)
        .min_inner_size(720.0, 560.0)
        // Links to the outside world open in the default browser, never in this window.
        .on_navigation(keep_inside(app))
        .on_new_window(new_window_to_browser);
    let b = b.on_page_load(|w, p| {
        if p.event() == tauri::webview::PageLoadEvent::Finished {
            // A new page knows nothing of the window's chrome yet.
            #[cfg(target_os = "macos")]
            crate::chrome::sync(&w, true);
            #[cfg(debug_assertions)]
            if crate::smoke::enabled() {
                crate::smoke::run(&w);
            }
            #[cfg(not(any(target_os = "macos", debug_assertions)))]
            let _ = &w;
        }
    });
    // On macOS 26 and later the page is clear behind the sidebar and a sheet of Liquid Glass shows there.
    #[cfg(target_os = "macos")]
    let b = if crate::chrome::has_glass() { b.transparent(true).initialization_script(GLASS_SCRIPT) } else { b };
    // Windows 11 from build 22523: Acrylic, and the window stays hidden until the accent colour is off its frame, or the
    // accent-coloured title bar shows while the WebView is built. A maximized state restored meanwhile applies on show.
    #[cfg(windows)]
    let b = if has_glass() {
        b.transparent(true).background_color(CLEAR).initialization_script(GLASS_SCRIPT).effects(acrylic()).visible(false)
    } else {
        b
    };
    #[cfg(target_os = "macos")]
    let b =
        b.title_bar_style(tauri::TitleBarStyle::Overlay).hidden_title(true).traffic_light_position(tauri::LogicalPosition::new(18.0, 29.0));
    let w = b.build()?;
    #[cfg(target_os = "macos")]
    crate::chrome::install(&w);
    #[cfg(target_os = "macos")]
    crate::chrome::glass(&w, 0.0);
    #[cfg(windows)]
    {
        hide_caption(&w);
        taskbar::dress(&w);
        if has_glass() {
            keep_restore_on_screen(&w);
            clear_accent(&w, true);
            let _ = w.show();
        }
    }
    Ok(w)
}

/// The main window's title bar draws only its buttons: the sidebar shows the mark and the name right below it. The
/// title stays set, so the taskbar and Alt+Tab still say Recursa.
#[cfg(windows)]
fn hide_caption(w: &WebviewWindow) {
    use windows_sys::Win32::UI::Controls::{SetWindowThemeAttribute, WTA_NONCLIENT, WTA_OPTIONS, WTNCA_NODRAWCAPTION, WTNCA_NODRAWICON};
    let Ok(hwnd) = w.hwnd() else { return };
    let hide = WTNCA_NODRAWCAPTION | WTNCA_NODRAWICON;
    let options = WTA_OPTIONS { dwFlags: hide, dwMask: hide };
    // SAFETY: a live window's handle, and a pointer to a WTA_OPTIONS of the size passed.
    let hr = unsafe { SetWindowThemeAttribute(hwnd.0 as _, WTA_NONCLIENT, (&raw const options).cast(), size_of::<WTA_OPTIONS>() as u32) };
    if hr < 0 {
        eprintln!("Couldn't hide the title bar's caption: HRESULT {hr:#010x}");
    }
}

/// window-state brings a maximized window back where it was before it was maximized, but a save from before
/// patches/tauri-plugin-window-state can hold the maximized corner there (a repeated `Moved` while maximized), and
/// Restore then leaves the title bar above the screen. Such a window is centred on its monitor's work area instead.
/// Only while it is still hidden: moving it drops the maximized state (tao), and `show` applies it again.
#[cfg(windows)]
fn keep_restore_on_screen(w: &WebviewWindow) {
    if !w.is_maximized().unwrap_or(false) {
        return;
    }
    let (Ok(at), Ok(size), Ok(Some(monitor))) = (w.outer_position(), w.outer_size(), w.current_monitor()) else { return };
    let work = monitor.work_area();
    if at.y >= work.position.y {
        return;
    }
    let x = work.position.x + (work.size.width.saturating_sub(size.width) / 2) as i32;
    let y = work.position.y + (work.size.height.saturating_sub(size.height) / 2) as i32;
    let _ = w.set_position(tauri::PhysicalPosition::new(x, y));
    let _ = w.maximize();
}

/// Marks the page as sitting on glass (Liquid Glass, or Acrylic on Windows) before it first paints. A document-start
/// script runs once `<html>` exists in WKWebView, but before it in WebView2, where `document.documentElement` is still
/// null: there the class goes on as soon as the element arrives.
#[cfg(any(target_os = "macos", windows))]
const GLASS_SCRIPT: &str = "(function () {
  var mark = function () { document.documentElement.classList.add('glass'); };
  if (document.documentElement) return mark();
  new MutationObserver(function (_, seen) {
    if (!document.documentElement) return;
    seen.disconnect();
    mark();
  }).observe(document, { childList: true });
})();";

/// Whether the system can put Acrylic behind a window: Windows 11 from build 22523. Older builds stay solid.
#[cfg(windows)]
fn has_glass() -> bool {
    windows_version::OsVersion::current().build >= 22523
}

/// What a window on Acrylic is erased to, so the Acrylic shows wherever the page is clear. Since tauri-runtime-wry 2.14
/// Tauri does this only for windows from its config file; one built in code is never erased and stays solid.
#[cfg(windows)]
const CLEAR: tauri::window::Color = tauri::window::Color(0, 0, 0, 0);

#[cfg(windows)]
fn acrylic() -> tauri::utils::config::WindowEffectsConfig {
    tauri::window::EffectsBuilder::new().effect(tauri::window::Effect::Acrylic).build()
}

/// Keep the accent colour off a window on Acrylic, so the glass runs to its edges as the page's own bars already do:
/// the title bar and the border are drawn with no colour of their own, even where Windows is set to paint them in the
/// accent colour. The caption's text and buttons, Snap Layouts, the rounded corners and the shadow stay as the system
/// draws them. A window with no title bar (the panel) passes `caption: false` and only loses the border.
///
/// Microsoft documents "no colour" for the border only; Windows 11 honours it on the title bar too, though the docs name
/// only the default there. A build that refuses either leaves that part as the system draws it, and logs the failure.
#[cfg(windows)]
fn clear_accent(w: &WebviewWindow, caption: bool) {
    use windows_sys::Win32::Graphics::Dwm::{DWMWA_BORDER_COLOR, DWMWA_CAPTION_COLOR, DWMWA_COLOR_NONE, DwmSetWindowAttribute};
    let Ok(hwnd) = w.hwnd() else { return };
    let none: u32 = DWMWA_COLOR_NONE;
    for (attribute, part) in [(DWMWA_CAPTION_COLOR, "title bar"), (DWMWA_BORDER_COLOR, "border")] {
        if attribute == DWMWA_CAPTION_COLOR && !caption {
            continue;
        }
        // SAFETY: a live window's handle, and a pointer to a COLORREF of the size passed.
        let hr = unsafe { DwmSetWindowAttribute(hwnd.0 as _, attribute as _, (&raw const none).cast(), size_of::<u32>() as u32) };
        if hr < 0 {
            eprintln!("Couldn't clear the accent colour from the {part}: HRESULT {hr:#010x}");
        }
    }
}

/// The panel's width in logical px; its height starts at `PANEL_HEIGHT` and the page then asks for what it needs.
#[cfg(any(target_os = "macos", windows))]
const PANEL_WIDTH: f64 = 360.0;
#[cfg(any(target_os = "macos", windows))]
const PANEL_HEIGHT: f64 = 460.0;

/// The tray glyph's colour on Windows, which doesn't tint a tray icon for the taskbar as macOS does for the menu bar.
/// The taskbar has a theme of its own (Settings > Colors > "Windows mode"), which no window event reports.
#[cfg(windows)]
mod taskbar {
    use std::ptr::null_mut;
    use tauri::image::Image;
    use tauri::{Manager, WebviewWindow};
    use windows_sys::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_NOTIFY, REG_NOTIFY_CHANGE_LAST_SET, RRF_RT_REG_DWORD, RegGetValueW, RegNotifyChangeKeyValue,
        RegOpenKeyExW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{ICON_BIG, ICON_SMALL, SendMessageW, WM_GETICON, WM_SETICON};
    use windows_sys::w;

    const KEY: windows_sys::core::PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize");

    /// Windows without the setting (before 1903) has a dark taskbar.
    pub fn is_light() -> bool {
        let (mut light, mut size) = (0u32, 4u32);
        // SAFETY: a DWORD read into a u32, with its size.
        let got = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                KEY,
                w!("SystemUsesLightTheme"),
                RRF_RT_REG_DWORD,
                null_mut(),
                (&raw mut light).cast(),
                &mut size,
            )
        };
        got == 0 && light != 0
    }

    pub fn glyph(light: bool) -> tauri::Result<Image<'static>> {
        let black = Image::from_bytes(include_bytes!("../icons/tray-windows.png"))?;
        let mut rgba = black.rgba().to_vec();
        if !light {
            rgba.as_chunks_mut::<4>().0.iter_mut().for_each(|p| p[..3].fill(255));
        }
        Ok(Image::new_owned(rgba, black.width(), black.height()))
    }

    /// Show a window on the taskbar as the dial alone, in colours for the taskbar's theme, not as the app icon's tile.
    /// Tauri sets only the small icon; the taskbar asks for the big one, so the same icon is handed over as that too.
    pub fn dress(w: &WebviewWindow) {
        let v = w.clone();
        // On the main thread set_icon takes effect before it returns.
        let _ = w.run_on_main_thread(move || dress_now(&v));
    }

    fn dress_now(w: &WebviewWindow) {
        let png: &[u8] =
            if is_light() { include_bytes!("../icons/taskbar-light.png") } else { include_bytes!("../icons/taskbar-dark.png") };
        let (Ok(icon), Ok(hwnd)) = (Image::from_bytes(png), w.hwnd()) else { return };
        if w.set_icon(icon).is_ok() {
            // SAFETY: a live window's handle; the icon belongs to the window and lasts until the next one is set.
            unsafe {
                let icon = SendMessageW(hwnd.0 as _, WM_GETICON, ICON_SMALL as _, 0);
                SendMessageW(hwnd.0 as _, WM_SETICON, ICON_BIG as _, icon);
            }
        }
    }

    /// Redraw the glyph and the windows' icons whenever the taskbar changes theme.
    pub fn follow(tray: tauri::tray::TrayIcon) {
        std::thread::spawn(move || {
            let mut key: HKEY = null_mut();
            // SAFETY: a constant path and a live out pointer. The key stays open for as long as the app runs.
            if unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, KEY, 0, KEY_NOTIFY, &mut key) } != 0 {
                return;
            }
            let mut shown = None;
            loop {
                let light = is_light();
                if shown != Some(light) && glyph(light).and_then(|g| tray.set_icon(Some(g))).is_ok() {
                    shown = Some(light);
                    tray.app_handle().webview_windows().values().for_each(dress);
                }
                // SAFETY: the key opened above; with no event the call waits for the next change.
                if unsafe { RegNotifyChangeKeyValue(key, 0, REG_NOTIFY_CHANGE_LAST_SET, null_mut(), 0) } != 0 {
                    return;
                }
            }
        });
    }
}

/// The gap between the menu-bar or tray icon and the panel, in logical px.
#[cfg(any(target_os = "macos", windows))]
const PANEL_GAP: f64 = 6.0;

/// How long a new panel's WebView2 takes to start, and to take the focus from the window as it does.
#[cfg(windows)]
const PANEL_SETTLES: std::time::Duration = std::time::Duration::from_secs(1);

/// Whether `w` is the window in front. Its own focus doesn't tell: the WebView inside holds that.
#[cfg(windows)]
fn in_front(w: &WebviewWindow) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
    // SAFETY: no arguments; the handle is only compared.
    w.hwnd().is_ok_and(|h| h.0 as isize == unsafe { GetForegroundWindow() } as isize)
}

/// When the panel last lost focus, or (Windows) a double click on the icon opened the window. A click on the icon while
/// the panel is open blurs (hides) it first and then arrives as a click; that click must close the panel, not open it
/// again. Likewise the release that ends a double click must not bring the panel back over the window it opened.
#[cfg(any(target_os = "macos", windows))]
static PANEL_BLURRED: std::sync::Mutex<Option<std::time::Instant>> = std::sync::Mutex::new(None);

/// The tray icon the panel was last opened from, so the panel can stay anchored to it when its height changes.
#[cfg(windows)]
static PANEL_ICON: std::sync::Mutex<Option<tauri::Rect>> = std::sync::Mutex::new(None);

/// A click on the menu-bar or tray icon: show the panel beside it, or hide it if it is up.
#[cfg(any(target_os = "macos", windows))]
fn toggle_panel(app: &AppHandle, rect: tauri::Rect) {
    let just_hidden = PANEL_BLURRED.lock().unwrap().is_some_and(|t| t.elapsed() < std::time::Duration::from_millis(250));
    if just_hidden {
        return;
    }
    let w = match app.get_webview_window(PANEL) {
        Some(w) => w,
        None => match build_panel(app) {
            Ok(w) => w,
            Err(e) => return eprintln!("Couldn't open the panel: {e}"),
        },
    };
    if w.is_visible().unwrap_or(false) {
        let _ = w.hide();
        return;
    }
    #[cfg(windows)]
    {
        *PANEL_ICON.lock().unwrap() = Some(rect);
    }
    place_panel(app, &w, &rect);
    let _ = w.show();
    let _ = w.set_focus();
}

/// Built once, on the first click, and hidden and shown after that. It stays out of the Dock and the window state.
#[cfg(any(target_os = "macos", windows))]
fn build_panel(app: &AppHandle) -> tauri::Result<WebviewWindow> {
    // On macOS 26 and later, and Windows 11 from build 22523, the page is clear and glass shows behind it.
    #[cfg(target_os = "macos")]
    let glass = crate::chrome::has_glass();
    #[cfg(windows)]
    let glass = has_glass();
    let b = WebviewWindowBuilder::new(app, PANEL, WebviewUrl::App(PANEL.into()))
        .title("Recursa")
        .transparent(glass)
        .initialization_script(if glass { GLASS_SCRIPT } else { "" })
        .inner_size(PANEL_WIDTH, PANEL_HEIGHT)
        .visible(false)
        .decorations(false)
        .resizable(false)
        .minimizable(false)
        .maximizable(false)
        .always_on_top(true)
        .skip_taskbar(true)
        // On Windows 11 the shadow also gives the borderless window its rounded corners.
        .shadow(true)
        .on_navigation(keep_inside(app))
        .on_new_window(new_window_to_browser);
    #[cfg(target_os = "macos")]
    let b = b.visible_on_all_workspaces(true);
    #[cfg(windows)]
    let b = if glass { b.background_color(CLEAR).effects(acrylic()) } else { b };
    let w = b.build()?;
    #[cfg(target_os = "macos")]
    {
        crate::chrome::round(&w, 14.0);
        crate::chrome::glass(&w, 14.0);
    }
    #[cfg(windows)]
    if glass {
        clear_accent(&w, false);
    }
    let p = w.clone();
    #[cfg(windows)]
    let built = std::time::Instant::now();
    // A click elsewhere in that first second is ignored below and sends no second event, so look once it is over.
    #[cfg(windows)]
    {
        let p = w.clone();
        std::thread::spawn(move || {
            std::thread::sleep(PANEL_SETTLES);
            if p.is_visible().unwrap_or(false) && !in_front(&p) {
                let _ = p.hide();
            }
        });
    }
    w.on_window_event(move |event| {
        if let tauri::WindowEvent::Focused(false) = event
            && p.is_visible().unwrap_or(false)
        {
            // A new WebView2 takes the focus from the window as it starts, which is no click elsewhere.
            #[cfg(windows)]
            if built.elapsed() < PANEL_SETTLES {
                return;
            }
            *PANEL_BLURRED.lock().unwrap() = Some(std::time::Instant::now());
            let _ = p.hide();
        }
    });
    Ok(w)
}

/// Put the panel beside the icon, inside the work area of the monitor the icon is on. Below the menu bar on macOS; on
/// Windows on the side of the icon away from the taskbar's edge, centred on it along the bar.
#[cfg(any(target_os = "macos", windows))]
fn place_panel(app: &AppHandle, w: &WebviewWindow, rect: &tauri::Rect) {
    let pos = rect.position.to_physical::<f64>(1.0);
    let size = rect.size.to_physical::<f64>(1.0);
    // The icon's rect is in physical pixels at its screen's scale, but `monitor_from_point` takes points, so on a
    // Retina screen it finds nothing. Match each monitor's physical bounds instead.
    let (cx, cy) = (pos.x + size.width / 2.0, pos.y + size.height / 2.0);
    let Some(monitor) = app.available_monitors().unwrap_or_default().into_iter().find(|m| {
        let (p, s) = (m.position(), m.size());
        let (x, y) = (f64::from(p.x), f64::from(p.y));
        (x..x + f64::from(s.width)).contains(&cx) && (y..y + f64::from(s.height)).contains(&cy)
    }) else {
        return;
    };
    let scale = monitor.scale_factor();
    // The panel's size in this monitor's pixels: the hidden window may last have been on a screen of another scale.
    let win = match (w.outer_size(), w.scale_factor()) {
        (Ok(s), Ok(f)) => (f64::from(s.width) / f * scale, f64::from(s.height) / f * scale),
        _ => (PANEL_WIDTH * scale, PANEL_HEIGHT * scale),
    };
    let area = monitor.work_area();
    let (left, top) = (f64::from(area.position.x), f64::from(area.position.y));
    let (area_w, area_h) = (f64::from(area.size.width), f64::from(area.size.height));
    // Which way the panel opens from the icon, as a step in x and y. The taskbar is the edge where the work area falls
    // shortest of the monitor; with none (hidden, or the icon in the overflow flyout) assume the bottom.
    #[cfg(windows)]
    let (dx, dy) = {
        let (mp, ms) = (monitor.position(), monitor.size());
        let (l, t) = (left - f64::from(mp.x), top - f64::from(mp.y));
        let r = f64::from(mp.x) + f64::from(ms.width) - (left + area_w);
        let b = f64::from(mp.y) + f64::from(ms.height) - (top + area_h);
        let most = l.max(t).max(r).max(b);
        if b >= most {
            (0.0, -1.0)
        } else if t >= most {
            (0.0, 1.0)
        } else if l >= most {
            (1.0, 0.0)
        } else {
            (-1.0, 0.0)
        }
    };
    #[cfg(not(windows))]
    let (dx, dy) = (0.0, 1.0);
    let gap = PANEL_GAP * scale;
    let x = match dx {
        0.0 => pos.x + size.width / 2.0 - win.0 / 2.0,
        d if d > 0.0 => pos.x + size.width + gap,
        _ => pos.x - gap - win.0,
    };
    let y = match dy {
        0.0 => pos.y + size.height / 2.0 - win.1 / 2.0,
        d if d > 0.0 => pos.y + size.height + gap,
        _ => pos.y - gap - win.1,
    };
    let x = x.clamp(left, (left + area_w - win.0).max(left));
    let y = y.clamp(top, (top + area_h - win.1).max(top));
    // Windows reads a physical position as virtual-screen pixels, whatever screen the hidden panel was last on. On macOS
    // it would be read at that screen's scale, so give points.
    #[cfg(windows)]
    let _ = w.set_position(tauri::PhysicalPosition::new(x.round() as i32, y.round() as i32));
    #[cfg(not(windows))]
    let _ = w.set_position(tauri::LogicalPosition::new((x / scale).round(), (y / scale).round()));
}

/// Hide the panel (a no-op where there is none).
pub fn hide_panel(app: &AppHandle) {
    if let Some(w) = app.get_webview_window(PANEL) {
        let _ = w.hide();
    }
}

/// The panel's page asks for the height its content needs, so no tile scrolls unless the screen is short.
pub fn fit_panel(app: &AppHandle, height: f64) {
    #[cfg(any(target_os = "macos", windows))]
    if let Some(w) = app.get_webview_window(PANEL).filter(|_| height.is_finite()) {
        let max = w.current_monitor().ok().flatten().map_or(900.0, |m| m.work_area().size.height as f64 / m.scale_factor() - 24.0);
        let _ = w.set_size(tauri::LogicalSize::new(PANEL_WIDTH, height.clamp(120.0, max.max(120.0))));
        // A new height grows the window down and to the right: set it against the icon again (a bottom taskbar keeps the bottom edge).
        #[cfg(windows)]
        if w.is_visible().unwrap_or(false)
            && let Some(rect) = *PANEL_ICON.lock().unwrap()
        {
            place_panel(app, &w, &rect);
        }
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    let _ = (app, height);
}

/// A window's navigation rule: the app's own pages stay in it, anything else opens in the default browser.
fn keep_inside(app: &AppHandle) -> impl Fn(&Url) -> bool + Send + 'static {
    let dev = dev_url(app);
    move |url| {
        let internal = is_internal(url, dev.as_ref());
        if !internal {
            open_external(url);
        }
        internal
    }
}

/// A page asking for a new window: its link opens in the default browser instead.
fn new_window_to_browser(url: Url, _: tauri::webview::NewWindowFeatures) -> NewWindowResponse<Wry> {
    open_external(&url);
    NewWindowResponse::Deny
}

/// The Vite dev server (`devUrl` in tauri.conf.json), which serves the pages whenever Tauri does, that is in any
/// build without the `custom-protocol` feature (`tauri dev --release` included), not only debug builds.
fn dev_url(app: &AppHandle) -> Option<Url> {
    app.config().build.dev_url.clone().filter(|_| tauri::is_dev())
}

/// The app's own pages: its custom schemes, the hosts Windows serves them on, and `dev`, the dev server's origin.
/// Any other server on this computer, `localhost` included, opens in the browser, not in a Recursa window.
fn is_internal(url: &Url, dev: Option<&Url>) -> bool {
    match (url.scheme(), url.host_str(), url.port()) {
        ("tauri" | "asset" | "ipc", _, _) | ("http" | "https", Some("tauri.localhost" | "ipc.localhost"), None) => true,
        _ => dev.is_some_and(|d| d.origin() == url.origin()),
    }
}

fn open_external(url: &Url) {
    if matches!(url.scheme(), "http" | "https" | "mailto") {
        let _ = open::that_detached(url.as_str());
    }
}

/// A window is gone. The main window's event streams go with it, and the app leaves the
/// Dock once no window is left (Settings can outlive the main window).
pub fn on_window_destroyed(app: &AppHandle, label: &str) {
    // The panel never shows in the Dock, so it neither keeps the app there nor takes it away.
    if label == PANEL {
        return;
    }
    if label == MAIN {
        app.state::<crate::ipc::Streams>().clear();
        watch_run(app);
    }
    let other = if label == MAIN { SETTINGS } else { MAIN };
    if app.get_webview_window(other).is_none() {
        set_dock(app, false);
    }
}

/// The main window's page says when a run ends. With the window closed mid-run nothing would, so wait for the end here and
/// send the same notification, unless the window is open again by then.
fn watch_run(app: &AppHandle) {
    /// The wait in progress: closing the window twice in one run must not notify twice.
    static WATCH: std::sync::Mutex<Option<tauri::async_runtime::JoinHandle<()>>> = std::sync::Mutex::new(None);
    let state = app.state::<Arc<AppState>>();
    let id = state.active_run.lock().unwrap().clone();
    let Some(run) = id.and_then(|id| state.run_handle(&id)) else { return };
    let handle = app.clone();
    let task = tauri::async_runtime::spawn(async move {
        let (mut events, _) = run.subscribe();
        while run.state().status == "running" {
            if let Err(tokio::sync::broadcast::error::RecvError::Closed) = events.recv().await {
                return;
            }
        }
        if handle.get_webview_window(MAIN).is_some() {
            return;
        }
        let (title, n) = {
            let s = run.state();
            let resolvers: std::collections::HashSet<&str> = s.targets.iter().map(|t| t.resolver_id.as_str()).collect();
            (if s.status == "cancelled" { "Benchmark stopped" } else { "Benchmark finished" }, resolvers.len())
        };
        let body = format!("Results for {n} resolver{} are ready.", if n == 1 { "" } else { "s" });
        crate::ipc::notify(handle, title.into(), body);
    });
    if let Some(old) = WATCH.lock().unwrap().replace(task) {
        old.abort();
    }
}

fn set_dock(app: &AppHandle, visible: bool) {
    #[cfg(target_os = "macos")]
    {
        use tauri::ActivationPolicy::{Accessory, Regular};
        let _ = app.set_activation_policy(if visible { Regular } else { Accessory });
        if visible {
            // A Dock tile that comes back starts from the bundle's icon: set it again.
            DOCK_TILE.store(0, std::sync::atomic::Ordering::Relaxed);
            sync_dock_icon(app);
        }
    }
    #[cfg(not(target_os = "macos"))]
    let _ = (app, visible);
}

/// The Dock tile `sync_dock_icon` last set: 0 none (the bundle's), 1 Paper, 2 Slate.
#[cfg(target_os = "macos")]
static DOCK_TILE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

/// The Dock icon follows the system appearance: the Paper tile in light mode, the Slate tile
/// (the bundle's icon) in dark. Finder keeps showing the bundle's icon.
pub fn sync_dock_icon(app: &AppHandle) {
    #[cfg(target_os = "macos")]
    let _ = app.run_on_main_thread(|| {
        use objc2::AnyThread;
        use objc2_app_kit::{NSAppearanceNameAqua, NSAppearanceNameDarkAqua, NSApplication, NSImage};
        use objc2_foundation::{NSArray, NSData, NSUserDefaults, ns_string};
        use std::sync::atomic::Ordering;
        let Some(mtm) = objc2::MainThreadMarker::new() else { return };
        let ns = NSApplication::sharedApplication(mtm);
        // With no theme picked in Settings the app's appearance is the system's. A picked theme sets the whole app's
        // appearance, so then the system's setting is read ("Dark", or none in light mode); the Dock stays in it.
        let dark = if ns.appearance().is_none() {
            let (light, dark) = unsafe { (NSAppearanceNameAqua, NSAppearanceNameDarkAqua) };
            let best = ns.effectiveAppearance().bestMatchFromAppearancesWithNames(&NSArray::from_slice(&[light, dark]));
            best.is_some_and(|name| &*name == dark)
        } else {
            NSUserDefaults::standardUserDefaults()
                .stringForKey(ns_string!("AppleInterfaceStyle"))
                .is_some_and(|s| s.isEqualToString(ns_string!("Dark")))
        };
        let tile = if dark { 2 } else { 1 };
        if DOCK_TILE.swap(tile, Ordering::Relaxed) == tile {
            return;
        }
        let png: &[u8] = if dark { include_bytes!("../icons/icon.png") } else { include_bytes!("../icons/icon-light.png") };
        if let Some(image) = NSImage::initWithData(NSImage::alloc(), &NSData::with_bytes(png)) {
            unsafe { ns.setApplicationIconImage(Some(&image)) };
        }
    });
    #[cfg(not(target_os = "macos"))]
    let _ = app;
}

/// With a theme picked in Settings the app keeps its appearance when the system's changes, so no window reports a
/// theme change: the system's own notice brings the Dock icon along. It is read again a moment later in case the
/// setting is written after the notice goes out. Kept for the life of the app.
#[cfg(target_os = "macos")]
fn watch_system_appearance(app: &AppHandle) {
    use objc2_foundation::{NSDistributedNotificationCenter, NSNotification, ns_string};
    let app = app.clone();
    let block = block2::RcBlock::new(move |_: std::ptr::NonNull<NSNotification>| {
        sync_dock_icon(&app);
        let app = app.clone();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(500));
            sync_dock_icon(&app);
        });
    });
    let token = unsafe {
        NSDistributedNotificationCenter::defaultCenter().addObserverForName_object_queue_usingBlock(
            Some(ns_string!("AppleInterfaceThemeChangedNotification")),
            None,
            None,
            &block,
        )
    };
    std::mem::forget(token);
}

#[cfg(not(target_os = "macos"))]
fn toggle_monitor(app: &AppHandle) {
    let state = app.state::<Arc<AppState>>();
    let mut cfg = state.monitor.borrow().clone();
    cfg.enabled = !cfg.enabled;
    state.set_monitor(cfg);
}

fn toggle_login(app: &AppHandle) {
    let on = login_enabled(app);
    if let Err(e) = set_login(app, !on) {
        eprintln!("Couldn't change Open at Login: {e}");
    }
}

pub fn login_enabled(app: &AppHandle) -> bool {
    app.autolaunch().is_enabled().unwrap_or(false)
}

/// Turn Open at Login on or off; returns the state it ended up in.
pub fn set_login(app: &AppHandle, on: bool) -> Result<bool, String> {
    let launcher = app.autolaunch();
    let result = if on { launcher.enable() } else { launcher.disable() };
    sync_menus(app);
    result.map_err(|e| e.to_string())?;
    Ok(login_enabled(app))
}

/// Make the check items match the monitoring config and the login item.
fn sync_menus(app: &AppHandle) {
    let Some(t) = app.try_state::<Toggles>() else { return };
    #[cfg(not(target_os = "macos"))]
    {
        let cfg = app.state::<Arc<AppState>>().monitor.borrow().clone();
        let _ = t.monitor.set_checked(cfg.enabled);
        let _ = t.monitor.set_text(if cfg.enabled { format!("Monitoring Every {} min", cfg.interval_min) } else { "Monitoring".into() });
    }
    let login = login_enabled(app);
    for item in &t.login {
        let _ = item.set_checked(login);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_apps_own_pages_stay_in_its_windows() {
        let dev = Url::parse("http://localhost:5173").unwrap();
        let internal = |u: &str, dev: Option<&Url>| is_internal(&Url::parse(u).unwrap(), dev);
        assert!(internal("tauri://localhost/runs", None));
        assert!(internal("http://tauri.localhost/settings", None));
        assert!(!internal("http://localhost:8080/", Some(&dev)));
        assert!(!internal("http://tauri.localhost:8080/", None));
        assert!(!internal("https://example.com/", None));
        assert!(internal("http://localhost:5173/runs", Some(&dev)));
        assert!(!internal("http://localhost:5173/runs", None));
    }
}
