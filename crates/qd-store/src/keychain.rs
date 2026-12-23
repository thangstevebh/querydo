/// The keychain service of every querydo password.
pub const SERVICE: &str = crate::old_name::NAME;

/// What the user calls the place of saved passwords, after "the".
#[cfg(not(target_os = "linux"))]
pub const KEYCHAIN_NAME: &str = "macOS Keychain";
#[cfg(target_os = "linux")]
pub const KEYCHAIN_NAME: &str = "keyring";

/// The same place inside a sentence, after "the": "missing from the keychain".
#[cfg(not(target_os = "linux"))]
pub const KEYCHAIN_WORD: &str = "keychain";
#[cfg(target_os = "linux")]
pub const KEYCHAIN_WORD: &str = "keyring";

/// Generic passwords in the login keychain of macOS, or items of the Secret Service on Linux (GNOME
/// Keyring, KWallet). On other systems every call fails with
/// [`SecretError::Unavailable`](crate::SecretError::Unavailable).
#[derive(Debug, Clone)]
pub struct Keychain {
    service: String,
}

impl Keychain {
    pub fn new() -> Self {
        Self::with_service(SERVICE)
    }

    /// Tests use their own service, so they never touch real querydo passwords.
    pub fn with_service(service: impl Into<String>) -> Self {
        Self {
            service: service.into(),
        }
    }

    pub fn service(&self) -> &str {
        &self.service
    }
}

impl Default for Keychain {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
mod other {
    use secrecy::SecretString;

    use super::Keychain;
    use crate::secret::{Prompt, SecretError, SecretStore};

    impl SecretStore for Keychain {
        fn get(&self, _: &str, _: Prompt) -> Result<Option<SecretString>, SecretError> {
            Err(SecretError::Unavailable)
        }

        fn set(&self, _: &str, _: &SecretString, _: Prompt) -> Result<(), SecretError> {
            Err(SecretError::Unavailable)
        }

        fn delete(&self, _: &str, _: Prompt) -> Result<(), SecretError> {
            Err(SecretError::Unavailable)
        }
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use std::collections::HashMap;

    use secrecy::{ExposeSecret, SecretString};
    use secret_service::blocking::{Collection, Item, SecretService};
    use secret_service::{EncryptionType, Error as ServiceError, SearchItemsResult};

    use super::Keychain;
    use crate::secret::{Prompt, SecretError, SecretStore};

    const LOCKED: &str = "the keyring is locked, and asking is turned off here";
    const NO_COLLECTION: &str = "the keyring has no collection to save in";

    impl SecretStore for Keychain {
        fn get(&self, account: &str, prompt: Prompt) -> Result<Option<SecretString>, SecretError> {
            let service = connect()?;
            let found = self.find(&service, account, prompt)?;
            let item = match (found.unlocked.first(), found.locked.first()) {
                (Some(item), _) => item,
                (None, Some(item)) => {
                    may_ask(prompt)?;
                    item.unlock().map_err(convert)?;
                    item
                }
                (None, None) => return Ok(None),
            };
            let bytes = item.get_secret().map_err(convert)?;
            String::from_utf8(bytes)
                .map(|text| Some(SecretString::from(text)))
                .map_err(|_| SecretError::Other("the saved password is not UTF-8".to_owned()))
        }

        fn set(
            &self,
            account: &str,
            secret: &SecretString,
            prompt: Prompt,
        ) -> Result<(), SecretError> {
            let service = connect()?;
            let collection = collection(&service)?
                .ok_or_else(|| SecretError::Other(NO_COLLECTION.to_owned()))?;
            if collection.is_locked().map_err(convert)? {
                may_ask(prompt)?;
                collection.unlock().map_err(convert)?;
            }
            collection
                .create_item(
                    &format!("{} {account}", self.service),
                    self.attributes(account),
                    secret.expose_secret().as_bytes(),
                    true,
                    "text/plain",
                )
                .map_err(convert)?;
            Ok(())
        }

        fn delete(&self, account: &str, prompt: Prompt) -> Result<(), SecretError> {
            let service = connect()?;
            let found = self.find(&service, account, prompt)?;
            if !found.locked.is_empty() {
                may_ask(prompt)?;
                let locked: Vec<_> = found.locked.iter().collect();
                service.unlock_all(&locked).map_err(convert)?;
            }
            for item in found.unlocked.iter().chain(&found.locked) {
                item.delete().map_err(convert)?;
            }
            Ok(())
        }
    }

    impl Keychain {
        /// The attributes the keyring crate of Rust gives an item, so other tools find it.
        fn attributes<'a>(&'a self, account: &'a str) -> HashMap<&'a str, &'a str> {
            HashMap::from([("service", self.service.as_str()), ("username", account)])
        }

