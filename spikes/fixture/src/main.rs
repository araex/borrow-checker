//! Test SSH server for the spike. It exits when standard input closes (input
//! bytes are ignored); `QUIT` is not a control command.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Output;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use anyhow::{bail, Context, Result};
use russh::keys::{Algorithm, PrivateKey, PublicKey};
use russh::server::{self, Auth, Msg, PublicKeyOffer, Session, VerifiedPublicKey};
use russh::{Channel, ChannelId, ChannelMsg, ChannelWriteHalf};
use spike_common::control::{Counters, HttpsCounters};
use std::process::Command as StdCommand;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::process::{Child, Command};

#[derive(Clone, Copy, PartialEq, Eq)]
enum GitCommand {
    Upload,
    Receive,
}

impl GitCommand {
    fn word(self) -> &'static str {
        match self {
            GitCommand::Upload => "git-upload-pack",
            GitCommand::Receive => "git-receive-pack",
        }
    }
}

struct HostKeys {
    keys: [PrivateKey; 2],
    current: usize,
}

struct Armed {
    refname: String,
    oid: String,
}

struct Shared {
    root: PathBuf,
    /// Owned HOME of every Git subprocess, so ambient user configuration
    /// cannot reach the fixture.
    git_home: PathBuf,
    /// Owned XDG config home of every Git subprocess.
    git_xdg: PathBuf,
    /// Owned empty global config of every Git subprocess.
    git_config: PathBuf,
    host_keys: Mutex<HostKeys>,
    authorized: Mutex<Option<PublicKey>>,
    counters: Mutex<Counters>,
    /// Infrastructure failures are health evidence, not resettable attempt counters.
    fixture_failures: Mutex<Vec<String>>,
    /// Input bytes for each receive-pack connection, in connection-start order.
    /// Each buffer has independent ownership so RESETC can forget old connections.
    receive_pack_input: Mutex<Vec<Arc<Mutex<Vec<u8>>>>>,
    armed: Mutex<HashMap<PathBuf, Armed>>,
    hook_log: PathBuf,
    next_repo: AtomicU64,
}

impl Shared {
    fn new(root: PathBuf, keys: [PrivateKey; 2]) -> Result<Self> {
        let hook_log = root.join(".fixture-hook-runs");
        // Every Git subprocess runs with an owned HOME and XDG directory, an
        // owned empty global config and no system config, so ambient user or
        // system Git configuration cannot change fixture behavior (for
        // example core.hooksPath hiding the required pre-receive hook).
        let git_home = root.join(".fixture-home");
        let git_xdg = root.join(".fixture-xdg");
        let git_config = root.join(".fixture-gitconfig");
        for directory in [&git_home, &git_xdg] {
            std::fs::create_dir_all(directory).with_context(|| {
                format!("create the fixture Git directory {}", directory.display())
            })?;
            let metadata = std::fs::symlink_metadata(directory).with_context(|| {
                format!("inspect the fixture Git directory {}", directory.display())
            })?;
            if !metadata.file_type().is_dir() {
                bail!(
                    "the fixture Git directory {} is not a real directory",
                    directory.display()
                );
            }
        }
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&git_config)
        {
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                // A restart on the same root may reuse the file; accept only
                // the empty regular file this fixture creates, never a
                // replacement.
                let metadata = std::fs::symlink_metadata(&git_config).with_context(|| {
                    format!("inspect the fixture Git config {}", git_config.display())
                })?;
                if !metadata.file_type().is_file() || metadata.len() != 0 {
                    bail!(
                        "the fixture Git config {} is not the empty file this fixture created",
                        git_config.display()
                    );
                }
            }
            Err(e) => {
                return Err(e).with_context(|| {
                    format!("create the fixture Git config {}", git_config.display())
                })
            }
        }
        Ok(Self {
            root,
            git_home,
            git_xdg,
            git_config,
            host_keys: Mutex::new(HostKeys { keys, current: 0 }),
            authorized: Mutex::new(None),
            counters: Mutex::new(Counters::default()),
            fixture_failures: Mutex::new(Vec::new()),
            receive_pack_input: Mutex::new(Vec::new()),
            armed: Mutex::new(HashMap::new()),
            hook_log,
            next_repo: AtomicU64::new(0),
        })
    }

    fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
        mutex.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Start a Git command without any inherited Git state.
    fn git_command(&self) -> StdCommand {
        let mut command = StdCommand::new("git");
        self.sanitize_git(&mut command);
        command
    }

    /// Give a Git subprocess an owned HOME and XDG directory, an owned empty
    /// global config, no system config and no inherited GIT_* variable, so
    /// ambient user or system configuration cannot reach it.
    fn sanitize_git(&self, command: &mut StdCommand) {
        for (name, _) in std::env::vars_os() {
            if spike_common::is_git_environment_variable(&name) {
                command.env_remove(name);
            }
        }
        command
            .env("HOME", &self.git_home)
            .env("XDG_CONFIG_HOME", &self.git_xdg)
            .env("GIT_CONFIG_GLOBAL", &self.git_config)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_TERMINAL_PROMPT", "0");
    }

    fn current_host_key(&self) -> Result<(PrivateKey, String)> {
        let host = Self::lock(&self.host_keys);
        let key = host.keys[host.current].clone();
        let line = key.public_key().to_openssh()?;
        Ok((key, line.trim().to_string()))
    }

    fn rotate_host_key(&self) -> Result<String> {
        let mut host = Self::lock(&self.host_keys);
        host.current = 1 - host.current;
        Ok(host.keys[host.current]
            .public_key()
            .to_openssh()?
            .trim()
            .to_string())
    }

    fn key_allowed(&self, key: &PublicKey) -> bool {
        Self::lock(&self.authorized)
            .as_ref()
            .is_some_and(|allowed| allowed.key_data() == key.key_data())
    }

    /// Resolve a repository to its canonical Git directory, rejecting paths
    /// outside the fixture root (including symlinks and separate Git dirs).
    fn repository(&self, text: &str) -> Result<PathBuf> {
        self.validate_repository(text).map_err(|e| {
            self.record_failure(format!("repository validation failed for {text:?}: {e:#}"));
            e
        })
    }

    fn validate_repository(&self, text: &str) -> Result<PathBuf> {
        if text.is_empty() || text.contains('\0') {
            bail!("empty or invalid repository path");
        }
        let path = Path::new(text)
            .canonicalize()
            .with_context(|| format!("repository does not exist: {text}"))?;
        if path == self.root || !path.starts_with(&self.root) {
            bail!("repository is outside --root: {text}");
        }
        let output = self
            .git_command()
            .arg("-C")
            .arg(&path)
            .args(["rev-parse", "--absolute-git-dir"])
            .output()
            .context("run git rev-parse")?;
        if !output.status.success() {
            bail!("not a repository: {}: {}", text, output_error(&output));
        }
        let git_dir = String::from_utf8(output.stdout)?.trim().to_string();
        let git_dir = PathBuf::from(git_dir).canonicalize()?;
        if !git_dir.starts_with(&self.root) {
            bail!("repository Git directory is outside --root: {text}");
        }
        Ok(git_dir)
    }

    fn new_repo(&self) -> Result<String> {
        let n = self.next_repo.fetch_add(1, Ordering::Relaxed) + 1;
        let path = self
            .root
            .join(format!("repo-{}-{n}.git", std::process::id()));
        if path.exists() {
            bail!("repository already exists: {}", path.display());
        }
        let output = self
            .git_command()
            .arg("init")
            .arg("--bare")
            .arg("--initial-branch=main")
            .arg(&path)
            .output()
            .context("run git init")?;
        if !output.status.success() {
            bail!("git init failed: {}", output_error(&output));
        }
        Ok(path.to_string_lossy().into_owned())
    }

    fn refs(&self, repo: &str) -> Result<Vec<String>> {
        let git_dir = self.repository(repo)?;
        let output = self
            .git_command()
            .arg("--git-dir")
            .arg(&git_dir)
            .args(["for-each-ref", "--format=%(refname) %(objectname)"])
            .output()
            .context("list refs")?;
        if !output.status.success() {
            bail!("git for-each-ref failed: {}", output_error(&output));
        }
        Ok(String::from_utf8(output.stdout)?
            .lines()
            .map(str::to_string)
            .collect())
    }

    fn check_refname(&self, refname: &str) -> Result<()> {
        if !refname.starts_with("refs/") {
            bail!("ref must start with refs/: {refname}");
        }
        let output = self
            .git_command()
            .args(["check-ref-format", refname])
            .output()
            .context("validate ref name")?;
        if !output.status.success() {
            bail!("invalid ref name: {refname}");
        }
        Ok(())
    }

    fn check_oid(&self, git_dir: &Path, oid: &str) -> Result<()> {
        if !matches!(oid.len(), 40 | 64) || !oid.bytes().all(|b| b.is_ascii_hexdigit()) {
            bail!("invalid object ID: {oid}");
        }
        let output = self
            .git_command()
            .arg("--git-dir")
            .arg(git_dir)
            .args(["cat-file", "-e", oid])
            .output()
            .context("check object ID")?;
        if !output.status.success() {
            bail!("object ID is not in the repository: {oid}");
        }
        Ok(())
    }

    fn move_ref(&self, git_dir: &Path, refname: &str, oid: Option<&str>) -> Result<()> {
        self.check_refname(refname)?;
        let mut command = self.git_command();
        command.arg("--git-dir").arg(git_dir).arg("update-ref");
        match oid {
            Some(oid) => {
                self.check_oid(git_dir, oid)?;
                command.arg(refname).arg(oid);
            }
            None => {
                command.arg("-d").arg(refname);
            }
        }
        let output = command.output().context("move ref")?;
        if !output.status.success() {
            bail!("git update-ref failed: {}", output_error(&output));
        }
        Ok(())
    }

    fn arm(&self, repo: &str, refname: &str, oid: &str) -> Result<()> {
        let git_dir = self.repository(repo)?;
        self.check_refname(refname)?;
        self.check_oid(&git_dir, oid)?;
        Self::lock(&self.armed).insert(
            git_dir,
            Armed {
                refname: refname.to_string(),
                oid: oid.to_string(),
            },
        );
        Ok(())
    }

    fn apply_armed(&self, git_dir: &Path) -> Result<()> {
        let armed = Self::lock(&self.armed).remove(git_dir);
        if let Some(armed) = armed {
            self.move_ref(git_dir, &armed.refname, Some(&armed.oid))?;
        }
        Ok(())
    }

    fn set_hook(&self, repo: &str, refuse: bool) -> Result<()> {
        let git_dir = self.repository(repo)?;
        let hook = git_dir.join("hooks").join("pre-receive");
        if refuse {
            std::fs::create_dir_all(hook.parent().unwrap())?;
            let log = shell_quote(&self.hook_log.to_string_lossy());
            std::fs::write(
                &hook,
                format!("#!/bin/sh\nprintf 'run\\n' >> {log}\nexit 1\n"),
            )?;
            let mut permissions = std::fs::metadata(&hook)?.permissions();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                permissions.set_mode(0o755);
            }
            std::fs::set_permissions(&hook, permissions)?;
        } else {
            match std::fs::remove_file(&hook) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }
        }
        Ok(())
    }

    fn hook_runs(&self) -> Result<u64> {
        match std::fs::read(&self.hook_log) {
            Ok(bytes) => Ok(String::from_utf8_lossy(&bytes).lines().count() as u64),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(0),
            Err(e) => Err(e.into()),
        }
    }

    fn record_failure(&self, message: impl AsRef<str>) {
        // Semicolons separate failures in COUNTERS. Collapse all whitespace so
        // every stored failure is nonempty, single-line protocol-safe text.
        let sanitized = message
            .as_ref()
            .chars()
            .map(|c| if c.is_control() || c == ';' { ' ' } else { c })
            .collect::<String>();
        let sanitized = sanitized.split_whitespace().collect::<Vec<_>>().join(" ");
        let sanitized = if sanitized.is_empty() {
            "unspecified fixture failure".to_string()
        } else {
            sanitized
        };
        Self::lock(&self.fixture_failures).push(sanitized);
    }

    fn reset_counters(&self) -> Result<()> {
        *Self::lock(&self.counters) = Counters::default();
        Self::lock(&self.receive_pack_input).clear();
        std::fs::write(&self.hook_log, [])?;
        Ok(())
    }

    fn counters(&self) -> Result<Counters> {
        let mut counters = Self::lock(&self.counters).clone();
        counters.fixture_failures = Self::lock(&self.fixture_failures).clone();
        counters.hook_runs = self.hook_runs()?;
        let latest = Self::lock(&self.receive_pack_input).last().cloned();
        if let Some(input) = latest {
            // Parse on demand so malformed or truncated commands become a
            // control error instead of looking like an empty update list.
            let input = Self::lock(&input);
            counters.updates = parse_receive_pack_updates(input.as_slice())?;
        }
        Ok(counters)
    }

    fn https_counters(&self) -> Result<HttpsCounters> {
        https_counters(&self.root)
    }

    fn reset_https(&self) -> Result<()> {
        // The HTTPS server appends from another process. Never truncate or
        // replace its log: an append-only marker cannot erase a concurrent
        // error, and readers can ignore a marker only until its newline arrives.
        let mut log = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(https_log(&self.root))
            .context("open the HTTPS log for a reset marker")?;
        std::io::Write::write_all(&mut log, b"reset\n").context("append the HTTPS reset marker")?;
        Ok(())
    }
}

