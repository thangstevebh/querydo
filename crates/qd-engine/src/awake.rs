/// Keeps the computer from going to sleep by itself while an export, an import, a copy of tables or
/// a change of many documents runs, until it drops. Closing the lid still puts it to sleep. macOS
/// and Linux (logind); elsewhere it does nothing.
pub(crate) struct KeepAwake(#[allow(dead_code)] system::Activity);

impl KeepAwake {
    pub fn exporting() -> Self {
        Self(system::Activity::begin("querydo is exporting"))
    }

    pub fn importing() -> Self {
        Self(system::Activity::begin("querydo is importing"))
    }

    pub fn copying() -> Self {
        Self(system::Activity::begin("querydo is copying tables"))
    }

    pub fn changing() -> Self {
        Self(system::Activity::begin("querydo is changing documents"))
    }
}

#[cfg(target_os = "macos")]
mod system {
    use objc2::rc::{Retained, autoreleasepool};
    use objc2::runtime::{NSObjectProtocol, ProtocolObject};
    use objc2_foundation::{NSActivityOptions, NSProcessInfo, NSString};

    pub struct Activity(Retained<ProtocolObject<dyn NSObjectProtocol>>);

    // SAFETY: `NSProcessInfo` is thread-safe, and the token is an opaque object that is only ever
    // handed back to it.
    unsafe impl Send for Activity {}
    unsafe impl Sync for Activity {}

    impl Activity {
        /// `reason` is what `pmset -g assertions` shows.
        pub fn begin(reason: &str) -> Self {
            // A tokio thread has no pool of its own.
            autoreleasepool(|_| {
                Self(
                    NSProcessInfo::processInfo().beginActivityWithOptions_reason(
                        NSActivityOptions::UserInitiated,
                        &NSString::from_str(reason),
                    ),
                )
            })
        }
    }

    impl Drop for Activity {
        fn drop(&mut self) {
            // SAFETY: the token came from `beginActivityWithOptions:reason:` and ends once.
            autoreleasepool(|_| unsafe { NSProcessInfo::processInfo().endActivity(&self.0) });
        }
    }
}

#[cfg(target_os = "linux")]
mod system {
    use zbus::blocking::Connection;
    use zbus::zvariant::OwnedFd;

    /// logind holds the lock while the descriptor is open.
    pub struct Activity(#[allow(dead_code)] pub(super) Option<OwnedFd>);

    impl Activity {
        /// `reason` is what `systemd-inhibit --list` shows. Without logind (a container, another
        /// init) the work goes on awake or not, and the log says why.
        pub fn begin(reason: &str) -> Self {
            match inhibit(reason) {
                Ok(fd) => Self(Some(fd)),
                Err(error) => {
                    tracing::warn!("cannot keep the computer awake: {error}");
                    Self(None)
                }
            }
        }
    }

    fn inhibit(reason: &str) -> zbus::Result<OwnedFd> {
        let connection = Connection::system()?;
        let reply = connection.call_method(
            Some("org.freedesktop.login1"),
            "/org/freedesktop/login1",
            Some("org.freedesktop.login1.Manager"),
            "Inhibit",
            &("idle:sleep", "querydo", reason, "block"),
        )?;
        reply.body().deserialize()
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
mod system {
    pub struct Activity;

    impl Activity {
        pub fn begin(_reason: &str) -> Self {
            Self
        }
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use std::process::Command;

    use super::*;

    /// What `pmset` says this process holds.
    fn held(reason: &str) -> usize {
        let output = Command::new("/usr/bin/pmset")
            .args(["-g", "assertions"])
            .output()
            .unwrap();
        let process = format!("pid {}(", std::process::id());
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter(|line| line.contains(&process) && line.contains(reason))
            .filter(|line| line.contains("PreventUserIdleSystemSleep"))
            .count()
    }

    #[test]
    fn the_computer_is_kept_awake_until_the_last_one_drops() {
        let reason = "querydo is importing";
        assert_eq!(held(reason), 0);
        let one = KeepAwake::importing();
        let other = std::thread::spawn(KeepAwake::importing).join().unwrap();
        assert!(held(reason) > 0);
        drop(one);
        assert!(held(reason) > 0);
        std::thread::spawn(move || drop(other)).join().unwrap();
        assert_eq!(held(reason), 0);
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    /// The build container has no logind: the export goes on without the lock.
    #[test]
    fn without_logind_the_work_goes_on() {
        let awake = KeepAwake::exporting();
        assert!(awake.0.0.is_none() || std::path::Path::new("/run/systemd/system").exists());
    }
}
