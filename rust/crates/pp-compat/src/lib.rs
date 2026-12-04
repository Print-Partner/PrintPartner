mod account_pin;
pub use account_pin::DesktopAccountPin;
pub mod drain;
mod logs;
pub use logs::{CoreLog, log_folder, recent_diagnostics, recent_logs};
#[cfg(unix)]
mod parent_death;
pub mod redact;
pub mod settings;
#[cfg(unix)]
mod unix;
#[cfg(unix)]
use unix as platform;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
use windows as platform;

/// The supervised child process.
pub use platform::Child;
use platform::ParentDeathGuard;
mod release;
use anyhow::{Context, Result, bail, ensure};
use axum::{
    body::Body,
    http::{HeaderValue, Request, Response},
};
use hmac::{Hmac, Mac};
use http_body_util::BodyExt;
use hyper_util::rt::TokioIo;
pub use release::{MeasuredBundle, verify_bundle};
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use std::{
    path::{Path, PathBuf},
    process::{ExitStatus, Stdio},
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{
    io::AsyncWriteExt,
    process::{ChildStdin, Command},
    sync::{mpsc, watch},
    task::JoinHandle,
};
use tokio_util::{
    sync::CancellationToken,
    task::{TaskTracker, task_tracker::TaskTrackerToken},
};

#[derive(Clone)]
pub struct Bundle {
    pub node: PathBuf,
    pub entry: PathBuf,
    pub web_root: PathBuf,
    pub runtime_version: String,
    pub commit: String,
}

impl Bundle {
    /// The community manifests Node reads: `manifest-apply.js` sits in
    /// `services/` next to `entry` and joins `../data/manifests`.
    pub fn community_manifests_dir(&self) -> Option<PathBuf> {
        // ast-grep-ignore: no-writer-family-literal -- Node's shipped community manifests, read only; Rust never writes them.
        self.entry.parent().map(|dist| dist.join("data/manifests"))
    }
}

static SPAWN_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Start `command` while no compat spawn holds inheritable handles. On
/// Windows a child created with handle inheritance gets every inheritable
/// handle in the process, and Node's pipe ends are inheritable for the length
/// of its `CreateProcessW` call; a child that keeps them would hide stdin EOF
/// from Node and the log readers. Every other child the process starts goes
/// through here.
pub fn spawn_child(command: &mut Command) -> std::io::Result<tokio::process::Child> {
    let _spawning = SPAWN_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    command.spawn()
}

#[cfg(test)]
pub type BeforeSetup = Box<dyn Fn(&Path, u32) -> Result<()> + Send + Sync>;

pub struct SpawnSpec {
    pub account_pin: DesktopAccountPin,
    pub bundle: MeasuredBundle,
    pub data_dir: PathBuf,
    pub runtime_dir: PathBuf,
    #[cfg(test)]
    pub setup_padding: String,
    /// The exclusive printpartner.lock descriptor, inherited by the supervised child.
    pub storage_lock: std::fs::File,
    pub port: u16,
    pub gateway_rate_limit: bool,
    /// User settings for the child's environment. Only `Owner::DesktopSettings` names.
    pub settings: Vec<(&'static str, String)>,
    #[cfg(test)]
    pub before_setup: BeforeSetup,
}

#[derive(Clone, Debug, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Status {
    Starting,
    Ready { generation: String, pid: u32 },
    Backoff { attempt: usize },
    Guarded,
    Stopping,
    Stopped,
    Failed,
}

#[derive(Clone)]
pub struct Endpoint {
    channel: Arc<platform::Channel>,
    generation: String,
    key: [u8; 32],
    connections: Arc<Connections>,
}

/// The Node child's end of an [`Endpoint::fake`] channel.
pub struct FakeChild(platform::FakeChild);

/// One connection a [`FakeChild`] accepted.
pub type FakeStream = platform::FakeStream;

impl FakeChild {
    /// The next connection the endpoint opens to its child.
    pub async fn accept(&mut self) -> std::io::Result<FakeStream> {
        self.0.accept().await
    }
}

struct Connections {
    closed: Mutex<bool>,
    tasks: TaskTracker,
    cancelled: CancellationToken,
}
impl Connections {
    fn new() -> Self {
        Self {
            closed: Mutex::new(false),
            tasks: TaskTracker::new(),
            cancelled: CancellationToken::new(),
        }
    }
    fn admit(&self) -> Result<TaskTrackerToken> {
        let closed = self.closed.lock().expect("Connection gate poisoned");
        anyhow::ensure!(!*closed, "Compatibility generation is stopping");
        Ok(self.tasks.token())
    }
    fn close(&self) {
        *self.closed.lock().expect("Connection gate poisoned") = true;
        self.cancelled.cancel();
        self.tasks.close();
    }
    async fn join(&self) -> Result<()> {
        tokio::time::timeout(Duration::from_secs(2), self.tasks.wait())
            .await
            .context("Compatibility connection join timed out")
    }
}

#[derive(Serialize, Deserialize)]
struct Principal<'a> {
    version: u8,
    generation: &'a str,
    tenant: &'a str,
    actor: &'a str,
    method: &'a str,
    target: &'a str,
    issued_at: u64,
}

