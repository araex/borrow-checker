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
use spike_common::control::Counters;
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
    host_keys: Mutex<HostKeys>,
    authorized: Mutex<Option<PublicKey>>,
    counters: Mutex<Counters>,
    armed: Mutex<HashMap<PathBuf, Armed>>,
    hook_log: PathBuf,
    next_repo: AtomicU64,
}

impl Shared {
    fn new(root: PathBuf, keys: [PrivateKey; 2]) -> Self {
        let hook_log = root.join(".fixture-hook-runs");
        Self {
            root,
            host_keys: Mutex::new(HostKeys { keys, current: 0 }),
            authorized: Mutex::new(None),
            counters: Mutex::new(Counters::default()),
            armed: Mutex::new(HashMap::new()),
            hook_log,
            next_repo: AtomicU64::new(0),
        }
    }

    fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
        mutex.lock().unwrap_or_else(|e| e.into_inner())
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
        if text.is_empty() || text.contains('\0') {
            bail!("empty or invalid repository path");
        }
        let path = Path::new(text)
            .canonicalize()
            .with_context(|| format!("repository does not exist: {text}"))?;
        if path == self.root || !path.starts_with(&self.root) {
            bail!("repository is outside --root: {text}");
        }
        let output = StdCommand::new("git")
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
        let output = StdCommand::new("git")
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
        let output = StdCommand::new("git")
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

    fn check_refname(refname: &str) -> Result<()> {
        if !refname.starts_with("refs/") {
            bail!("ref must start with refs/: {refname}");
        }
        let output = StdCommand::new("git")
            .args(["check-ref-format", refname])
            .output()
            .context("validate ref name")?;
        if !output.status.success() {
            bail!("invalid ref name: {refname}");
        }
        Ok(())
    }

    fn check_oid(git_dir: &Path, oid: &str) -> Result<()> {
        if !matches!(oid.len(), 40 | 64) || !oid.bytes().all(|b| b.is_ascii_hexdigit()) {
            bail!("invalid object ID: {oid}");
        }
        let output = StdCommand::new("git")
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

    fn move_ref(git_dir: &Path, refname: &str, oid: Option<&str>) -> Result<()> {
        Self::check_refname(refname)?;
        let mut command = StdCommand::new("git");
        command.arg("--git-dir").arg(git_dir).arg("update-ref");
        match oid {
            Some(oid) => {
                Self::check_oid(git_dir, oid)?;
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
        Self::check_refname(refname)?;
        Self::check_oid(&git_dir, oid)?;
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
            Self::move_ref(git_dir, &armed.refname, Some(&armed.oid))?;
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

    fn reset_counters(&self) -> Result<()> {
        *Self::lock(&self.counters) = Counters::default();
        std::fs::write(&self.hook_log, [])?;
        Ok(())
    }

    fn counters(&self) -> Result<Counters> {
        let mut counters = Self::lock(&self.counters).clone();
        counters.hook_runs = self.hook_runs()?;
        Ok(counters)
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
    let shared = Arc::new(Shared::new(root, keys));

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
        Shared::lock(&self.shared.counters).auth_publickey += 1;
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

        let mut process = Command::new(command.word());
        process
            .arg(&git_dir)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);
        let child = match process.spawn() {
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

async fn run_git(
    shared: Arc<Shared>,
    channel: Channel<Msg>,
    mut child: Child,
    command: GitCommand,
    git_dir: PathBuf,
) -> Result<()> {
    let (mut input, writer) = channel.split();
    let writer = Arc::new(writer);
    let mut stdin = child.stdin.take().context("Git stdin was not piped")?;
    let mut stdout = child.stdout.take().context("Git stdout was not piped")?;
    let mut stderr = child.stderr.take().context("Git stderr was not piped")?;

    let error_writer = writer.clone();
    let stderr_task =
        tokio::spawn(async move { forward_output(&mut stderr, error_writer, Some(1)).await });

    if command == GitCommand::Receive {
        let barrier = async {
            forward_advertisement(&mut stdout, writer.clone()).await?;
            let shared = shared.clone();
            let dir = git_dir.clone();
            tokio::task::spawn_blocking(move || shared.apply_armed(&dir))
                .await
                .context("join armed move")??;
            Ok::<(), anyhow::Error>(())
        }
        .await;
        if let Err(e) = barrier {
            drop(stdin);
            let _ = child.start_kill();
            let _ = child.wait().await;
            let _ = writer
                .extended_data_bytes(1, format!("fixture: receive-pack barrier: {e:#}\n"))
                .await;
            let _ = writer.exit_status(1).await;
            let _ = writer.eof().await;
            let _ = writer.close().await;
            let _ = stderr_task.await;
            return Err(e);
        }
    }

    let output_writer = writer.clone();
    let stdout_task =
        tokio::spawn(async move { forward_output(&mut stdout, output_writer, None).await });
    let input_task = tokio::spawn(async move {
        while let Some(message) = input.wait().await {
            match message {
                ChannelMsg::Data { data } => {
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

    let status_result = child.wait().await;
    if status_result.is_err() {
        let _ = child.start_kill();
        let _ = child.wait().await;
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

async fn forward_advertisement(
    stdout: &mut (impl AsyncRead + Unpin),
    writer: Arc<ChannelWriteHalf<Msg>>,
) -> Result<()> {
    loop {
        let mut packet = vec![0; 4];
        stdout
            .read_exact(&mut packet)
            .await
            .context("read receive-pack ref advertisement")?;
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
            stdout.read_exact(&mut payload).await?;
            packet.extend_from_slice(&payload);
        }
        writer.data_bytes(packet).await?;
        if length == 0 {
            return Ok(());
        }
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
                format!("auth_ok {}", c.auth_ok),
                format!("auth_other {}", c.auth_other),
                format!("exec {}", c.exec.join(";")),
                format!("hook_runs {}", c.hook_runs),
                format!("decoy {}", c.decoy),
            ]);
        }
        "RESETC" => {
            shared.reset_counters()?;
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
        Shared::move_ref(&git_dir, refname, oid)?;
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
