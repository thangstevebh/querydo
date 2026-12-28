//! The engine runs on its own tokio runtime; GPUI has its own executor.

use std::future::Future;
use std::io;
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::Global;
use qd_engine::{Engine, KnownHosts, Settings, TunnelOptions};
use qd_store::ConnectionStore;
use tokio::runtime::{Builder, Handle, Runtime};
use tokio::sync::watch;
use tokio::task::JoinHandle;

/// Two workers: sessions mostly wait on the network.
const WORKERS: usize = 2;

pub struct EngineBridge {
    runtime: Option<Runtime>,
    handle: Handle,
    engine: Arc<Engine>,
    /// The files the engine checks SSH host keys against; Trust and Connect writes to its own file.
    known_hosts: Option<KnownHosts>,
}

impl Global for EngineBridge {}

impl EngineBridge {
    /// Every driver of the build; SSH host keys checked against `~/.ssh/known_hosts` and querydo's
    /// own file.
    pub fn new() -> io::Result<Self> {
        let known_hosts = ConnectionStore::open_default()
            .ok()
            .map(|store| KnownHosts::new(store.known_hosts_path()));
        Self::with(known_hosts)
    }

    /// Tests check host keys against their own files, never the user's.
    pub fn with_known_hosts(known_hosts: KnownHosts) -> io::Result<Self> {
        Self::with(Some(known_hosts))
    }

    /// Tests give their own SSH config file, never the user's.
    pub fn with_tunnels(known_hosts: KnownHosts, options: TunnelOptions) -> io::Result<Self> {
        Self::build(Some(known_hosts), options, Settings::default())
    }

    /// Tests reach the memory limit of a session without reading 256 MB.
    pub fn with_memory_cap(bytes: usize) -> io::Result<Self> {
        let settings = Settings {
            memory_cap: bytes,
            ..Settings::default()
        };
        Self::build(None, TunnelOptions::default(), settings)
    }

    fn with(known_hosts: Option<KnownHosts>) -> io::Result<Self> {
        Self::build(known_hosts, TunnelOptions::default(), Settings::default())
    }

    fn build(
        known_hosts: Option<KnownHosts>,
        options: TunnelOptions,
        settings: Settings,
    ) -> io::Result<Self> {
        let runtime = Builder::new_multi_thread()
            .worker_threads(WORKERS)
            .thread_name("qd-engine")
            .enable_all()
            .build()?;
        let engine = Engine::with_default_drivers(settings);
        let engine = match &known_hosts {
            Some(known_hosts) => engine.with_tunnels(known_hosts.clone(), options),
            None => engine,
        };
        Ok(Self {
            handle: runtime.handle().clone(),
            runtime: Some(runtime),
            engine: Arc::new(engine),
            known_hosts,
        })
    }

    pub fn engine(&self) -> &Arc<Engine> {
        &self.engine
    }

    /// `None` when querydo has no folder for its files: a new SSH server cannot be trusted.
    pub fn known_hosts(&self) -> Option<&KnownHosts> {
        self.known_hosts.as_ref()
    }

    /// Every async call into the engine (`open`, `run`, `cancel`, `close`, `Script::next`) goes
    /// through here: they spawn tasks of their own, which need the runtime. A GPUI task awaits the
    /// handle.
    pub fn spawn<F>(&self, future: F) -> JoinHandle<F::Output>
    where
        F: Future + Send + 'static,
        F::Output: Send + 'static,
    {
        self.handle.spawn(future)
    }

    /// `work` goes on when nobody waits for it any more. What it came to is for all who hear of it,
    /// with [`heard`].
    pub fn spawn_to_the_end<T: Clone + Send + Sync + 'static>(
        &self,
        work: impl Future<Output = T> + Send + 'static,
    ) -> watch::Receiver<Option<T>> {
        let (ended, end) = watch::channel(None);
        self.handle.spawn(async move {
            ended.send_replace(Some(work.await));
        });
        end
    }

    /// For a task that awaits something else before it calls the engine: spawning on this
    /// handle is [`Self::spawn`].
    pub fn runtime(&self) -> Handle {
        self.handle.clone()
    }

    /// Waits at most `limit` for running tasks; later calls to [`Self::spawn`] fail their handle.
    pub fn shutdown(&mut self, limit: Duration) {
        if let Some(runtime) = self.runtime.take() {
            runtime.shutdown_timeout(limit);
        }
    }
}

/// Once there is something in it.
pub async fn heard<T: Clone>(mut end: watch::Receiver<Option<T>>) -> Option<T> {
    let end = end.wait_for(Option::is_some).await.ok()?;
    end.clone()
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::task::{Context, Poll, Wake, Waker};
    use std::thread::{self, Thread};

    use qd_core::ConnectionConfig;
    use qd_engine::RunState;

    use super::*;

    /// Polls on the calling thread, like a GPUI task does: outside the runtime.
    fn block_on<F: Future>(future: F) -> F::Output {
        struct Unpark(Thread);
        impl Wake for Unpark {
            fn wake(self: Arc<Self>) {
                self.0.unpark();
            }
        }
        let waker = Waker::from(Arc::new(Unpark(thread::current())));
        let mut context = Context::from_waker(&waker);
        let mut future = std::pin::pin!(future);
        loop {
            match future.as_mut().poll(&mut context) {
                Poll::Ready(output) => return output,
                Poll::Pending => thread::park(),
            }
        }
    }

    #[test]
    fn engine_calls_run_on_the_bridge() {
        let mut bridge = EngineBridge::new().unwrap();
        let engine = bridge.engine().clone();
        let (config, _) = ConnectionConfig::from_url("sqlite::memory:").unwrap();
        let session = block_on(bridge.spawn(async move {
            engine
                .open(
                    &config,
                    &qd_engine::Secrets::default(),
                    engine.session_options(),
                )
                .await
        }))
        .unwrap()
        .unwrap();
        let mut run = block_on(bridge.spawn({
            let session = session.clone();
            async move { session.run("select 1 union all select 2").await }
        }))
        .unwrap()
        .unwrap();
        run.load_all();
        let status = block_on(async { run.finished().await });
        assert_eq!((status.state, status.loaded), (RunState::Done, 2));
        bridge.shutdown(Duration::from_secs(2));
        assert!(block_on(bridge.spawn(async {})).is_err());
    }
}