impl Endpoint {
    /// Authenticate a quota debit from this private, measured Node generation.
    pub fn rate_limit_bucket(&self, encoded: &str, signature: &str) -> Option<bool> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Debit {
            generation: String,
            bucket: String,
            issued_at: u64,
        }
        if encoded.len() > 1024 || signature.len() != 64 {
            return None;
        }
        let mut verifier = Hmac::<Sha256>::new_from_slice(&self.key).ok()?;
        verifier.update(encoded.as_bytes());
        verifier.verify_slice(&hex::decode(signature).ok()?).ok()?;
        let debit: Debit = serde_json::from_slice(&hex::decode(encoded).ok()?).ok()?;
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()?
            .as_millis() as u64;
        if debit.generation != self.generation || now.abs_diff(debit.issued_at) > 5000 {
            return None;
        }
        match debit.bucket.as_str() {
            "app" => Some(false),
            "media" => Some(true),
            _ => None,
        }
    }

    /// Socket endpoint with no child. Tests drop publication while a refresh is blocked on it.
    pub fn bound_to(socket: impl Into<PathBuf>) -> Arc<Self> {
        Self::without_child(platform::Channel::unbound(socket.into()))
    }

    /// Endpoint with no child process, for tests. The returned [`FakeChild`]
    /// stands in for Node on a channel in `dir`: a Unix socket, or a named pipe
    /// on Windows.
    pub fn fake(dir: &Path) -> std::io::Result<(Arc<Self>, FakeChild)> {
        let (channel, child) = platform::fake_channel(dir)?;
        Ok((Self::without_child(channel), FakeChild(child)))
    }

    fn without_child(channel: platform::Channel) -> Arc<Self> {
        Arc::new(Self {
            channel: Arc::new(channel),
            generation: "test-generation".into(),
            key: [9; 32],
            connections: Arc::new(Connections::new()),
        })
    }

    pub async fn forward(&self, mut request: Request<Body>) -> Result<Response<Body>> {
        let admitted = self.connections.admit()?;
        let target = request
            .uri()
            .path_and_query()
            .context("Missing request target")?
            .as_str()
            .to_owned();
        let assertion = Principal {
            version: 1,
            generation: &self.generation,
            tenant: "default",
            actor: "desktop-owner",
            method: request.method().as_str(),
            target: &target,
            issued_at: SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis() as u64,
        };
        let encoded = hex::encode(serde_json::to_vec(&assertion)?);
        let mut signer = Hmac::<Sha256>::new_from_slice(&self.key)?;
        signer.update(encoded.as_bytes());
        let signature = hex::encode(signer.finalize().into_bytes());
        request
            .headers_mut()
            .insert("x-pp-principal", HeaderValue::from_str(&encoded)?);
        request
            .headers_mut()
            .insert("x-pp-signature", HeaderValue::from_str(&signature)?);
        request
            .headers_mut()
            .insert("host", HeaderValue::from_static("desktop-compat"));
        let stream = tokio::select! {
            biased;
            _ = self.connections.cancelled.cancelled() => bail!("Compatibility connection stopped"),
            stream = self.channel.connect() => stream.context("Compatibility socket unavailable")?,
        };
        let (mut sender, connection) = tokio::select! {
            biased;
            _ = self.connections.cancelled.cancelled() => bail!("Compatibility connection stopped"),
            handshake = hyper::client::conn::http1::handshake(TokioIo::new(stream)) => handshake?,
        };
        let cancelled = self.connections.cancelled.clone();
        tokio::spawn(async move {
            let _admitted = admitted;
            tokio::select! {
                biased;
                _ = cancelled.cancelled() => {},
                _ = connection.with_upgrades() => {},
            }
        });
        let response = tokio::select! {
            biased;
            _ = self.connections.cancelled.cancelled() => bail!("Compatibility dispatch outcome unknown"),
            response = sender.send_request(request) => response.context("Compatibility dispatch outcome unknown")?,
        };
        Ok(response.map(Body::new))
    }

    async fn ready(&self, bundle: &Bundle, cancelled: &CancellationToken) -> bool {
        let probe = async {
            let response = self
                .forward(Request::builder().uri("/health").body(Body::empty())?)
                .await?;
            if !response.status().is_success() {
                bail!("Health denied");
            }
            let bytes = http_body_util::Limited::new(response.into_body(), 65536)
                .collect()
                .await
                .map_err(|_| anyhow::anyhow!("Invalid health response body"))?
                .to_bytes();
            let health: serde_json::Value = serde_json::from_slice(&bytes)?;
            if health["ok"] != true
                || health["version"] != bundle.runtime_version
                || health["release"]["commit"] != bundle.commit
            {
                bail!("Release or database health mismatch");
            }
            Ok::<(), anyhow::Error>(())
        };
        tokio::select! {
            biased;
            _ = cancelled.cancelled() => false,
            result = tokio::time::timeout(Duration::from_secs(2), probe) => {
                matches!(result, Ok(Ok(())))
            }
        }
    }
}

#[derive(Clone)]
pub struct CompatHandle {
    endpoint: watch::Receiver<Option<Arc<Endpoint>>>,
    pub status: watch::Receiver<Status>,
    recover: mpsc::Sender<()>,
}

impl CompatHandle {
    /// No child endpoint is published. Node-owned routes must fail closed.
    pub fn unpublished() -> Self {
        let (_endpoints, endpoint) = watch::channel(None);
        let (_states, status) = watch::channel(Status::Starting);
        let (recover, _recovery) = mpsc::channel(1);
        Self {
            endpoint,
            status,
            recover,
        }
    }

    /// Caller replaces the published child. `None` is an unpublished backend.
    pub fn replaceable(
        endpoint: Option<Arc<Endpoint>>,
    ) -> (Self, watch::Sender<Option<Arc<Endpoint>>>) {
        let (tx, rx) = watch::channel(endpoint);
        let (_states, status) = watch::channel(Status::Starting);
        let (recover, _recovery) = mpsc::channel(1);
        (
            Self {
                endpoint: rx,
                status,
                recover,
            },
            tx,
        )
    }

    pub fn endpoint(&self) -> Option<Arc<Endpoint>> {
        self.endpoint.borrow().clone()
    }
    pub async fn recover(&self) -> Result<()> {
        let status = self.status.borrow();
        if !matches!(*status, Status::Guarded) {
            bail!("Recovery is available only after the crash guard stops the child");
        }
        // Keep the status read lock through admission so Starting can drain
        // every request admitted against this guard before spawning again.
        let result = self.recover.try_send(()).map_err(|error| match error {
            mpsc::error::TrySendError::Full(()) => anyhow::anyhow!("Recovery already requested"),
            mpsc::error::TrySendError::Closed(()) => anyhow::anyhow!("Supervisor stopped"),
        });
        drop(status);
        result
    }
}

pub struct Supervisor {
    pub handle: CompatHandle,
    stop: CancellationToken,
    restarts_disarmed: CancellationToken,
    task: Option<JoinHandle<Result<CompatExit>>>,
}

fn restarts_blocked(cancelled: &CancellationToken, disarmed: &CancellationToken) -> bool {
    !drain::restarts_allowed(cancelled.is_cancelled() || disarmed.is_cancelled())
}

fn startup_probe_publishes(blocked: bool, probe_ready: bool) -> bool {
    probe_ready && !blocked
}

