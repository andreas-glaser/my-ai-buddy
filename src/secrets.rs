//! API keys in the OS keychain (service `my-ai-buddy`). A missing key is not an error.
//!
//! Reads are serialized and cached in memory per account so startup, Settings,
//! model refreshes, and worker threads never trigger duplicate OS keychain prompts.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use keyring_core::{Entry, Error};

const SERVICE: &str = "my-ai-buddy";
/// Names another keychain service, so an isolated preview instance can show, save,
/// and remove keys without touching the real ones.
const SERVICE_ENV: &str = "MAB_KEYCHAIN_SERVICE";

fn service() -> &'static str {
    static NAME: OnceLock<String> = OnceLock::new();
    NAME.get_or_init(|| service_name(std::env::var(SERVICE_ENV).ok()))
}

fn service_name(configured: Option<String>) -> String {
    configured
        .map(|name| name.trim().to_string())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| SERVICE.to_string())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Account {
    Stt,
    Llm,
    Tts,
}

impl Account {
    fn user(self) -> &'static str {
        match self {
            Account::Stt => "stt-api-key",
            Account::Llm => "llm-api-key",
            Account::Tts => "tts-api-key",
        }
    }
}

#[derive(Default)]
struct SecretCache {
    entries: HashMap<Account, Result<Option<String>, String>>,
}

impl SecretCache {
    fn get_or_load(
        &mut self,
        account: Account,
        load: impl FnOnce(Account) -> Result<Option<String>, String>,
    ) -> Result<Option<String>, String> {
        if let Some(cached) = self.entries.get(&account) {
            return cached.clone();
        }
        let value = load(account);
        self.entries.insert(account, value.clone());
        value
    }

    fn set_cached(&mut self, account: Account, value: Option<String>) {
        self.entries.insert(account, Ok(value));
    }
}

fn cache() -> &'static Mutex<SecretCache> {
    static CACHE: OnceLock<Mutex<SecretCache>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(SecretCache::default()))
}

fn init_store() -> Result<(), String> {
    #[cfg(target_os = "linux")]
    let store = zbus_secret_service_keyring_store::Store::new().map_err(|e| {
        format!("No keychain available (is a Secret Service such as GNOME Keyring running?): {e}")
    })?;
    #[cfg(target_os = "macos")]
    let store = apple_native_keyring_store::keychain::Store::new()
        .map_err(|e| format!("Keychain unavailable: {e}"))?;
    #[cfg(target_os = "windows")]
    let store = windows_native_keyring_store::Store::new()
        .map_err(|e| format!("Windows Credential Manager unavailable: {e}"))?;
    keyring_core::set_default_store(store);
    Ok(())
}

fn entry(account: Account) -> Result<Entry, String> {
    static STORE: OnceLock<Result<(), String>> = OnceLock::new();
    STORE.get_or_init(init_store).clone()?;
    Entry::new(service(), account.user()).map_err(|e| format!("Keychain error: {e}"))
}

fn read_from_keychain(account: Account) -> Result<Option<String>, String> {
    match entry(account)?.get_password() {
        Ok(key) if key.trim().is_empty() => Ok(None),
        Ok(key) => Ok(Some(key.trim().to_string())),
        Err(Error::NoEntry) => Ok(None),
        Err(e) => Err(format!("Could not read the API key from the keychain: {e}")),
    }
}

/// Reads an API key, caching the result in memory for the life of the process
/// so startup and UI callers never prompt the OS keychain more than once per account.
/// Call from a worker thread (the first read may block while the keychain unlocks).
pub fn get(account: Account) -> Result<Option<String>, String> {
    let mut guard = cache().lock().unwrap_or_else(|p| p.into_inner());
    guard.get_or_load(account, read_from_keychain)
}

/// An empty key removes the entry and updates the in-process cache.
pub fn set(account: Account, key: &str) -> Result<(), String> {
    let mut guard = cache().lock().unwrap_or_else(|p| p.into_inner());
    let entry = entry(account)?;
    let key = key.trim();
    if key.is_empty() {
        match entry.delete_credential() {
            Ok(()) | Err(Error::NoEntry) => {
                guard.set_cached(account, None);
                return Ok(());
            }
            Err(e) => {
                return Err(format!(
                    "Could not remove the API key from the keychain: {e}"
                ));
            }
        }
    }
    entry
        .set_password(key)
        .map_err(|e| format!("Could not store the API key in the keychain: {e}"))?;
    guard.set_cached(account, Some(key.to_string()));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_service_is_the_app_id_unless_overridden() {
        assert_eq!(service_name(None), "my-ai-buddy");
        assert_eq!(service_name(Some("  ".into())), "my-ai-buddy");
        assert_eq!(
            service_name(Some("my-ai-buddy-preview".into())),
            "my-ai-buddy-preview"
        );
    }

    #[test]
    fn cache_reads_each_account_once_and_updates_on_save() {
        let mut cache = SecretCache::default();
        let mut calls = 0usize;

        let first = cache.get_or_load(Account::Stt, |_| {
            calls += 1;
            Ok(Some("synthetic-key".into()))
        });
        let second = cache.get_or_load(Account::Stt, |_| {
            calls += 1;
            Ok(Some("should-not-run".into()))
        });
        assert_eq!(first, Ok(Some("synthetic-key".into())));
        assert_eq!(second, Ok(Some("synthetic-key".into())));
        assert_eq!(calls, 1, "second read must hit the in-process cache");

        // A denied read is also cached so background callers do not spam prompts.
        let denied = cache.get_or_load(Account::Llm, |_| {
            calls += 1;
            Err("denied".into())
        });
        let denied_again = cache.get_or_load(Account::Llm, |_| {
            calls += 1;
            Ok(None)
        });
        assert_eq!(denied, Err("denied".into()));
        assert_eq!(denied_again, Err("denied".into()));
        assert_eq!(calls, 2);

        // Saving updates the cache immediately without re-reading the keychain.
        cache.set_cached(Account::Llm, Some("new-key".into()));
        assert_eq!(
            cache.get_or_load(Account::Llm, |_| unreachable!()),
            Ok(Some("new-key".into()))
        );
        cache.set_cached(Account::Llm, None);
        assert_eq!(
            cache.get_or_load(Account::Llm, |_| unreachable!()),
            Ok(None)
        );
    }
}
