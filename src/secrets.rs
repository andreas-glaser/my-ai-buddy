//! API keys in the OS keychain (service `my-ai-buddy`). A missing key is not an error.

use std::sync::OnceLock;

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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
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

fn init_store() -> Result<(), String> {
    #[cfg(target_os = "linux")]
    let store = zbus_secret_service_keyring_store::Store::new().map_err(|e| {
        format!("No keychain available (is a Secret Service such as GNOME Keyring running?): {e}")
    })?;
    #[cfg(target_os = "macos")]
    let store = apple_native_keyring_store::keychain::Store::new()
        .map_err(|e| format!("Keychain unavailable: {e}"))?;
    keyring_core::set_default_store(store);
    Ok(())
}

fn entry(account: Account) -> Result<Entry, String> {
    static STORE: OnceLock<Result<(), String>> = OnceLock::new();
    STORE.get_or_init(init_store).clone()?;
    Entry::new(service(), account.user()).map_err(|e| format!("Keychain error: {e}"))
}

/// Blocks while the keychain is locked and asks the user to unlock it; call from a worker thread.
pub fn get(account: Account) -> Result<Option<String>, String> {
    match entry(account)?.get_password() {
        Ok(key) if key.trim().is_empty() => Ok(None),
        Ok(key) => Ok(Some(key.trim().to_string())),
        Err(Error::NoEntry) => Ok(None),
        Err(e) => Err(format!("Could not read the API key from the keychain: {e}")),
    }
}

/// An empty key removes the entry.
pub fn set(account: Account, key: &str) -> Result<(), String> {
    let entry = entry(account)?;
    let key = key.trim();
    if key.is_empty() {
        return match entry.delete_credential() {
            Ok(()) | Err(Error::NoEntry) => Ok(()),
            Err(e) => Err(format!(
                "Could not remove the API key from the keychain: {e}"
            )),
        };
    }
    entry
        .set_password(key)
        .map_err(|e| format!("Could not store the API key in the keychain: {e}"))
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
}
