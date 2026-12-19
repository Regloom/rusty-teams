//! Native `POST /api/authsvc/v1.0/authz` lookup and cache for Work sessions.
//!
//! Replaces the per-call page-JS `skype_token.js` / `presence_base.js` / `discover_host.js`
//! fetches when `Session::is_native()` is enabled, so AMS uploads/downloads, pinned-post
//! requests, presence endpoint discovery, and Trouter host discovery do not wake the
//! managed browser tab.

use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, LazyLock, Weak};
use std::time::{Duration, Instant};

use serde_json::Value;
use session::{Method, Request, SPACES, Scope, Session};
use tokio::sync::Mutex;

use crate::error::{Error, Result};

const AUTHZ_URL: &str = "https://teams.cloud.microsoft/api/authsvc/v1.0/authz";
const EXPIRY_MARGIN: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AuthzInfo {
    pub skype_token: String,
    pub expires_at: Instant,
    pub chat_service: Option<String>,
    pub calling_trouter_url: Option<String>,
    pub presence_ups: Option<String>,
    pub unified_presence: Option<String>,
}

#[derive(Default)]
struct AuthzCache {
    entries: Mutex<HashMap<u64, AuthzInfo>>,
    /// One in-flight `authz` request per session/tenant (`Weak` so idle keys are pruned automatically).
    gates: Mutex<HashMap<u64, Weak<Mutex<()>>>>,
}

impl AuthzCache {
    async fn gate_for(&self, key: u64) -> Arc<Mutex<()>> {
        let mut gates = self.gates.lock().await;
        gates.retain(|_, weak| weak.strong_count() > 0);
        if let Some(existing) = gates.get(&key).and_then(Weak::upgrade) {
            return existing;
        }
        let gate = Arc::new(Mutex::new(()));
        gates.insert(key, Arc::downgrade(&gate));
        gate
    }

    async fn get_or_fetch<F, Fut>(&self, key: u64, now: Instant, fetch: F) -> Result<AuthzInfo>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<AuthzInfo>>,
    {
        if let Some(cached) = self.valid(key, now).await {
            return Ok(cached);
        }
        let gate = self.gate_for(key).await;
        let _turn = gate.lock().await;
        // Another caller waiting on the same key may have populated the cache while we waited.
        let now = Instant::now();
        if let Some(cached) = self.valid(key, now).await {
            return Ok(cached);
        }
        let fresh = fetch().await?;
        let mut entries = self.entries.lock().await;
        entries.retain(|_, entry| now + EXPIRY_MARGIN < entry.expires_at);
        entries.insert(key, fresh.clone());
        Ok(fresh)
    }

    async fn valid(&self, key: u64, now: Instant) -> Option<AuthzInfo> {
        let guard = self.entries.lock().await;
        let entry = guard.get(&key)?;
        (now + EXPIRY_MARGIN < entry.expires_at).then(|| entry.clone())
    }

    /// Removes the cached entry only if it still holds `rejected_token`, so a late 401
    /// from an older request cannot evict a freshly fetched token.
    async fn invalidate(&self, key: u64, rejected_token: &str) {
        let mut entries = self.entries.lock().await;
        if entries
            .get(&key)
            .is_some_and(|entry| entry.skype_token == rejected_token)
        {
            entries.remove(&key);
        }
        let now = Instant::now();
        entries.retain(|_, entry| now + EXPIRY_MARGIN < entry.expires_at);
    }
}

static CACHE: LazyLock<AuthzCache> = LazyLock::new(AuthzCache::default);

pub(crate) async fn get(session: &Session) -> Result<AuthzInfo> {
    let key = session.cache_id();
    CACHE
        .get_or_fetch(key, Instant::now(), || fetch_authz(session))
        .await
}

pub(crate) async fn invalidate(session: &Session, rejected_token: &str) {
    CACHE.invalidate(session.cache_id(), rejected_token).await;
}

async fn fetch_authz(session: &Session) -> Result<AuthzInfo> {
    let scope = Scope::new(SPACES, "authorization.readwrite");
    let mut request = Request::get(AUTHZ_URL);
    request.method = Method::Post;
    let response = session.batch(&[request], &scope).await?.remove(0);
    if !(200..300).contains(&response.status) {
        return Err(Error::UnexpectedAnswer(format!(
            "authz failed with HTTP {}",
            response.status
        )));
    }
    parse_authz(&response.body, Instant::now())
}

