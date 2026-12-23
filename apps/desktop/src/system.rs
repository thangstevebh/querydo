//! What the app says differently on Linux: the keyring for the macOS Keychain.

/// `linux` on Linux, `mac` elsewhere. Both are built, so both keys of the string table stay
/// in the code and in the check of `every_key_in_the_code_is_in_the_string_table`.
pub fn on_linux<T>(mac: T, linux: T) -> T {
    if cfg!(target_os = "linux") {
        linux
    } else {
        mac
    }
}
