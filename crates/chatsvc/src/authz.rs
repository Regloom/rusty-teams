//! Native `POST /api/authsvc/v1.0/authz` helper for browserless OAuth sessions.
//!
//! Fetches and caches per-tenant `skypeToken` and `regionGtms` (`chatService`,
//! `calling_trouterUrl`, `presenceUPS`, `unifiedPresence`) without running page JS.

use std::collections::HashMap;
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use serde_json::Value;
use session::{Method, Request, SPACES, Scope, Session};
use tokio::sync::Mutex;

use crate::error::{Error, Result};

const AUTHZ_URL: &str = "https://teams.cloud.microsoft/api/authsvc/v1.0/authz";
const EXPIRY_MARGIN: Duration = Duration::from_secs(60);

#[derive(Debug, Clone)]
pub(crate) struct AuthzInfo {
    pub skype_token: String,
    pub expires_at: Instant,
    pub chat_service: Option<String>,
    pub calling_trouter_url: Option<String>,
    pub presence_ups: Option<String>,
    pub unified_presence: Option<String>,
}

static CACHE: LazyLock<Mutex<HashMap<Option<String>, AuthzInfo>>> = LazyLock::new(Mutex::default);

pub(crate) async fn get(session: &Session) -> Result<AuthzInfo> {
    let key = session.tenant().map(str::to_owned);
    {
        let cache = CACHE.lock().await;
        if let Some(cached) = cache.get(&key)
            && Instant::now() + EXPIRY_MARGIN < cached.expires_at
        {
            return Ok(cached.clone());
        }
    }

    let scope = Scope::new(SPACES, "authorization.readwrite");
    let mut req = Request::get(AUTHZ_URL);
    req.method = Method::Post;
    let response = session.send(req, &scope).await?;
    if !(200..300).contains(&response.status) {
        return Err(Error::UnexpectedAnswer(format!(
            "authz failed with HTTP {}",
            response.status
        )));
    }

    let info = parse_authz(&response.body)?;
    CACHE.lock().await.insert(key, info.clone());
    Ok(info)
}

fn parse_authz(body: &Value) -> Result<AuthzInfo> {
    let tokens = body
        .get("tokens")
        .ok_or_else(|| Error::UnexpectedAnswer("authz response missing tokens".into()))?;
    let skype_token = tokens
        .get("skypeToken")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| Error::UnexpectedAnswer("authz response missing skypeToken".into()))?
        .to_owned();
    let expires_in = tokens
        .get("expiresIn")
        .and_then(|v| {
            v.as_u64()
                .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
        })
        .unwrap_or(3600);
    let gtms = body.get("regionGtms");
    let gtm = |name: &str| {
        gtms.and_then(|g| g.get(name))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };
    Ok(AuthzInfo {
        skype_token,
        expires_at: Instant::now() + Duration::from_secs(expires_in),
        chat_service: gtm("chatService"),
        calling_trouter_url: gtm("calling_trouterUrl"),
        presence_ups: gtm("presenceUPS"),
        unified_presence: gtm("unifiedPresence"),
    })
}