        /// The items of `account`. oo7, the keyring of Fedora from 45, finds none in a locked
        /// collection, where GNOME Keyring returns them as locked: finding nothing while the
        /// collection is locked unlocks it, or is the locked error of a quiet call.
        fn find<'a>(
            &self,
            service: &'a SecretService<'a>,
            account: &str,
            prompt: Prompt,
        ) -> Result<SearchItemsResult<Item<'a>>, SecretError> {
            let found = service
                .search_items(self.attributes(account))
                .map_err(convert)?;
            if !found.unlocked.is_empty() || !found.locked.is_empty() {
                return Ok(found);
            }
            let Some(collection) = collection(service)? else {
                return Ok(found);
            };
            if !collection.is_locked().map_err(convert)? {
                return Ok(found);
            }
            may_ask(prompt)?;
            collection.unlock().map_err(convert)?;
            service
                .search_items(self.attributes(account))
                .map_err(convert)
        }
    }

    /// No session bus, or no keyring on it, is a system without a keychain: saving a password fails
    /// with what to install.
    fn connect() -> Result<SecretService<'static>, SecretError> {
        SecretService::connect(EncryptionType::Dh).map_err(|error| match error {
            ServiceError::Zbus(_) | ServiceError::ZbusFdo(_) => SecretError::Unavailable,
            other => convert(other),
        })
    }

    /// The login collection, or the only one when the keyring has no default; none when it has
    /// no collection at all.
    fn collection<'a>(
        service: &'a SecretService<'a>,
    ) -> Result<Option<Collection<'a>>, SecretError> {
        let found = match service.get_default_collection() {
            Err(ServiceError::NoResult) => service.get_any_collection(),
            found => found,
        };
        match found {
            Err(ServiceError::NoResult) => Ok(None),
            found => found.map(Some).map_err(convert),
        }
    }

    /// Unlocking shows the keyring's own dialog, which a quiet call may not.
    fn may_ask(prompt: Prompt) -> Result<(), SecretError> {
        match prompt {
            Prompt::Allowed => Ok(()),
            Prompt::Never => Err(SecretError::Other(LOCKED.to_owned())),
        }
    }

    fn convert(error: ServiceError) -> SecretError {
        match error {
            ServiceError::Unavailable => SecretError::Unavailable,
            ServiceError::Locked => SecretError::Other(LOCKED.to_owned()),
            ServiceError::Prompt => {
                SecretError::Other("unlocking the keyring was cancelled".to_owned())
            }
            ServiceError::NoResult => SecretError::Other(NO_COLLECTION.to_owned()),
            other => SecretError::Other(other.to_string()),
        }
    }
}

#[cfg(target_os = "macos")]
mod mac {
    use std::process::{Command, Stdio};
    use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

    use apple_native_keyring_store::keychain::Store;
    use keyring_core::{Entry, Error as KeyringError};
    use secrecy::{ExposeSecret, SecretString};
    use security_framework::os::macos::keychain::{KeychainUserInteractionLock, SecKeychain};

    use super::Keychain;
    use crate::secret::{Prompt, SecretError, SecretStore};

    impl SecretStore for Keychain {
        fn get(&self, account: &str, prompt: Prompt) -> Result<Option<SecretString>, SecretError> {
            let _quiet = quiet(prompt)?;
            match self.entry(account)?.get_password() {
                Ok(password) => Ok(Some(SecretString::from(password))),
                Err(KeyringError::NoEntry) => Ok(None),
                Err(error) => Err(convert(error)),
            }
        }

        fn set(
            &self,
            account: &str,
            secret: &SecretString,
            prompt: Prompt,
        ) -> Result<(), SecretError> {
            let _quiet = quiet(prompt)?;
            match self.entry(account)?.set_password(secret.expose_secret()) {
                Ok(()) => Ok(()),
                Err(error) => match convert(error) {
                    // An item made by another build cannot be overwritten: it cannot be read, so
                    // the keychain tries to add a second one (-25299) or refuses the change
                    // (-25244). Apple's tool may delete it; then a new item takes its place.
                    SecretError::Keychain {
                        code: -25299 | -25244,
                        ..
                    } if self.delete_with_security_tool(account) => self
                        .entry(account)?
                        .set_password(secret.expose_secret())
                        .map_err(convert),
                    other => Err(other),
                },
            }
        }

        fn delete(&self, account: &str, prompt: Prompt) -> Result<(), SecretError> {
            let _quiet = quiet(prompt)?;
            match self.entry(account)?.delete_credential() {
                Ok(()) | Err(KeyringError::NoEntry) => Ok(()),
                // An item made by another build of this program, which is a different program to
                // the keychain while builds are unsigned. Apple's own tool may still delete it,
                // without a dialog.
                Err(error @ KeyringError::NoStorageAccess(_)) => {
                    if self.delete_with_security_tool(account) {
                        Ok(())
                    } else {
                        Err(convert(error))
                    }
                }
                Err(error) => Err(convert(error)),
            }
        }
    }

