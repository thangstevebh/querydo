//! A Linux system without a session bus, or without a keyring on it, has no keychain: every call
//! says so, and the app can tell the user why the password was not saved.
#![cfg(target_os = "linux")]

use qd_store::{Keychain, Prompt, SecretError, SecretStore};
use secrecy::SecretString;

#[test]
fn without_a_session_bus_there_is_no_keychain() {
    // SAFETY: the only test of this binary, so no other thread reads the environment.
    unsafe {
        std::env::set_var(
            "DBUS_SESSION_BUS_ADDRESS",
            "unix:path=/nonexistent/querydo-test-bus",
        )
    };
    let keychain = Keychain::with_service("querydo-test");
    let secret = SecretString::from("pw");
    assert_eq!(
        keychain
            .get("x", Prompt::Never)
            .map(|found| found.is_some()),
        Err(SecretError::Unavailable)
    );
    assert_eq!(
        keychain.set("x", &secret, Prompt::Never),
        Err(SecretError::Unavailable)
    );
    assert_eq!(
        keychain.delete("x", Prompt::Never),
        Err(SecretError::Unavailable)
    );
    assert_eq!(
        SecretError::Unavailable.to_string(),
        "there is no keyring on this system: install GNOME Keyring or KWallet to save passwords",
        "says what to install"
    );
}
