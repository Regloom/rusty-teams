//! What the Teams tab and the Microsoft sign-in cookies look like when Microsoft refuses to renew
//! the session (#297): one line for the diagnostics log, so the daily "reconnect" can be told
//! apart from a real sign-in. A Teams web app's refresh token lasts 24 hours; a browser renews it
//! silently through the session cookie of login.microsoftonline.com, the hidden session browser
//! does not, and Teams then shows a button that renews it with a top-level navigation.
//!
//! Nothing secret is read: no cookie values, no tokens. The page part lists only controls and
//! dialogs whose text is about signing in, the hosts of embedded frames and the error codes in
//! Teams' own auth cache; the cookie part lists names, expiry and flags of Microsoft's sign-in
//! cookies.

use serde_json::{Value, json};

use crate::{App, Session};

/// Runs in the Teams tab; returns a JSON summary without user content.
const PAGE_PROBE: &str = r#"
const short = (text) => String(text || '').replace(/\s+/g, ' ').trim().slice(0, 60);
const about = /sign|reconnect|refresh|continue|try again|session|expired|login|войти|подключ|обнов/i;
const shown = (element) => element.getClientRects().length > 0;
const controls = [...document.querySelectorAll('button, [role="button"], a[href]')]
  .filter(shown)
  .map((element) => ({
    tid: short(element.getAttribute('data-tid')),
    label: short(element.getAttribute('aria-label') || element.innerText),
  }))
  .filter((control) => about.test(control.label) || about.test(control.tid))
  .slice(0, 12);
const dialogs = [...document.querySelectorAll('[role="dialog"], [role="alertdialog"]')]
  .filter(shown)
  .map((element) => ({
    tid: short(element.getAttribute('data-tid')),
    heading: short((element.querySelector('h1, h2, h3, [role="heading"]') || {}).innerText),
  }))
  .filter((dialog) => about.test(dialog.heading) || about.test(dialog.tid))
  .slice(0, 5);
const frames = [...document.querySelectorAll('iframe')]
  .map((frame) => { try { const url = new URL(frame.src, location.href); return url.host + url.pathname; } catch { return ''; } })
  .filter((frame) => frame && frame !== 'blank')
  .slice(0, 12);
const authErrors = {};
for (let index = 0; index < localStorage.length; index += 1) {
  const key = localStorage.key(index) || '';
  if (!key.startsWith('tmp.auth.v1.')) continue;
  const text = localStorage.getItem(key) || '';
  for (const match of text.matchAll(/"(?:errorCode|error|userAuthState|UserAuthState)"\s*:\s*"([^"]{1,40})"/g)) {
    authErrors[match[1]] = (authErrors[match[1]] || 0) + 1;
  }
}
return { page: location.host + location.pathname, visibility: document.visibilityState, controls, dialogs, frames, authErrors };
"#;

/// Sign-in cookie hosts of Microsoft's identity platform.
const SIGN_IN_HOSTS: [&str; 3] = [
    "microsoftonline.com",
    "login.microsoft.com",
    "login.live.com",
];

impl Session {
    /// One diagnostics line on the Teams tab and Microsoft's sign-in cookies, taken when the
    /// renewal is refused. Never fails: a part that cannot be read says why.
    pub async fn expiry_probe(&self) -> String {
        let page = match self
            .run_page_script(App::Teams, PAGE_PROBE, &json!({}))
            .await
        {
            Ok(summary) => summarize_page(&summary),
            Err(error) => format!("page not read: {error}"),
        };
        let cookies = if self.transport.supports_cookie_storage() {
            match self
                .cdp_in(App::Teams, "Storage.getCookies", json!({}))
                .await
            {
                Ok(Some(cookies)) => summarize_cookies(&cookies, now_secs()),
                Ok(None) => "cookies not read: no Teams tab".to_owned(),
                Err(error) => format!("cookies not read: {error}"),
            }
        } else {
            "cookies not read on this transport".to_owned()
        };
        format!("{page}; {cookies}")
    }
}

fn now_secs() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |elapsed| elapsed.as_secs_f64())
}