struct Process {
    child: Child,
    pid: u32,
    stdin: Option<ChildStdin>,
    endpoint: Arc<Endpoint>,
    logs: Vec<JoinHandle<()>>,
    parent_death: Option<ParentDeathGuard>,
}

#[derive(Debug)]
enum StopOutcome {
    Observed(ExitStatus),
    Forced(ExitStatus),
}

impl StopOutcome {
    fn exit(&self) -> CompatExit {
        match self {
            Self::Observed(_) => CompatExit::Graceful,
            Self::Forced(_) => CompatExit::Forced,
        }
    }
}

/// Evidence from the last compatibility child when supervision ends.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CompatExit {
    /// A planned stop exited without parent-forced termination, or no child ever started.
    Graceful,
    /// The parent SIGKILLed the leader or surviving process-group members.
    Forced,
    /// The last child was reaped after an unplanned exit or failed readiness/health.
    Interrupted,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StopIntent {
    PlannedShutdown,
    Restart,
}

#[derive(Default)]
struct CleanupErrors {
    first: Option<anyhow::Error>,
}

impl CleanupErrors {
    fn capture<T>(&mut self, result: Result<T>) -> Option<T> {
        match result {
            Ok(value) => Some(value),
            Err(error) => {
                if self.first.is_none() {
                    self.first = Some(error);
                }
                None
            }
        }
    }

    fn finish(self) -> Result<()> {
        match self.first {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }
}

fn validate_stop_outcome(outcome: StopOutcome, intent: StopIntent) -> Result<()> {
    match (outcome, intent) {
        (StopOutcome::Observed(_) | StopOutcome::Forced(_), StopIntent::Restart) => Ok(()),
        (StopOutcome::Forced(status), StopIntent::PlannedShutdown)
            if platform::stopped_by_parent(&status) || status.success() =>
        {
            Ok(())
        }
        (StopOutcome::Forced(status), StopIntent::PlannedShutdown) => {
            bail!("Compatibility child required parent-forced termination: {status}")
        }
        (StopOutcome::Observed(status), StopIntent::PlannedShutdown)
            if status.success() || platform::stopped_by_parent(&status) =>
        {
            Ok(())
        }
        (StopOutcome::Observed(status), StopIntent::PlannedShutdown) => {
            bail!("Compatibility child exited unexpectedly during shutdown: {status}")
        }
    }
}

fn classify_stop_outcome(
    outcome: StopOutcome,
    cancelled: &CancellationToken,
) -> Result<StopIntent> {
    let intent = if cancelled.is_cancelled() {
        StopIntent::PlannedShutdown
    } else {
        StopIntent::Restart
    };
    validate_stop_outcome(outcome, intent)?;
    Ok(intent)
}

enum SetupWrite {
    Sent,
    Cancelled,
}

async fn write_setup_or_cancel(
    stdin: &mut ChildStdin,
    setup: serde_json::Value,
    cancelled: &CancellationToken,
) -> std::io::Result<SetupWrite> {
    let bytes = format!("{setup}\n");
    tokio::select! {
        biased;
        _ = cancelled.cancelled() => Ok(SetupWrite::Cancelled),
        result = stdin.write_all(bytes.as_bytes()) => result.map(|()| SetupWrite::Sent),
    }
}

impl Process {
    /// The first spawn uses the verification that produced `spec.bundle`. A respawn passes
    /// the restart-disarm token, measures the release again on a blocking thread that stops
    /// between files once `cancelled` fires, and starts no child if restarts were blocked
    /// while it measured.
    async fn spawn(
        spec: &SpawnSpec,
        capture: &logs::Logs,
        cancelled: &CancellationToken,
        respawn: Option<&CancellationToken>,
    ) -> Result<Self> {
        if let Some(disarmed) = respawn {
            let bundle = Bundle::clone(&spec.bundle);
            let stop = cancelled.clone();
            tokio::task::spawn_blocking(move || release::verify_backend(&bundle, &stop))
                .await
                .context("Release verification task failed")??;
            ensure!(
                !restarts_blocked(cancelled, disarmed),
                "Compatibility restart blocked during release verification"
            );
        }
        let package_root = release::package_root(&spec.bundle)?;
        let preload = spec
            .bundle
            .entry
            .parent()
            .context("Missing backend root")?
            .join("desktop-resolution.js")
            .canonicalize()
            .context("Measured desktop preload unavailable")?;
        let mut root_argument = std::ffi::OsString::from("--pp-desktop-package-root=");
        root_argument.push(pp_os::display_path(&package_root));
        let generation = hex::encode(rand::random::<[u8; 16]>());
        let key = rand::random::<[u8; 32]>();
        let endpoint = Arc::new(Endpoint {
            channel: Arc::new(
                platform::Channel::bind(&spec.runtime_dir, &generation)
                    .context("Could not create the compatibility channel")?,
            ),
            generation,
            key,
            connections: Arc::new(Connections::new()),
        });
        if let Some((name, _)) = spec
            .settings
            .iter()
            .find(|(name, _)| !settings::is_desktop_setting(name))
        {
            bail!("{name} is not a desktop setting");
        }
        let mut command = Command::new(&spec.bundle.node);
        command
            .arg("--no-global-search-paths")
            .arg("--import")
            .arg(platform::import_specifier(&preload).context("Desktop preload unavailable")?)
            .arg(pp_os::display_path(&spec.bundle.entry))
            .arg(root_argument)
            .env_remove("NODE_OPTIONS")
            .env_remove("NODE_PATH")
            .current_dir(&spec.bundle.web_root)
            .env_clear()
            .envs(
                platform::INHERITED_ENV
                    .iter()
                    .filter_map(|name| std::env::var_os(name).map(|value| (*name, value))),
            )
            .env("PP_COMMIT", release::manifest()?.commit)
            .envs(settings::fixed_env())
            .envs(
                spec.settings
                    .iter()
                    .map(|(name, value)| (*name, value.as_str())),
            )
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let (child_setup, mut parent_death) =
            platform::configure_child(&mut command, &spec.storage_lock)
                .context("Could not arm parent-death watcher")?;
        let mut child =
            platform::spawn(&mut command, &child_setup).context("Could not start bundled Node")?;
        if let Err(error) = platform::adopt(child_setup, &mut parent_death, &child) {
            let _ = child.kill().await;
            let _ = child.wait().await;
            return Err(error).context("Could not arm parent-death watcher");
        }
        #[cfg(test)]
        if let Err(error) =
            (spec.before_setup)(&spec.data_dir, child.id().context("Missing child PID")?)
        {
            let _ = child.kill().await;
            let _ = child.wait().await;
            return Err(error);
        }
        let mut stdin = child.stdin.take().context("Missing parent-liveness pipe")?;
        let mut setup = serde_json::json!({ "version":1, "data_dir":spec.data_dir, "socket_path":endpoint.channel.name(),
            "generation":endpoint.generation, "key":hex::encode(key), "parent_pid":std::process::id(),
            "port":spec.port, "gateway_rate_limit":spec.gateway_rate_limit });
        spec.account_pin.apply(&mut setup);
        #[cfg(test)]
        if !spec.setup_padding.is_empty() {
            setup["test_padding"] = spec.setup_padding.clone().into();
        }
        if write_setup_or_cancel(&mut stdin, setup, cancelled)
            .await
            .is_err()
        {
            let _ = child.kill().await;
            let _ = child.wait().await;
            bail!("Compatibility setup failed");
        }
        // The child receives its HMAC key on stdin; never let it echo back.
        let capture = &capture.with_secret(hex::encode(key));
        let mut logs = Vec::new();
        if let Some(stdout) = child.stdout.take() {
            let capture = capture.clone();
            logs.push(tokio::spawn(async move { capture.capture(stdout).await }));
        }
        if let Some(stderr) = child.stderr.take() {
            let capture = capture.clone();
            logs.push(tokio::spawn(async move { capture.capture(stderr).await }));
        }
        Ok(Self {
            pid: child.id().context("Missing child PID")?,
            child,
            stdin: Some(stdin),
            endpoint,
            logs,
            parent_death: Some(parent_death),
        })
    }