    impl Keychain {
        fn entry(&self, account: &str) -> Result<Entry, SecretError> {
            let store: Arc<keyring_core::CredentialStore> = Store::new().map_err(convert)?;
            Entry::new_in_store(&store, &self.service, account).map_err(convert)
        }

        fn delete_with_security_tool(&self, account: &str) -> bool {
            const NOT_FOUND: i32 = 44;
            Command::new("/usr/bin/security")
                .args([
                    "delete-generic-password",
                    "-s",
                    &self.service,
                    "-a",
                    account,
                ])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|status| status.success() || status.code() == Some(NOT_FOUND))
        }
    }

    /// One keychain call at a time in this process. Whether macOS may show its dialog is a
    /// single setting for the whole process, so a call on another thread would otherwise turn
    /// the dialog back on during a quiet call, or keep it off during one that may ask. A call
    /// waiting for an answer in the dialog holds up the others: one dialog at a time.
    static TURN: Mutex<()> = Mutex::new(());

    /// Held for the whole of a keychain call. Fields drop in order, so the dialog setting is
    /// back to normal before the next call starts.
    struct Quiet {
        _dialog_off: Option<KeychainUserInteractionLock>,
        _turn: MutexGuard<'static, ()>,
    }

    /// Waits for the keychain calls of other threads, then turns the dialog off for this call
    /// when it may not be shown.
    fn quiet(prompt: Prompt) -> Result<Quiet, SecretError> {
        let turn = TURN.lock().unwrap_or_else(PoisonError::into_inner);
        let dialog_off = match prompt {
            Prompt::Allowed => None,
            Prompt::Never => Some(
                SecKeychain::disable_user_interaction()
                    .map_err(|error| keychain_error(error.code(), error.message()))?,
            ),
        };
        Ok(Quiet {
            _dialog_off: dialog_off,
            _turn: turn,
        })
    }

    fn convert(error: KeyringError) -> SecretError {
        match error {
            KeyringError::PlatformFailure(inner) | KeyringError::NoStorageAccess(inner) => {
                match inner.downcast_ref::<security_framework::base::Error>() {
                    Some(error) => keychain_error(error.code(), error.message()),
                    None => SecretError::Other(inner.to_string()),
                }
            }
            // Both carry the stored bytes, which must not reach a message.
            KeyringError::BadEncoding(_) => {
                SecretError::Other("the saved password is not UTF-8".to_owned())
            }
            KeyringError::BadDataFormat(..) => {
                SecretError::Other("the keychain item is not in the expected format".to_owned())
            }
            other => SecretError::Other(other.to_string()),
        }
    }

    /// macOS describes some refusals in words that mislead here: -25293 reads "The user name or
    /// passphrase you entered is not correct" when no one typed anything.
    fn keychain_error(code: i32, message: Option<String>) -> SecretError {
        let message = match code {
            -128 => "access was denied in the keychain dialog".to_owned(),
            -25293 => "the keychain did not allow this program to read the item".to_owned(),
            -25244 => "the keychain item belongs to another program".to_owned(),
            -25308 => "the keychain needs to ask, and asking is turned off here".to_owned(),
            _ => message.unwrap_or_else(|| "unknown keychain error".to_owned()),
        };
        SecretError::Keychain { code, message }
    }

    #[cfg(test)]
    mod tests {
        use std::sync::Barrier;
        use std::thread;
        use std::time::Duration;

        use security_framework::os::macos::keychain::SecKeychain;

        use super::quiet;
        use crate::secret::Prompt;

        fn dialog_allowed() -> bool {
            SecKeychain::user_interaction_allowed().unwrap()
        }

        /// Only flips the setting of this test process: no keychain item is read, so no dialog
        /// shows even when the test fails.
        #[test]
        fn calls_on_other_threads_keep_the_dialog_setting_of_a_call() {
            const THREADS: usize = 8;
            let start = Barrier::new(THREADS);
            thread::scope(|scope| {
                for n in 0..THREADS {
                    let start = &start;
                    let prompt = if n % 2 == 0 {
                        Prompt::Never
                    } else {
                        Prompt::Allowed
                    };
                    scope.spawn(move || {
                        start.wait();
                        for _ in 0..50 {
                            let _quiet = quiet(prompt).unwrap();
                            thread::sleep(Duration::from_micros(200));
                            assert_eq!(dialog_allowed(), prompt == Prompt::Allowed);
                        }
                    });
                }
            });
            assert!(dialog_allowed());
        }
    }
}