fn summarize_page(summary: &Value) -> String {
    let pairs = |key: &str, first: &str, second: &str| -> String {
        summary[key]
            .as_array()
            .map(|items| {
                items
                    .iter()
                    .map(|item| {
                        format!(
                            "{}|{}",
                            item[first].as_str().unwrap_or_default(),
                            item[second].as_str().unwrap_or_default()
                        )
                    })
                    .collect::<Vec<_>>()
                    .join(", ")
            })
            .unwrap_or_default()
    };
    let frames = summary["frames"]
        .as_array()
        .map(|frames| {
            frames
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(", ")
        })
        .unwrap_or_default();
    let errors = summary["authErrors"]
        .as_object()
        .map(|errors| {
            errors
                .iter()
                .map(|(code, count)| format!("{code}x{count}"))
                .collect::<Vec<_>>()
                .join(", ")
        })
        .unwrap_or_default();
    format!(
        "page {} ({}); controls [{}]; dialogs [{}]; frames [{}]; auth errors [{}]",
        summary["page"].as_str().unwrap_or("?"),
        summary["visibility"].as_str().unwrap_or("?"),
        pairs("controls", "tid", "label"),
        pairs("dialogs", "tid", "heading"),
        frames,
        errors,
    )
}

/// Names, hosts, expiry and flags of Microsoft's sign-in cookies; never their values.
fn summarize_cookies(get_cookies: &Value, now_secs: f64) -> String {
    let Some(cookies) = get_cookies["cookies"].as_array() else {
        return "cookies: none".to_owned();
    };
    let listed: Vec<String> = cookies
        .iter()
        .filter(|cookie| {
            let domain = cookie["domain"].as_str().unwrap_or_default();
            SIGN_IN_HOSTS.iter().any(|host| domain.ends_with(host))
        })
        .filter(|cookie| {
            let name = cookie["name"].as_str().unwrap_or_default();
            name.starts_with("ESTS") || name == "SignInStateCookie" || name == "buid"
        })
        .map(|cookie| {
            let expires = cookie["expires"].as_f64().unwrap_or(-1.0);
            let lifetime = if expires <= 0.0 {
                "session".to_owned()
            } else {
                format!("{:.0}h", (expires - now_secs) / 3600.0)
            };
            format!(
                "{}@{} {} {}{}",
                cookie["name"].as_str().unwrap_or_default(),
                cookie["domain"].as_str().unwrap_or_default(),
                lifetime,
                cookie["sameSite"].as_str().unwrap_or("-"),
                if cookie.get("partitionKey").is_some_and(|key| !key.is_null()) {
                    " partitioned"
                } else {
                    ""
                },
            )
        })
        .collect();
    if listed.is_empty() {
        "sign-in cookies: none".to_owned()
    } else {
        format!("sign-in cookies [{}]", listed.join(", "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cookies_are_listed_without_their_values() {
        let cookies = json!({"cookies": [
            {"name": "ESTSAUTHPERSISTENT", "value": "secret", "domain": ".login.microsoftonline.com",
             "expires": 3600.0 * 48.0, "sameSite": "None"},
            {"name": "ESTSAUTH", "value": "secret", "domain": ".login.microsoftonline.com",
             "expires": -1.0, "sameSite": "None", "partitionKey": {"topLevelSite": "https://teams.cloud.microsoft"}},
            {"name": "other", "value": "secret", "domain": ".login.microsoftonline.com", "expires": -1.0},
            {"name": "ESTSAUTH", "value": "secret", "domain": "example.com", "expires": -1.0},
        ]});
        let line = summarize_cookies(&cookies, 0.0);
        assert_eq!(
            line,
            "sign-in cookies [ESTSAUTHPERSISTENT@.login.microsoftonline.com 48h None, \
             ESTSAUTH@.login.microsoftonline.com session None partitioned]"
        );
        assert!(!line.contains("secret"));
    }

    #[test]
    fn the_page_summary_names_controls_frames_and_error_codes() {
        let summary = json!({
            "page": "teams.cloud.microsoft/v2/",
            "visibility": "visible",
            "controls": [{"tid": "reconnect-button", "label": "Reconnect"}],
            "dialogs": [],
            "frames": ["login.microsoftonline.com/common/oauth2/v2.0/authorize"],
            "authErrors": {"InteractionRequired": 3},
        });
        assert_eq!(
            summarize_page(&summary),
            "page teams.cloud.microsoft/v2/ (visible); controls [reconnect-button|Reconnect]; \
             dialogs []; frames [login.microsoftonline.com/common/oauth2/v2.0/authorize]; \
             auth errors [InteractionRequiredx3]"
        );
    }
}
