// Only the main StarBox window can request a signed package. The webview
// supplies the displayed version, never a download URL or verification key.
use std::{
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};
use tauri::{ipc::Channel, Manager, State, WebviewWindow};
use tauri_plugin_updater::UpdaterExt;

const RELEASES: &str = "https://github.com/Rxngo/starbox/releases/download";

pub struct Installer {
    port: u16,
    token: String,
    busy: AtomicBool,
}

impl Installer {
    pub fn new(port: u16, token: String) -> Self {
        Self {
            port,
            token,
            busy: AtomicBool::new(false),
        }
    }
}

fn release_root(version: &str) -> Option<String> {
    let parts = version.split('.');
    (parts.clone().count() == 3
        && parts
            .into_iter()
            .all(|part| part.parse::<u32>().is_ok_and(|n| n.to_string() == part)))
    .then(|| format!("{RELEASES}/v{version}/"))
}

#[tauri::command]
pub async fn install_update(
    window: WebviewWindow,
    state: State<'_, Installer>,
    token: String,
    version: String,
    progress: Channel<u32>,
) -> Result<(), String> {
    let url = window.url().map_err(|_| "Cannot identify this window.")?;
    if window.label() != "main"
        || token != state.token
        || url.path() != "/"
        || !super::local_app_url(url.as_str(), state.port)
    {
        return Err("Reopen StarBox before updating.".into());
    }
    let root = release_root(&version).ok_or("Invalid release version.")?;
    if state.busy.swap(true, Ordering::AcqRel) {
        return Err("An update is already in progress.".into());
    }
    let result = install(&window, &root, &version, progress).await;
    if result.is_ok() {
        window.app_handle().request_restart();
    } else {
        state.busy.store(false, Ordering::Release);
    }
    result
}

async fn install(
    window: &WebviewWindow,
    root: &str,
    version: &str,
    progress: Channel<u32>,
) -> Result<(), String> {
    let endpoint = format!("{root}latest.json")
        .parse()
        .map_err(|_| "Invalid release address.")?;
    let updater = window
        .app_handle()
        .updater_builder()
        .endpoints(vec![endpoint])
        .and_then(|b| b.timeout(Duration::from_secs(30)).build())
        .map_err(|_| "Could not start the updater.")?;
    let mut update = updater
        .check()
        .await
        .map_err(|_| {
            "No signed update could be retrieved for this system. Retry or open the release page."
        })?
        .ok_or("This version is already installed or newer.")?;
    if update.version != version || !update.download_url.as_str().starts_with(root) {
        return Err("The update does not match this release.".into());
    }
    update.timeout = Some(Duration::from_secs(600));
    let mut received = 0u64;
    let mut last = 0;
    let bytes = update
        .download(
            |chunk, total| {
                received += chunk as u64;
                if let Some(size) = total.filter(|s| *s > 0) {
                    let pct = (received.saturating_mul(100) / size).min(99) as u32;
                    if pct > last {
                        last = pct;
                        let _ = progress.send(pct);
                    }
                }
            },
            || {
                let _ = progress.send(100);
            },
        )
        .await
        .map_err(|_| "Download or signature verification failed. Nothing was installed.")?;
    let _ = progress.send(101);
    update
        .install(bytes)
        .map_err(|_| "Installation failed. Check disk space and permissions, then retry.".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_numeric_release_tags() {
        assert_eq!(
            release_root("2.23.0").unwrap(),
            format!("{RELEASES}/v2.23.0/")
        );
        for bad in [
            "",
            "2.23",
            "2.4.0-rc",
            "2.1.1/../",
            "2.1.3?x",
            "2.1.+4",
            "2.02.1",
        ] {
            assert!(release_root(bad).is_none());
        }
    }
}
