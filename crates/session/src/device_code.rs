//! Browserless Microsoft OAuth device-code transport for work/school accounts.
//!
//! Uses the official Microsoft Teams public client ID (`1fec8e78-bce4-4aaf-ab1b-5451cc387264`)
//! with OAuth v1 device-code sign-in and OAuth v2 refresh-token exchange per resource (`/.default`).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde::Deserialize;
use tokio::sync::{Mutex, Notify, watch};

use crate::app::App;
use crate::error::{Error, Result};
use crate::native::ensure_crypto_provider;
use crate::scope::Scope;
use crate::transport::{BoxFuture, Diagnosis, OpenedTab, Transport};

pub const TEAMS_CLIENT_ID: &str = "1fec8e78-bce4-4aaf-ab1b-5451cc387264";
const DEFAULT_AUTHORITY: &str = "https://login.microsoftonline.com";
const DEFAULT_TENANT: &str = "organizations";
const DEVICE_CODE_RESOURCE: &str = "https://api.spaces.skype.com";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceCodePrompt {
    pub verification_url: String,
    pub user_code: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeviceAuthState {
    Idle,
    Prompt(DeviceCodePrompt),
    SignedIn,
    Failed(String),
}

/// Persistent storage for the OAuth refresh token (e.g. OS keyring).
pub trait RefreshTokenStore: Send + Sync {
    fn load(&self) -> Option<String>;
    fn save(&self, refresh_token: &str) -> std::result::Result<(), String>;
    fn clear(&self);
}

#[derive(Deserialize)]
struct DeviceCodeResponse {
    device_code: String,
    user_code: String,
    #[serde(default)]
    verification_url: Option<String>,
    #[serde(default)]
    verification_uri: Option<String>,
    #[serde(default = "default_interval", deserialize_with = "de_u64_or_string")]
    interval: u64,
    #[serde(default = "default_expires_in", deserialize_with = "de_u64_or_string")]
    expires_in: u64,
}

fn de_u64_or_string<'de, D>(deserializer: D) -> std::result::Result<u64, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = serde_json::Value::deserialize(deserializer)?;
    match value {
        serde_json::Value::Number(n) => n
            .as_u64()
            .ok_or_else(|| serde::de::Error::custom("invalid integer")),
        serde_json::Value::String(s) => s
            .trim()
            .parse::<u64>()
            .map_err(|_| serde::de::Error::custom("invalid integer string")),
        _ => Err(serde::de::Error::custom("expected integer or string")),
    }
}

fn default_interval() -> u64 {
    5
}

fn default_expires_in() -> u64 {
    900
}

#[derive(Deserialize)]
struct TokenResponse {
    access_token: Option<String>,
    refresh_token: Option<String>,
    error: Option<String>,
    error_description: Option<String>,
}

struct Inner {
    client: reqwest::Client,
    authority_base: String,
    store: Arc<dyn RefreshTokenStore>,
    refresh_token: Mutex<Option<String>>,
    store_loaded: AtomicBool,
    sign_in_active: AtomicBool,
    state_tx: watch::Sender<DeviceAuthState>,
    signed_in_notify: Notify,
}

/// Browserless `Transport` backed by Microsoft OAuth device-code + refresh tokens.
#[derive(Clone)]
pub struct DeviceCodeTransport {
    inner: Arc<Inner>,
}

impl DeviceCodeTransport {
    pub fn new(store: Arc<dyn RefreshTokenStore>) -> Self {
        Self::with_authority(store, DEFAULT_AUTHORITY)
    }

    pub fn with_authority(store: Arc<dyn RefreshTokenStore>, authority_base: &str) -> Self {
        ensure_crypto_provider();
        let client = reqwest::Client::builder()
            .timeout(REQUEST_TIMEOUT)
            .build()
            .expect("reqwest client for oauth");
        let (state_tx, _) = watch::channel(DeviceAuthState::Idle);
        DeviceCodeTransport {
            inner: Arc::new(Inner {
                client,
                authority_base: authority_base.trim_end_matches('/').to_owned(),
                store,
                refresh_token: Mutex::new(None),
                store_loaded: AtomicBool::new(false),
                sign_in_active: AtomicBool::new(false),
                state_tx,
                signed_in_notify: Notify::new(),
            }),
        }
    }