    async fn stop(
        mut self,
        observed: Option<ExitStatus>,
        cancelled: &CancellationToken,
        eof_watchdog: bool,
    ) -> Result<(StopIntent, CompatExit)> {
        let pid = self.pid;
        let mut errors = CleanupErrors::default();
        let mut outcome = None;
        if cancelled.is_cancelled() {
            let eof_closed = {
                let connections = Arc::clone(&self.endpoint.connections);
                let mut reject = move || connections.close();
                drain::reject_and_arm_eof(eof_watchdog, &mut self.stdin, &mut reject)
            };
            match drain::drive_shutdown_group(
                &mut self.child,
                pid,
                eof_closed,
                drain::SIGTERM_GRACE,
                observed,
            )
            .await
            {
                Ok(report) => {
                    outcome = Some(match report.exit {
                        drain::GroupExit::Observed(status) => StopOutcome::Observed(status),
                        drain::GroupExit::Forced(status) => StopOutcome::Forced(status),
                    });
                    if !report.group_absent {
                        errors.capture::<()>(Err(anyhow::anyhow!("Process group still present")));
                    }
                }
                Err(error) => {
                    errors.capture::<()>(Err(error));
                }
            }
        } else {
            self.endpoint.connections.close();
            self.stdin.take();
            outcome = observed.map(StopOutcome::Observed);
            if outcome.is_none() {
                let shutdown = cancelled.cancelled();
                tokio::pin!(shutdown);
                tokio::select! {
                    biased;
                    _ = &mut shutdown => {
                        match drain::drive_shutdown_group(
                            &mut self.child,
                            pid,
                            true,
                            drain::SIGTERM_GRACE,
                            None,
                        )
                        .await
                        {
                            Ok(report) => {
                                outcome = Some(match report.exit {
                                    drain::GroupExit::Observed(status) => StopOutcome::Observed(status),
                                    drain::GroupExit::Forced(status) => {
                                        StopOutcome::Forced(status)
                                    }
                                });
                                if !report.group_absent {
                                    errors.capture::<()>(Err(anyhow::anyhow!(
                                        "Process group still present"
                                    )));
                                }
                            }
                            Err(error) => {
                                errors.capture::<()>(Err(error));
                            }
                        }
                    }
                    finished = tokio::time::timeout(Duration::from_secs(10), self.child.wait()) => {
                        match finished {
                            Ok(result) => {
                                if let Some(status) =
                                    errors.capture(result.context("Child reap failed"))
                                {
                                    outcome = Some(StopOutcome::Observed(status));
                                }
                            }
                            Err(_) => {
                                drain::reap_process_group(pid);
                                errors.capture(
                                    self.child.start_kill().context("Child termination failed"),
                                );
                                match tokio::time::timeout(Duration::from_secs(2), self.child.wait())
                                    .await
                                {
                                    Ok(result) => {
                                        if let Some(status) =
                                            errors.capture(result.context("Child reap failed"))
                                        {
                                            outcome =
                                                Some(StopOutcome::Forced(status));
                                        }
                                    }
                                    Err(error) => {
                                        errors.capture::<()>(
                                            Err(error).context("Child reap timed out"),
                                        );
                                    }
                                }
                            }
                        }
                    }
                }
            }
            let leader_exited = matches!(outcome, Some(StopOutcome::Observed(_)));
            if drain::reap_settled_group(pid, leader_exited).await {
                outcome = outcome.map(|outcome| match outcome {
                    StopOutcome::Observed(status) | StopOutcome::Forced(status) => {
                        StopOutcome::Forced(status)
                    }
                });
            }
            errors.capture(
                tokio::time::timeout(Duration::from_secs(2), async {
                    loop {
                        if drain::process_group_absent(pid) {
                            return;
                        }
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                })
                .await
                .context("Process group still present"),
            );
        }
        if let Some(guard) = self.parent_death.as_mut() {
            guard.release();
        }
        errors.capture(self.endpoint.connections.join().await);
        for mut log in self.logs {
            let result = match tokio::time::timeout(Duration::from_secs(1), &mut log).await {
                Ok(result) => result.context("Log reader join failed"),
                Err(_) => {
                    log.abort();
                    let _ = log.await;
                    Err(anyhow::anyhow!("Log reader join timed out"))
                }
            };
            errors.capture(result);
        }
        errors.capture(
            self.endpoint
                .channel
                .close()
                .await
                .context("Compatibility socket cleanup failed"),
        );
        let stopped = outcome
            .map(|outcome| {
                let exit = outcome.exit();
                classify_stop_outcome(outcome, cancelled).map(|intent| (intent, exit))
            })
            .transpose()?;
        errors.finish()?;
        stopped.context("Compatibility child outcome unavailable after cleanup")
    }
}

pub fn backoff(attempt: usize) -> Duration {
    Duration::from_millis([500, 1000, 2000, 4000, 8000, 30_000][attempt.min(5)])
}

/// Timing policy owned by an individual compatibility supervisor.
#[derive(Clone, Copy, Debug)]
pub struct SupervisorConfig {
    /// Ready time required to reset backoff, and age beyond which crashes expire.
    pub crash_guard_window: Duration,
    /// Close compat stdin during planned shutdown. Restart cleanup always closes it.
    pub eof_watchdog: bool,
}

impl Default for SupervisorConfig {
    fn default() -> Self {
        Self {
            crash_guard_window: Duration::from_secs(120),
            eof_watchdog: true,
        }
    }
}

impl Supervisor {
    pub fn start(spec: SpawnSpec) -> Result<Self> {
        Self::start_with_config(spec, SupervisorConfig::default())
    }

