//! StarBox desktop: a native window around the same local server + UI
//! the CLI binary serves. No browser, no account, state stays in
//! ~/.starbox exactly as before.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod update;

use std::sync::mpsc;
use std::time::Duration;
use tauri::menu::{MenuBuilder, MenuItemBuilder, PredefinedMenuItem, SubmenuBuilder};
use tauri::{Manager, WebviewUrl, WebviewWindowBuilder};

fn item(app: &tauri::App, id: &str, label: &str, accel: Option<&str>) -> tauri::Result<tauri::menu::MenuItem<tauri::Wry>> {
    let mut b = MenuItemBuilder::with_id(id, label);
    if let Some(a) = accel {
        b = b.accelerator(a);
    }
    b.build(app)
}

fn build_menu(app: &tauri::App) -> tauri::Result<tauri::menu::Menu<tauri::Wry>> {
    let mut menu = MenuBuilder::new(app);

    // macOS gets the standard app-name submenu; Windows and Linux use File.
    #[cfg(target_os = "macos")]
    {
        let app_menu = SubmenuBuilder::new(app, "StarBox")
            .item(&PredefinedMenuItem::about(app, Some("About StarBox"), None)?)
            .separator()
            .item(&PredefinedMenuItem::services(app, None)?)
            .separator()
            .item(&PredefinedMenuItem::hide(app, None)?)
            .item(&PredefinedMenuItem::hide_others(app, None)?)
            .item(&PredefinedMenuItem::show_all(app, None)?)
            .separator()
            .item(&PredefinedMenuItem::quit(app, None)?)
            .build()?;
        menu = menu.item(&app_menu);
    }

    let mut file = SubmenuBuilder::new(app, "File")
        .item(&item(app, "refresh", "Refresh Stars", Some("CmdOrCtrl+R"))?)
        .separator()
        .item(&item(app, "export-md", "Export Markdown…", Some("CmdOrCtrl+Shift+E"))?)
        .item(&item(app, "export-json", "Export JSON…", Some("CmdOrCtrl+E"))?)
        .item(&item(app, "import-json", "Import JSON…", Some("CmdOrCtrl+Shift+I"))?)
        .separator();
    #[cfg(target_os = "macos")]
    {
        file = file.item(&PredefinedMenuItem::close_window(app, None)?);
    }
    #[cfg(not(target_os = "macos"))]
    {
        file = file.item(&item(app, "quit", "Quit", Some("CmdOrCtrl+Q"))?);
    }
    let file_menu = file.build()?;
    menu = menu.item(&file_menu);

    // Undo/Redo are macOS-only in Tauri; clipboard items work everywhere.
    #[cfg(target_os = "macos")]
    let edit = SubmenuBuilder::new(app, "Edit")
        .item(&PredefinedMenuItem::undo(app, None)?)
        .item(&PredefinedMenuItem::redo(app, None)?)
        .separator();
    #[cfg(not(target_os = "macos"))]
    let edit = SubmenuBuilder::new(app, "Edit");
    let edit_menu = edit
        .item(&PredefinedMenuItem::cut(app, None)?)
        .item(&PredefinedMenuItem::copy(app, None)?)
        .item(&PredefinedMenuItem::paste(app, None)?)
        .item(&PredefinedMenuItem::select_all(app, None)?)
        .build()?;
    menu = menu.item(&edit_menu);

    let mut view = SubmenuBuilder::new(app, "View")
        .item(&item(app, "palette", "Quick Open…", Some("CmdOrCtrl+K"))?)
        .item(&item(app, "search", "Search", Some("CmdOrCtrl+F"))?)
        .separator()
        .item(&item(app, "grid", "Grid", Some("CmdOrCtrl+1"))?)
        .item(&item(app, "list", "List", Some("CmdOrCtrl+2"))?)
        .separator()
        .item(&item(app, "triage", "Triage", Some("CmdOrCtrl+T"))?)
        .item(&item(app, "fix-categories", "Fix Categories", None)?)
        .separator();
    // Fullscreen is macOS-only in Tauri.
    #[cfg(target_os = "macos")]
    {
        view = view.item(&PredefinedMenuItem::fullscreen(app, None)?).separator();
    }
    let view_menu = view
        .item(&item(app, "select", "Select Projects", Some("CmdOrCtrl+Shift+S"))?)
        .build()?;
    menu = menu.item(&view_menu);

    // Window items are not supported on Linux.
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    {
        let window_menu = SubmenuBuilder::new(app, "Window")
            .item(&PredefinedMenuItem::minimize(app, None)?)
            .item(&PredefinedMenuItem::maximize(app, None)?)
            .build()?;
        menu = menu.item(&window_menu);
    }

    menu.build()
}