    pub fn subscribe(&self) -> watch::Receiver<DeviceAuthState> {
        self.inner.state_tx.subscribe()
    }

    pub fn state(&self) -> DeviceAuthState {
        self.inner.state_tx.borrow().clone()
    }

    /// Starts a fresh device-code sign-in flow on the current Tokio runtime if one is not already active.
    pub fn start_sign_in(&self) {
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            self.start_sign_in_on(&handle);
        }
    }

    /// Starts a fresh device-code sign-in flow on `handle` if one is not already active.
    pub fn start_sign_in_on(&self, handle: &tokio::runtime::Handle) {
        if self
            .inner
            .sign_in_active
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return;
        }
        let this = self.clone();
        handle.spawn(async move {
            this.run_device_code_flow().await;
            this.inner.sign_in_active.store(false, Ordering::SeqCst);
        });
    }

    /// Clears the in-memory and stored refresh token and starts a new sign-in flow.
    pub async fn reset_and_sign_in(&self) {
        *self.inner.refresh_token.lock().await = None;
        self.inner.store_loaded.store(true, Ordering::SeqCst);
        let store = self.inner.store.clone();
        let _ = tokio::task::spawn_blocking(move || store.clear()).await;
        self.ensure_device_code_flow();
    }

    async fn load_refresh_token(&self) -> Option<String> {
        let mut guard = self.inner.refresh_token.lock().await;
        if let Some(token) = guard.as_ref() {
            return Some(token.clone());
        }
        if !self.inner.store_loaded.swap(true, Ordering::SeqCst) {
            let store = self.inner.store.clone();
            let loaded = tokio::task::spawn_blocking(move || store.load())
                .await
                .ok()
                .flatten()
                .filter(|t| !t.trim().is_empty());
            *guard = loaded;
        }
        guard.clone()
    }

    async fn store_refresh_token(&self, token: String) {
        *self.inner.refresh_token.lock().await = Some(token.clone());
        self.inner.store_loaded.store(true, Ordering::SeqCst);
        let store = self.inner.store.clone();
        let _ = tokio::task::spawn_blocking(move || {
            let _ = store.save(&token);
        })
        .await;
    }

    async fn clear_refresh_token(&self) {
        *self.inner.refresh_token.lock().await = None;
        let store = self.inner.store.clone();
        let _ = tokio::task::spawn_blocking(move || store.clear()).await;
    }

    fn ensure_device_code_flow(&self) {
        self.start_sign_in();
    }

    async fn run_device_code_flow(&self) {
        let url = format!(
            "{}/{DEFAULT_TENANT}/oauth2/devicecode?api-version=1.0",
            self.inner.authority_base
        );
        let response = match self
            .inner
            .client
            .post(&url)
            .header("Content-Type", "application/x-www-form-urlencoded")
            .body(encode_form(&[
                ("client_id", TEAMS_CLIENT_ID),
                ("resource", DEVICE_CODE_RESOURCE),
            ]))
            .send()
            .await
        {
            Ok(response) => response,
            Err(error) => {
                self.inner
                    .state_tx
                    .send_replace(DeviceAuthState::Failed(format!(
                        "device code request failed: {}",
                        error.without_url()
                    )));
                return;
            }
        };

        let status = response.status();
        let body = match response.text().await {
            Ok(body) => body,
            Err(error) => {
                self.inner
                    .state_tx
                    .send_replace(DeviceAuthState::Failed(format!(
                        "device code response unreadable: {}",
                        error.without_url()
                    )));
                return;
            }
        };

        if !status.is_success() {
            self.inner
                .state_tx
                .send_replace(DeviceAuthState::Failed(format!(
                    "device code rejected (HTTP {})",
                    status.as_u16()
                )));
            return;
        }

        let dc: DeviceCodeResponse = match serde_json::from_str(&body) {
            Ok(dc) => dc,
            Err(_) => {
                self.inner.state_tx.send_replace(DeviceAuthState::Failed(
                    "device code response had an unexpected shape".into(),
                ));
                return;
            }
        };

        let verification_url = dc
            .verification_url
            .or(dc.verification_uri)
            .unwrap_or_else(|| "https://microsoft.com/devicelogin".into());
        self.inner
            .state_tx
            .send_replace(DeviceAuthState::Prompt(DeviceCodePrompt {
                verification_url,
                user_code: dc.user_code,
            }));

        let mut interval = Duration::from_secs(dc.interval.max(1));
        let deadline = Instant::now() + Duration::from_secs(dc.expires_in.max(30));
        let token_url = format!(
            "{}/{DEFAULT_TENANT}/oauth2/token?api-version=1.0",
            self.inner.authority_base
        );

        while Instant::now() < deadline {
            tokio::time::sleep(interval).await;
            let poll = match self
                .inner
                .client
                .post(&token_url)
                .header("Content-Type", "application/x-www-form-urlencoded")
                .body(encode_form(&[
                    ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
                    ("client_id", TEAMS_CLIENT_ID),
                    ("code", dc.device_code.as_str()),
                ]))
                .send()
                .await
            {
                Ok(resp) => resp,
                Err(_) => continue,
            };

            let status = poll.status();
            let text = match poll.text().await {
                Ok(text) => text,
                Err(_) => continue,
            };
            let parsed: TokenResponse = match serde_json::from_str(&text) {
                Ok(parsed) => parsed,
                Err(_) => continue,
            };

            if status.is_success()
                && let Some(rt) = parsed.refresh_token.filter(|s| !s.is_empty())
            {
                self.store_refresh_token(rt).await;
                self.inner.state_tx.send_replace(DeviceAuthState::SignedIn);
                self.inner.signed_in_notify.notify_waiters();
                return;
            }

            match parsed.error.as_deref() {
                Some("authorization_pending") => continue,
                Some("slow_down") => {
                    interval += Duration::from_secs(5);
                    continue;
                }
                Some(err) => {
                    let detail = parsed
                        .error_description
                        .as_deref()
                        .and_then(|s| s.lines().next())
                        .unwrap_or(err);
                    self.inner
                        .state_tx
                        .send_replace(DeviceAuthState::Failed(detail.to_owned()));
                    return;
                }
                None => continue,
            }
        }

        self.inner
            .state_tx
            .send_replace(DeviceAuthState::Failed("device code expired".into()));
    }

    async fn acquire_token(&self, scope: Scope, tenant: Option<String>) -> Result<String> {
        let Some(rt) = self.load_refresh_token().await else {
            self.ensure_device_code_flow();
            return Err(Error::LoginRequired("device code sign-in required".into()));
        };

        let tenant_segment = tenant.as_deref().unwrap_or(DEFAULT_TENANT);
        let url = format!(
            "{}/{tenant_segment}/oauth2/v2.0/token",
            self.inner.authority_base
        );
        let scope_param = format!(
            "{}/.default offline_access",
            scope.resource.trim_end_matches('/')
        );

        let response = self
            .inner
            .client
            .post(&url)
            .header("Content-Type", "application/x-www-form-urlencoded")
            .body(encode_form(&[
                ("grant_type", "refresh_token"),
                ("client_id", TEAMS_CLIENT_ID),
                ("refresh_token", rt.as_str()),
                ("scope", scope_param.as_str()),
            ]))
            .send()
            .await
            .map_err(|error| Error::NoFreshToken {
                scope: scope.to_string(),
                detail: format!(" (oauth token request failed: {})", error.without_url()),
            })?;

        let status = response.status();
        let text = response.text().await.map_err(|error| Error::NoFreshToken {
            scope: scope.to_string(),
            detail: format!(
                " (oauth token response unreadable: {})",
                error.without_url()
            ),
        })?;

        let parsed: TokenResponse =
            serde_json::from_str(&text).map_err(|_| Error::NoFreshToken {
                scope: scope.to_string(),
                detail: format!(" (oauth token HTTP {}: unexpected body)", status.as_u16()),
            })?;

        if status.is_success()
            && let Some(access_token) = parsed.access_token.filter(|s| !s.is_empty())
        {
            if tenant.is_none()
                && let Some(new_rt) = parsed.refresh_token.filter(|s| !s.is_empty() && *s != rt)
            {
                self.store_refresh_token(new_rt).await;
            }
            if !matches!(*self.inner.state_tx.borrow(), DeviceAuthState::SignedIn) {
                self.inner.state_tx.send_replace(DeviceAuthState::SignedIn);
            }
            return Ok(access_token);
        }

        let err_code = parsed.error.as_deref().unwrap_or("unknown_error");
        let desc = parsed
            .error_description
            .as_deref()
            .and_then(|s| s.lines().next())
            .unwrap_or(err_code);

        if is_interaction_error(err_code, desc) {
            if tenant.is_none() {
                self.clear_refresh_token().await;
                self.ensure_device_code_flow();
            }
            return Err(Error::LoginRequired(format!("{err_code}: {desc}")));
        }

        Err(Error::NoFreshToken {
            scope: scope.to_string(),
            detail: format!(" (oauth {err_code}: {desc})"),
        })
    }
}