fn output_error(output: &Output) -> String {
    let text = String::from_utf8_lossy(&output.stderr);
    let text = text.trim();
    if text.is_empty() {
        format!("exit status {}", output.status)
    } else {
        text.to_string()
    }
}

fn shell_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\"'\"'"))
}

struct Options {
    root: String,
    ssh_port: u16,
    control_port: u16,
    decoy_port: u16,
}

fn parse_args() -> Result<Options> {
    let mut root = None;
    let mut ssh_port = 0;
    let mut control_port = 0;
    let mut decoy_port = 0;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let mut value = || args.next().context("missing option value");
        match arg.as_str() {
            "--root" => root = Some(value()?),
            "--ssh-port" => ssh_port = value()?.parse()?,
            "--control-port" => control_port = value()?.parse()?,
            "--decoy-port" => decoy_port = value()?.parse()?,
            _ => bail!("unknown argument: {arg}"),
        }
    }
    Ok(Options {
        root: root.context(
            "usage: spike-fixture --root DIR [--ssh-port N] [--control-port N] [--decoy-port N]",
        )?,
        ssh_port,
        control_port,
        decoy_port,
    })
}

#[tokio::main]
async fn main() -> Result<()> {
    let options = parse_args()?;
    if options.root.contains(['\r', '\n']) {
        bail!("--root must not contain a newline");
    }
    std::fs::create_dir_all(&options.root)?;
    let root = PathBuf::from(&options.root).canonicalize()?;
    let keys = [
        PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519)?,
        PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519)?,
    ];
    let shared = Arc::new(Shared::new(root, keys)?);

    let ssh_listener = TcpListener::bind(("127.0.0.1", options.ssh_port)).await?;
    let control_listener = TcpListener::bind(("127.0.0.1", options.control_port)).await?;
    let decoy_listener = TcpListener::bind(("127.0.0.1", options.decoy_port)).await?;
    let ssh_port = ssh_listener.local_addr()?.port();
    let control_port = control_listener.local_addr()?.port();
    let decoy_port = decoy_listener.local_addr()?.port();

    let ssh_task = tokio::spawn(ssh_accept(shared.clone(), ssh_listener));
    let control_task = tokio::spawn(control_accept(shared.clone(), control_listener));
    let decoy_task = tokio::spawn(decoy_accept(shared.clone(), decoy_listener));

    println!("FIXTURE ssh={ssh_port} control={control_port} decoy={decoy_port}");
    std::io::Write::flush(&mut std::io::stdout())?;

    let mut stdin = tokio::io::stdin();
    let mut byte = [0];
    loop {
        match stdin.read(&mut byte).await {
            Ok(0) => break,
            Ok(_) => {}
            Err(e) => {
                eprintln!("stdin: {e}");
                break;
            }
        }
    }
    ssh_task.abort();
    control_task.abort();
    decoy_task.abort();
    Ok(())
}

