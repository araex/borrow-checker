//! The probes of the spike. See `spikes/README.md`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::control::Counters;
use crate::{
    err, free_bytes, Backend, Endpoint, HostKeySeen, Oid, PushOutcome, RefUpdate, Result,
    SpikeError, Ssh, SyncMechanism, SyncStep, UserKey, LOCAL_REF, REMOTE_BRANCH,
};

pub enum Verdict {
    Pass,
    Fail,
    NotShown,
}

pub struct Probe {
    pub number: u8,
    pub title: &'static str,
    pub verdict: Verdict,
    pub evidence: String,
}

impl Probe {
    fn pass(number: u8, title: &'static str, evidence: impl Into<String>) -> Probe {
        Probe {
            number,
            title,
            verdict: Verdict::Pass,
            evidence: evidence.into(),
        }
    }

    fn fail(number: u8, title: &'static str, evidence: impl Into<String>) -> Probe {
        Probe {
            number,
            title,
            verdict: Verdict::Fail,
            evidence: evidence.into(),
        }
    }

    fn not_shown(number: u8, title: &'static str, evidence: impl Into<String>) -> Probe {
        Probe {
            number,
            title,
            verdict: Verdict::NotShown,
            evidence: evidence.into(),
        }
    }
}

/// What a probe may use.
pub struct Ctx<'a> {
    pub fixture: &'a mut crate::control::Fixture,
    /// Host, port and user of the SSH endpoint. The repository path is set per repository.
    pub endpoint: Endpoint,
    pub decoy_port: u16,
    pub user_key: &'a UserKey,
    /// A directory on this platform that the probe may write.
    pub dir: &'a Path,
}

impl<'a> Ctx<'a> {
    /// A new empty bare repository on the host of the fixture.
    pub fn remote(&mut self) -> Result<(String, Endpoint)> {
        let path = self.fixture.new_repo()?;
        let endpoint = Endpoint {
            repo_path: path.clone(),
            ..self.endpoint.clone()
        };
        Ok((path, endpoint))
    }

    /// A new bare repository on this platform.
    pub fn local(&self, backend: &dyn Backend, tag: &str) -> Result<PathBuf> {
        let path = self.dir.join(format!("local-{tag}-{}", unique()));
        std::fs::create_dir_all(&path)?;
        backend.init_bare(&path)?;
        Ok(path)
    }

    fn ssh<'b>(
        &'b self,
        endpoint: &'b Endpoint,
        pinned: Option<&'b str>,
        on_first_contact: Option<Box<dyn Fn(&HostKeySeen) -> bool + Send + 'b>>,
        on_host_key_seen: Option<&'b dyn Fn(&HostKeySeen)>,
    ) -> Ssh<'b> {
        Ssh {
            endpoint,
            user_private_key: &self.user_key.private,
            user_public_key: &self.user_key.public,
            pinned_host_key: pinned,
            on_first_contact,
            on_host_key_seen,
        }
    }

    fn push(
        &self,
        backend: &dyn Backend,
        local: &Path,
        endpoint: &Endpoint,
        pinned: Option<&str>,
        oid: &Oid,
        expected: Option<&Oid>,
    ) -> Result<PushOutcome> {
        backend.push(
            local,
            &self.ssh(endpoint, pinned, None, None),
            oid,
            REMOTE_BRANCH,
            expected,
        )
    }

    fn fetch(
        &self,
        backend: &dyn Backend,
        local: &Path,
        endpoint: &Endpoint,
        pinned: Option<&str>,
        baseline: Option<&Oid>,
    ) -> Result<crate::FetchCounts> {
        backend.fetch_counts(
            local,
            &self.ssh(endpoint, pinned, None, None),
            REMOTE_BRANCH,
            baseline,
        )
    }

    fn remote_tip(&mut self, repo: &str) -> Result<Option<Oid>> {
        self.fixture.main_tip(repo)
    }
}

fn unique() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    nanos.wrapping_add(N.fetch_add(1, Ordering::Relaxed))
}

const G: &str = "11111111-1111-4111-8111-111111111111";
const E1: &str = "22222222-2222-4222-8222-222222222222";
const E2: &str = "33333333-3333-4333-8333-333333333333";

/// One event file, as the protocol stores it.
fn event(kind: &str, id: &str) -> (String, Vec<u8>) {
    (
        format!("events/{kind}/{id}.json"),
        format!("{{\n  \"id\": \"{id}\"\n}}\n").into_bytes(),
    )
}

fn events<const N: usize>(items: [(&str, &str); N]) -> BTreeMap<String, Vec<u8>> {
    items
        .into_iter()
        .map(|(kind, id)| event(kind, id))
        .collect()
}

fn one(kind: &str, id: &str) -> BTreeMap<String, Vec<u8>> {
    events([(kind, id)])
}

fn group() -> BTreeMap<String, Vec<u8>> {
    one("group.created", G)
}

fn readme() -> (String, Vec<u8>) {
    ("README".to_string(), b"read me\n".to_vec())
}

fn branch() -> String {
    format!("refs/heads/{REMOTE_BRANCH}")
}

fn short(oid: &str) -> String {
    oid.chars().take(8).collect()
}