fn encode_form(pairs: &[(&str, &str)]) -> String {
    let mut serializer = url::form_urlencoded::Serializer::new(String::new());
    for (k, v) in pairs {
        serializer.append_pair(k, v);
    }
    serializer.finish()
}

fn is_interaction_error(code: &str, description: &str) -> bool {
    matches!(
        code,
        "invalid_grant" | "interaction_required" | "consent_required" | "login_required"
    ) || description.contains("AADSTS50076")
        || description.contains("AADSTS50079")
        || description.contains("AADSTS70008")
        || description.contains("AADSTS50173")
}

impl Transport for DeviceCodeTransport {
    fn check(&self) -> BoxFuture<'_, Result<()>> {
        Box::pin(async { Ok(()) })
    }

    fn open(&self, _app: App, _with_events: bool) -> BoxFuture<'_, Result<Option<OpenedTab>>> {
        Box::pin(async { Ok(None) })
    }

    fn wake(&self, _app: App) -> BoxFuture<'_, Result<()>> {
        Box::pin(async { Ok(()) })
    }

    fn diagnose(&self, _apps: &'static [App]) -> BoxFuture<'_, Result<Diagnosis>> {
        Box::pin(async move {
            let login_pending = matches!(
                *self.inner.state_tx.borrow(),
                DeviceAuthState::Prompt(_) | DeviceAuthState::Failed(_)
            );
            Ok(Diagnosis {
                login_pending,
                app_tab_open: false,
            })
        })
    }

    fn supports_cdp(&self) -> bool {
        false
    }

    fn is_oauth(&self) -> bool {
        true
    }

    fn oauth_token(
        &self,
        scope: &Scope,
        tenant: Option<&str>,
        _force_refresh: bool,
    ) -> Option<BoxFuture<'_, Result<String>>> {
        let scope = scope.clone();
        let tenant = tenant.map(str::to_owned);
        Some(Box::pin(
            async move { self.acquire_token(scope, tenant).await },
        ))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex as StdMutex;
    use std::sync::atomic::AtomicUsize;

    use serde_json::json;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    use super::*;
    use crate::scope::IC3;

    struct MemoryStore {
        token: StdMutex<Option<String>>,
    }

    impl MemoryStore {
        fn new(initial: Option<&str>) -> Arc<Self> {
            Arc::new(MemoryStore {
                token: StdMutex::new(initial.map(str::to_owned)),
            })
        }

        fn current(&self) -> Option<String> {
            self.token.lock().unwrap().clone()
        }
    }

    impl RefreshTokenStore for MemoryStore {
        fn load(&self) -> Option<String> {
            self.token.lock().unwrap().clone()
        }

        fn save(&self, refresh_token: &str) -> std::result::Result<(), String> {
            *self.token.lock().unwrap() = Some(refresh_token.to_owned());
            Ok(())
        }

        fn clear(&self) {
            *self.token.lock().unwrap() = None;
        }
    }

    async fn mock_server<F>(handler: F) -> String
    where
        F: Fn(&str, &str) -> (u16, String) + Send + Sync + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handler = Arc::new(handler);
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let handler = handler.clone();
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 8192];
                    let n = stream.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let path = req
                        .lines()
                        .next()
                        .and_then(|line| line.split_whitespace().nth(1))
                        .unwrap_or("");
                    let body = req.split("\r\n\r\n").nth(1).unwrap_or("");
                    let (status, resp_body) = handler(path, body);
                    let reply = format!(
                        "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp_body}",
                        resp_body.len()
                    );
                    let _ = stream.write_all(reply.as_bytes()).await;
                });
            }
        });
        format!("http://{addr}")
    }

    #[tokio::test]
    async fn refresh_token_mints_access_token_and_rotates_store() {
        let authority = mock_server(|path, _body| {
            assert_eq!(path, "/organizations/oauth2/v2.0/token");
            (
                200,
                json!({
                    "access_token": "acc-1",
                    "refresh_token": "rt-rotated"
                })
                .to_string(),
            )
        })
        .await;
        let store = MemoryStore::new(Some("rt-initial"));
        let transport = DeviceCodeTransport::with_authority(store.clone(), &authority);

        let token = transport
            .oauth_token(&Scope::new(IC3, "Teams.AccessAsUser.All"), None, false)
            .unwrap()
            .await
            .unwrap();
        assert_eq!(token, "acc-1");
        assert_eq!(store.current().as_deref(), Some("rt-rotated"));
        assert_eq!(transport.state(), DeviceAuthState::SignedIn);
    }

    #[tokio::test]
    async fn missing_token_starts_device_code_flow_and_completes() {
        let polls = Arc::new(AtomicUsize::new(0));
        let polls_clone = polls.clone();
        let authority = mock_server(move |path, _body| {
            if path.contains("/oauth2/devicecode") {
                return (
                    200,
                    json!({
                        "device_code": "dc-123",
                        "user_code": "ABCD1234",
                        "verification_url": "https://login.microsoft.com/device",
                        "interval": "1",
                        "expires_in": "60"
                    })
                    .to_string(),
                );
            }
            if path.contains("/oauth2/token?") {
                let count = polls_clone.fetch_add(1, Ordering::SeqCst);
                if count == 0 {
                    return (400, json!({"error": "authorization_pending"}).to_string());
                }
                return (
                    200,
                    json!({
                        "access_token": "acc-init",
                        "refresh_token": "rt-from-device"
                    })
                    .to_string(),
                );
            }
            (
                200,
                json!({
                    "access_token": "acc-ic3",
                    "refresh_token": "rt-from-device"
                })
                .to_string(),
            )
        })
        .await;

        let store = MemoryStore::new(None);
        let transport = DeviceCodeTransport::with_authority(store.clone(), &authority);
        let mut rx = transport.subscribe();

        let err = transport
            .oauth_token(&Scope::new(IC3, "Teams.AccessAsUser.All"), None, false)
            .unwrap()
            .await
            .unwrap_err();
        assert!(matches!(err, Error::LoginRequired(_)));

        // Wait for Prompt then SignedIn.
        let mut saw_prompt = false;
        loop {
            rx.changed().await.unwrap();
            match rx.borrow().clone() {
                DeviceAuthState::Prompt(p) => {
                    assert_eq!(p.user_code, "ABCD1234");
                    saw_prompt = true;
                }
                DeviceAuthState::SignedIn => break,
                DeviceAuthState::Failed(msg) => panic!("unexpected failure: {msg}"),
                DeviceAuthState::Idle => {}
            }
        }
        assert!(saw_prompt);
        assert_eq!(store.current().as_deref(), Some("rt-from-device"));

        let token = transport
            .oauth_token(&Scope::new(IC3, "Teams.AccessAsUser.All"), None, false)
            .unwrap()
            .await
            .unwrap();
        assert_eq!(token, "acc-ic3");
    }

    #[tokio::test]
    async fn guest_invalid_grant_does_not_clear_home_refresh_token() {
        let authority = mock_server(|_path, _body| {
            (
                400,
                json!({
                    "error": "invalid_grant",
                    "error_description": "AADSTS50076: MFA required"
                })
                .to_string(),
            )
        })
        .await;
        let store = MemoryStore::new(Some("rt-home"));
        let transport = DeviceCodeTransport::with_authority(store.clone(), &authority);

        let err = transport
            .oauth_token(
                &Scope::new(IC3, "Teams.AccessAsUser.All"),
                Some("guest-tenant-id"),
                false,
            )
            .unwrap()
            .await
            .unwrap_err();
        assert!(matches!(err, Error::LoginRequired(_)));
        assert_eq!(store.current().as_deref(), Some("rt-home"));
    }
}