async fn ssh_accept(shared: Arc<Shared>, listener: TcpListener) -> Result<()> {
    loop {
        let (stream, _) = listener.accept().await?;
        let shared = shared.clone();
        tokio::spawn(async move {
            let result = async {
                let (key, _) = shared.current_host_key()?;
                let mut config = server::Config::default();
                config.keys = vec![key];
                config.auth_rejection_time = Duration::from_millis(50);
                config.auth_rejection_time_initial = Some(Duration::ZERO);
                config.nodelay = true;
                let handler = SshHandler {
                    shared: shared.clone(),
                    channels: HashMap::new(),
                };
                server::run_stream(Arc::new(config), stream, handler)
                    .await?
                    .await?;
                Ok::<(), anyhow::Error>(())
            }
            .await;
            if let Err(e) = result {
                eprintln!("SSH connection: {e:#}");
            }
        });
    }
}

struct SshHandler {
    shared: Arc<Shared>,
    channels: HashMap<ChannelId, Channel<Msg>>,
}

impl server::Handler for SshHandler {
    type Error = anyhow::Error;

    async fn auth_none(&mut self, _user: &str) -> Result<Auth, Self::Error> {
        Shared::lock(&self.shared.counters).auth_none += 1;
        Ok(Auth::reject())
    }

    async fn auth_publickey_offered(
        &mut self,
        _user: &str,
        offer: PublicKeyOffer<'_>,
    ) -> Result<Auth, Self::Error> {
        let fingerprint = spike_common::fingerprint(&offer.public_key.to_openssh()?);
        // Russh calls this callback for unsigned probes and for signed requests
        // without an accepted matching probe. A signed request following this
        // accepted probe was already recorded here, so auth_publickey must not
        // count the verified callback a second time.
        Shared::lock(&self.shared.counters).record_publickey_offer(fingerprint);
        if self.shared.key_allowed(offer.public_key) {
            Ok(Auth::Accept)
        } else {
            Ok(Auth::reject())
        }
    }

    async fn auth_publickey(
        &mut self,
        _user: &str,
        key: VerifiedPublicKey<'_>,
    ) -> Result<Auth, Self::Error> {
        Shared::lock(&self.shared.counters).auth_ok += 1;
        if self.shared.key_allowed(key.public_key) {
            Ok(Auth::Accept)
        } else {
            Ok(Auth::reject())
        }
    }

    async fn auth_keyboard_interactive<'a>(
        &'a mut self,
        _user: &str,
        _submethods: &str,
        _response: Option<russh::server::Response<'a>>,
    ) -> Result<Auth, Self::Error> {
        Shared::lock(&self.shared.counters).auth_other += 1;
        Ok(Auth::reject())
    }

    async fn auth_password(&mut self, _user: &str, _password: &str) -> Result<Auth, Self::Error> {
        Shared::lock(&self.shared.counters).auth_other += 1;
        Ok(Auth::reject())
    }

    async fn channel_open_session(
        &mut self,
        channel: Channel<Msg>,
        reply: server::ChannelOpenHandle,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.channels.insert(channel.id(), channel);
        reply.accept().await;
        Ok(())
    }

    async fn channel_close(
        &mut self,
        channel: ChannelId,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.channels.remove(&channel);
        Ok(())
    }

    async fn exec_request(
        &mut self,
        channel: ChannelId,
        data: &[u8],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        let Some(channel_handle) = self.channels.remove(&channel) else {
            return refuse_exec(session, channel, "only one exec request per channel");
        };
        let result = parse_exec(data).and_then(|(command, path)| {
            let git_dir = self.shared.repository(&path)?;
            Ok((command, path, git_dir))
        });
        let (command, path, git_dir) = match result {
            Ok(value) => value,
            Err(e) => return refuse_exec(session, channel, &format!("{e:#}")),
        };

        let child = match spawn_git(&self.shared, command.word(), &git_dir) {
            Ok(child) => child,
            Err(e) => {
                return refuse_exec(session, channel, &format!("start {}: {e}", command.word()))
            }
        };
        Shared::lock(&self.shared.counters)
            .exec
            .push(format!("{} {path}", command.word()));
        session.channel_success(channel)?;
        let shared = self.shared.clone();
        tokio::spawn(async move {
            if let Err(e) = run_git(shared, channel_handle, child, command, git_dir).await {
                eprintln!("{} {path}: {e:#}", command.word());
            }
        });
        Ok(())
    }

    async fn shell_request(
        &mut self,
        channel: ChannelId,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        session.channel_failure(channel)?;
        Ok(())
    }

    async fn subsystem_request(
        &mut self,
        channel: ChannelId,
        _name: &str,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        session.channel_failure(channel)?;
        Ok(())
    }

    async fn tcpip_forward(
        &mut self,
        _address: &str,
        _port: &mut u32,
        _session: &mut Session,
    ) -> Result<bool, Self::Error> {
        Ok(false)
    }
}

fn spawn_git(shared: &Shared, program: &str, git_dir: &Path) -> std::io::Result<Child> {
    let mut process = Command::new(program);
    shared.sanitize_git(process.as_std_mut());
    process
        .arg(git_dir)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    process.spawn().map_err(|e| {
        shared.record_failure(format!("Git launch {program} {}: {e}", git_dir.display()));
        e
    })
}

fn refuse_exec(
    session: &mut Session,
    channel: ChannelId,
    message: &str,
) -> Result<(), anyhow::Error> {
    session.channel_failure(channel)?;
    session.extended_data(channel, 1, format!("fixture: refused: {message}\n"))?;
    session.exit_status_request(channel, 1)?;
    session.eof(channel)?;
    session.close(channel)?;
    Ok(())
}

fn parse_exec(data: &[u8]) -> Result<(GitCommand, String)> {
    let text = std::str::from_utf8(data).context("exec command is not UTF-8")?;
    for (prefix, command) in [
        ("git-upload-pack", GitCommand::Upload),
        ("git-receive-pack", GitCommand::Receive),
    ] {
        if let Some(rest) = text.strip_prefix(prefix) {
            let path = rest.strip_prefix(' ').context("exec command has no path")?;
            if path.is_empty() || path.contains('\0') {
                bail!("exec command has an invalid path");
            }
            let path = if path.starts_with('\'') || path.ends_with('\'') {
                if path.len() < 2 || !path.starts_with('\'') || !path.ends_with('\'') {
                    bail!("unbalanced quotes in exec command");
                }
                let inner = &path[1..path.len() - 1];
                if inner.contains('\'') {
                    bail!("invalid quotes in exec command");
                }
                inner
            } else {
                path
            };
            if path.is_empty() {
                bail!("exec command has an empty path");
            }
            return Ok((command, path.to_string()));
        }
    }
    bail!("command is not git-upload-pack or git-receive-pack");
}

async fn wait_for_git(
    shared: &Shared,
    child: &mut Child,
    command: GitCommand,
    git_dir: &Path,
) -> std::io::Result<std::process::ExitStatus> {
    let result = child.wait().await;
    if let Err(e) = &result {
        shared.record_failure(format!(
            "Git child wait {} {}: {e}",
            command.word(),
            git_dir.display()
        ));
    }
    result
}

