// SPDX-License-Identifier: GPL-3.0-or-later

//! API keys and tokens in the OS keychain (macOS Keychain, Secret Service on
//! Linux, Credential Manager on Windows), never in the settings file.
//!
//! # See also
//! - keyring crate: <https://docs.rs/keyring>

/// Keychain service name of every TkmViewer secret.
const SERVICE: &str = "ro.tribootech.taskmonitor.viewer";

/// Account name of the Anthropic API key.
pub const ANTHROPIC_KEY: &str = "anthropic-api-key";

/// Account name of the GitHub token for Copilot.
pub const COPILOT_TOKEN: &str = "github-copilot-token";

/// Reads a secret.
///
/// # Returns
/// `Ok(None)` when nothing is stored under `account`.
///
/// # Errors
/// The keychain is missing or refused access.
pub fn get(account: &str) -> Result<Option<String>, String> {
    let e = keyring::Entry::new(SERVICE, account).map_err(|e| e.to_string())?;
    match e.get_password() {
        Ok(s) => Ok(Some(s)),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(e) => Err(e.to_string()),
    }
}

/// Stores a secret, or deletes it when `value` is empty.
///
/// # Errors
/// The keychain is missing or refused access.
pub fn set(account: &str, value: &str) -> Result<(), String> {
    let e = keyring::Entry::new(SERVICE, account).map_err(|e| e.to_string())?;
    if value.is_empty() {
        match e.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(e.to_string()),
        }
    } else {
        e.set_password(value).map_err(|e| e.to_string())
    }
}