    /// Start with a per-instance timing policy; `start` uses production defaults.
    pub fn start_with_config(spec: SpawnSpec, config: SupervisorConfig) -> Result<Self> {
        let logs = logs::Logs::open(spec.data_dir.join("logs"))?;
        let (endpoints, endpoint) = watch::channel(None);
        let (states, status) = watch::channel(Status::Starting);
        let (recover, mut recovery) = mpsc::channel(1);
        let stop = CancellationToken::new();
        let cancelled = stop.clone();
        let restarts_disarmed = CancellationToken::new();
        let disarmed = restarts_disarmed.clone();
        let task = tokio::spawn(async move {
            let mut crashes = std::collections::VecDeque::new();
            let mut exit = CompatExit::Graceful;
            let mut attempt = 0;
            let mut spawned = false;
            loop {
                if restarts_blocked(&cancelled, &disarmed) {
                    break;
                }
                states.send_replace(Status::Starting);
                // A concurrent caller may enqueue after the guard receives the
                // first request. Starting closes admission before draining it.
                while recovery.try_recv().is_ok() {}
                logs.event(logs::Event::Starting, 30);
                let process =
                    Process::spawn(&spec, &logs, &cancelled, spawned.then_some(&disarmed)).await;
                spawned = true;
                let mut failure = logs::FailureReason::SpawnFailed;
                let mut termination = None;
                if let Ok(mut process) = process {
                    exit = CompatExit::Interrupted;
                    failure = logs::FailureReason::ReadinessTimeout;
                    let mut ready = false;
                    let mut observed_exit = None;
                    if !restarts_blocked(&cancelled, &disarmed) {
                        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
                        while tokio::time::Instant::now() < deadline {
                            if restarts_blocked(&cancelled, &disarmed) {
                                break;
                            }
                            if let Some(status) =
                                process.child.try_wait().context("Child status failed")?
                            {
                                observed_exit = Some(status);
                                break;
                            }
                            let probe = tokio::select! {
                                biased;
                                _ = cancelled.cancelled() => None,
                                _ = disarmed.cancelled() => None,
                                probe = tokio::time::timeout_at(deadline, process.endpoint.ready(&spec.bundle, &cancelled)) => {
                                    Some(probe.unwrap_or(false))
                                }
                            };
                            match probe {
                                None => break,
                                Some(probe_ready) => {
                                    ready = startup_probe_publishes(
                                        restarts_blocked(&cancelled, &disarmed),
                                        probe_ready,
                                    );
                                    if ready || restarts_blocked(&cancelled, &disarmed) {
                                        break;
                                    }
                                }
                            }
                            tokio::select! {
                                biased;
                                _ = cancelled.cancelled() => break,
                                _ = disarmed.cancelled() => break,
                                _ = tokio::time::sleep_until(std::cmp::min(deadline, tokio::time::Instant::now() + Duration::from_millis(250))) => {}
                            }
                        }
                    }
                    if ready && !restarts_blocked(&cancelled, &disarmed) {
                        logs.event(logs::Event::Ready, 30);
                        failure = logs::FailureReason::HealthLost;
                        let pid = process.child.id().unwrap_or_default();
                        endpoints.send_replace(Some(process.endpoint.clone()));
                        states.send_replace(Status::Ready {
                            generation: process.endpoint.generation.clone(),
                            pid,
                        });
                        let ready_since = tokio::time::Instant::now();
                        let mut failures = 0;
                        loop {
                            tokio::select! {
                                biased;
                                _ = cancelled.cancelled() => break,
                                result = process.child.wait() => {
                                    observed_exit = Some(result.context("Child reap failed")?);
                                    break;
                                },
                                _ = tokio::time::sleep(Duration::from_secs(10)) => {
                                    if process.endpoint.ready(&spec.bundle, &cancelled).await { failures = 0; } else { failures += 1; }
                                    if failures >= 3 { break; }
                                }
                            }
                        }
                        // Preserve escalation for repeated crashes, but forget old failures
                        // once the child has stayed ready for the crash-guard window.
                        if ready_since.elapsed() >= config.crash_guard_window {
                            attempt = 0;
                        }
                    }
                    endpoints.send_replace(None);
                    states.send_replace(Status::Stopping);
                    if let Some(status) = observed_exit {
                        failure = logs::FailureReason::ChildExit;
                        termination = status
                            .code()
                            .map(logs::Termination::ExitCode)
                            .or_else(|| platform::signal(&status).map(logs::Termination::Signal));
                    }
                    let planned_stop = cancelled.is_cancelled() && observed_exit.is_none();
                    let (stop_intent, stop_exit) = match process
                        .stop(observed_exit, &cancelled, config.eof_watchdog)
                        .await
                    {
                        Ok(stopped) => stopped,
                        Err(error) => {
                            logs.event(
                                logs::Event::Failure {
                                    reason: logs::FailureReason::CleanupFailed,
                                    termination,
                                },
                                50,
                            );
                            states.send_replace(Status::Failed);
                            return Err(error);
                        }
                    };
                    logs.event(logs::Event::Reaped, 30);
                    if stop_exit == CompatExit::Forced {
                        exit = stop_exit;
                    }
                    if stop_intent == StopIntent::PlannedShutdown {
                        if planned_stop {
                            exit = stop_exit;
                        }
                        break;
                    }
                } else if cancelled.is_cancelled() {
                    break;
                }
                if restarts_blocked(&cancelled, &disarmed) {
                    break;
                }
                logs.event(
                    logs::Event::Failure {
                        reason: failure,
                        termination,
                    },
                    50,
                );
                let now = tokio::time::Instant::now();
                crashes.push_back(now);
                while crashes
                    .front()
                    .is_some_and(|t| now.duration_since(*t) > config.crash_guard_window)
                {
                    crashes.pop_front();
                }
                if crashes.len() >= 5 {
                    logs.event(logs::Event::CrashGuard, 50);
                    states.send_replace(Status::Guarded);
                    tokio::select! {
                        biased;
                        _ = cancelled.cancelled() => break,
                        _ = disarmed.cancelled() => break,
                        _ = recovery.recv() => { crashes.clear(); attempt = 0; }
                    }
                } else {
                    states.send_replace(Status::Backoff { attempt });
                    // Drain disarms restarts before shutdown cancels this task.
                    tokio::select! {
                        biased;
                        _ = cancelled.cancelled() => break,
                        _ = disarmed.cancelled() => break,
                        _ = tokio::time::sleep(backoff(attempt)) => {}
                    }
                    attempt += 1;
                }
            }
            endpoints.send_replace(None);
            states.send_replace(Status::Stopped);
            Ok(exit)
        });
        Ok(Self {
            handle: CompatHandle {
                endpoint,
                status,
                recover,
            },
            stop,
            restarts_disarmed,
            task: Some(task),
        })
    }