async fn run_git(
    shared: Arc<Shared>,
    channel: Channel<Msg>,
    mut child: Child,
    command: GitCommand,
    git_dir: PathBuf,
) -> Result<()> {
    let receive_input = if command == GitCommand::Receive {
        let input = Arc::new(Mutex::new(Vec::new()));
        Shared::lock(&shared.receive_pack_input).push(input.clone());
        Some(input)
    } else {
        None
    };
    let (mut input, writer) = channel.split();
    let writer = Arc::new(writer);
    let mut stdin = child.stdin.take().context("Git stdin was not piped")?;
    let mut stdout = child.stdout.take().context("Git stdout was not piped")?;
    let mut stderr = child.stderr.take().context("Git stderr was not piped")?;

    let error_writer = writer.clone();
    let stderr_task =
        tokio::spawn(async move { forward_output(&mut stderr, error_writer, Some(1)).await });

    // Both Git protocols start with a pkt-line ref advertisement. Do not
    // mistake a child that exits before its flush packet for a Git refusal.
    let advertisement = match read_git_advertisement(&shared, &mut stdout, command, &git_dir).await
    {
        Ok(advertisement) => advertisement,
        Err(e) => {
            return abort_git_startup(
                &shared,
                &mut child,
                stdin,
                &writer,
                stderr_task,
                receive_input.clone(),
                command,
                &git_dir,
                e,
            )
            .await;
        }
    };
    let barrier = async {
        for chunk in advertisement.chunks(16 * 1024) {
            writer
                .data_bytes(chunk.to_vec())
                .await
                .context("forward Git ref advertisement")?;
        }
        if command == GitCommand::Receive {
            let shared = shared.clone();
            let dir = git_dir.clone();
            tokio::task::spawn_blocking(move || shared.apply_armed(&dir))
                .await
                .context("join armed move")??;
        }
        Ok::<(), anyhow::Error>(())
    }
    .await;
    if let Err(e) = barrier {
        shared.record_failure(format!(
            "Git {} startup {}: {e:#}",
            command.word(),
            git_dir.display()
        ));
        return abort_git_startup(
            &shared,
            &mut child,
            stdin,
            &writer,
            stderr_task,
            receive_input.clone(),
            command,
            &git_dir,
            e,
        )
        .await;
    }

    let output_writer = writer.clone();
    let stdout_task =
        tokio::spawn(async move { forward_output(&mut stdout, output_writer, None).await });
    let input_recording = receive_input.clone();
    let input_task = tokio::spawn(async move {
        while let Some(message) = input.wait().await {
            match message {
                ChannelMsg::Data { data } => {
                    if let Some(recording) = &input_recording {
                        Shared::lock(recording.as_ref()).extend_from_slice(&data);
                    }
                    stdin.write_all(&data).await?;
                    stdin.flush().await?;
                }
                ChannelMsg::Eof | ChannelMsg::Close => break,
                _ => {}
            }
        }
        stdin.shutdown().await?;
        Ok::<(), anyhow::Error>(())
    });

    let status_result = wait_for_git(&shared, &mut child, command, &git_dir).await;
    if status_result.is_err() {
        let _ = child.start_kill();
        let _ = wait_for_git(&shared, &mut child, command, &git_dir).await;
    }
    input_task.abort();
    let _ = input_task.await;
    let stdout_result = stdout_task.await;
    let stderr_result = stderr_task.await;

    let status = status_result.context("wait for Git")?;
    stdout_result.context("join Git stdout forwarder")??;
    stderr_result.context("join Git stderr forwarder")??;
    writer
        .exit_status(status.code().unwrap_or(1) as u32)
        .await?;
    writer.eof().await?;
    writer.close().await?;
    Ok(())
}

async fn abort_git_startup(
    shared: &Shared,
    child: &mut Child,
    stdin: tokio::process::ChildStdin,
    writer: &Arc<ChannelWriteHalf<Msg>>,
    stderr_task: tokio::task::JoinHandle<Result<()>>,
    receive_input: Option<Arc<Mutex<Vec<u8>>>>,
    command: GitCommand,
    git_dir: &Path,
    error: anyhow::Error,
) -> Result<()> {
    // A failed startup produced no commands to report. Do not let its empty
    // recording mask the persistent failure with a receive-pack parse error.
    if let Some(input) = receive_input {
        Shared::lock(&shared.receive_pack_input)
            .retain(|candidate| !Arc::ptr_eq(candidate, &input));
    }
    drop(stdin);
    let _ = child.start_kill();
    let _ = wait_for_git(shared, child, command, git_dir).await;
    let _ = writer
        .extended_data_bytes(
            1,
            format!("fixture: {} startup: {error:#}\n", command.word()),
        )
        .await;
    let _ = writer.exit_status(1).await;
    let _ = writer.eof().await;
    let _ = writer.close().await;
    let _ = stderr_task.await;
    Err(error)
}

async fn read_git_advertisement(
    shared: &Shared,
    stdout: &mut (impl AsyncRead + Unpin),
    command: GitCommand,
    git_dir: &Path,
) -> Result<Vec<u8>> {
    let result = read_advertisement(stdout, command).await;
    if let Err(e) = &result {
        shared.record_failure(format!(
            "Git {} advertisement {}: {e:#}",
            command.word(),
            git_dir.display()
        ));
    }
    result
}

async fn read_advertisement(
    stdout: &mut (impl AsyncRead + Unpin),
    command: GitCommand,
) -> Result<Vec<u8>> {
    let mut advertisement = Vec::new();
    loop {
        let mut packet = vec![0; 4];
        stdout
            .read_exact(&mut packet)
            .await
            .with_context(|| format!("read {} ref advertisement header", command.word()))?;
        let header = std::str::from_utf8(&packet)?;
        let length = if header == "0000" {
            0
        } else {
            let length = usize::from_str_radix(header, 16).context("invalid pkt-line header")?;
            if length < 4 {
                bail!("invalid pkt-line length: {header}");
            }
            length
        };
        if length > 4 {
            let mut payload = vec![0; length - 4];
            stdout
                .read_exact(&mut payload)
                .await
                .with_context(|| format!("read {} ref advertisement payload", command.word()))?;
            packet.extend_from_slice(&payload);
        }
        advertisement.extend_from_slice(&packet);
        if length == 0 {
            return Ok(advertisement);
        }
    }
}

/// Parse receive-pack commands up to the first flush. The first command may
/// carry NUL-separated capabilities. Bytes after the flush are pack data, not
/// pkt-lines, and are deliberately not examined.
fn parse_receive_pack_updates(mut input: &[u8]) -> Result<Vec<String>> {
    let mut updates = Vec::new();
    let mut first = true;
    loop {
        if input.len() < 4 {
            bail!("truncated receive-pack command header or missing flush");
        }
        let (header, _) = input.split_at(4);
        if header == b"0000" {
            return Ok(updates);
        }
        let header_text =
            std::str::from_utf8(header).context("receive-pack command header is not ASCII")?;
        let length = usize::from_str_radix(header_text, 16)
            .context("invalid receive-pack pkt-line header")?;
        if !(4..=65_520).contains(&length) {
            bail!("invalid receive-pack pkt-line length: {header_text}");
        }
        if input.len() < length {
            bail!("truncated receive-pack command pkt-line");
        }
        let (packet, rest) = input.split_at(length);
        let payload = &packet[4..];
        input = rest;

        let nul = payload.iter().position(|byte| *byte == 0);
        if nul.is_some() && !first {
            bail!("capabilities on a non-first receive-pack command");
        }
        if let Some(nul) = nul {
            if payload[nul + 1..].contains(&0) {
                bail!("multiple NUL separators in a receive-pack command");
            }
        }
        let command_end = nul.unwrap_or(payload.len());
        let command = std::str::from_utf8(&payload[..command_end])
            .context("receive-pack command is not UTF-8")?;
        let command = command.strip_suffix('\n').unwrap_or(command);
        let fields: Vec<_> = command.split(' ').collect();
        if fields.len() != 3 || fields.iter().any(|field| field.is_empty()) {
            bail!("malformed receive-pack command: {command:?}");
        }
        let (old, new, refname) = (fields[0], fields[1], fields[2]);
        let valid_oid = |oid: &str| {
            matches!(oid.len(), 40 | 64) && oid.bytes().all(|byte| byte.is_ascii_hexdigit())
        };
        if !valid_oid(old) || !valid_oid(new) {
            bail!("invalid object ID in receive-pack command: {command:?}");
        }
        if refname.bytes().any(|byte| byte.is_ascii_control()) {
            bail!("invalid ref name in receive-pack command: {command:?}");
        }
        updates.push(format!("{old} {new} {refname}"));
        first = false;
    }
}

async fn forward_output(
    reader: &mut (impl AsyncRead + Unpin),
    writer: Arc<ChannelWriteHalf<Msg>>,
    extended: Option<u32>,
) -> Result<()> {
    let mut buffer = vec![0; 16 * 1024];
    loop {
        let n = reader.read(&mut buffer).await?;
        if n == 0 {
            return Ok(());
        }
        let data = buffer[..n].to_vec();
        match extended {
            Some(code) => writer.extended_data_bytes(code, data).await?,
            None => writer.data_bytes(data).await?,
        }
    }
}