/// A chain of commits in `local`: one event each, each on top of the previous one.
fn chain(backend: &dyn Backend, local: &Path, items: [(&str, &str); 3]) -> Result<[Oid; 3]> {
    let mut parent: Option<Oid> = None;
    let mut out = Vec::new();
    for (kind, id) in items {
        let parents: Vec<&Oid> = parent.iter().collect();
        let oid = backend.commit(
            local,
            &parents,
            &[],
            &one(kind, id),
            &format!("{kind} {id}"),
        )?;
        parent = Some(oid.clone());
        out.push(oid);
    }
    Ok([out[0].clone(), out[1].clone(), out[2].clone()])
}

const ABC: [(&str, &str); 3] = [
    ("group.created", G),
    ("entity.added", E1),
    ("entity.added", E2),
];

fn finish(number: u8, title: &'static str, outcome: Result<String>) -> Probe {
    match outcome {
        Ok(evidence) => Probe::pass(number, title, evidence),
        Err(SpikeError(e)) if e.starts_with("NOT SHOWN: ") => Probe::not_shown(number, title, e),
        Err(SpikeError(e)) => Probe::fail(number, title, e),
    }
}

fn with_note(mut probe: Probe, note: &str, text: &str) -> Probe {
    probe.evidence = format!("{} {note}: {text}", probe.evidence);
    probe
}

fn quiet_failure(c: &Counters) -> Option<String> {
    if c.quiet() {
        None
    } else {
        Some(format!(
            "the fixture saw auth_none={}, auth_publickey={}, auth_ok={}, auth_other={}, exec={:?}",
            c.auth_none, c.auth_publickey, c.auth_ok, c.auth_other, c.exec
        ))
    }
}

/// Probe 1. Host key checked before any authentication, on every connection.
pub fn host_key(backend: &dyn Backend, cx: &mut Ctx) -> Probe {
    const N: u8 = 1;
    const T: &str = "host key checked before authentication, on every connection";
    let mut run = || -> Result<String> {
        let (repo, endpoint) = cx.remote()?;
        let pinned = cx.fixture.host_key()?;
        cx.fixture.authorize(&cx.user_key.public)?;
        let local = cx.local(backend, "p1")?;
        let [a, b2, _c] = chain(backend, &local, ABC)?;
        let mut problems = Vec::new();

        // Control: the pinned key is the one the server presents.
        cx.fixture.reset_counters()?;
        let pushed = cx.push(backend, &local, &endpoint, Some(&pinned), &a, None)?;
        let fetched = cx.fetch(backend, &local, &endpoint, Some(&pinned), Some(&a))?;
        let control = cx.fixture.counters()?;
        if pushed != PushOutcome::Confirmed
            || fetched.tip.as_ref() != Some(&a)
            || control.auth_ok < 2
        {
            return err(format!(
                "the control failed: push {pushed:?}, fetch tip {:?}, verified authentications {}",
                fetched.tip, control.auth_ok
            ));
        }

        // The server now presents another key. The client has the old one pinned.
        let other = cx.fixture.rotate_host_key()?;
        let expected_fingerprint = crate::fingerprint(&other);
        let saw_other = |seen: &[HostKeySeen]| {
            seen.iter().any(|s| {
                s.fingerprint == expected_fingerprint
                    && s.host == endpoint.host
                    && s.port == endpoint.port
            })
        };

        // A fetch with the old key pinned.
        let seen_fetch: std::sync::Mutex<Vec<HostKeySeen>> = std::sync::Mutex::new(Vec::new());
        cx.fixture.reset_counters()?;
        let fetch_result = backend
            .fetch_counts(
                &local,
                &cx.ssh(
                    &endpoint,
                    Some(&pinned),
                    None,
                    Some(&|s: &HostKeySeen| {
                        seen_fetch.lock().unwrap().push(s.clone());
                    }),
                ),
                REMOTE_BRANCH,
                Some(&a),
            )
            .err()
            .map(|e| e.to_string())
            .unwrap_or_else(|| "the fetch succeeded".to_string());
        let after_fetch = cx.fixture.counters()?;
        if !fetch_result.contains("HostKeyChanged") {
            problems.push(format!("fetch with a changed key: {fetch_result}"));
        }
        if let Some(p) = quiet_failure(&after_fetch) {
            problems.push(format!("after the refused fetch, {p}"));
        }
        let seen_fetch = seen_fetch.lock().unwrap().clone();
        if !saw_other(&seen_fetch) {
            problems.push(format!(
                "during the refused fetch the client saw {seen_fetch:?}"
            ));
        }

        // A push with the old key pinned.
        let seen_push: std::sync::Mutex<Vec<HostKeySeen>> = std::sync::Mutex::new(Vec::new());
        cx.fixture.reset_counters()?;
        let push_result = backend
            .push(
                &local,
                &cx.ssh(
                    &endpoint,
                    Some(&pinned),
                    None,
                    Some(&|s: &HostKeySeen| {
                        seen_push.lock().unwrap().push(s.clone());
                    }),
                ),
                &b2,
                REMOTE_BRANCH,
                Some(&a),
            )
            .map(|o| format!("{o:?}"))
            .unwrap_or_else(|e| e.to_string());
        let after_push = cx.fixture.counters()?;
        if push_result != "HostKeyChanged" {
            problems.push(format!("push with a changed key: {push_result}"));
        }
        if let Some(p) = quiet_failure(&after_push) {
            problems.push(format!("after the refused push, {p}"));
        }
        let seen_push = seen_push.lock().unwrap().clone();
        if !saw_other(&seen_push) {
            problems.push(format!(
                "during the refused push the client saw {seen_push:?}"
            ));
        }
        if cx.remote_tip(&repo)? != Some(a.clone()) {
            problems.push("the remote changed during the refused push".to_string());
        }

        // First contact, declined. The callback must have been called.
        cx.fixture.reset_counters()?;
        let seen_declined: std::sync::Mutex<Vec<HostKeySeen>> = std::sync::Mutex::new(Vec::new());
        let declined = backend
            .fetch_counts(
                &local,
                &cx.ssh(
                    &endpoint,
                    None,
                    Some(Box::new({
                        let seen = &seen_declined;
                        move |s: &HostKeySeen| {
                            seen.lock().unwrap().push(s.clone());
                            false
                        }
                    })),
                    None,
                ),
                REMOTE_BRANCH,
                Some(&a),
            )
            .err()
            .map(|e| e.to_string());
        let after_declined = cx.fixture.counters()?;
        let declined_gave_cancelled = matches!(&declined, Some(e) if e.contains("Cancelled"));
        if !declined_gave_cancelled {
            problems.push(format!("a declined key at first contact gave {declined:?}"));
        }
        if let Some(p) = quiet_failure(&after_declined) {
            problems.push(format!("after the declined key, {p}"));
        }
        let seen_declined = seen_declined.lock().unwrap().clone();
        if seen_declined.is_empty() {
            problems
                .push("a declined key at first contact: the callback was not called".to_string());
        } else if !saw_other(&seen_declined) {
            problems.push(format!(
                "the callback at first contact saw {seen_declined:?}"
            ));
        }

        // First contact, accepted.
        let seen_accepted: std::sync::Mutex<Vec<HostKeySeen>> = std::sync::Mutex::new(Vec::new());
        let accepted = backend.fetch_counts(
            &local,
            &cx.ssh(
                &endpoint,
                None,
                Some(Box::new({
                    let seen = &seen_accepted;
                    move |s: &HostKeySeen| {
                        seen.lock().unwrap().push(s.clone());
                        true
                    }
                })),
                None,
            ),
            REMOTE_BRANCH,
            Some(&a),
        );
        let seen_accepted_empty = seen_accepted.lock().unwrap().is_empty();
        if accepted.is_err() || seen_accepted_empty {
            problems.push("an accepted key at first contact did not lead to a fetch".to_string());
        }

        if problems.is_empty() {
            Ok(format!(
                "the control authenticated; a refused fetch and a refused push left the counters at zero; a declined key gave Cancelled; the callback saw fingerprint {expected_fingerprint}"
            ))
        } else {
            Err(SpikeError(problems.join("; ")))
        }
    };
    finish(N, T, run())
}