fn launch_url(port: u16, token: &str) -> String {
    // The macOS window has no title bar and keeps the native window buttons
    // over the sidebar, so the UI leaves room for them. The browser build
    // does not get this flag.
    #[cfg(target_os = "macos")]
    return format!("http://127.0.0.1:{port}/?starbox_token={token}&starbox_desktop=1");
    #[cfg(not(target_os = "macos"))]
    format!("http://127.0.0.1:{port}/?starbox_token={token}")
}

/// Only plain web links may leave the app. This keeps file:, custom schemes
/// and control characters out of the OS opener.
fn allowed_external_url(raw: &str) -> Option<&str> {
    if raw.is_empty() || raw.len() > 8192 || raw.contains('\\')
        || raw.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return None;
    }
    let rest = if raw.get(..8).is_some_and(|p| p.eq_ignore_ascii_case("https://")) {
        &raw[8..]
    } else if raw.get(..7).is_some_and(|p| p.eq_ignore_ascii_case("http://")) {
        &raw[7..]
    } else {
        return None;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() {
        return None;
    }
    Some(raw)
}

fn open_external(url: &str) {
    // WKWebView drops target=_blank; hand external links to the OS browser.
    let Some(url) = allowed_external_url(url) else {
        eprintln!("StarBox: blocked an unsupported external link.");
        return;
    };
    #[cfg(target_os = "macos")]
    let result = std::process::Command::new("open").arg(url).spawn();
    #[cfg(target_os = "linux")]
    let result = std::process::Command::new("xdg-open").arg(url).spawn();
    #[cfg(target_os = "windows")]
    let result = std::process::Command::new("explorer.exe").arg(url).spawn();
    if let Err(e) = result {
        eprintln!("StarBox: could not open external link: {e}");
    }
}

/// Navigation inside the app window is limited to the local StarBox server.
/// Other http(s) links open in the system browser instead of replacing the UI.
fn local_app_url(raw: &str, port: u16) -> bool {
    if raw == "about:blank" {
        return true;
    }
    let origin = format!("http://127.0.0.1:{port}");
    match raw.strip_prefix(&origin) {
        Some(rest) => rest.is_empty() || rest.starts_with('/') || rest.starts_with('?') || rest.starts_with('#'),
        None => false,
    }
}

/// Build the main StarBox window for the startup URL, or recreate it when
/// macOS reopens the app with no visible windows.
fn open_main_window(app: &tauri::AppHandle, url: &str, port: u16) -> tauri::Result<()> {
    let url = url.parse().expect("valid url");
    let builder = WebviewWindowBuilder::new(app, "main", WebviewUrl::External(url))
        .title("StarBox")
        .inner_size(1280.0, 860.0)
        .min_inner_size(720.0, 520.0);
    // macOS: hide the title bar and let the page run to the top edge. The
    // native traffic lights (close, minimize, fullscreen) stay on top of
    // the sidebar. Other platforms keep the native title bar.
    #[cfg(target_os = "macos")]
    let builder = builder
        .title_bar_style(tauri::TitleBarStyle::Overlay)
        .hidden_title(true)
        .accept_first_mouse(true);
    builder
        .on_navigation(move |url| {
            let raw = url.as_str();
            if local_app_url(raw, port) {
                true
            } else {
                open_external(raw);
                false
            }
        })
        .on_new_window(|url, _features| {
            open_external(url.as_str());
            tauri::webview::NewWindowResponse::Deny
        })
        .build()?;
    Ok(())
}