async fn control_accept(shared: Arc<Shared>, listener: TcpListener) -> Result<()> {
    loop {
        let (stream, _) = listener.accept().await?;
        let shared = shared.clone();
        tokio::spawn(async move {
            if let Err(e) = control_connection(shared, stream).await {
                eprintln!("control connection: {e:#}");
            }
        });
    }
}

async fn control_connection(shared: Arc<Shared>, stream: TcpStream) -> Result<()> {
    let (read, mut write) = stream.into_split();
    let mut lines = BufReader::new(read);
    loop {
        let mut request = String::new();
        if lines.read_line(&mut request).await? == 0 {
            return Ok(());
        }
        while request.ends_with(['\r', '\n']) {
            request.pop();
        }
        let shared = shared.clone();
        let reply = tokio::task::spawn_blocking(move || execute_control(&shared, &request))
            .await
            .context("join control request")??;
        for line in reply {
            write.write_all(line.as_bytes()).await?;
            write.write_all(b"\n").await?;
        }
        write.write_all(b".\n").await?;
        write.flush().await?;
    }
}

fn execute_control(shared: &Arc<Shared>, request: &str) -> Result<Vec<String>> {
    let result = execute_control_inner(shared, request);
    result.or_else(|e| {
        Ok(vec![format!(
            "ERR {}",
            format!("{e:#}").replace(['\r', '\n'], " ")
        )])
    })
}

fn execute_control_inner(shared: &Arc<Shared>, request: &str) -> Result<Vec<String>> {
    match request {
        "NEW" => return Ok(vec![shared.new_repo()?]),
        "HOSTKEY" => return Ok(vec![shared.current_host_key()?.1]),
        "ROTATE" => return Ok(vec![shared.rotate_host_key()?]),
        "COUNTERS" => {
            let c = shared.counters()?;
            return Ok(vec![
                format!("auth_none {}", c.auth_none),
                format!("auth_publickey {}", c.auth_publickey),
                format!(
                    "auth_key_fingerprints {}",
                    c.auth_publickey_fingerprints.join(";")
                ),
                format!("auth_ok {}", c.auth_ok),
                format!("auth_other {}", c.auth_other),
                format!("exec {}", c.exec.join(";")),
                format!("updates {}", c.updates.join(";")),
                format!("hook_runs {}", c.hook_runs),
                format!("decoy {}", c.decoy),
                format!("fixture_failures {}", c.fixture_failures.join(";")),
            ]);
        }
        "RESETC" => {
            shared.reset_counters()?;
            return Ok(vec!["ok".into()]);
        }
        "HTTPSC" => {
            let c = shared.https_counters()?;
            return Ok(vec![
                format!("connections {}", c.connections),
                format!("tls_errors {}", c.tls_errors),
                format!("handler_errors {}", c.handler_errors),
                format!("handler_errors_total {}", c.handler_errors_total),
                format!("requests {}", c.requests),
                format!("with_authorization {}", c.with_authorization),
            ]);
        }
        "HTTPSR" => {
            shared.reset_https()?;
            return Ok(vec!["ok".into()]);
        }
        _ => {}
    }
    if let Some(key) = request.strip_prefix("AUTH ") {
        let key = PublicKey::from_openssh(key).context("invalid AUTH public key")?;
        *Shared::lock(&shared.authorized) = Some(key);
        return Ok(vec!["ok".into()]);
    }
    if let Some(rest) = request.strip_prefix("HOOK ") {
        let (repo, mode) = rest
            .rsplit_once(' ')
            .context("usage: HOOK REPO refuse|none")?;
        match mode {
            "refuse" => shared.set_hook(repo, true)?,
            "none" => shared.set_hook(repo, false)?,
            _ => bail!("unknown HOOK mode: {mode}"),
        }
        return Ok(vec!["ok".into()]);
    }
    if let Some(repo) = request.strip_prefix("REFS ") {
        return shared.refs(repo);
    }
    if let Some(rest) = request.strip_prefix("MOVE ") {
        let (repo, refname, oid) = parse_move(rest)?;
        let git_dir = shared.repository(repo)?;
        let oid = (oid != "-").then_some(oid);
        shared.move_ref(&git_dir, refname, oid)?;
        return Ok(vec!["ok".into()]);
    }
    if let Some(rest) = request.strip_prefix("ARM ") {
        let (repo, refname, oid) = parse_move(rest)?;
        if oid == "-" {
            bail!("ARM requires an object ID");
        }
        shared.arm(repo, refname, oid)?;
        return Ok(vec!["ok".into()]);
    }
    bail!("unknown control request")
}

/// The append-only log of the HTTPS test server, run by `spikes/run.py` next
/// to this fixture. It records `connection` for every accepted TCP connection,
/// `tls-error` for a handshake failure, `handler-error` for a non-TLS handler
/// failure, and `request <method> <path> <authorization header or ->` for each
/// answered HTTP request. A `reset` line starts a new current-counter generation.
fn https_log(root: &Path) -> PathBuf {
    root.join("https-requests.log")
}

fn https_counters(root: &Path) -> Result<HttpsCounters> {
    let bytes = std::fs::read(https_log(root)).context("read the log of the HTTPS test server")?;
    // A concurrent appender may have written only part of its last line. Only
    // newline-terminated records are visible to this snapshot; a later read
    // will see the rest without counting any earlier complete line again.
    let complete = bytes
        .iter()
        .rposition(|byte| *byte == b'\n')
        .map_or(0, |position| position + 1);
    let text = std::str::from_utf8(&bytes[..complete])
        .context("the complete HTTPS log records are not UTF-8")?;
    parse_https_counters(text)
}

fn parse_https_counters(text: &str) -> Result<HttpsCounters> {
    let mut counters = HttpsCounters::default();
    for line in text.lines() {
        match line {
            "reset" => {
                counters.connections = 0;
                counters.tls_errors = 0;
                counters.handler_errors = 0;
                counters.requests = 0;
                counters.with_authorization = 0;
            }
            "connection" => counters.connections += 1,
            "tls-error" => counters.tls_errors += 1,
            "handler-error" => {
                counters.handler_errors += 1;
                counters.handler_errors_total = counters
                    .handler_errors_total
                    .checked_add(1)
                    .context("HTTPS handler-error total overflow")?;
            }
            _ if line.starts_with("request ") => {
                counters.requests += 1;
                if line.ends_with(" authorization") {
                    counters.with_authorization += 1;
                }
            }
            _ => {}
        }
    }
    Ok(counters)
}

fn parse_move(rest: &str) -> Result<(&str, &str, &str)> {
    let (before_oid, oid) = rest.rsplit_once(' ').context("missing object ID")?;
    let (repo, refname) = before_oid.rsplit_once(' ').context("missing ref name")?;
    if repo.is_empty() || refname.is_empty() || oid.is_empty() {
        bail!("invalid MOVE or ARM request");
    }
    Ok((repo, refname, oid))
}

