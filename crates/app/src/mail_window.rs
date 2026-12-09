//! Where the Mail button opens Outlook on the web when the app cannot embed it. By default a tab
//! of the default browser; on Linux the user can pick a Chromium browser instead, which shows
//! the page in a window of its own (`--app=<url>`: no tabs, no address bar) in that browser's
//! everyday profile, so Outlook is signed in as it is there. A local setting.

use std::path::{Path, PathBuf};

use gpui_kit::App;
use store::Store;

const META_MAIL_BROWSER: &str = "rail.mail.browser";

/// The browser picked for Mail, or None for the default browser.
pub fn load(store: &Store) -> Option<PathBuf> {
    store
        .meta(META_MAIL_BROWSER)
        .ok()
        .flatten()
        .filter(|path| !path.trim().is_empty())
        .map(PathBuf::from)
}

pub fn save(store: &Store, browser: Option<&Path>) {
    let value = browser
        .map(|path| path.to_string_lossy().into_owned())
        .unwrap_or_default();
    if let Err(error) = store.set_meta(META_MAIL_BROWSER, &value) {
        app_base::diagnostics::record(format!("mail browser not saved: {error}"));
    }
}

/// Opens `link` in the picked browser's own window while that browser is installed, else in
/// the default browser.
pub fn open(store: &Store, link: &str, cx: &mut App) {
    #[cfg(target_os = "linux")]
    if let Some(browser) = load(store).filter(|path| path.is_file())
        && let Some(url) = app_base::open_link::openable_url(link).filter(|url| is_web(url))
    {
        match spawn_app_window(&browser, &url) {
            Ok(()) => return,
            Err(error) => {
                app_base::diagnostics::record(format!("mail window not started: {error}"))
            }
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = store;
    app_base::open_link::open_url(cx, link);
}

/// Only web pages get an app window; other schemes go to the system as before.
#[cfg(any(target_os = "linux", test))]
fn is_web(url: &str) -> bool {
    url.starts_with("https://") || url.starts_with("http://")
}

#[cfg(any(target_os = "linux", test))]
fn app_argument(url: &str) -> String {
    format!("--app={url}")
}

#[cfg(target_os = "linux")]
fn spawn_app_window(browser: &Path, url: &str) -> std::io::Result<()> {
    use std::process::{Command, Stdio};

    let mut child = Command::new(browser)
        .arg(app_argument(url))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    // A running browser takes the window over and this process ends at once; a browser started
    // here runs until it is closed. Either way it is reaped, never left as a zombie.
    std::thread::Builder::new()
        .name("mail window".into())
        .spawn(move || {
            let _ = child.wait();
        })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_choice_round_trips_and_empty_means_the_default_browser() {
        let store = Store::open_in_memory().unwrap();
        assert_eq!(load(&store), None);
        save(&store, Some(Path::new("/usr/bin/chromium")));
        assert_eq!(load(&store), Some(PathBuf::from("/usr/bin/chromium")));
        save(&store, None);
        assert_eq!(load(&store), None);
    }

    #[test]
    fn only_web_pages_get_an_app_window() {
        assert!(is_web("https://outlook.office.com/mail/"));
        assert!(!is_web("mailto:someone@example.com"));
        assert_eq!(
            app_argument("https://outlook.office.com/mail/"),
            "--app=https://outlook.office.com/mail/"
        );
    }
}
