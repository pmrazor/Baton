//! Keeps the webview on the app: web links go to the system browser, and the
//! window never navigates away or opens a child window.

use tauri::webview::NewWindowResponse;
use tauri::{AppHandle, Url, WebviewWindowBuilder};
use tauri_plugin_opener::OpenerExt;

const WINDOW_LABEL: &str = "main";

#[derive(Debug, PartialEq, Eq)]
enum LinkTarget {
    /// The app's own content: the webview may load it.
    App,
    /// Opened by the system (browser, mail client, …) instead.
    External,
    /// Neither loaded nor opened.
    Blocked,
}

fn same_origin(a: &Url, b: &Url) -> bool {
    a.scheme() == b.scheme() && a.host_str() == b.host_str() && a.port_or_known_default() == b.port_or_known_default()
}

fn classify(url: &Url, dev_url: Option<&Url>) -> LinkTarget {
    match url.scheme() {
        "tauri" | "asset" | "blob" | "data" => LinkTarget::App,
        "about" if matches!(url.path(), "blank" | "srcdoc") => LinkTarget::App,
        "http" | "https" => {
            let internal = matches!(url.host_str(), Some("tauri.localhost" | "asset.localhost" | "ipc.localhost"));
            if internal || dev_url.is_some_and(|dev| same_origin(url, dev)) {
                LinkTarget::App
            } else {
                LinkTarget::External
            }
        }
        "mailto" | "tel" => LinkTarget::External,
        _ => LinkTarget::Blocked,
    }
}

fn open_externally(app: &AppHandle, url: &Url) {
    if let Err(e) = app.opener().open_url(url.as_str(), None::<&str>) {
        eprintln!("링크를 열지 못했어요 ({url}): {e}");
    }
}

/// Builds the main window from its `tauri.conf.json` entry (`create: false`), so
/// the navigation and new-window guards can be attached.
pub fn create_main_window(app: &AppHandle) -> tauri::Result<()> {
    #[cfg_attr(not(target_os = "macos"), allow(unused_mut))]
    let mut config = app
        .config()
        .app
        .windows
        .iter()
        .find(|w| w.label == WINDOW_LABEL)
        .cloned()
        .ok_or(tauri::Error::WindowNotFound)?;
    // Placed by `traffic_lights` instead, so it can change with the UI mode.
    #[cfg(target_os = "macos")]
    let traffic_lights = config.traffic_light_position.take();
    let dev_url = if tauri::is_dev() { app.config().build.dev_url.clone() } else { None };

    let navigation_app = app.clone();
    let navigation_dev_url = dev_url.clone();
    let new_window_app = app.clone();
    let window = WebviewWindowBuilder::from_config(app, &config)?;
    // "붙여넣기" in the menu bar and editor reads the clipboard; WebView2 would ask each time.
    #[cfg(windows)]
    let window = window.enable_clipboard_access();
    let window = window
        .on_navigation(move |url| match classify(url, navigation_dev_url.as_ref()) {
            LinkTarget::App => true,
            LinkTarget::External => {
                open_externally(&navigation_app, url);
                false
            }
            LinkTarget::Blocked => false,
        })
        .on_new_window(move |url, _features| {
            if classify(&url, dev_url.as_ref()) == LinkTarget::External {
                open_externally(&new_window_app, &url);
            }
            NewWindowResponse::Deny
        })
        .build()?;
    #[cfg(target_os = "macos")]
    if let Some(position) = traffic_lights {
        crate::traffic_lights::install(&window, (position.x, position.y))?;
    }
    #[cfg(not(target_os = "macos"))]
    let _ = window;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(url: &str, dev: Option<&str>) -> LinkTarget {
        let dev = dev.map(|d| Url::parse(d).unwrap());
        classify(&Url::parse(url).unwrap(), dev.as_ref())
    }

    #[test]
    fn app_content_stays_in_the_webview() {
        for url in [
            "tauri://localhost/index.html",
            "http://tauri.localhost/",
            "https://tauri.localhost/index.html",
            "about:blank",
            "about:srcdoc",
            "blob:tauri://localhost/1234",
            "data:text/plain,hi",
            "asset://localhost/file.png",
            "http://asset.localhost/file.png",
            "http://ipc.localhost/cmd",
        ] {
            assert_eq!(check(url, None), LinkTarget::App, "{url}");
        }
        let dev = Some("http://localhost:1420");
        assert_eq!(check("http://localhost:1420/src/main.tsx", dev), LinkTarget::App);
    }

    #[test]
    fn web_and_contact_links_open_externally() {
        let dev = Some("http://localhost:1420");
        for url in [
            "https://github.com/Baton-IDE/Baton",
            "http://example.com",
            "https://tauri.localhost.evil.com",
            "https://evil-tauri.localhost/",
            "https://tauri.localhost@evil.com/",
            "http://localhost:3000",
            "https://localhost:1420",
            "http://127.0.0.1:1420",
            "mailto:someone@example.com",
            "tel:+8210",
        ] {
            assert_eq!(check(url, dev), LinkTarget::External, "{url}");
        }
        // Without a dev URL (release builds) localhost is just another website.
        assert_eq!(check("http://localhost:1420", None), LinkTarget::External);
    }

    #[test]
    fn other_schemes_are_blocked() {
        for url in ["file:///etc/passwd", "javascript:alert(1)", "about:config", "ftp://example.com", "vscode://open"] {
            assert_eq!(check(url, None), LinkTarget::Blocked, "{url}");
        }
    }
}