async fn decoy_accept(shared: Arc<Shared>, listener: TcpListener) -> Result<()> {
    loop {
        let (stream, _) = listener.accept().await?;
        Shared::lock(&shared.counters).decoy += 1;
        drop(stream);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write as _;
    use std::sync::atomic::AtomicBool;

    /// Serializes the tests that change the process environment.
    static ENVIRONMENT_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// Sets environment variables and restores the previous environment when
    /// dropped, including on panic.
    struct EnvGuard(Vec<(std::ffi::OsString, Option<std::ffi::OsString>)>);

    impl EnvGuard {
        fn set(vars: &[(&str, Option<&str>)]) -> Self {
            let saved = vars
                .iter()
                .map(|(name, _)| (std::ffi::OsString::from(name), std::env::var_os(name)))
                .collect();
            for (name, value) in vars {
                match value {
                    Some(value) => std::env::set_var(name, value),
                    None => std::env::remove_var(name),
                }
            }
            Self(saved)
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            for (name, value) in &self.0 {
                match value {
                    Some(value) => std::env::set_var(name, value),
                    None => std::env::remove_var(name),
                }
            }
        }
    }

    /// Run a Git command through the fixture's hermetic environment.
    fn hermetic_git(shared: &Shared, args: &[&str]) -> std::process::Output {
        shared.git_command().args(args).output().unwrap()
    }

    /// An exclusively allocated test root, removed when dropped. The guard
    /// owns only the directory tempfile allocated; pre-existing data in the
    /// shared temporary directory is never touched. The path is canonical,
    /// the same representation `main` gives `--root`, because repository
    /// validation canonicalizes the paths it compares against the root.
    struct TestRoot {
        path: PathBuf,
        _guard: tempfile::TempDir,
    }

    impl TestRoot {
        fn new(name: &str) -> Self {
            let guard = tempfile::TempDir::new()
                .unwrap_or_else(|e| panic!("could not allocate the test root {name:?}: {e}"));
            let path = guard
                .path()
                .canonicalize()
                .unwrap_or_else(|e| panic!("could not resolve the test root {name:?}: {e}"));
            Self {
                path,
                _guard: guard,
            }
        }
    }

    fn test_shared(root: &TestRoot) -> Arc<Shared> {
        let keys = [
            PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519).unwrap(),
            PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519).unwrap(),
        ];
        Arc::new(Shared::new(root.path.clone(), keys).expect("create the test fixture"))
    }

    fn reply_value(reply: &[String], name: &str) -> String {
        let prefix = format!("{name} ");
        reply
            .iter()
            .find_map(|line| line.strip_prefix(&prefix))
            .unwrap_or_else(|| panic!("missing {name} in {reply:?}"))
            .to_string()
    }

    fn reply_number(reply: &[String], name: &str) -> u64 {
        reply_value(reply, name).parse().unwrap()
    }

    fn pkt_line(payload: &[u8]) -> Vec<u8> {
        let mut packet = format!("{:04x}", payload.len() + 4).into_bytes();
        packet.extend_from_slice(payload);
        packet
    }

    fn command(old: &str, new: &str, refname: &str, capabilities: Option<&str>) -> Vec<u8> {
        let mut payload = format!("{old} {new} {refname}").into_bytes();
        if let Some(capabilities) = capabilities {
            payload.push(0);
            payload.extend_from_slice(capabilities.as_bytes());
        }
        pkt_line(&payload)
    }

    fn append_https_log(log: &Path, bytes: &[u8]) {
        let mut file = std::fs::OpenOptions::new().append(true).open(log).unwrap();
        file.write_all(bytes).unwrap();
    }

    #[test]
    fn receive_pack_parser_stops_at_the_command_flush() {
        let old = "1".repeat(40);
        let new = "2".repeat(40);
        let mut input = command(&old, &new, "refs/heads/main", Some("report-status"));
        input.extend(command(&new, &old, "refs/heads/other", None));
        input.extend_from_slice(b"0000");
        input.extend_from_slice(b"pack bytes are not pkt-lines\xff\x00");

        let updates = parse_receive_pack_updates(&input).unwrap();
        assert_eq!(
            updates,
            vec![
                format!("{old} {new} refs/heads/main"),
                format!("{new} {old} refs/heads/other"),
            ]
        );
    }

    #[test]
    fn receive_pack_parser_rejects_malformed_commands() {
        let old = "1".repeat(40);
        let new = "2".repeat(40);
        let valid = command(&old, &new, "refs/heads/main", None);
        let mut missing_flush = valid.clone();
        missing_flush.extend_from_slice(b"0000");
        missing_flush.truncate(missing_flush.len() - 1);

        let mut bad_command = pkt_line(b"not a command");
        bad_command.extend_from_slice(b"0000");
        let mut bad_header = b"000g".to_vec();
        bad_header.extend_from_slice(b"0000");
        let mut capabilities_on_second = valid.clone();
        capabilities_on_second.extend(command(
            &old,
            &new,
            "refs/heads/other",
            Some("report-status"),
        ));
        capabilities_on_second.extend_from_slice(b"0000");

        for input in [
            Vec::new(),
            valid,
            missing_flush,
            bad_command,
            bad_header,
            capabilities_on_second,
        ] {
            assert!(
                parse_receive_pack_updates(&input).is_err(),
                "accepted malformed input: {input:?}"
            );
        }
    }

    #[test]
    fn https_counters_keep_connections_tls_handler_errors_and_requests_distinct() {
        let counters = parse_https_counters(
            "connection\ntls-error\nhandler-error\nconnection\nrequest GET /repository.git -\nrequest POST /repository.git authorization\n",
        )
        .unwrap();
        assert_eq!(
            counters,
            HttpsCounters {
                connections: 2,
                tls_errors: 1,
                handler_errors: 1,
                handler_errors_total: 1,
                requests: 2,
                with_authorization: 1,
            }
        );
    }

    #[test]
    fn git_launch_failures_survive_resetc_and_are_exposed_in_counters() {
        let root = TestRoot::new("launch-failure");
        let shared = test_shared(&root);
        let reply = execute_control_inner(&shared, "COUNTERS").unwrap();
        assert_eq!(reply_value(&reply, "fixture_failures"), "");

        let missing = root.path.join("program-that-does-not-exist");
        let result = spawn_git(&shared, missing.to_str().unwrap(), &root.path);
        assert!(result.is_err());
        let before = shared.counters().unwrap();
        assert_eq!(before.fixture_failures.len(), 1);
        assert!(before.fixture_failures[0].contains("Git launch"));

        Shared::lock(&shared.counters).auth_none = 9;
        execute_control_inner(&shared, "RESETC").unwrap();
        let after = shared.counters().unwrap();
        assert_eq!(after.auth_none, 0);
        assert_eq!(after.fixture_failures, before.fixture_failures);
        let reply = execute_control_inner(&shared, "COUNTERS").unwrap();
        assert_eq!(
            reply_value(&reply, "fixture_failures"),
            before.fixture_failures.join(";")
        );
    }

    #[test]
    fn wait_and_barrier_failure_text_is_sanitized_without_losing_failures() {
        let root = TestRoot::new("failure-sanitizing");
        let shared = test_shared(&root);
        shared.record_failure("Git child wait: first\nsecond;third\r");
        shared.record_failure("Git receive-pack barrier: bad\0news");
        shared.record_failure(";\n");

        assert_eq!(
            shared.counters().unwrap().fixture_failures,
            vec![
                "Git child wait: first second third",
                "Git receive-pack barrier: bad news",
                "unspecified fixture failure",
            ]
        );
    }

    #[test]
    fn https_handler_errors_accumulate_across_reads_and_resets() {
        let root = TestRoot::new("https-total");
        let shared = test_shared(&root);
        let log = https_log(&root.path);

        // The positive control is reset before any fault is injected.
        std::fs::write(
            &log,
            "connection\nrequest GET /https-control authorization\n",
        )
        .unwrap();
        execute_control_inner(&shared, "HTTPSR").unwrap();
        append_https_log(&log, b"handler-error\nhandler-error\n");

        // HTTPSC is a snapshot: repeating it must not add the current log again.
        for _ in 0..2 {
            let reply = execute_control_inner(&shared, "HTTPSC").unwrap();
            assert_eq!(reply_number(&reply, "handler_errors"), 2);
            assert_eq!(reply_number(&reply, "handler_errors_total"), 2);
        }

        // RESETC does not erase HTTPS health evidence either.
        execute_control_inner(&shared, "RESETC").unwrap();
        assert_eq!(shared.https_counters().unwrap().handler_errors_total, 2);
        execute_control_inner(&shared, "HTTPSR").unwrap();
        let reply = execute_control_inner(&shared, "HTTPSC").unwrap();
        assert_eq!(reply_number(&reply, "handler_errors"), 0);
        assert_eq!(reply_number(&reply, "handler_errors_total"), 2);

        // A later candidate adds to, rather than replaces, the earlier total.
        append_https_log(&log, b"handler-error\n");
        let counters = shared.https_counters().unwrap();
        assert_eq!(counters.handler_errors, 1);
        assert_eq!(counters.handler_errors_total, 3);
        execute_control_inner(&shared, "HTTPSR").unwrap();
        let reply = execute_control_inner(&shared, "HTTPSC").unwrap();
        assert_eq!(reply_number(&reply, "handler_errors"), 0);
        assert_eq!(reply_number(&reply, "handler_errors_total"), 3);
    }

    #[test]
    fn https_reset_starts_a_generation_but_never_erases_the_total() {
        let counters = parse_https_counters(concat!(
            "connection\n",
            "tls-error\n",
            "handler-error\n",
            "request GET /old -\n",
            "reset\n",
            "connection\n",
            "handler-error\n",
            "handler-error\n",
            "request POST /new authorization\n",
        ))
        .unwrap();
        assert_eq!(
            counters,
            HttpsCounters {
                connections: 1,
                tls_errors: 0,
                handler_errors: 2,
                handler_errors_total: 3,
                requests: 1,
                with_authorization: 1,
            }
        );
    }

    #[test]
    fn https_reads_ignore_then_recover_a_trailing_partial_line() {
        let root = TestRoot::new("https-partial");
        let shared = test_shared(&root);
        let log = https_log(&root.path);
        std::fs::write(&log, b"handler-error\nreset\nconnection\nhandler-er").unwrap();

        let counters = shared.https_counters().unwrap();
        assert_eq!(counters.connections, 1);
        assert_eq!(counters.handler_errors, 0);
        assert_eq!(counters.handler_errors_total, 1);

        append_https_log(&log, b"ror\n");
        let counters = shared.https_counters().unwrap();
        assert_eq!(counters.connections, 1);
        assert_eq!(counters.handler_errors, 1);
        assert_eq!(counters.handler_errors_total, 2);
        assert_eq!(shared.https_counters().unwrap(), counters);
    }

    #[test]
    fn repository_validation_failures_are_persistent_health_evidence() {
        let root = TestRoot::new("repository-validation");
        let shared = test_shared(&root);
        let missing = root.path.join("missing.git");
        let missing = missing.to_string_lossy();

        let error = shared.repository(&missing).unwrap_err();
        assert!(format!("{error:#}").contains("repository does not exist"));
        let before = shared.counters().unwrap();
        assert_eq!(before.fixture_failures.len(), 1);
        assert!(before.fixture_failures[0].contains("repository validation failed"));
        assert!(before.fixture_failures[0].contains("missing.git"));

        execute_control_inner(&shared, "RESETC").unwrap();
        assert_eq!(
            shared.counters().unwrap().fixture_failures,
            before.fixture_failures
        );
    }

    #[test]
    fn test_roots_preserve_preexisting_sentinels_and_clean_only_the_owned_root() {
        // Sentinels at the predictable paths the old helper deleted before
        // ownership must survive helper creation and cleanup: a test root
        // owns only the directory it exclusively allocated.
        let name = "sentinel";
        let pid = std::process::id();
        let mut sentinels = Vec::new();
        for unique in 0..64u64 {
            let path = std::env::temp_dir().join(format!("spike-fixture-{name}-{pid}-{unique}"));
            match std::fs::create_dir(&path) {
                Ok(()) => {
                    std::fs::write(path.join("sentinel"), b"do not remove\n").unwrap();
                    sentinels.push(path);
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => panic!("could not create the sentinel directory: {e}"),
            }
        }
        assert!(!sentinels.is_empty(), "no sentinel directory was created");

        let root = TestRoot::new(name);
        let owned_path = root.path.clone();
        for path in &sentinels {
            assert_eq!(
                std::fs::read(path.join("sentinel")).unwrap(),
                b"do not remove\n",
                "helper creation disturbed the pre-existing {}",
                path.display()
            );
        }
        assert!(!sentinels.contains(&owned_path));

        drop(root);
        assert!(!owned_path.exists(), "the owned test root was not cleaned");
        for path in &sentinels {
            assert_eq!(
                std::fs::read(path.join("sentinel")).unwrap(),
                b"do not remove\n"
            );
            std::fs::remove_dir_all(path).unwrap();
        }
    }

    #[cfg(unix)]
    #[test]
    fn fixture_git_commands_override_ambient_config_and_inherited_git_state() {
        let _lock = ENVIRONMENT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let root = TestRoot::new("hermetic-git-env");
        // An ambient HOME and GIT_CONFIG_* whose global config redirects every
        // hook to /dev/null, plus an inherited repository selector.
        let poisoned_home = root.path.join("poisoned-home");
        std::fs::create_dir(&poisoned_home).unwrap();
        let poisoned_config = poisoned_home.join(".gitconfig");
        std::fs::write(&poisoned_config, "[core]\n\thooksPath = /dev/null\n").unwrap();
        let poisoned_home = poisoned_home.to_str().unwrap().to_string();
        let poisoned_config = poisoned_config.to_str().unwrap().to_string();
        let _environment = EnvGuard::set(&[
            ("HOME", Some(poisoned_home.as_str())),
            ("GIT_CONFIG_GLOBAL", Some(poisoned_config.as_str())),
            ("GIT_CONFIG_SYSTEM", Some(poisoned_config.as_str())),
            ("GIT_DIR", Some("/inherited/repository")),
        ]);

        let shared = test_shared(&root);
        let command = shared.git_command();
        let env = |name: &str| {
            command
                .get_envs()
                .find(|(key, _)| *key == std::ffi::OsStr::new(name))
                .map(|(_, value)| value)
        };
        assert_eq!(env("HOME"), Some(Some(shared.git_home.as_os_str())));
        assert_eq!(
            env("XDG_CONFIG_HOME"),
            Some(Some(shared.git_xdg.as_os_str()))
        );
        assert_eq!(
            env("GIT_CONFIG_GLOBAL"),
            Some(Some(shared.git_config.as_os_str()))
        );
        assert_eq!(
            env("GIT_CONFIG_NOSYSTEM"),
            Some(Some(std::ffi::OsStr::new("1")))
        );
        assert_eq!(env("GIT_CONFIG_SYSTEM"), Some(None));
        assert_eq!(env("GIT_DIR"), Some(None));

        // Functionally: the poisoned ambient hooksPath is invisible to a
        // fixture Git command.
        let repo = shared.new_repo().unwrap();
        let git_dir = shared.repository(&repo).unwrap();
        let output = hermetic_git(
            &shared,
            &[
                "--git-dir",
                git_dir.to_str().unwrap(),
                "config",
                "--get",
                "core.hooksPath",
            ],
        );
        assert_eq!(
            output.status.code(),
            Some(1),
            "the ambient core.hooksPath was visible: {}",
            String::from_utf8_lossy(&output.stdout)
        );
        assert!(output.stdout.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn ambient_git_config_cannot_hide_the_required_hook() {
        let _lock = ENVIRONMENT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let root = TestRoot::new("ambient-git-config");
        // An ambient HOME, XDG directory and GIT_CONFIG_* whose global config
        // redirects every hook to /dev/null. No fixture Git subprocess may
        // read it.
        let poisoned_home = root.path.join("poisoned-home");
        std::fs::create_dir(&poisoned_home).unwrap();
        let poisoned_config = poisoned_home.join(".gitconfig");
        std::fs::write(&poisoned_config, "[core]\n\thooksPath = /dev/null\n").unwrap();
        let poisoned_home = poisoned_home.to_str().unwrap().to_string();
        let poisoned_config = poisoned_config.to_str().unwrap().to_string();
        let _environment = EnvGuard::set(&[
            ("HOME", Some(poisoned_home.as_str())),
            ("XDG_CONFIG_HOME", Some(poisoned_home.as_str())),
            ("GIT_CONFIG_GLOBAL", Some(poisoned_config.as_str())),
            ("GIT_CONFIG_SYSTEM", Some(poisoned_config.as_str())),
        ]);

        let shared = test_shared(&root);
        let repo = shared.new_repo().unwrap();
        shared.set_hook(&repo, true).unwrap();

        // A scratch work repository with one commit, built and pushed through
        // the fixture's hermetic Git command. The local push runs
        // receive-pack on the bare repository, which must invoke the installed
        // pre-receive hook and refuse the update. With the ambient
        // configuration leaking through, the hook would not run and the push
        // would succeed.
        let work = root.path.join("work");
        let work = work.to_str().unwrap().to_string();
        let init = hermetic_git(&shared, &["init", "-q", &work]);
        assert!(
            init.status.success(),
            "git init: {}",
            String::from_utf8_lossy(&init.stderr)
        );
        let commit = hermetic_git(
            &shared,
            &[
                "-C",
                &work,
                "-c",
                "user.name=spike",
                "-c",
                "user.email=spike@localhost",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "control",
            ],
        );
        assert!(
            commit.status.success(),
            "git commit: {}",
            String::from_utf8_lossy(&commit.stderr)
        );
        let push = hermetic_git(
            &shared,
            &["-C", &work, "push", &repo, "HEAD:refs/heads/main"],
        );

        assert!(
            !push.status.success(),
            "the refusing hook did not refuse the push: {}",
            String::from_utf8_lossy(&push.stderr)
        );
        assert_eq!(
            shared.hook_runs().unwrap(),
            1,
            "the required pre-receive hook was not invoked"
        );
        assert_eq!(shared.refs(&repo).unwrap(), Vec::<String>::new());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn spawned_git_children_get_the_owned_environment() {
        let _lock = ENVIRONMENT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let root = TestRoot::new("spawn-git-env");
        let dump = root.path.join("env-dump");
        let script = root.path.join("dump-env.sh");
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\nenv > {}\n",
                shell_quote(&dump.to_string_lossy())
            ),
        )
        .unwrap();
        let mut permissions = std::fs::metadata(&script).unwrap().permissions();
        {
            use std::os::unix::fs::PermissionsExt;
            permissions.set_mode(0o755);
        }
        std::fs::set_permissions(&script, permissions).unwrap();

        let _environment = EnvGuard::set(&[
            ("HOME", Some("/poisoned/home")),
            ("GIT_DIR", Some("/inherited/repository")),
        ]);

        let shared = test_shared(&root);
        let mut child = spawn_git(&shared, script.to_str().unwrap(), &root.path).unwrap();
        let status = child.wait().await.unwrap();
        assert!(status.success());
        let dumped = std::fs::read_to_string(&dump).unwrap();
        assert!(
            dumped.contains(&format!("HOME={}", shared.git_home.display())),
            "{dumped}"
        );
        assert!(
            dumped.contains(&format!(
                "GIT_CONFIG_GLOBAL={}",
                shared.git_config.display()
            )),
            "{dumped}"
        );
        assert!(dumped.contains("GIT_CONFIG_NOSYSTEM=1"), "{dumped}");
        assert!(!dumped.contains("GIT_DIR="), "{dumped}");
        assert!(!dumped.contains("/poisoned"), "{dumped}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn upload_pack_resolving_to_false_is_an_internal_failure() {
        let root = TestRoot::new("upload-pack-false");
        let shared = test_shared(&root);
        let bin = root.path.join("bin");
        std::fs::create_dir(&bin).unwrap();
        let program = bin.join("git-upload-pack");
        std::fs::write(&program, "#!/bin/sh\nexec false\n").unwrap();
        let mut permissions = std::fs::metadata(&program).unwrap().permissions();
        {
            use std::os::unix::fs::PermissionsExt;
            permissions.set_mode(0o755);
        }
        std::fs::set_permissions(&program, permissions).unwrap();
        let path = format!(
            "{}:{}",
            bin.display(),
            std::env::var("PATH").expect("test PATH")
        );

        let mut process = Command::new("git-upload-pack");
        process
            .env("PATH", path)
            .arg(&root.path)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);
        let mut child = process.spawn().unwrap();
        let mut stdout = child.stdout.take().unwrap();
        let error = read_git_advertisement(&shared, &mut stdout, GitCommand::Upload, &root.path)
            .await
            .unwrap_err();
        assert!(format!("{error:#}").contains("git-upload-pack"));
        let status = wait_for_git(&shared, &mut child, GitCommand::Upload, &root.path)
            .await
            .unwrap();
        assert!(!status.success());

        // The nonzero exit itself is not a second failure: the missing
        // advertisement is the single infrastructure error.
        let failures = shared.counters().unwrap().fixture_failures;
        assert_eq!(failures.len(), 1);
        assert!(failures[0].contains("git-upload-pack"));
        assert!(failures[0].contains("advertisement"));
    }

    #[tokio::test]
    async fn post_advertisement_receive_pack_refusal_is_not_infrastructure() {
        let root = TestRoot::new("post-advertisement-refusal");
        let shared = test_shared(&root);
        let mut process = Command::new("sh");
        process
            .arg("-c")
            .arg("printf 0000; exit 1")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);
        let mut child = process.spawn().unwrap();
        let mut stdout = child.stdout.take().unwrap();

        let advertisement =
            read_git_advertisement(&shared, &mut stdout, GitCommand::Receive, &root.path)
                .await
                .unwrap();
        assert_eq!(advertisement, b"0000");
        let status = wait_for_git(&shared, &mut child, GitCommand::Receive, &root.path)
            .await
            .unwrap();
        assert_eq!(status.code(), Some(1));
        assert!(shared.counters().unwrap().fixture_failures.is_empty());
    }

    #[test]
    fn https_concurrent_python_appends_and_resets_keep_exact_totals() {
        const APPENDERS: u64 = 4;
        const ERRORS_PER_APPENDER: u64 = 250;
        const RESETS: u64 = 80;
        let expected_total = APPENDERS * ERRORS_PER_APPENDER;
        let root = TestRoot::new("https-concurrent");
        let shared = test_shared(&root);
        let log = https_log(&root.path);
        std::fs::write(&log, []).unwrap();
        let script = r#"import sys
with open(sys.argv[1], "a", buffering=1) as out:
    for _ in range(int(sys.argv[2])):
        for line in ("connection", "tls-error", "request GET / -", "handler-error"):
            out.write(line + "\n")
"#;

        let mut children = Vec::new();
        for _ in 0..APPENDERS {
            children.push(
                StdCommand::new("python3")
                    .arg("-c")
                    .arg(script)
                    .arg(&log)
                    .arg(ERRORS_PER_APPENDER.to_string())
                    .spawn()
                    .expect("spawn concurrent Python HTTPS appender"),
            );
        }

        let done = Arc::new(AtomicBool::new(false));
        let reader_done = done.clone();
        let reader_shared = shared.clone();
        let reader = std::thread::spawn(move || {
            let mut previous_total = 0;
            let mut reads = 0;
            while !reader_done.load(Ordering::Acquire) {
                let counters = reader_shared.https_counters().unwrap();
                assert!(counters.handler_errors_total >= previous_total);
                assert!(counters.handler_errors_total <= expected_total);
                previous_total = counters.handler_errors_total;
                reads += 1;
                std::thread::yield_now();
            }
            reads
        });
        let reset_shared = shared.clone();
        let resetter = std::thread::spawn(move || {
            for _ in 0..RESETS {
                execute_control_inner(&reset_shared, "HTTPSR").unwrap();
                std::thread::yield_now();
            }
        });

        let statuses: Vec<_> = children.iter_mut().map(|child| child.wait()).collect();
        let reset_result = resetter.join();
        done.store(true, Ordering::Release);
        let reader_result = reader.join();
        for status in statuses {
            assert!(status.unwrap().success());
        }
        reset_result.unwrap();
        assert!(reader_result.unwrap() > 0);

        let snapshot = shared.https_counters().unwrap();
        assert_eq!(snapshot.handler_errors_total, expected_total);
        for _ in 0..8 {
            assert_eq!(shared.https_counters().unwrap(), snapshot);
        }
        let text = std::fs::read_to_string(&log).unwrap();
        assert_eq!(
            text.lines().filter(|line| *line == "handler-error").count() as u64,
            expected_total
        );
        assert_eq!(
            text.lines().filter(|line| *line == "reset").count() as u64,
            RESETS
        );

        // End on a known generation so every current counter, not just the
        // cumulative total, has an exact assertion after the concurrent stress.
        execute_control_inner(&shared, "HTTPSR").unwrap();
        append_https_log(
            &log,
            b"connection\nrequest POST /final authorization\nhandler-error\nhandler-error\n",
        );
        assert_eq!(
            shared.https_counters().unwrap(),
            HttpsCounters {
                connections: 1,
                tls_errors: 0,
                handler_errors: 2,
                handler_errors_total: expected_total + 2,
                requests: 1,
                with_authorization: 1,
            }
        );
    }
}