    pub fn disarm_restarts(&self) {
        self.restarts_disarmed.cancel();
    }

    pub async fn shutdown(mut self) -> Result<CompatExit> {
        self.stop.cancel();
        match self.task.take() {
            Some(task) => task.await.context("Compatibility supervisor join failed")?,
            None => Ok(CompatExit::Graceful),
        }
    }
}

impl Drop for Supervisor {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

#[cfg(test)]
mod tests {
    pub(crate) fn node_binary() -> std::path::PathBuf {
        static NODE: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();
        NODE.get_or_init(|| {
            let configured = std::env::var_os("PP_TEST_NODE").unwrap_or_else(|| "node".into());
            let output = std::process::Command::new(configured)
                .args(["-p", "process.execPath"])
                .output()
                .expect("Node must report its native executable");
            assert!(output.status.success());
            std::path::PathBuf::from(String::from_utf8(output.stdout).unwrap().trim())
        })
        .clone()
    }

    #[cfg(unix)]
    fn pid_has_exited(pid: i32) -> bool {
        let result = unsafe { libc::kill(pid, 0) };
        (result < 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH))
            || matches!(linux_proc_state(pid as u32), Some('Z' | 'X'))
    }

    /// `kill(pid, 0)` is true for a zombie. A preserved peer has to still be
    /// running: `try_wait` has not reaped it, and Linux does not report `Z`.
    #[cfg(unix)]
    fn peer_is_running(peer: &mut std::process::Child) -> bool {
        let state = linux_proc_state(peer.id());
        let unreaped = peer.try_wait().unwrap().is_none();
        unreaped && state.is_none_or(|state| state != 'Z' && state != 'X')
    }

    #[cfg(unix)]
    fn linux_proc_state(pid: u32) -> Option<char> {
        #[cfg(target_os = "linux")]
        {
            let text = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
            let close = text.rfind(')')?;
            text[close + 1..].split_whitespace().next()?.chars().next()
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = pid;
            None
        }
    }