/// Probe 2. Key supplied in memory.
pub fn key_in_memory(backend: &dyn Backend, cx: &mut Ctx) -> Probe {
    const N: u8 = 2;
    const T: &str = "key supplied in memory";
    let mut run = || -> Result<String> {
        let (repo, endpoint) = cx.remote()?;
        let pinned = cx.fixture.host_key()?;
        cx.fixture.authorize(&cx.user_key.public)?;
        let local = cx.local(backend, "p2")?;
        let [a, b2, _c] = chain(backend, &local, ABC)?;
        cx.fixture.reset_counters()?;
        let pushed = cx.push(backend, &local, &endpoint, Some(&pinned), &a, None)?;
        let auth_ok = cx.fixture.counters()?.auth_ok;
        if pushed != PushOutcome::Confirmed || auth_ok == 0 {
            return err(format!(
                "push with the fresh key: {pushed:?}; verified authentications: {auth_ok}"
            ));
        }
        let wrong = crate::fresh_user_key()?;
        let outcome = backend.push(
            &local,
            &Ssh {
                endpoint: &endpoint,
                user_private_key: &wrong.private,
                user_public_key: &wrong.public,
                pinned_host_key: Some(&pinned),
                on_first_contact: None,
                on_host_key_seen: None,
            },
            &b2,
            REMOTE_BRANCH,
            Some(&a),
        );
        let remote = cx.remote_tip(&repo)?;
        if matches!(outcome, Ok(PushOutcome::Auth)) && remote == Some(a.clone()) {
            Ok("the fresh key authenticated and pushed; a wrong key was refused".to_string())
        } else {
            err(format!(
                "a wrong key gave {outcome:?}; the remote holds {remote:?}"
            ))
        }
    };
    with_note(finish(N, T, run()), "Key path", backend.key_path())
}

/// Where a Git configuration lives in one run.
#[derive(Clone, Copy)]
enum ConfigSource {
    /// The file `.gitconfig` in the home directory of the process.
    Home,
    /// The file named by the environment variable `GIT_CONFIG_SYSTEM`.
    SystemVariable,
    /// The file `config` of the repository.
    Repository,
}

impl ConfigSource {
    fn name(self) -> &'static str {
        match self {
            ConfigSource::Home => "the config in the home directory",
            ConfigSource::SystemVariable => "the system config, named by GIT_CONFIG_SYSTEM",
            ConfigSource::Repository => "the config of the repository",
        }
    }
}