fn main() {
    // Start our own server. Keep the usual 7878 origin when it is free so
    // browser storage (themes, local UI state) survives launches. If 7878 is
    // taken, use an OS-assigned port instead of ever attaching to the other
    // process. The ready callback gives us the real port and per-launch API
    // token before requests are accepted.
    const PREFERRED_PORT: u16 = 7878;
    let (ready_tx, ready_rx) = mpsc::channel();
    std::thread::spawn(move || {
        let fallback_tx = ready_tx.clone();
        if let Err(e) = starbox::serve_with_ready(PREFERRED_PORT, move |port, token| {
            let _ = ready_tx.send((port, token.to_string()));
        }) {
            eprintln!("StarBox: port {PREFERRED_PORT} is unavailable ({e}); using an assigned port.");
            if let Err(e) = starbox::serve_with_ready(0, move |port, token| {
                let _ = fallback_tx.send((port, token.to_string()));
            }) {
                eprintln!("StarBox: could not start the local server: {e}");
            }
        }
    });
    let (port, api_token) = match ready_rx.recv_timeout(Duration::from_secs(5)) {
        Ok(v) => v,
        Err(_) => {
            eprintln!("StarBox: the local server did not start.");
            std::process::exit(1);
        }
    };
    let setup_url = launch_url(port, &api_token);
    #[cfg(target_os = "macos")]
    let reopen_url = setup_url.clone();

    tauri::Builder::default()
        .manage(update::Installer::new(port, api_token))
        .plugin(tauri_plugin_updater::Builder::new().build())
        .invoke_handler(tauri::generate_handler![update::install_update])
        .setup(move |app| {
            let menu = build_menu(app)?;
            app.set_menu(menu)?;
            app.on_menu_event(|app, event| {
                let action = event.id().as_ref();
                if action == "quit" {
                    app.exit(0);
                } else if let Some(window) = app.get_webview_window("main") {
                    let _ = window.eval(format!(
                        "window.dispatchEvent(new CustomEvent('starbox-menu', {{detail: '{action}'}}))"
                    ));
                }
            });
            open_main_window(app.handle(), &setup_url, port)?;
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("error while building StarBox")
        .run(move |app, event| {
            // macOS: clicking the Dock icon with no windows recreates one.
            #[cfg(target_os = "macos")]
            {
                if let tauri::RunEvent::Reopen { has_visible_windows: false, .. } = event {
                    let _ = open_main_window(app, &reopen_url, port);
                }
            }
            #[cfg(not(target_os = "macos"))]
            let _ = (app, event);
        });
}

#[cfg(test)]
mod tests {
    use super::{allowed_external_url, launch_url, local_app_url};

    #[test]
    fn allows_http_and_https_links() {
        let with_query = "https://github.com/owner/repo?tab=readme&plain=1";
        assert_eq!(allowed_external_url(with_query), Some(with_query));
        assert_eq!(allowed_external_url("http://example.com/path"), Some("http://example.com/path"));
        assert_eq!(allowed_external_url("https://vscodethemes.com/e/a.b/c"), Some("https://vscodethemes.com/e/a.b/c"));
        assert_eq!(allowed_external_url("HTTPS://example.com/x"), Some("HTTPS://example.com/x"));
    }

    #[test]
    fn rejects_non_web_schemes() {
        for bad in [
            "file:///etc/passwd", "javascript:alert(1)", "data:text/html,hi",
            "mailto:a@b.c", "ssh://host", "//example.com/path",
            "ftp://example.com", "example.com",
        ] {
            assert_eq!(allowed_external_url(bad), None, "{bad}");
        }
    }

    #[test]
    fn rejects_whitespace_controls_and_empty_authority() {
        for bad in [
            "https://example.com/a b", "https://example.com/\nnext",
            "https://example.com/\t", "http://", "https:///path",
            "https://?q=1", "https://#frag", "https://example.com/\\evil",
        ] {
            assert_eq!(allowed_external_url(bad), None, "{bad:?}");
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn launch_url_marks_the_borderless_mac_window() {
        assert_eq!(
            launch_url(7878, "abc"),
            "http://127.0.0.1:7878/?starbox_token=abc&starbox_desktop=1"
        );
    }

    #[test]
    fn allows_only_local_app_origin() {
        assert!(local_app_url("http://127.0.0.1:7878", 7878));
        assert!(local_app_url("http://127.0.0.1:7878/", 7878));
        assert!(local_app_url("http://127.0.0.1:7878/?starbox_token=abc", 7878));
        assert!(local_app_url("http://127.0.0.1:7878/#section", 7878));
        assert!(local_app_url("about:blank", 7878));
        for bad in [
            "http://127.0.0.1:7879/",
            "http://127.0.0.1:7878.evil.com/",
            "https://127.0.0.1:7878/",
            "https://github.com/owner/repo",
            "file:///etc/passwd",
            "javascript:alert(1)",
        ] {
            assert!(!local_app_url(bad, 7878), "{bad}");
        }
    }

    #[test]
    fn rejects_empty_and_too_long_urls() {
        assert_eq!(allowed_external_url(""), None);
        let long = format!("https://example.com/{}", "a".repeat(8192));
        assert_eq!(allowed_external_url(&long), None);
        let prefix = "https://example.com/";
        let edge = format!("{prefix}{}", "a".repeat(8192 - prefix.len()));
        assert!(allowed_external_url(&edge).is_some());
    }
}