fn parse_authz(body: &Value, now: Instant) -> Result<AuthzInfo> {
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
        .unwrap_or(0);
    let gtms = body.get("regionGtms");
    let gtm = |name: &str| {
        gtms.and_then(|g| g.get(name))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };
    Ok(AuthzInfo {
        skype_token,
        expires_at: now + Duration::from_secs(expires_in),
        chat_service: gtm("chatService"),
        calling_trouter_url: gtm("calling_trouterUrl"),
        presence_ups: gtm("presenceUPS"),
        unified_presence: gtm("unifiedPresence"),
    })
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use serde_json::json;

    use super::*;

    fn sample_info(token: &str, ttl_secs: u64) -> AuthzInfo {
        AuthzInfo {
            skype_token: token.to_owned(),
            expires_at: Instant::now() + Duration::from_secs(ttl_secs),
            chat_service: Some("https://eu.ng.msg.teams.microsoft.com".into()),
            calling_trouter_url: Some("https://go-eu.trouter.teams.microsoft.com/".into()),
            presence_ups: Some("https://teams.cloud.microsoft/ups/emea/".into()),
            unified_presence: Some("https://presence.teams.microsoft.com".into()),
        }
    }

    #[test]
    fn parses_authz_tokens_and_region_gtms() {
        let now = Instant::now();
        let info = parse_authz(
            &json!({
                "tokens": { "skypeToken": "sk-1", "expiresIn": 3600 },
                "regionGtms": {
                    "chatService": "https://eu.ng.msg.teams.microsoft.com",
                    "calling_trouterUrl": "https://go-eu.trouter.teams.microsoft.com/",
                    "presenceUPS": "https://teams.cloud.microsoft/ups/emea/",
                    "unifiedPresence": "https://presence.teams.microsoft.com"
                }
            }),
            now,
        )
        .unwrap();
        assert_eq!(info.skype_token, "sk-1");
        assert_eq!(info.expires_at, now + Duration::from_secs(3600));
        assert_eq!(
            info.chat_service.as_deref(),
            Some("https://eu.ng.msg.teams.microsoft.com")
        );
        assert_eq!(
            info.calling_trouter_url.as_deref(),
            Some("https://go-eu.trouter.teams.microsoft.com/")
        );
        assert_eq!(
            info.presence_ups.as_deref(),
            Some("https://teams.cloud.microsoft/ups/emea/")
        );
        assert_eq!(
            info.unified_presence.as_deref(),
            Some("https://presence.teams.microsoft.com")
        );
    }

    #[test]
    fn parses_string_expires_in_and_rejects_missing_skype_token() {
        let now = Instant::now();
        let info = parse_authz(
            &json!({ "tokens": { "skypeToken": "sk-2", "expiresIn": "1800" } }),
            now,
        )
        .unwrap();
        assert_eq!(info.expires_at, now + Duration::from_secs(1800));
        assert!(parse_authz(&json!({ "tokens": {} }), now).is_err());
        assert!(parse_authz(&json!({}), now).is_err());
    }

    #[tokio::test]
    async fn concurrent_callers_share_one_authz_fetch_and_invalidation_is_token_scoped() {
        let cache = Arc::new(AuthzCache::default());
        let calls = Arc::new(AtomicUsize::new(0));

        let f1 = {
            let cache = cache.clone();
            let calls = calls.clone();
            tokio::spawn(async move {
                cache
                    .get_or_fetch(1, Instant::now(), || async move {
                        tokio::time::sleep(Duration::from_millis(30)).await;
                        let n = calls.fetch_add(1, Ordering::SeqCst) + 1;
                        Ok(sample_info(&format!("sk-{n}"), 3600))
                    })
                    .await
                    .unwrap()
            })
        };
        let f2 = {
            let cache = cache.clone();
            let calls = calls.clone();
            tokio::spawn(async move {
                cache
                    .get_or_fetch(1, Instant::now(), || async move {
                        let n = calls.fetch_add(1, Ordering::SeqCst) + 1;
                        Ok(sample_info(&format!("sk-{n}"), 3600))
                    })
                    .await
                    .unwrap()
            })
        };
        let (a, b) = tokio::join!(f1, f2);
        assert_eq!(a.unwrap().skype_token, "sk-1");
        assert_eq!(b.unwrap().skype_token, "sk-1");
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        // Separate session/tenant key does not reuse key 1.
        let guest = cache
            .get_or_fetch(2, Instant::now(), || async {
                let n = calls.fetch_add(1, Ordering::SeqCst) + 1;
                Ok(sample_info(&format!("sk-{n}"), 3600))
            })
            .await
            .unwrap();
        assert_eq!(guest.skype_token, "sk-2");
        assert_eq!(calls.load(Ordering::SeqCst), 2);

        // Stale invalidation with a non-matching token does NOT evict sk-1.
        cache.invalidate(1, "sk-stale").await;
        let still_cached = cache
            .get_or_fetch(1, Instant::now(), || async { panic!("should not refetch") })
            .await
            .unwrap();
        assert_eq!(still_cached.skype_token, "sk-1");

        // Matching invalidation forces a fresh fetch.
        cache.invalidate(1, "sk-1").await;
        let refreshed = cache
            .get_or_fetch(1, Instant::now(), || async {
                let n = calls.fetch_add(1, Ordering::SeqCst) + 1;
                Ok(sample_info(&format!("sk-{n}"), 3600))
            })
            .await
            .unwrap();
        assert_eq!(refreshed.skype_token, "sk-3");
    }

    #[tokio::test]
    async fn failed_fetch_does_not_poison_cache_and_expired_entries_are_pruned() {
        let cache = AuthzCache::default();
        let err = cache
            .get_or_fetch(10, Instant::now(), || async {
                Err(Error::UnexpectedAnswer("authz failed with HTTP 500".into()))
            })
            .await;
        assert!(err.is_err());

        let recovered = cache
            .get_or_fetch(10, Instant::now(), || async {
                Ok(sample_info("sk-recovered", 3600))
            })
            .await
            .unwrap();
        assert_eq!(recovered.skype_token, "sk-recovered");

        // An entry expiring within EXPIRY_MARGIN is refetched and pruned on the next insert.
        let short = cache
            .get_or_fetch(11, Instant::now(), || async {
                Ok(sample_info("expiring-soon", 30))
            })
            .await
            .unwrap();
        assert_eq!(short.skype_token, "expiring-soon");

        let next = cache
            .get_or_fetch(12, Instant::now(), || async {
                Ok(sample_info("fresh", 3600))
            })
            .await
            .unwrap();
        assert_eq!(next.skype_token, "fresh");
        assert!(!cache.entries.lock().await.contains_key(&11));
        // Dropped Weak gates are cleaned up when the next gate is requested.
        let _ = cache.gate_for(13).await;
        assert_eq!(cache.gates.lock().await.len(), 1);
    }
}