/// Sets environment variables and restores them when dropped.
struct EnvGuard(Vec<(&'static str, Option<std::ffi::OsString>)>);

impl EnvGuard {
    fn set(vars: &[(&'static str, Option<&str>)]) -> EnvGuard {
        let saved = vars
            .iter()
            .map(|(k, _)| (*k, std::env::var_os(k)))
            .collect();
        for (k, v) in vars {
            match v {
                Some(v) => std::env::set_var(k, v),
                None => std::env::remove_var(k),
            }
        }
        EnvGuard(saved)
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        for (k, v) in &self.0 {
            match v {
                Some(v) => std::env::set_var(k, v),
                None => std::env::remove_var(k),
            }
        }
    }
}

/// Outcome of the control with the `git` command.
#[derive(Debug, PartialEq, Eq)]
enum Control {
    /// No `git` command on this platform. The control runs elsewhere.
    NoGit,
    /// The rewrite sent the `git` command to the decoy.
    Reached,
    /// The rewrite did not send the `git` command to the decoy.
    NotReached,
}

/// Run the `git` command with a rewrite in place. A fetch rewrite is tried
/// with a fetch, a push rewrite with a push.
#[allow(clippy::too_many_arguments)]
fn git_control(
    bound: &str,
    decoy_url: &str,
    kind: &str,
    source: ConfigSource,
    home: &Path,
    poison: &Path,
    empty: &Path,
    work: &Path,
    cx: &mut Ctx,
) -> Result<Control> {
    let git = match std::process::Command::new("git").arg("--version").output() {
        Ok(_) => "git",
        Err(_) => return Ok(Control::NoGit),
    };
    fn step(name: &str, e: impl std::fmt::Display) -> SpikeError {
        SpikeError(format!("control, {name}: {e}"))
    }
    let before = cx
        .fixture
        .counters()
        .map_err(|e| step("counters before", e))?
        .decoy;
    let mut command = std::process::Command::new(git);
    let system = match source {
        ConfigSource::SystemVariable => poison,
        _ => empty,
    };
    command
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", empty)
        .env("GIT_CONFIG_SYSTEM", system)
        .env("GIT_TERMINAL_PROMPT", "0");
    if matches!(source, ConfigSource::Home) {
        // GIT_CONFIG_GLOBAL would replace the file in the home directory.
        command.env_remove("GIT_CONFIG_GLOBAL");
    } else {
        command.env("GIT_CONFIG_GLOBAL", empty);
    }
    if matches!(source, ConfigSource::Repository) {
        // The rewrite goes into the config of a repository with one commit.
        let dir = work.join("control-repo");
        std::fs::create_dir_all(&dir).map_err(|e| step("create the control repository", e))?;
        std::process::Command::new(git)
            .args(["init", "-q"])
            .current_dir(&dir)
            .status()
            .map_err(|e| step("git init", e))?;
        std::process::Command::new(git)
            .args([
                "-c",
                "user.name=spike",
                "-c",
                "user.email=spike@localhost",
                "commit",
                "--allow-empty",
                "-qm",
                "control",
            ])
            .current_dir(&dir)
            .status()
            .map_err(|e| step("git commit", e))?;
        let path = dir.join(".git/config");
        let mut config =
            std::fs::read_to_string(&path).map_err(|e| step("read the control config", e))?;
        config.push_str(&format!("[url {decoy_url:?}]\n\t{kind} = {bound}\n"));
        std::fs::write(&path, config).map_err(|e| step("write the control config", e))?;
        command.current_dir(&dir);
    }
    if kind == "insteadOf" {
        command.args(["ls-remote", bound]);
    } else {
        command.args(["push", "--dry-run", bound, "HEAD:refs/heads/spike-control"]);
    }
    command.output().map_err(|e| step("run git", e))?;
    let after = cx
        .fixture
        .counters()
        .map_err(|e| step("counters after", e))?
        .decoy;
    Ok(if after > before {
        Control::Reached
    } else {
        Control::NotReached
    })
}

/// Probe 3. One URL for fetch and push.
pub fn one_url(backend: &dyn Backend, cx: &mut Ctx) -> Probe {
    const N: u8 = 3;
    const T: &str = "one URL for fetch and push";
    let mut run = || -> Result<String> {
        let pinned = cx.fixture.host_key()?;
        cx.fixture.authorize(&cx.user_key.public)?;
        let local = cx.local(backend, "p3")?;
        let [a, _b2, _c] = chain(backend, &local, ABC)?;
        let work = cx.dir.join(format!("p3-work-{}", unique()));
        std::fs::create_dir_all(&work)?;
        // A home directory and an XDG directory without any Git config.
        let empty_home = work.join("empty-home");
        std::fs::create_dir_all(&empty_home)?;
        let empty_config = work.join("empty-gitconfig");
        std::fs::write(&empty_config, b"")?;
        // The library found the home directory when the process started. The
        // runner set HOME before that. Only the file in it changes here.
        // The runner sets HOME to a directory it made for the spike and puts a
        // marker file into it. Without the marker, this probe touches nothing:
        // the home directory could be the real one of the user.
        let process_home = std::path::PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
        let global_config = process_home.join(".gitconfig");
        if !process_home.join(".spike-home").is_file() {
            return Err(SpikeError(
                "NOT SHOWN: the runner did not set a home directory for this process".into(),
            ));
        }
        if global_config.exists() {
            return Err(SpikeError(
                "NOT SHOWN: the home directory of the spike already holds a .gitconfig".into(),
            ));
        }
        let mut problems = Vec::new();
        let mut honored = Vec::new();
        let mut controls = [0usize; 3]; // reached, not reached, not run
        for source in [
            ConfigSource::Home,
            ConfigSource::SystemVariable,
            ConfigSource::Repository,
        ] {
            for kind in ["insteadOf", "pushInsteadOf"] {
                // A fresh remote for every rewrite: each iteration creates the branch.
                let (_repo, endpoint) = cx.remote()?;
                let bound = endpoint.url();
                let decoy = format!(
                    "ssh://{}@{}:{}/",
                    endpoint.user, endpoint.host, cx.decoy_port
                );
                let text = format!("[url {decoy:?}]\n\t{kind} = {bound}\n");
                let (home, poison) = match source {
                    ConfigSource::Home => {
                        // Create the file exclusively. An existing file is never replaced.
                        let poison = global_config.clone();
                        let mut file = std::fs::OpenOptions::new()
                            .write(true)
                            .create_new(true)
                            .open(&poison)?;
                        std::io::Write::write_all(&mut file, text.as_bytes())?;
                        (process_home.clone(), poison)
                    }
                    _ => {
                        let poison = work.join(format!(
                            "poison-{}-{}-{}",
                            kind,
                            source.name().replace(' ', "-"),
                            unique()
                        ));
                        std::fs::write(&poison, &text)?;
                        (empty_home.clone(), poison)
                    }
                };
                let guard = EnvGuard::set(&[
                    ("XDG_CONFIG_HOME", Some(empty_home.to_str().unwrap_or(""))),
                    (
                        "GIT_CONFIG_GLOBAL",
                        match source {
                            ConfigSource::Home => None,
                            _ => Some(empty_config.to_str().unwrap_or("")),
                        },
                    ),
                    (
                        "GIT_CONFIG_SYSTEM",
                        Some(match source {
                            ConfigSource::SystemVariable => poison.to_str().unwrap_or(""),
                            _ => empty_config.to_str().unwrap_or(""),
                        }),
                    ),
                    ("GIT_CONFIG_NOSYSTEM", None),
                    ("GIT_TERMINAL_PROMPT", Some("0")),
                    ("SSH_AUTH_SOCK", None),
                ]);
                let label = format!("{kind} in {}", source.name());
                if matches!(source, ConfigSource::Repository) {
                    // The key is given to the backend without quotes. The backend
                    // and its library write the section. The probe reads the result.
                    backend.set_config(&local, &format!("url.{decoy}.{kind}"), Some(&bound))?;
                    let written = std::fs::read_to_string(local.join("config")).unwrap_or_default();
                    let holds_rewrite = written.lines().any(|line| {
                        line.trim_start().starts_with(&format!("{kind} = "))
                            && line.trim_end().ends_with(&bound)
                    }) && written.contains(&decoy);
                    if !holds_rewrite {
                        problems.push(format!(
                            "the repository config written for the candidate does not hold the rewrite for {label}: {written:?}"
                        ));
                    }
                }
                cx.fixture.reset_counters()?;
                let fetched = cx
                    .fetch(backend, &local, &endpoint, Some(&pinned), None)
                    .map(|_| ())
                    .map_err(|e| e.to_string());
                let pushed = cx
                    .push(backend, &local, &endpoint, Some(&pinned), &a, None)
                    .map(|o| format!("{o:?}"))
                    .map_err(|e| e.to_string());
                let counters = cx.fixture.counters()?;
                match git_control(
                    &bound,
                    &decoy,
                    kind,
                    source,
                    &home,
                    &poison,
                    &empty_config,
                    &work,
                    cx,
                )? {
                    Control::Reached => controls[0] += 1,
                    Control::NoGit => controls[2] += 1,
                    Control::NotReached => {
                        controls[1] += 1;
                        problems.push(format!(
                            "the git control did not reach the decoy for {label}"
                        ));
                    }
                }
                if counters.decoy != 0 {
                    honored.push(label.clone());
                    problems.push(format!(
                        "the decoy was reached {} time(s) for {label}",
                        counters.decoy
                    ));
                }
                if !matches!(fetched, Ok(())) {
                    problems.push(format!(
                        "the fetch failed for {label}: {}",
                        fetched.unwrap_err()
                    ));
                }
                if pushed != Ok("Confirmed".to_string()) {
                    problems.push(format!("the push gave {pushed:?} for {label}"));
                }
                let saw_upload = counters
                    .exec
                    .iter()
                    .any(|c| c.starts_with("git-upload-pack"));
                let saw_receive = counters
                    .exec
                    .iter()
                    .any(|c| c.starts_with("git-receive-pack"));
                if !saw_upload || !saw_receive {
                    problems.push(format!(
                        "the bound endpoint saw {:?} for {label}",
                        counters.exec
                    ));
                }
                drop(guard);
                if matches!(source, ConfigSource::Home) {
                    // The file this iteration created.
                    std::fs::remove_file(&poison).ok();
                }
                if matches!(source, ConfigSource::Repository) {
                    backend.set_config(&local, &format!("url.{decoy}.{kind}"), None)?;
                }
            }
        }
        let summary = format!(
            "six rewrites; the candidate reached only the bound endpoint; the git control reached the decoy {} of 6 times, did not reach it {} of 6 times, and did not run {} of 6 times",
            controls[0], controls[1], controls[2]
        );
        if !problems.is_empty() {
            let mut text = problems.join("; ");
            if !honored.is_empty() {
                text = format!(
                    "the candidate honored a rewrite ({}) -- {text}",
                    honored.join(", ")
                );
            }
            return Err(SpikeError(text));
        }
        if controls[1] > 0 {
            return Err(SpikeError(format!("NOT SHOWN: {summary}")));
        }
        Ok(summary)
    };
    with_note(
        finish(N, T, run()),
        "Config isolation",
        backend.config_isolation(),
    )
}

/// Probe 4. Push by object ID.
pub fn push_by_oid(backend: &dyn Backend, cx: &mut Ctx) -> Probe {
    const N: u8 = 4;
    const T: &str = "push by object ID";
    let mut run = || -> Result<String> {
        let (repo, endpoint) = cx.remote()?;
        let pinned = cx.fixture.host_key()?;
        cx.fixture.authorize(&cx.user_key.public)?;
        let local = cx.local(backend, "p4")?;
        let [a, b2, c] = chain(backend, &local, ABC)?;
        let pushed = cx.push(backend, &local, &endpoint, Some(&pinned), &a, None)?;
        if pushed != PushOutcome::Confirmed {
            return err(format!("the first push gave {pushed:?}"));
        }
        // The local ref points at A. It moves on to C. Then B is pushed by its saved ID.
        if backend.set_ref(&local, LOCAL_REF, &a, None)? != RefUpdate::Done {
            return err("the local ref could not be created at A");
        }
        if backend.set_ref(&local, LOCAL_REF, &c, Some(&a))? != RefUpdate::Done {
            return err("the local ref could not be moved to C");
        }
        let pushed = cx.push(backend, &local, &endpoint, Some(&pinned), &b2, Some(&a))?;
        let remote = cx.remote_tip(&repo)?;
        let local_ref = backend.read_ref(&local, LOCAL_REF)?;
        if pushed == PushOutcome::Confirmed
            && remote == Some(b2.clone())
            && local_ref == Some(c.clone())
        {
            Ok(format!(
                "the remote holds B ({}); the local ref holds C ({})",
                short(&b2),
                short(&c)
            ))
        } else {
            err(format!(
                "push {pushed:?}; the remote holds {}; the local ref holds {}",
                remote.as_deref().map(short).unwrap_or_else(|| "-".into()),
                local_ref
                    .as_deref()
                    .map(short)
                    .unwrap_or_else(|| "-".into())
            ))
        }
    };
    finish(N, T, run())
}

/// Probe 5. Exact confirmation by the remote.
pub fn exact_confirmation(backend: &dyn Backend, cx: &mut Ctx) -> Probe {
    const N: u8 = 5;
    const T: &str = "exact confirmation by the remote";
    let mut run = || -> Result<String> {
        let (repo, endpoint) = cx.remote()?;
        let pinned = cx.fixture.host_key()?;
        cx.fixture.authorize(&cx.user_key.public)?;
        let local = cx.local(backend, "p5")?;
        let [a, b2, c] = chain(backend, &local, ABC)?;
        // D has no parent. It descends from nothing.
        let d = backend.commit(
            &local,
            &[],
            &[],
            &one("entity.renamed", "44444444-4444-4444-8444-444444444444"),
            "unrelated",
        )?;
        // E is on another line from A.
        let e = backend.commit(
            &local,
            &[&a],
            &[],
            &one("entity.renamed", "55555555-5555-4555-8555-555555555555"),
            "other line",
        )?;
        let mut problems = Vec::new();

        // d. Creation.
        let outcome = cx.push(backend, &local, &endpoint, Some(&pinned), &a, None)?;
        if outcome != PushOutcome::Confirmed || cx.remote_tip(&repo)? != Some(a.clone()) {
            problems.push(format!("case d gave {outcome:?}"));
        }
        // a. Update from the expected tip.
        let outcome = cx.push(backend, &local, &endpoint, Some(&pinned), &b2, Some(&a))?;
        if outcome != PushOutcome::Confirmed || cx.remote_tip(&repo)? != Some(b2.clone()) {
            problems.push(format!("case a gave {outcome:?}"));
        }
        // b. The remote is at B, ahead of the expected tip A. C descends from B.
        let outcome = cx.push(backend, &local, &endpoint, Some(&pinned), &c, Some(&a))?;
        if outcome != PushOutcome::Moved || cx.remote_tip(&repo)? != Some(b2.clone()) {
            problems.push(format!("case b gave {outcome:?}"));
        }
        // g. The remote is at A. At the barrier it moves to B. C descends from B.
        cx.fixture.move_ref(&repo, &branch(), Some(&a))?;
        cx.fixture.arm_move(&repo, &branch(), &b2)?;
        let outcome = cx.push(backend, &local, &endpoint, Some(&pinned), &c, Some(&a))?;
        if outcome != PushOutcome::Moved || cx.remote_tip(&repo)? != Some(b2.clone()) {
            problems.push(format!("case g gave {outcome:?}"));
        }
        // c. Not a fast-forward. D does not descend from B.
        let outcome = cx.push(backend, &local, &endpoint, Some(&pinned), &d, Some(&b2))?;
        if !matches!(outcome, PushOutcome::Rejected(_)) || cx.remote_tip(&repo)? != Some(b2.clone())
        {
            problems.push(format!("case c gave {outcome:?}"));
        }
        // e. Creation over an existing branch. The remote is at B. C descends from B.
        let outcome = cx.push(backend, &local, &endpoint, Some(&pinned), &c, None)?;
        if outcome != PushOutcome::Moved || cx.remote_tip(&repo)? != Some(b2.clone()) {
            problems.push(format!("case e gave {outcome:?}"));
        }
        // f. A server hook refuses an update that is otherwise valid.
        cx.fixture.move_ref(&repo, &branch(), Some(&a))?;
        cx.fixture.hook(&repo, true)?;
        cx.fixture.reset_counters()?;
        let outcome = cx.push(backend, &local, &endpoint, Some(&pinned), &e, Some(&a))?;
        let hook_runs = cx.fixture.counters()?.hook_runs;
        cx.fixture.hook(&repo, false)?;
        if !matches!(outcome, PushOutcome::Rejected(_))
            || cx.remote_tip(&repo)? != Some(a.clone())
            || hook_runs == 0
        {
            problems.push(format!(
                "case f gave {outcome:?}; the hook ran {hook_runs} time(s)"
            ));
        }
        if problems.is_empty() {
            Ok("cases a to g as expected".to_string())
        } else {
            Err(SpikeError(problems.join("; ")))
        }
    };
    with_note(
        finish(N, T, run()),
        "Classification",
        backend.push_classification(),
    )
}

/// Probe 6. A local ref moves only from an expected commit.
pub fn local_ref(backend: &dyn Backend, cx: &mut Ctx) -> Probe {
    const N: u8 = 6;
    const T: &str = "a local ref moves only from an expected commit";
    let run = || -> Result<String> {
        let local = cx.local(backend, "p6")?;
        let [a, b2, _c] = chain(backend, &local, ABC)?;
        let is = |v: Option<Oid>| v.map(|o| short(&o)).unwrap_or_else(|| "-".into());
        let mut bad = Vec::new();
        macro_rules! case {
            ($name:expr, $expected:expr, $body:expr, $after:expr) => {{
                let got = $body;
                let now = backend.read_ref(&local, LOCAL_REF)?;
                if got != $expected || now != $after {
                    bad.push(format!("{}: got {:?}, ref {}", $name, got, is(now)));
                }
            }};
        }
        case!(
            "create from absent",
            RefUpdate::Done,
            backend.set_ref(&local, LOCAL_REF, &a, None)?,
            Some(a.clone())
        );
        case!(
            "create over existing",
            RefUpdate::NotAtExpected,
            backend.set_ref(&local, LOCAL_REF, &b2, None)?,
            Some(a.clone())
        );
        case!(
            "update from the expected commit",
            RefUpdate::Done,
            backend.set_ref(&local, LOCAL_REF, &b2, Some(&a))?,
            Some(b2.clone())
        );
        case!(
            "update from another commit",
            RefUpdate::NotAtExpected,
            backend.set_ref(&local, LOCAL_REF, &a, Some(&a))?,
            Some(b2.clone())
        );
        case!(
            "delete from another commit",
            RefUpdate::NotAtExpected,
            backend.delete_ref(&local, LOCAL_REF, &a)?,
            Some(b2.clone())
        );
        case!(
            "delete from the expected commit",
            RefUpdate::Done,
            backend.delete_ref(&local, LOCAL_REF, &b2)?,
            None
        );
        if bad.is_empty() {
            Ok("six conditional updates as expected".to_string())
        } else {
            Err(SpikeError(bad.join("; ")))
        }
    };
    with_note(
        finish(N, T, run()),
        "Conditional update",
        backend.conditional_update_api(),
    )
}

/// Probe 7. Sync to disk, in order.
pub fn sync_order(backend: &dyn Backend, cx: &mut Ctx) -> Probe {
    const N: u8 = 7;
    const T: &str = "sync to disk in order";
    let run = || -> Result<String> {
        let local = cx.local(backend, "p7")?;
        let first = LOCAL_REF;
        let second = "refs/borrow-checker/remote";
        let key = "borrowchecker.integrate.pending";
        let a = backend.commit(&local, &[], &[], &group(), "group.created g")?;
        backend.commit(
            &local,
            &[&a],
            &[],
            &one("entity.added", E1),
            "entity.added e",
        )?;
        let mut report = Vec::new();
        let mut not_shown = false;
        let mut failed = false;

        // 1. Objects.
        let m = backend.sync(&local, SyncStep::Objects)?;
        report.push(("objects", m));
        // 2. A config entry.
        backend.set_config(&local, key, Some("x y z"))?;
        // Git stores `borrowchecker.integrate.pending` as the section
        // `borrowchecker`, the subsection `integrate`, and the variable `pending`.
        let entry = "pending = ";
        let holds = std::fs::read_to_string(local.join("config"))
            .unwrap_or_default()
            .contains(entry);
        let m = backend.sync(&local, SyncStep::ConfigSet)?;
        report.push(("config entry", m));
        // 3. The first ref.
        if backend.set_ref(&local, first, &a, None)? != RefUpdate::Done {
            return err("the first ref was not created");
        }
        let m = backend.sync(&local, SyncStep::RefSet)?;
        report.push(("ref", m));
        // 4. The second ref.
        if backend.set_ref(&local, second, &a, None)? != RefUpdate::Done {
            return err("the second ref was not created");
        }
        let m = backend.sync(&local, SyncStep::RefSetSecond)?;
        report.push(("second ref", m));
        // 5. The removal of the first ref.
        if backend.delete_ref(&local, first, &a)? != RefUpdate::Done {
            return err("the first ref was not deleted");
        }
        let m = backend.sync(&local, SyncStep::RefDelete)?;
        report.push(("ref removal", m));
        // 6. The removal of the config entry.
        backend.set_config(&local, key, None)?;
        let gone = !std::fs::read_to_string(local.join("config"))
            .unwrap_or_default()
            .contains(entry);
        let m = backend.sync(&local, SyncStep::ConfigRemove)?;
        report.push(("config removal", m));

        // The state the sequence must have left.
        let mut wrong = Vec::new();
        if !holds {
            wrong.push("the config entry was not written".to_string());
        }
        if backend.read_ref(&local, first)?.is_some() {
            wrong.push("the first ref still exists".to_string());
        }
        if backend.read_ref(&local, second)?.as_deref() != Some(a.as_str()) {
            wrong.push("the second ref does not hold the commit".to_string());
        }
        if !gone {
            wrong.push("the config entry was not removed".to_string());
        }

        let mut text = Vec::new();
        for (name, mechanism) in &report {
            match mechanism {
                SyncMechanism::AdapterSync => text.push(format!("{name}: by the adapter")),
                SyncMechanism::LibraryOption(_) => {
                    text.push(format!("{name}: option of the library"));
                    not_shown = true;
                }
                SyncMechanism::None => {
                    text.push(format!("{name}: nothing"));
                    failed = true;
                }
            }
        }
        let text = text.join(", ");
        if !wrong.is_empty() {
            Err(SpikeError(format!("{}; {text}", wrong.join("; "))))
        } else if failed {
            Err(SpikeError(text))
        } else if not_shown {
            Err(SpikeError(format!("NOT SHOWN: {text}")))
        } else {
            Ok(text)
        }
    };
    finish(N, T, run())
}

/// Probe 8. Free disk space at an initialized bare repository.
pub fn free_space(backend: &dyn Backend, cx: &mut Ctx) -> Probe {
    const N: u8 = 8;
    const T: &str = "free disk space at the repository";
    match cx
        .local(backend, "p8")
        .and_then(|repo| free_bytes(&repo).map_err(SpikeError::from))
    {
        Ok(bytes) if bytes > 0 => {
            Probe::pass(N, T, format!("{} bytes free at the bare repository", bytes))
        }
        Ok(bytes) => Probe::fail(N, T, format!("statvfs returned {bytes} bytes")),
        Err(e) => Probe::fail(N, T, format!("{e}")),
    }
}

/// Probe 9. Counts after a fetch.
pub fn counts(backend: &dyn Backend, cx: &mut Ctx) -> Probe {
    const N: u8 = 9;
    const T: &str = "counts after a fetch";
    let mut run = || -> Result<String> {
        let (_repo, endpoint) = cx.remote()?;
        let pinned = cx.fixture.host_key()?;
        cx.fixture.authorize(&cx.user_key.public)?;
        let build = cx.local(backend, "p9-build")?;
        // A holds the group. R adds a README. M and X branch off R. Mg merges them.
        let mut with_readme = group();
        with_readme.insert(readme().0, readme().1);
        let a = backend.commit(&build, &[], &[], &group(), "group.created g")?;
        let r = backend.commit(&build, &[&a], &[], &with_readme, "readme")?;
        let mut line_m = with_readme.clone();
        line_m.extend(one(
            "expense.created",
            "aaaa0000-0000-4000-8000-000000000001",
        ));
        let m = backend.commit(&build, &[&r], &[], &line_m, "e1")?;
        let mut line_x = with_readme.clone();
        line_x.extend(one(
            "expense.created",
            "bbbb0000-0000-4000-8000-000000000002",
        ));
        let x = backend.commit(&build, &[&r], &[], &line_x, "e2")?;
        let mut merged = line_m.clone();
        merged.extend(line_x.clone());
        let mg = backend.commit(&build, &[&m, &x], &[], &merged, "merge")?;
        if cx.push(backend, &build, &endpoint, Some(&pinned), &mg, None)? != PushOutcome::Confirmed
        {
            return err("the setup push was not confirmed");
        }
        let local = cx.local(backend, "p9")?;
        let all = cx.fetch(backend, &local, &endpoint, Some(&pinned), None)?;
        let from_r = cx.fetch(backend, &local, &endpoint, Some(&pinned), Some(&r))?;
        let from_tip = cx.fetch(backend, &local, &endpoint, Some(&pinned), Some(&mg))?;
        let mut problems = Vec::new();
        let expected = [
            (&all, 5, 3, "without a baseline"),
            (&from_r, 3, 2, "from R"),
            (&from_tip, 0, 0, "from the tip"),
        ];
        for (got, commits, events_expected, label) in expected {
            if got.tip.as_ref() != Some(&mg)
                || got.new_commits != commits
                || got.new_events != events_expected
            {
                problems.push(format!(
                    "{label}: tip {}, {} commits, {} events; expected {commits} and {events_expected}",
                    got.tip.as_deref().map(short).unwrap_or_else(|| "-".into()),
                    got.new_commits,
                    got.new_events
                ));
            }
        }
        if problems.is_empty() {
            Ok("counts as expected, with and without an accepted tip".to_string())
        } else {
            Err(SpikeError(problems.join("; ")))
        }
    };
    finish(N, T, run())
}

/// Probe 10 is a build step. It is run by `spikes/reproducible.sh`, not here.

/// Run one probe. `8` is the only probe that needs no backend.
pub fn run(number: u8, backend: &dyn Backend, cx: &mut Ctx) -> Option<Probe> {
    Some(match number {
        1 => host_key(backend, cx),
        2 => key_in_memory(backend, cx),
        3 => one_url(backend, cx),
        4 => push_by_oid(backend, cx),
        5 => exact_confirmation(backend, cx),
        6 => local_ref(backend, cx),
        7 => sync_order(backend, cx),
        8 => free_space(backend, cx),
        9 => counts(backend, cx),
        _ => return None,
    })
}
