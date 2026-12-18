//! OS keyring storage for browserless Microsoft OAuth refresh tokens.

use session::RefreshTokenStore;
use store::account::Account;

const SERVICE: &str = "rusty-teams.oauth";

fn account_key(account: &Account) -> String {
    account.name().unwrap_or("default").to_owned()
}

/// Keyring-backed [`RefreshTokenStore`] for [`session::DeviceCodeTransport`].
pub struct KeyringTokenStore {
    key: String,
}

impl KeyringTokenStore {
    pub fn new(account: &Account) -> Self {
        KeyringTokenStore {
            key: account_key(account),
        }
    }
}

impl RefreshTokenStore for KeyringTokenStore {
    fn load(&self) -> Option<String> {
        let _turn = store::keyring_lock();
        let entry = keyring::Entry::new(SERVICE, &self.key).ok()?;
        match entry.get_password() {
            Ok(token) if !token.trim().is_empty() => Some(token),
            _ => None,
        }
    }

    fn save(&self, refresh_token: &str) -> Result<(), String> {
        let _turn = store::keyring_lock();
        let entry = keyring::Entry::new(SERVICE, &self.key).map_err(|e| e.to_string())?;
        entry.set_password(refresh_token).map_err(|e| e.to_string())
    }

    fn clear(&self) {
        let _turn = store::keyring_lock();
        if let Ok(entry) = keyring::Entry::new(SERVICE, &self.key) {
            let _ = entry.delete_credential();
        }
    }
}

/// Best-effort deletion of the saved OAuth refresh token on sign-out.
pub fn delete_refresh_token(account: &Account) -> Result<(), String> {
    let _turn = store::try_keyring_lock();
    let entry = keyring::Entry::new(SERVICE, &account_key(account)).map_err(|e| e.to_string())?;
    match entry.delete_credential() {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(error) => Err(error.to_string()),
    }
}
