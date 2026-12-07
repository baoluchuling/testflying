//! Same-user stable bootstrap. Only the signed worker binary is replaceable.
use super::{diagnostic::Log, worker::Config, Failure};
use reqwest::{Client, Method};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    env,
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    os::fd::AsRawFd,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use store_update::{SignedCommand, Trust};
use tokio::{
    process::{Child, Command},
    time::{sleep, timeout, Instant},
};

type Result<T> = std::result::Result<T, String>;
const BINARY: &str = "screenshot-connector";
const LIMIT: u64 = 64 * 1024 * 1024;
const PARENT: &str = "TESTFLYING_SCREENSHOT_MANAGER_PID";
const NONCE: &str = "TESTFLYING_SCREENSHOT_MANAGER_NONCE";

fn metadata(path: &Path, directory: bool) -> Result<fs::Metadata> {
    let m = fs::symlink_metadata(path).map_err(|_| "update_file_unavailable")?;
    if m.file_type().is_symlink()
        || (directory && !m.is_dir())
        || (!directory && (!m.is_file() || m.nlink() != 1))
        || m.uid() != unsafe { libc::geteuid() }
        || m.mode() & 0o077 != 0
    {
        return Err("update_unsafe_path".into());
    }
    Ok(m)
}
fn read(path: &Path, limit: u64) -> Result<Vec<u8>> {
    let before = metadata(path, false)?;
    if before.len() > limit {
        return Err("update_file_limit".into());
    }
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .map_err(|_| "update_read_failed")?;
    let opened = file.metadata().map_err(|_| "update_read_failed")?;
    if opened.ino() != before.ino() || opened.dev() != before.dev() {
        return Err("update_unsafe_path".into());
    }
    let mut bytes = Vec::new();
    std::io::Read::by_ref(&mut file)
        .take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "update_read_failed")?;
    if bytes.len() as u64 > limit {
        return Err("update_file_limit".into());
    }
    Ok(bytes)
}
fn write(path: &Path, bytes: &[u8], mode: u32) -> Result<()> {
    let stage = path.with_extension("next");
    if stage.exists() {
        metadata(&stage, false)?;
        fs::remove_file(&stage).map_err(|_| "update_write_failed")?;
    }
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&stage)
        .map_err(|_| "update_write_failed")?;
    file.write_all(bytes)
        .and_then(|_| file.sync_all())
        .map_err(|_| "update_write_failed")?;
    fs::rename(stage, path).map_err(|_| "update_write_failed")?;
    File::open(path.parent().ok_or("update_unsafe_path")?)
        .and_then(|f| f.sync_all())
        .map_err(|_| "update_write_failed".into())
}
fn save<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    write(
        path,
        &serde_json::to_vec(value).map_err(|_| "update_write_failed")?,
        0o600,
    )
}
fn load<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T> {
    serde_json::from_slice(&read(path, 16384)?).map_err(|_| "update_invalid_state".into())
}
fn digest(path: &Path) -> Result<String> {
    Ok(hex::encode(Sha256::digest(read(path, LIMIT)?)))
}
fn private_dir(path: &Path) -> Result<()> {
    if !path.exists() {
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new()
            .mode(0o700)
            .create(path)
            .map_err(|_| "update_directory_failed")?;
    }
    metadata(path, true)?;
    Ok(())
}
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Owner {
    protocol: u32,
    node_id: String,
    component: String,
}
fn owner(path: &Path, node: &str, create: bool) -> Result<()> {
    if !path.exists() && create {
        private_dir(path)?;
        save(
            &path.join(".owner.json"),
            &Owner {
                protocol: 1,
                node_id: node.into(),
                component: "screenshot".into(),
            },
        )?;
    }
    metadata(path, true)?;
    let value: Owner = load(&path.join(".owner.json"))?;
    if value.protocol != 1 || value.node_id != node || value.component != "screenshot" {
        return Err("update_unknown_owner".into());
    }
    Ok(())
}
fn clear_slot(path: &Path, node: &str) -> Result<()> {
    if !matches!(
        path.file_name().and_then(|p| p.to_str()),
        Some("candidate" | "retired")
    ) {
        return Err("update_unsafe_path".into());
    }
    owner(path, node, false)?;
    let device = metadata(path, true)?.dev();
    for item in fs::read_dir(path).map_err(|_| "update_cleanup_pending")? {
        let p = item.map_err(|_| "update_cleanup_pending")?.path();
        if p.file_name().and_then(|s| s.to_str()) == Some(".owner.json") {
            continue;
        }
        if p.file_name().and_then(|s| s.to_str()) != Some(BINARY) {
            return Err("update_cleanup_unknown".into());
        }
        let m = metadata(&p, false)?;
        if m.dev() != device || m.len() > LIMIT {
            return Err("update_cleanup_unknown".into());
        }
        fs::remove_file(&p).map_err(|_| "update_cleanup_pending")?;
    }
    Ok(())
}
pub(super) struct Lock(File);
impl Lock {
    fn acquire(path: &Path) -> Result<Self> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(path)
            .map_err(|_| "update_lock_failed")?;
        metadata(path, false)?;
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            return Err("worker_running".into());
        }
        Ok(Self(file))
    }
}
impl Drop for Lock {
    fn drop(&mut self) {
        unsafe {
            libc::flock(self.0.as_raw_fd(), libc::LOCK_UN);
        }
    }
}
fn root(config: &Path) -> Result<PathBuf> {
    let canonical = fs::canonicalize(config).map_err(|_| "update_config_unavailable")?;
    if canonical.file_name().and_then(|s| s.to_str()) != Some("connector.json")
        || canonical != config
    {
        return Err("unsupported_installation".into());
    }
    let root = canonical
        .parent()
        .ok_or("unsupported_installation")?
        .to_path_buf();
    metadata(&root, true)?;
    Ok(root)
}
fn trust(config: &Config, root: &Path) -> Result<Trust> {
    let value: Trust = serde_json::from_slice(&read(&root.join("update-trust.json"), 8192)?)
        .map_err(|_| "invalid_update_trust")?;
    if value.protocol != 1
        || value.target != "darwin-arm64"
        || value.node_id != config.connector_id
        || value.server_url.trim_end_matches('/')
            != config.server_url.as_str().trim_end_matches('/')
        || !store_update::valid_public_key(&value.public_key)
    {
        return Err("invalid_update_trust".into());
    }
    Ok(value)
}
pub(super) fn prepare(config_path: &Path) -> Result<()> {
    let root = root(config_path)?;
    let config = Config::load(config_path).map_err(|_| "invalid_update_config")?;
    trust(&config, &root)?;
    if fs::canonicalize(env::current_exe().map_err(|_| "update_binary_unavailable")?)
        .map_err(|_| "update_binary_unavailable")?
        != root.join(BINARY)
    {
        return Err("unsupported_installation".into());
    }
    let updater = root.join("updater");
    owner(&updater, &config.connector_id, true)?;
    let bootstrap = updater.join("bootstrap");
    private_dir(&bootstrap)?;
    if !bootstrap.join(BINARY).exists() {
        write(
            &bootstrap.join(BINARY),
            &read(&root.join(BINARY), LIMIT)?,
            0o700,
        )?;
    }
    metadata(&bootstrap.join(BINARY), false)?;
    for name in ["candidate", "retired"] {
        owner(&updater.join(name), &config.connector_id, true)?;
    }
    Ok(())
}
pub(super) fn managed() -> bool {
    env::var(PARENT)
        .ok()
        .and_then(|v| v.parse::<u32>().ok())
        .is_some_and(|p| p > 1)
        && env::var(NONCE)
            .ok()
            .is_some_and(|s| uuid::Uuid::parse_str(&s).is_ok())
}
pub(super) fn parent_alive() -> bool {
    !managed()
        || env::var(PARENT).ok().and_then(|v| v.parse::<u32>().ok())
            == Some(unsafe { libc::getppid() } as u32)
}
pub(super) fn worker_locks(config: &Path) -> Result<Vec<Lock>> {
    let root = config.parent().ok_or("update_unsafe_path")?;
    let mut locks = Vec::new();
    if !managed() {
        locks.push(Lock::acquire(&root.join(".screenshot-manager.lock"))?);
    }
    locks.push(Lock::acquire(&root.join(".screenshot-worker.lock"))?);
    Ok(locks)
}
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Runtime {
    pid: u32,
    nonce: String,
    busy: bool,
}
fn activity(config: &Path, busy: bool) {
    if managed() {
        let path = config.parent().unwrap().join("updater/runtime.json");
        let _ = save(
            &path,
            &Runtime {
                pid: std::process::id(),
                nonce: env::var(NONCE).unwrap_or_default(),
                busy,
            },
        );
    }
}
pub(super) struct Activity<'a>(&'a Path);
impl<'a> Activity<'a> {
    pub(super) fn enter(config: &'a Path) -> Self {
        activity(config, true);
        Self(config)
    }
}
impl Drop for Activity<'_> {
    fn drop(&mut self) {
        activity(self.0, false)
    }
}
pub(super) fn initialize_activity(config: &Path) {
    activity(config, false)
}
pub(super) fn capability(config_path: &Path, config: &Config) -> Option<Value> {
    let root = root(config_path).ok()?;
    trust(config, &root).ok()?;
    owner(&root.join("updater"), &config.connector_id, false).ok()?;
    metadata(&root.join("updater/bootstrap").join(BINARY), false).ok()?;
    managed().then(
        || json!({"protocol":1,"target":"darwin-arm64","installed":true,"bootstrapVersion":1}),
    )
}
pub(super) fn notify(config_path: &Path, config: &Config, command: SignedCommand) -> Result<()> {
    let root = root(config_path)?;
    let trust = trust(config, &root)?;
    store_update::verify(&command, &trust, store_update::now())?;
    if store_update::compare_versions(&command.request.version, env!("CARGO_PKG_VERSION"))?
        != std::cmp::Ordering::Greater
    {
        return Ok(());
    }
    owner(&root.join("updater"), &config.connector_id, false)?;
    save(&root.join("updater/notification.json"), &command)?;
    Ok(())
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Journal {
    command: SignedCommand,
    phase: String,
    old_hash: String,
    new_hash: String,
    #[serde(default)]
    error_code: Option<String>,
}
struct Manager {
    root: PathBuf,
    config_path: PathBuf,
    config: Config,
    trust: Trust,
    client: Client,
    nonce: String,
    child: Option<Child>,
    log: Log,
    _lock: Lock,
}
impl Manager {
    fn new(path: &Path) -> Result<Self> {
        let root = root(path)?;
        let config = Config::load(path).map_err(|_| "invalid_update_config")?;
        let trust = trust(&config, &root)?;
        owner(&root.join("updater"), &config.connector_id, false)?;
        if fs::canonicalize(env::current_exe().map_err(|_| "update_binary_unavailable")?)
            .map_err(|_| "update_binary_unavailable")?
            != root.join("updater/bootstrap").join(BINARY)
        {
            return Err("unsupported_installation".into());
        }
        let lock = Lock::acquire(&root.join(".screenshot-manager.lock"))?;
        let mut builder = Client::builder()
            .no_proxy()
            .https_only(true)
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(15));
        let ca = config
            .ca_file
            .clone()
            .unwrap_or_else(|| root.join("testflying-prod-ca.crt"));
        builder = builder.add_root_certificate(
            reqwest::Certificate::from_pem(&fs::read(ca).map_err(|_| "update_ca_unavailable")?)
                .map_err(|_| "update_ca_invalid")?,
        );
        Ok(Self {
            root,
            config_path: path.into(),
            config,
            trust,
            client: builder.build().map_err(|_| "update_client_failed")?,
            nonce: uuid::Uuid::new_v4().to_string(),
            child: None,
            log: Log::for_config(path),
            _lock: lock,
        })
    }
    fn updater(&self) -> PathBuf {
        self.root.join("updater")
    }
    fn journal(&self) -> PathBuf {
        self.updater().join("journal.json")
    }
    async fn api(&self, method: Method, suffix: &str, body: Option<Value>) -> Result<Value> {
        let url = format!(
            "{}/v1/connectors/{}/screenshot-upgrades/{}",
            self.trust.server_url.trim_end_matches('/'),
            self.trust.node_id,
            suffix
        );
        let mut request = self
            .client
            .request(method, url)
            .bearer_auth(&self.config.token);
        if let Some(body) = body {
            request = request.json(&body);
        }
        let response = request
            .send()
            .await
            .map_err(|_| "update_center_unavailable")?;
        if !response.status().is_success() {
            return Err("update_center_rejected".into());
        }
        let bytes = bounded_response(response, 16384).await?;
        serde_json::from_slice(&bytes).map_err(|_| "update_center_invalid".into())
    }
    async fn report(
        &self,
        command: &SignedCommand,
        state: &str,
        error: Option<&str>,
    ) -> Result<()> {
        self.log.event(
            None,
            format_args!(
                "upgrade.state request={} state={} code={}",
                command.request.request_id,
                state,
                error.unwrap_or("none")
            ),
        );
        self.api(Method::POST,&format!("{}/status",command.request.request_id),Some(json!({"requestId":command.request.request_id,"nodeId":self.trust.node_id,"state":state,"errorCode":error}))).await?;
        Ok(())
    }
    fn idle(&mut self) -> bool {
        let Some(child) = self.child.as_mut() else {
            return true;
        };
        if child.try_wait().ok().flatten().is_some() {
            return true;
        }
        let pid = child.id();
        load::<Runtime>(&self.updater().join("runtime.json"))
            .is_ok_and(|state| Some(state.pid) == pid && state.nonce == self.nonce && !state.busy)
    }
    async fn spawn(&mut self) -> Result<()> {
        loop {
            match Lock::acquire(&self.root.join(".screenshot-worker.lock")) {
                Ok(lock) => {
                    drop(lock);
                    break;
                }
                Err(e) if e == "worker_running" => sleep(Duration::from_secs(1)).await,
                Err(e) => return Err(e),
            }
        }
        self.nonce = uuid::Uuid::new_v4().to_string();
        self.child = Some(
            Command::new(self.root.join(BINARY))
                .arg(&self.config_path)
                .env(PARENT, std::process::id().to_string())
                .env(NONCE, &self.nonce)
                .stdin(Stdio::null())
                .spawn()
                .map_err(|_| "update_start_failed")?,
        );
        Ok(())
    }
    async fn stop_idle(&mut self) -> Result<()> {
        if !self.idle() {
            return Err("update_worker_busy".into());
        }
        if let Some(mut child) = self.child.take() {
            if child
                .try_wait()
                .map_err(|_| "update_stop_failed")?
                .is_none()
            {
                if let Some(pid) = child.id() {
                    unsafe {
                        libc::kill(pid as i32, libc::SIGTERM);
                    }
                }
                if timeout(Duration::from_secs(20), child.wait())
                    .await
                    .is_err()
                {
                    child.start_kill().map_err(|_| "update_stop_failed")?;
                    child.wait().await.map_err(|_| "update_stop_failed")?;
                }
            }
        }
        Ok(())
    }
    async fn wait_idle(&mut self) -> Result<()> {
        while !self.idle() {
            sleep(Duration::from_secs(1)).await;
        }
        self.stop_idle().await
    }
    async fn pending(&self) -> Result<Option<SignedCommand>> {
        let value = self.api(Method::GET, "pending", None).await?;
        if value["command"].is_null() {
            return Ok(None);
        }
        serde_json::from_value(value["command"].clone())
            .map(Some)
            .map_err(|_| "update_center_invalid".into())
    }
    fn persist(&self, journal: &Journal) -> Result<()> {
        save(&self.journal(), journal)
    }
    fn recover(&self, journal: &Journal) -> Result<()> {
        store_update::verify(
            &journal.command,
            &self.trust,
            journal.command.request.expires_at.saturating_sub(1),
        )?;
        if journal.phase == "confirmed" {
            return if digest(&self.root.join(BINARY))? == journal.new_hash {
                Ok(())
            } else {
                Err("update_confirmed_identity".into())
            };
        }
        let current = self.root.join(BINARY);
        let old = self.updater().join("retired").join(BINARY);
        if old.exists() {
            owner(&self.updater().join("retired"), &self.trust.node_id, false)?;
            if digest(&old)? != journal.old_hash {
                return Err("update_rollback_identity".into());
            }
            if current.exists() && digest(&current)? != journal.new_hash {
                return Err("update_rollback_identity".into());
            }
            fs::rename(old, current).map_err(|_| "update_rollback_failed")?;
        } else if digest(&current)? != journal.old_hash {
            return Err("update_rollback_missing".into());
        }
        Ok(())
    }
    fn cleanup(&self, journal: &Journal) -> Result<()> {
        for (slot, expected) in [
            ("candidate", &journal.new_hash),
            ("retired", &journal.old_hash),
        ] {
            let path = self.updater().join(slot).join(BINARY);
            if path.exists() && digest(&path)? != *expected {
                return Err("update_cleanup_identity".into());
            }
        }
        for name in ["candidate", "retired"] {
            clear_slot(&self.updater().join(name), &self.trust.node_id)?;
        }
        metadata(&self.journal(), false)?;
        fs::remove_file(self.journal()).map_err(|_| "update_cleanup_pending")?;
        Ok(())
    }
    async fn install(&mut self, command: &SignedCommand) -> Result<()> {
        store_update::verify(command, &self.trust, store_update::now())?;
        let old_version = version(&self.root.join(BINARY)).await?;
        if store_update::compare_versions(&command.request.version, &old_version)?
            != std::cmp::Ordering::Greater
        {
            return Err("update_version_not_newer".into());
        }
        disk_space(&self.root)?;
        self.report(command, "downloading", None).await?;
        let url = format!(
            "{}/v1/connectors/{}/screenshot-upgrades/{}/package",
            self.trust.server_url.trim_end_matches('/'),
            self.trust.node_id,
            command.request.request_id
        );
        let response = self
            .client
            .get(url)
            .bearer_auth(&self.config.token)
            .timeout(Duration::from_secs(120))
            .send()
            .await
            .map_err(|_| "update_download_failed")?;
        if !response.status().is_success() {
            return Err("update_download_failed".into());
        }
        let bytes = bounded_response(response, store_update::MAX_PACKAGE).await?;
        if bytes.len() as u64 != command.request.size_bytes
            || hex::encode(Sha256::digest(&bytes)) != command.request.sha256
        {
            return Err("update_package_hash".into());
        }
        let binary = unpack(&bytes)?;
        let mut journal = Journal {
            command: command.clone(),
            phase: "staging".into(),
            old_hash: digest(&self.root.join(BINARY))?,
            new_hash: hex::encode(Sha256::digest(&binary)),
            error_code: None,
        };
        self.persist(&journal)?;
        for name in ["candidate", "retired"] {
            clear_slot(&self.updater().join(name), &self.trust.node_id)?;
        }
        let candidate = self.updater().join("candidate").join(BINARY);
        write(&candidate, &binary, 0o700)?;
        if version(&candidate).await? != command.request.version {
            return Err("update_version_mismatch".into());
        }
        self.report(command, "draining", None).await?;
        journal.phase = "prepared".into();
        self.persist(&journal)?;
        loop {
            if command.request.expires_at <= store_update::now() + 180 {
                return Err("update_authorization_expired".into());
            }
            if self.idle()
                && self
                    .api(
                        Method::POST,
                        &format!("{}/ready", command.request.request_id),
                        Some(json!({"completedJobIds":[]})),
                    )
                    .await?["ready"]
                    == true
            {
                break;
            }
            sleep(Duration::from_secs(2)).await;
        }
        self.report(command, "installing", None).await?;
        self.stop_idle().await?;
        journal.phase = "replacing".into();
        self.persist(&journal)?;
        if digest(&self.root.join(BINARY))? != journal.old_hash {
            return Err("update_original_changed".into());
        }
        fs::rename(
            self.root.join(BINARY),
            self.updater().join("retired").join(BINARY),
        )
        .map_err(|_| "update_replace_failed")?;
        fs::rename(candidate, self.root.join(BINARY)).map_err(|_| "update_replace_failed")?;
        journal.phase = "awaiting_confirmation".into();
        self.persist(&journal)?;
        self.spawn().await?;
        self.report(command, "awaiting_confirmation", None).await?;
        let started = Instant::now();
        while started.elapsed() < Duration::from_secs(90) {
            if self
                .api(
                    Method::GET,
                    &format!("{}/confirm", command.request.request_id),
                    None,
                )
                .await
                .is_ok_and(|v| v["confirmed"] == true)
            {
                journal.phase = "confirmed".into();
                self.persist(&journal)?;
                self.report(command, "succeeded", None).await?;
                return self.cleanup(&journal);
            }
            if self
                .child
                .as_mut()
                .is_none_or(|child| child.try_wait().ok().flatten().is_some())
            {
                break;
            }
            sleep(Duration::from_secs(2)).await;
        }
        Err("update_confirmation_failed".into())
    }
}
async fn bounded_response(mut response: reqwest::Response, limit: u64) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| "update_download_failed")?
    {
        if bytes.len() as u64 + chunk.len() as u64 > limit {
            return Err("update_package_limit".into());
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}
fn unpack(bytes: &[u8]) -> Result<Vec<u8>> {
    let mut archive =
        zip::ZipArchive::new(std::io::Cursor::new(bytes)).map_err(|_| "update_invalid_package")?;
    if archive.len() != 1 {
        return Err("update_invalid_package".into());
    }
    let mut file = archive.by_index(0).map_err(|_| "update_invalid_package")?;
    if file.name() != BINARY
        || file.is_dir()
        || file.size() > LIMIT
        || file
            .unix_mode()
            .is_some_and(|mode| mode & 0o170000 != 0 && mode & 0o170000 != 0o100000)
    {
        return Err("update_invalid_package".into());
    }
    let mut binary = Vec::new();
    file.by_ref()
        .take(LIMIT + 1)
        .read_to_end(&mut binary)
        .map_err(|_| "update_unpack_failed")?;
    if binary.len() as u64 > LIMIT || !binary.starts_with(&[0xcf, 0xfa, 0xed, 0xfe, 0x0c, 0, 0, 1])
    {
        return Err("update_wrong_architecture".into());
    }
    Ok(binary)
}
async fn version(path: &Path) -> Result<String> {
    use tokio::io::AsyncReadExt;
    let mut child = Command::new(path)
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|_| "update_binary_invalid")?;
    let mut bytes = Vec::new();
    let mut stdout = child
        .stdout
        .take()
        .ok_or("update_binary_invalid")?
        .take(256);
    timeout(Duration::from_secs(5), stdout.read_to_end(&mut bytes))
        .await
        .map_err(|_| "update_binary_invalid")?
        .map_err(|_| "update_binary_invalid")?;
    let status = timeout(Duration::from_secs(5), child.wait())
        .await
        .map_err(|_| "update_binary_invalid")?
        .map_err(|_| "update_binary_invalid")?;
    let text = String::from_utf8(bytes).map_err(|_| "update_binary_invalid")?;
    let value = text
        .trim()
        .strip_prefix("screenshot-connector ")
        .ok_or("update_binary_invalid")?;
    if !status.success() || store_update::compare_versions(value, value).is_err() {
        return Err("update_binary_invalid".into());
    }
    Ok(value.into())
}
fn disk_space(path: &Path) -> Result<()> {
    let path = std::ffi::CString::new(path.as_os_str().as_encoded_bytes())
        .map_err(|_| "update_unsafe_path")?;
    let mut stat = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    if unsafe { libc::statvfs(path.as_ptr(), stat.as_mut_ptr()) } != 0 {
        return Err("update_space_unavailable".into());
    }
    let stat = unsafe { stat.assume_init() };
    if (stat.f_bavail as u64).saturating_mul(stat.f_frsize)
        < store_update::MAX_UNPACKED + store_update::MAX_PACKAGE + LIMIT
    {
        return Err("update_disk_space".into());
    }
    Ok(())
}
pub(super) async fn run(config: &Path) -> std::result::Result<(), Failure> {
    let mut manager = Manager::new(config)?;
    manager.log.event(None, "updater.started");
    // A parent crash never causes a second worker: the old child finishes its task and exits.
    loop {
        match Lock::acquire(&manager.root.join(".screenshot-worker.lock")) {
            Ok(lock) => {
                drop(lock);
                break;
            }
            Err(e) if e == "worker_running" => sleep(Duration::from_secs(1)).await,
            Err(e) => return Err(e.into()),
        }
    }
    if manager.journal().exists() {
        let mut journal: Journal = load(&manager.journal())?;
        manager.recover(&journal)?;
        if !matches!(
            journal.phase.as_str(),
            "confirmed" | "rolled_back" | "failed"
        ) {
            journal.phase = if matches!(
                journal.phase.as_str(),
                "replacing" | "awaiting_confirmation"
            ) {
                "rolled_back"
            } else {
                "failed"
            }
            .into();
            journal.error_code = Some("update_interrupted".into());
            manager.persist(&journal)?;
        }
    }
    manager.spawn().await?;
    let work = async {
        let mut last_poll = Instant::now() - Duration::from_secs(3);
        loop {
            if manager
                .child
                .as_mut()
                .is_none_or(|c| c.try_wait().ok().flatten().is_some())
            {
                manager.spawn().await?;
            }
            if manager.journal().exists() {
                let journal: Journal = load(&manager.journal())?;
                if matches!(
                    journal.phase.as_str(),
                    "confirmed" | "rolled_back" | "failed"
                ) {
                    if manager
                        .report(
                            &journal.command,
                            if journal.phase == "confirmed" {
                                "succeeded"
                            } else {
                                &journal.phase
                            },
                            journal.error_code.as_deref(),
                        )
                        .await
                        .is_ok()
                        && manager.cleanup(&journal).is_err()
                        && journal.phase == "confirmed"
                    {
                        let _ = manager
                            .report(
                                &journal.command,
                                "cleanup_pending",
                                Some("update_cleanup_pending"),
                            )
                            .await;
                    }
                    sleep(Duration::from_secs(3)).await;
                    continue;
                }
            }
            let notification_path = manager.updater().join("notification.json");
            let notification = load::<SignedCommand>(&notification_path).ok();
            if notification.is_some() {
                metadata(&notification_path, false)?;
                let _ = fs::remove_file(&notification_path);
            }
            let pending = if let Some(command) = notification {
                Ok(Some(command))
            } else if last_poll.elapsed() >= Duration::from_secs(3) {
                last_poll = Instant::now();
                manager.pending().await
            } else {
                Ok(None)
            };
            if let Ok(Some(command)) = pending {
                let result = manager.install(&command).await;
                if let Err(code) = result {
                    let mut rolled_back = false;
                    if manager.journal().exists() {
                        let mut journal: Journal = load(&manager.journal())?;
                        if journal.phase == "confirmed" {
                            continue;
                        }
                        if matches!(
                            journal.phase.as_str(),
                            "replacing" | "awaiting_confirmation"
                        ) {
                            manager.wait_idle().await?;
                            rolled_back = true;
                        }
                        manager.recover(&journal)?;
                        journal.phase = if rolled_back { "rolled_back" } else { "failed" }.into();
                        journal.error_code =
                            Some(if code.starts_with("update_") && code.len() < 64 {
                                code.clone()
                            } else {
                                "update_failed".into()
                            });
                        manager.persist(&journal)?;
                        if rolled_back {
                            manager.spawn().await?;
                        }
                        continue;
                    }
                    let code = if code.starts_with("update_") && code.len() < 64 {
                        code
                    } else {
                        "update_failed".into()
                    };
                    let _ = manager
                        .report(
                            &command,
                            if rolled_back { "rolled_back" } else { "failed" },
                            Some(&code),
                        )
                        .await;
                }
            }
            // A private durable notification avoids macOS's short Unix-socket path limit.
            // WSS delivery is observed locally; the HTTP fallback remains bounded to 3s.
            sleep(Duration::from_millis(250)).await;
        }
        #[allow(unreachable_code)]
        Ok::<(), String>(())
    };
    tokio::pin!(work);
    tokio::select! {result=&mut work=>result.map_err(Into::into),_=super::shutdown()=>Ok(())}
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fixture() -> (tempfile::TempDir, Manager, Journal) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        let node = "00000000-0000-4000-8000-000000000001";
        let config_path = root.join("connector.json");
        write(&config_path,&serde_json::to_vec(&json!({"kind":"screenshot","connectorId":node,"serverUrl":"https://fixture.invalid/store-api","token":"a".repeat(64),"messageKey":"b".repeat(64)})).unwrap(),0o600).unwrap();
        let config = Config::load(&config_path).unwrap();
        let trust = Trust {
            protocol: 1,
            node_id: node.into(),
            server_url: "https://fixture.invalid/store-api".into(),
            public_key: store_update::public_key(b"fixture").unwrap(),
            target: "darwin-arm64".into(),
        };
        owner(&root.join("updater"), node, true).unwrap();
        for slot in ["candidate", "retired"] {
            owner(&root.join("updater").join(slot), node, true).unwrap();
        }
        write(&root.join(BINARY), b"new", 0o700).unwrap();
        write(&root.join("updater/retired").join(BINARY), b"old", 0o700).unwrap();
        let command = store_update::sign(
            store_update::UpgradeRequest {
                protocol: 1,
                node_id: node.into(),
                request_id: "00000000-0000-4000-8000-000000000002".into(),
                version: "9.0.0".into(),
                target: "darwin-arm64".into(),
                sha256: "1".repeat(64),
                size_bytes: 123,
                expires_at: store_update::now() + 3600,
                bootstrap_version: 1,
            },
            b"fixture",
        )
        .unwrap();
        let journal = Journal {
            command,
            phase: "awaiting_confirmation".into(),
            old_hash: hex::encode(Sha256::digest(b"old")),
            new_hash: hex::encode(Sha256::digest(b"new")),
            error_code: None,
        };
        let manager = Manager {
            _lock: Lock::acquire(&root.join("manager-test.lock")).unwrap(),
            root: root.clone(),
            config_path: config_path.clone(),
            config,
            trust,
            client: Client::new(),
            nonce: uuid::Uuid::new_v4().to_string(),
            child: None,
            log: Log::for_config(&config_path),
        };
        manager.persist(&journal).unwrap();
        (dir, manager, journal)
    }
    #[test]
    fn unconfirmed_swap_recovers_old_binary_and_preserves_config_and_user_data() {
        let (_dir, manager, journal) = fixture();
        let config = fs::read(&manager.config_path).unwrap();
        fs::write(manager.root.join("connector.log"), b"preserved logs").unwrap();
        fs::create_dir(manager.root.join("skills")).unwrap();
        fs::write(manager.root.join("skills/skill.txt"), b"preserved skill").unwrap();
        manager.recover(&journal).unwrap();
        assert_eq!(fs::read(manager.root.join(BINARY)).unwrap(), b"old");
        assert_eq!(fs::read(&manager.config_path).unwrap(), config);
        assert_eq!(
            fs::read(manager.root.join("connector.log")).unwrap(),
            b"preserved logs"
        );
        assert_eq!(
            fs::read(manager.root.join("skills/skill.txt")).unwrap(),
            b"preserved skill"
        );
        assert!(
            manager.journal().exists(),
            "retain the receipt until the center acknowledges it"
        );
        manager.cleanup(&journal).unwrap();
        assert!(!manager.journal().exists());
    }
    #[test]
    fn rollback_refuses_unknown_binary_or_changed_backup() {
        let (_dir, manager, journal) = fixture();
        write(
            &manager.root.join("updater/retired").join(BINARY),
            b"foreign",
            0o700,
        )
        .unwrap();
        assert!(manager.recover(&journal).is_err());
        assert_eq!(fs::read(manager.root.join(BINARY)).unwrap(), b"new");
    }
    #[test]
    fn confirmed_receipt_survives_restart_and_cleanup_requires_owned_binary_hash() {
        let (_dir, manager, mut journal) = fixture();
        journal.phase = "confirmed".into();
        manager.persist(&journal).unwrap();
        manager.recover(&journal).unwrap();
        assert!(manager.journal().exists());
        assert_eq!(fs::read(manager.root.join(BINARY)).unwrap(), b"new");
        write(
            &manager.updater().join("retired").join(BINARY),
            b"foreign",
            0o700,
        )
        .unwrap();
        assert!(manager.cleanup(&journal).is_err());
        assert!(manager.journal().exists());
        write(
            &manager.updater().join("retired").join(BINARY),
            b"old",
            0o700,
        )
        .unwrap();
        manager.cleanup(&journal).unwrap();
        assert!(!manager.journal().exists());
        assert!(!manager.updater().join("retired").join(BINARY).exists());
    }
    #[test]
    fn cleanup_never_removes_unknown_files_symlinks_or_another_nodes_directory() {
        let (_dir, manager, _journal) = fixture();
        let slot = manager.updater().join("candidate");
        fs::write(slot.join("notes.txt"), b"user notes").unwrap();
        assert!(clear_slot(&slot, &manager.trust.node_id).is_err());
        assert!(slot.join("notes.txt").exists());
        fs::remove_file(slot.join("notes.txt")).unwrap();
        std::os::unix::fs::symlink(&manager.config_path, slot.join(BINARY)).unwrap();
        assert!(clear_slot(&slot, &manager.trust.node_id).is_err());
        assert!(manager.config_path.is_file());
        assert!(clear_slot(&slot, "foreign-node").is_err());
        assert!(clear_slot(&manager.root, &manager.trust.node_id).is_err());
    }
    #[test]
    fn only_one_worker_lock_can_be_held() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("lock");
        let first = Lock::acquire(&path).unwrap();
        assert!(Lock::acquire(&path).is_err());
        drop(first);
        assert!(Lock::acquire(&path).is_ok());
    }
    fn package(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        for (name, bytes) in entries {
            zip.start_file(
                *name,
                zip::write::SimpleFileOptions::default().unix_permissions(0o700),
            )
            .unwrap();
            zip.write_all(bytes).unwrap();
        }
        zip.finish().unwrap().into_inner()
    }
    #[test]
    fn package_rejects_traversal_extra_files_and_intel_binary() {
        let arm = [0xcf, 0xfa, 0xed, 0xfe, 0x0c, 0, 0, 1, 0];
        assert_eq!(unpack(&package(&[(BINARY, &arm)])).unwrap(), arm);
        assert!(unpack(&package(&[("../connector.json", &arm)])).is_err());
        assert!(unpack(&package(&[(BINARY, &arm), ("extra", b"x")])).is_err());
        assert!(unpack(&package(&[(BINARY, b"intel")])).is_err());
    }
    #[tokio::test]
    async fn readiness_requires_idle_current_child_with_matching_nonce() {
        let (_dir, mut manager, _) = fixture();
        let child = Command::new("/bin/sleep")
            .arg("20")
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let pid = child.id().unwrap();
        manager.child = Some(child);
        save(
            &manager.updater().join("runtime.json"),
            &Runtime {
                pid,
                nonce: manager.nonce.clone(),
                busy: true,
            },
        )
        .unwrap();
        assert!(!manager.idle());
        save(
            &manager.updater().join("runtime.json"),
            &Runtime {
                pid,
                nonce: "stale".into(),
                busy: false,
            },
        )
        .unwrap();
        assert!(!manager.idle());
        save(
            &manager.updater().join("runtime.json"),
            &Runtime {
                pid,
                nonce: manager.nonce.clone(),
                busy: false,
            },
        )
        .unwrap();
        assert!(manager.idle());
        manager.child.as_mut().unwrap().kill().await.unwrap();
    }
}
