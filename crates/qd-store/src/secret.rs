use secrecy::SecretString;

/// May macOS show its keychain dialog ("qd wants to use your confidential information")? The dialog
/// waits until someone answers, so `Never` is for runs without a person at a terminal: the call
/// then fails within milliseconds instead.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Prompt {
    Allowed,
    Never,
}

/// Never holds the secret itself.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SecretError {
    #[cfg_attr(
        target_os = "linux",
        error(
            "there is no keyring on this system: install GNOME Keyring or KWallet to save passwords"
        )
    )]
    #[cfg_attr(not(target_os = "linux"), error("there is no keychain on this system"))]
    Unavailable,
    #[error("{message} (keychain error {code})")]
    Keychain { code: i32, message: String },
    #[error("{0}")]
    Other(String),
}

/// Where passwords live. `account` names one secret; the store adds its own service name.
pub trait SecretStore: Send + Sync {
    /// `Ok(None)` when there is no such secret.
    fn get(&self, account: &str, prompt: Prompt) -> Result<Option<SecretString>, SecretError>;
    fn set(&self, account: &str, secret: &SecretString, prompt: Prompt) -> Result<(), SecretError>;
    /// `Ok` also when there is no such secret.
    fn delete(&self, account: &str, prompt: Prompt) -> Result<(), SecretError>;
}

#[cfg(any(test, feature = "testing"))]
pub use memory::MemorySecrets;

#[cfg(any(test, feature = "testing"))]
mod memory {
    use std::collections::BTreeMap;
    use std::sync::Mutex;

    use secrecy::{ExposeSecret, SecretString};

    use super::{Prompt, SecretError, SecretStore};

    /// Secrets in memory, for tests on systems without a keychain.
    #[derive(Debug, Default)]
    pub struct MemorySecrets(Mutex<BTreeMap<String, String>>);

    impl MemorySecrets {
        pub fn accounts(&self) -> Vec<String> {
            self.0.lock().unwrap().keys().cloned().collect()
        }
    }

    impl SecretStore for MemorySecrets {
        fn get(&self, account: &str, _: Prompt) -> Result<Option<SecretString>, SecretError> {
            Ok(self
                .0
                .lock()
                .unwrap()
                .get(account)
                .map(|secret| SecretString::from(secret.clone())))
        }

        fn set(&self, account: &str, secret: &SecretString, _: Prompt) -> Result<(), SecretError> {
            self.0
                .lock()
                .unwrap()
                .insert(account.to_owned(), secret.expose_secret().to_owned());
            Ok(())
        }

        fn delete(&self, account: &str, _: Prompt) -> Result<(), SecretError> {
            self.0.lock().unwrap().remove(account);
            Ok(())
        }
    }
}
