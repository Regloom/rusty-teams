//! Where the Mail button opens Outlook on the web when the app cannot embed it. By default a tab
//! of the system default browser. On Linux the user can pick one of the browsers the links
//! browser offers (Settings > Browser): a Chromium browser shows Outlook in a window of its own
//! (`--app=<url>`: no tabs, no address bar), Firefox, which has no such window, in a new window.
//! Either way in the browser's everyday profile, so Outlook is signed in as it is there. A local
//! setting, stored as the program name, as the links browser stores its choice.

use gpui_kit::App;
use store::Store;

const META_MAIL_BROWSER: &str = "rail.mail.browser";

/// The program picked for Mail, or None for the system default browser.
pub fn load(store: &Store) -> Option<String> {
    store
        .meta(META_MAIL_BROWSER)
        .ok()
        .flatten()
        .map(|program| program.trim().to_owned())
        .filter(|program| !program.is_empty() && !crate::external_browser::is_system_id(program))
}

pub fn save(store: &Store, program: Option<&str>) {
    if let Err(error) = store.set_meta(META_MAIL_BROWSER, program.unwrap_or_default()) {
        app_base::diagnostics::record(format!("mail browser not saved: {error}"));
    }
}

/// Opens `link` in a window of the picked browser while it is installed, else in the system
/// default browser.
pub fn open(store: &Store, link: &str, cx: &mut App) {
    #[cfg(target_os = "linux")]
    if let Some(program) = load(store).filter(|program| {
        crate::external_browser::available_choices()
            .iter()
            .any(|choice| &choice.id == program)
    }) && let Some(url) = app_base::open_link::openable_url(link).filter(|url| is_web(url))
    {
        match spawn_window(&program, &url) {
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

/// Only web pages go to the picked browser; other schemes go to the system as before.
#[cfg(any(target_os = "linux", test))]
fn is_web(url: &str) -> bool {
    url.starts_with("https://") || url.starts_with("http://")
}

/// An app window in a Chromium browser; Firefox has none, so a new window there.
#[cfg(any(target_os = "linux", test))]
fn window_arguments(program: &str, url: &str) -> Vec<String> {
    if program.contains("firefox") {
        vec!["--new-window".to_owned(), url.to_owned()]
    } else {
        vec![format!("--app={url}")]
    }
}

#[cfg(target_os = "linux")]
fn spawn_window(program: &str, url: &str) -> std::io::Result<()> {
    use std::process::{Command, Stdio};

    let mut child = Command::new(program)
        .args(window_arguments(program, url))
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
    fn the_choice_round_trips_and_system_means_the_default_browser() {
        let store = Store::open_in_memory().unwrap();
        assert_eq!(load(&store), None);
        save(&store, Some("chromium"));
        assert_eq!(load(&store).as_deref(), Some("chromium"));
        save(&store, None);
        assert_eq!(load(&store), None);
        save(&store, Some("system"));
        assert_eq!(load(&store), None);
    }

    #[test]
    fn chromium_gets_an_app_window_and_firefox_a_new_window() {
        let url = "https://outlook.office.com/mail/";
        assert_eq!(
            window_arguments("chromium", url),
            ["--app=https://outlook.office.com/mail/"]
        );
        assert_eq!(window_arguments("firefox", url), ["--new-window", url]);
        assert!(is_web(url));
        assert!(!is_web("mailto:someone@example.com"));
    }
}