    /// Windows counterparts of the parent-death tests below:
    /// `windows::tests::ticket_t_3_drain_job_object_kills_children_when_core_is_killed`
    /// and `windows::tests::ticket_t_3_drain_job_object_kills_child_when_core_exits_at_spawn`.
    #[cfg(unix)]
    #[tokio::test]
    async fn parent_death_fixture() {
        let Some(pidfile) = std::env::var_os("PP_COMPAT_DEATH_PIDFILE") else {
            return;
        };
        let lease = std::fs::File::open("/dev/null").unwrap();
        let node = node_binary();
        let mut command = tokio::process::Command::new(&node);
        command
            .arg("-e")
            .arg("const {spawn}=require('node:child_process'); const fs=require('node:fs'); const child=spawn(process.execPath,['-e','setInterval(() => {}, 1e9)'],{stdio:'ignore'}); const pidfile=process.env.PP_COMPAT_DEATH_PIDFILE+'.desc'; fs.writeFileSync(pidfile+'.tmp',String(child.pid)); fs.renameSync(pidfile+'.tmp',pidfile); setInterval(() => {}, 1e9)")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        let (parent_read, _parent_death) =
            super::platform::configure_child(&mut command, &lease).unwrap();
        let mut child = command.spawn().unwrap();
        drop(parent_read);
        let pidfile = std::path::PathBuf::from(pidfile);
        let temporary = pidfile.with_extension("tmp");
        std::fs::write(&temporary, child.id().unwrap().to_string()).unwrap();
        std::fs::rename(temporary, pidfile).unwrap();
        child.wait().await.unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn separate_group_child_dies_with_force_killed_parent() {
        use std::os::unix::process::CommandExt;
        struct Fixture {
            owner: std::process::Child,
            pidfile: std::path::PathBuf,
        }
        impl Drop for Fixture {
            fn drop(&mut self) {
                let _ = self.owner.kill();
                let _ = self.owner.wait();
                if let Ok(text) = std::fs::read_to_string(&self.pidfile)
                    && let Ok(pid) = text.parse::<i32>()
                {
                    unsafe {
                        libc::kill(-pid, libc::SIGKILL);
                    }
                }
                let _ = std::fs::remove_file(&self.pidfile);
                let _ = std::fs::remove_file(self.pidfile.with_extension("desc"));
                let _ = std::fs::remove_file(self.pidfile.with_extension("desc.tmp"));
            }
        }
        let node = node_binary();
        let pidfile = std::env::temp_dir().join(format!(
            "pp-compat-death-{}-{}",
            std::process::id(),
            rand::random::<u64>()
        ));
        let owner = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["parent_death_fixture", "--nocapture"])
            .env("PP_COMPAT_DEATH_PIDFILE", &pidfile)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped())
            .process_group(0)
            .spawn()
            .unwrap();
        let mut fixture = Fixture {
            owner,
            pidfile: pidfile.clone(),
        };
        let owner = &mut fixture.owner;
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while !pidfile.exists() && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        if !pidfile.exists() {
            let _ = owner.kill();
            owner.wait().unwrap();
            panic!("node fixture never spawned");
        }
        let pid: i32 = std::fs::read_to_string(&pidfile).unwrap().parse().unwrap();
        let descendant_file = pidfile.with_file_name(format!(
            "{}.desc",
            pidfile.file_name().unwrap().to_string_lossy()
        ));
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !descendant_file.exists() && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        let descendant: u32 = std::fs::read_to_string(&descendant_file)
            .unwrap()
            .parse()
            .unwrap();
        let group = unsafe { libc::getpgid(pid) };
        assert!(node.is_file(), "node binary missing: {}", node.display());
        #[cfg(target_os = "linux")]
        {
            let exe = std::fs::read_link(format!("/proc/{pid}/exe")).unwrap();
            assert_eq!(
                std::fs::canonicalize(&exe).unwrap_or(exe),
                std::fs::canonicalize(&node).unwrap(),
                "death subject must be the real node binary"
            );
        }
        // The peer keeps this stopped group from becoming orphaned before the
        // owner dies. The death guard must terminate the entire Node group.
        let mut peer = std::process::Command::new("sleep")
            .arg("600")
            .process_group(pid)
            .spawn()
            .unwrap();
        let peer_pid = peer.id() as i32;
        assert_eq!(unsafe { libc::getpgid(peer_pid) }, pid);
        assert_eq!(unsafe { libc::kill(pid, libc::SIGSTOP) }, 0);
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            let state = std::process::Command::new("ps")
                .args(["-o", "stat=", "-p", &pid.to_string()])
                .output()
                .unwrap();
            if String::from_utf8_lossy(&state.stdout).contains('T') {
                break;
            }
            assert!(std::time::Instant::now() < deadline, "node did not stop");
            std::thread::sleep(Duration::from_millis(10));
        }
        unsafe {
            libc::kill(-(owner.id() as i32), libc::SIGKILL);
        }
        owner.wait().unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let mut node_gone = pid_has_exited(pid);
        while !node_gone && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
            node_gone = pid_has_exited(pid);
        }
        let descendant_deadline = std::time::Instant::now() + Duration::from_secs(5);
        let mut descendant_gone = pid_has_exited(descendant as i32);
        while !descendant_gone && std::time::Instant::now() < descendant_deadline {
            std::thread::sleep(Duration::from_millis(10));
            descendant_gone = pid_has_exited(descendant as i32);
        }
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while peer_is_running(&mut peer) && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        let peer_alive = peer_is_running(&mut peer);
        unsafe {
            libc::kill(pid, libc::SIGKILL);
        }
        let _ = peer.kill();
        let _ = peer.wait();
        std::fs::remove_file(pidfile).unwrap();
        std::fs::remove_file(descendant_file).unwrap();
        assert_eq!(
            group, pid,
            "fixture must reproduce Node's separate process group"
        );
        assert!(node_gone, "stopped Node outlived its force-killed parent");
        assert!(!peer_alive, "Node group member outlived its owner");
        assert!(descendant_gone, "Node subprocess outlived its owner");
    }

    /// Windows has no watcher process; its counterpart is
    /// `windows::tests::ticket_t_3_drain_job_object_kills_child_when_core_exits_at_spawn`.
    #[cfg(unix)]
    #[test]
    fn watcher_is_isolated_before_node_can_spawn() {
        let lease = std::fs::File::open("/dev/null").unwrap();
        for _ in 0..32 {
            let mut command = tokio::process::Command::new("true");
            let (read, guard) = super::platform::configure_child(&mut command, &lease).unwrap();
            let session = unsafe { libc::getsid(guard.watcher) };
            let watcher = guard.watcher;
            drop(read);
            drop(guard);
            assert_eq!(
                session, watcher,
                "Node may spawn only after watcher isolation"
            );
        }
    }

    use super::platform::{test_shell, test_support};
    use std::{
        sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        },
        time::Duration,
    };

    struct AttemptOnDrop(Arc<AtomicBool>);

    impl Drop for AttemptOnDrop {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    #[test]
    fn cancellation_dominates_an_observed_abnormal_exit() {
        let cancelled = tokio_util::sync::CancellationToken::new();
        cancelled.cancel();

        assert!(
            super::classify_stop_outcome(
                super::StopOutcome::Observed(test_support::crashed()),
                &cancelled,
            )
            .is_err()
        );
    }

    #[test]
    fn startup_sleep_cancellation_classifies_as_planned_shutdown() {
        let cancelled = tokio_util::sync::CancellationToken::new();
        cancelled.cancel();

        assert_eq!(
            super::classify_stop_outcome(
                super::StopOutcome::Observed(test_support::exited(0)),
                &cancelled,
            )
            .unwrap(),
            super::StopIntent::PlannedShutdown
        );
    }

    #[test]
    fn observed_abnormal_exit_without_cancellation_still_restarts() {
        let active = tokio_util::sync::CancellationToken::new();

        assert_eq!(
            super::classify_stop_outcome(
                super::StopOutcome::Observed(test_support::crashed()),
                &active,
            )
            .unwrap(),
            super::StopIntent::Restart
        );
    }

    #[test]
    fn forced_exit_without_cancellation_still_restarts() {
        let active = tokio_util::sync::CancellationToken::new();

        assert_eq!(
            super::classify_stop_outcome(
                super::StopOutcome::Forced(test_support::killed()),
                &active,
            )
            .unwrap(),
            super::StopIntent::Restart
        );
    }

    /// An endpoint on a fresh runtime directory whose channel is bound, so the
    /// stop under test has a channel to close.
    struct TestEndpoint {
        runtime_dir: std::path::PathBuf,
        listener: test_support::Listener,
        connections: Arc<super::Connections>,
        endpoint: Arc<super::Endpoint>,
    }

    fn test_endpoint(label: &str) -> TestEndpoint {
        let generation = format!("{label}-{:016x}", rand::random::<u64>());
        let runtime_dir =
            std::env::temp_dir().join(format!("pp-compat-{generation}-{}", std::process::id()));
        std::fs::create_dir(&runtime_dir).unwrap();
        let (channel, listener) = test_support::channel(&runtime_dir, &generation);
        let connections = Arc::new(super::Connections::new());
        let endpoint = Arc::new(super::Endpoint {
            channel: Arc::new(channel),
            generation,
            key: [0; 32],
            connections: connections.clone(),
        });
        TestEndpoint {
            runtime_dir,
            listener,
            connections,
            endpoint,
        }
    }

    #[tokio::test]
    async fn process_stop_continues_cleanup_after_log_join_error() {
        let (mut child, parent_death) =
            test_support::spawn_group(&mut test_shell(test_support::EXITS));
        let pid = child.id().unwrap();
        let observed = child.wait().await.unwrap();
        assert!(observed.success());

        let TestEndpoint {
            runtime_dir,
            listener: _listener,
            connections,
            endpoint,
        } = test_endpoint("stop-regression");
        let channel = endpoint.channel.clone();
        test_support::channel_open(&channel).await.unwrap();

        let first_log = tokio::spawn(std::future::pending::<()>());
        first_log.abort();
        let later_attempted = Arc::new(AtomicBool::new(false));
        let later_release = tokio_util::sync::CancellationToken::new();
        let (later_started, started) = tokio::sync::oneshot::channel();
        let later_log = {
            let attempted = later_attempted.clone();
            let release = later_release.clone();
            tokio::spawn(async move {
                let _attempt = AttemptOnDrop(attempted);
                let _ = later_started.send(());
                release.cancelled().await;
            })
        };
        started.await.unwrap();

        let process = super::Process {
            child,
            pid,
            stdin: None,
            endpoint,
            logs: vec![first_log, later_log],
            parent_death,
        };
        let active = tokio_util::sync::CancellationToken::new();
        let error = process
            .stop(Some(observed), &active, true)
            .await
            .unwrap_err();

        let error_message = error.to_string();
        let later_cleanup_attempted = later_attempted.load(Ordering::SeqCst);
        let channel_closed = test_support::channel_open(&channel)
            .await
            .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound);
        let process_group_absent = super::drain::process_group_absent(pid);
        let connections_closed = *connections.closed.lock().unwrap();

        later_release.cancel();
        tokio::time::timeout(Duration::from_secs(1), async {
            while !later_attempted.load(Ordering::SeqCst) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        std::fs::remove_dir_all(&runtime_dir).unwrap();

        assert!(error_message.contains("Log reader join failed"));
        assert!(later_cleanup_attempted);
        assert!(channel_closed);
        assert!(process_group_absent);
        assert!(connections_closed);
    }

    #[test]
    fn planned_shutdown_accepts_term_or_forced_group_exit() {
        assert!(
            super::validate_stop_outcome(
                super::StopOutcome::Observed(test_support::exited(0)),
                super::StopIntent::PlannedShutdown,
            )
            .is_ok()
        );
        assert!(
            super::validate_stop_outcome(
                super::StopOutcome::Observed(test_support::killed()),
                super::StopIntent::PlannedShutdown,
            )
            .is_ok()
        );
        assert!(
            super::validate_stop_outcome(
                super::StopOutcome::Observed(test_support::terminated()),
                super::StopIntent::PlannedShutdown,
            )
            .is_ok()
        );
        assert!(
            super::validate_stop_outcome(
                super::StopOutcome::Observed(test_support::crashed()),
                super::StopIntent::PlannedShutdown,
            )
            .is_err()
        );
        assert!(
            super::validate_stop_outcome(
                super::StopOutcome::Observed(test_support::exited(7)),
                super::StopIntent::PlannedShutdown,
            )
            .is_err()
        );
        assert!(
            super::validate_stop_outcome(
                super::StopOutcome::Forced(test_support::killed()),
                super::StopIntent::PlannedShutdown,
            )
            .is_ok()
        );
        assert!(
            super::validate_stop_outcome(
                super::StopOutcome::Forced(test_support::terminated()),
                super::StopIntent::PlannedShutdown,
            )
            .is_ok()
        );
        assert!(
            super::validate_stop_outcome(
                super::StopOutcome::Forced(test_support::crashed()),
                super::StopIntent::PlannedShutdown,
            )
            .is_err()
        );
    }

    #[test]
    fn ticket_t_3_drain_planned_shutdown_accepts_sigterm_at_the_grace_boundary() {
        assert!(
            super::validate_stop_outcome(
                super::StopOutcome::Forced(test_support::terminated()),
                super::StopIntent::PlannedShutdown,
            )
            .is_ok()
        );
        assert!(
            super::validate_stop_outcome(
                super::StopOutcome::Forced(test_support::crashed()),
                super::StopIntent::PlannedShutdown,
            )
            .is_err()
        );
    }

    #[test]
    fn ticket_t_3_drain_forced_stop_outcome_reports_forced_exit() {
        for status in [
            test_support::killed(),
            test_support::terminated(),
            test_support::exited(0),
        ] {
            assert_eq!(
                super::StopOutcome::Forced(status).exit(),
                super::CompatExit::Forced
            );
            assert_eq!(
                super::StopOutcome::Observed(status).exit(),
                super::CompatExit::Graceful
            );
        }
    }

    #[test]
    fn unplanned_observed_exit_preserves_recovery_path() {
        assert!(
            super::validate_stop_outcome(
                super::StopOutcome::Observed(test_support::crashed()),
                super::StopIntent::Restart,
            )
            .is_ok()
        );
        assert!(
            super::validate_stop_outcome(
                super::StopOutcome::Forced(test_support::killed()),
                super::StopIntent::Restart,
            )
            .is_ok()
        );
    }

    #[test]
    fn production_crash_guard_window() {
        assert_eq!(
            super::SupervisorConfig::default().crash_guard_window,
            std::time::Duration::from_secs(120)
        );
    }

    #[test]
    fn product_backoff_schedule() {
        assert_eq!(
            (0..8)
                .map(|n| super::backoff(n).as_millis())
                .collect::<Vec<_>>(),
            vec![500, 1000, 2000, 4000, 8000, 30000, 30000, 30000]
        );
    }
}
