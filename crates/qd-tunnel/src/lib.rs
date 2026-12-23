//! SSH tunnels for the engine: an SSH session through one server or several, and for each database
//! behind it a local port on `127.0.0.1`, one `direct-tcpip` channel per connection to that port.
//! Drivers never know: they connect to the local port. Host keys are checked against the user's
//! known_hosts files and querydo's own, and trusted keys are written to the latter.

mod auth;
mod known_hosts;
mod route;
mod session;
mod ssh_config;
mod tunnel;

pub use known_hosts::{HostKeyStatus, KnownHosts, fingerprint, key_type};
pub use route::Route;
pub use russh::keys::PublicKey;
pub use session::{SshSecrets, SshSession, WeakSession};
pub use ssh_config::{NameSettings, config_names, name_settings};
pub use tunnel::{Target, Tunnel, TunnelOptions, TunnelWatch};

#[cfg(feature = "testing")]
pub mod testing;
