//! StarYard desktop: a native window around the same local server + UI
//! the CLI binary serves. No browser, no account, state stays in
//! ~/.staryard exactly as before.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::time::Duration;
use tauri::menu::{MenuBuilder, MenuItemBuilder, PredefinedMenuItem, SubmenuBuilder};
use tauri::{Manager, WebviewUrl, WebviewWindowBuilder};

const PORT: u16 = 7878;

fn item(app: &tauri::App, id: &str, label: &str, accel: Option<&str>) -> tauri::Result<tauri::menu::MenuItem<tauri::Wry>> {
    let mut b = MenuItemBuilder::with_id(id, label);
    if let Some(a) = accel {
        b = b.accelerator(a);
    }
    b.build(app)
}

fn build_menu(app: &tauri::App) -> tauri::Result<tauri::menu::Menu<tauri::Wry>> {
    let app_menu = SubmenuBuilder::new(app, "StarYard")
        .item(&PredefinedMenuItem::about(app, Some("About StarYard"), None)?)
        .separator()
        .item(&PredefinedMenuItem::services(app, None)?)
        .separator()
        .item(&PredefinedMenuItem::hide(app, None)?)
        .item(&PredefinedMenuItem::hide_others(app, None)?)
        .item(&PredefinedMenuItem::show_all(app, None)?)
        .separator()
        .item(&PredefinedMenuItem::quit(app, None)?)
        .build()?;

    let file_menu = SubmenuBuilder::new(app, "File")
        .item(&item(app, "refresh", "Refresh Stars", Some("CmdOrCtrl+R"))?)
        .separator()
        .item(&item(app, "export-md", "Export Markdown…", Some("CmdOrCtrl+Shift+E"))?)
        .item(&item(app, "export-json", "Export JSON…", Some("CmdOrCtrl+E"))?)
        .item(&item(app, "import-json", "Import JSON…", Some("CmdOrCtrl+Shift+I"))?)
        .separator()
        .item(&PredefinedMenuItem::close_window(app, None)?)
        .build()?;

    let edit_menu = SubmenuBuilder::new(app, "Edit")
        .item(&PredefinedMenuItem::undo(app, None)?)
        .item(&PredefinedMenuItem::redo(app, None)?)
        .separator()
        .item(&PredefinedMenuItem::cut(app, None)?)
        .item(&PredefinedMenuItem::copy(app, None)?)
        .item(&PredefinedMenuItem::paste(app, None)?)
        .item(&PredefinedMenuItem::select_all(app, None)?)
        .build()?;

    let view_menu = SubmenuBuilder::new(app, "View")
        .item(&item(app, "search", "Search", Some("CmdOrCtrl+F"))?)
        .separator()
        .item(&item(app, "grid", "Grid", Some("CmdOrCtrl+1"))?)
        .item(&item(app, "list", "List", Some("CmdOrCtrl+2"))?)
        .separator()
        .item(&item(app, "triage", "Triage", Some("CmdOrCtrl+T"))?)
        .separator()
        .item(&PredefinedMenuItem::fullscreen(app, None)?)
        .item(&item(app, "select", "Select Projects", Some("CmdOrCtrl+Shift+S"))?)
        .build()?;

    let window_menu = SubmenuBuilder::new(app, "Window")
        .item(&PredefinedMenuItem::minimize(app, None)?)
        .item(&PredefinedMenuItem::maximize(app, None)?)
        .build()?;

    MenuBuilder::new(app)
        .items(&[&app_menu, &file_menu, &edit_menu, &view_menu, &window_menu])
        .build()
}

fn wait_for_server() {
    // Poll /api/health until our server answers (or ~5s pass) instead of a
    // blind sleep; also verifies whatever holds the port is really StarYard.
    use std::io::{Read, Write};
    for _ in 0..50 {
        if let Ok(mut stream) =
            std::net::TcpStream::connect(("127.0.0.1", PORT))
        {
            let _ = stream.set_read_timeout(Some(Duration::from_millis(300)));
            let _ = stream.write_all(
                b"GET /api/health HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
            );
            let mut buf = String::new();
            if stream.read_to_string(&mut buf).is_ok() && buf.contains("\"staryard\"") {
                return;
            }
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    eprintln!("StarYard: server did not answer on 127.0.0.1:{PORT} — is another app using the port?");
}

fn open_external(url: &str) {
    // WKWebView drops target=_blank; hand external links to the OS browser.
    #[cfg(target_os = "macos")]
    let _ = std::process::Command::new("open").arg(url).spawn();
    #[cfg(target_os = "linux")]
    let _ = std::process::Command::new("xdg-open").arg(url).spawn();
    #[cfg(target_os = "windows")]
    let _ = std::process::Command::new("cmd").args(["/C", "start", "", url]).spawn();
}

fn main() {
    // Serve the catalog on loopback in the background. If another StarYard
    // (CLI or desktop) already holds the port, reuse it.
    std::thread::spawn(|| {
        let _ = staryard::serve(PORT);
    });
    wait_for_server();

    tauri::Builder::default()
        .setup(|app| {
            let menu = build_menu(app)?;
            app.set_menu(menu)?;
            app.on_menu_event(|app, event| {
                let action = event.id().as_ref();
                if let Some(window) = app.get_webview_window("main") {
                    let _ = window.eval(format!(
                        "window.dispatchEvent(new CustomEvent('staryard-menu', {{detail: '{action}'}}))"
                    ));
                }
            });
            let url = format!("http://127.0.0.1:{PORT}/").parse().expect("valid url");
            WebviewWindowBuilder::new(app, "main", WebviewUrl::External(url))
                .title("StarYard")
                .inner_size(1280.0, 860.0)
                .min_inner_size(720.0, 520.0)
                .on_new_window(|url, _features| {
                    open_external(url.as_str());
                    tauri::webview::NewWindowResponse::Deny
                })
                .build()?;
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("error while building StarYard")
        .run(|app, event| {
            // macOS: clicking the Dock icon with no windows recreates one.
            if let tauri::RunEvent::Reopen { has_visible_windows, .. } = event {
                if !has_visible_windows {
                    if let Ok(url) = format!("http://127.0.0.1:{PORT}/").parse() {
                        let _ = WebviewWindowBuilder::new(
                            app, "main", WebviewUrl::External(url))
                            .title("StarYard")
                            .inner_size(1280.0, 860.0)
                            .min_inner_size(720.0, 520.0)
                            .on_new_window(|url, _features| {
                                open_external(url.as_str());
                                tauri::webview::NewWindowResponse::Deny
                            })
                            .build();
                    }
                }
            }
        });
}
