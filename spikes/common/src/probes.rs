//! The probes of the spike. See `spikes/README.md`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::control::{self, Counters};
use crate::{
    err, free_bytes, Backend, Endpoint, HostKeySeen, HttpsError, Oid, PushOutcome, RefUpdate,
    Result, SpikeError, Ssh, SyncMechanism, SyncStep, UserKey, LOCAL_REF, REMOTE_BRANCH,
};

/// The aggregate result of the six host-side Git positive controls.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GitControlResults {
    pub reached: usize,
    pub not_reached: usize,
    pub no_git: usize,
}

impl GitControlResults {
    pub const EXPECTED: Self = Self {
        reached: 6,
        not_reached: 0,
        no_git: 0,
    };
}

impl std::str::FromStr for GitControlResults {
    type Err = String;

    fn from_str(text: &str) -> std::result::Result<Self, Self::Err> {
        let fields: Vec<&str> = text.split(',').collect();
        if fields.len() != 3
            || fields
                .iter()
                .any(|field| field.is_empty() || !field.bytes().all(|byte| byte.is_ascii_digit()))
        {
            return Err(format!(
                "expected REACHED,NOT_REACHED,NO_GIT as three non-negative integers, got {text:?}"
            ));
        }
        let number = |field: &str| {
            field
                .parse::<usize>()
                .map_err(|e| format!("invalid Git control count {field:?}: {e}"))
        };
        Ok(Self {
            reached: number(fields[0])?,
            not_reached: number(fields[1])?,
            no_git: number(fields[2])?,
        })
    }
}

fn invalid_https(message: impl std::fmt::Display) -> SpikeError {
    control::infrastructure_error(format!("invalid control configuration: {message}"))
}

fn validate_https_port(text: &str, label: &str) -> Result<()> {
    if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(invalid_https(format!(
            "{label} has a non-numeric or empty port {text:?}"
        )));
    }
    match text.parse::<u16>() {
        Ok(0) => Err(invalid_https(format!("{label} has invalid port 0"))),
        Ok(_) => Ok(()),
        Err(e) => Err(invalid_https(format!(
            "{label} has invalid port {text:?}: {e}"
        ))),
    }
}

fn validate_https_host(host: &str, bracketed: bool, label: &str) -> Result<()> {
    if host.is_empty() {
        return Err(invalid_https(format!("{label} has an empty host")));
    }
    if bracketed {
        // Brackets are required for an IPv6 authority. Zone identifiers and
        // IPvFuture forms are deliberately outside this conservative config.
        if host.parse::<std::net::Ipv6Addr>().is_err() {
            return Err(invalid_https(format!(
                "{label} has an invalid bracketed host {host:?}"
            )));
        }
        return Ok(());
    }
    if !host
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_'))
    {
        return Err(invalid_https(format!(
            "{label} has an invalid host {host:?}"
        )));
    }
    if host.starts_with('.')
        || host.ends_with('.')
        || host.split('.').any(|component| {
            component.is_empty() || component.starts_with('-') || component.ends_with('-')
        })
    {
        return Err(invalid_https(format!(
            "{label} has an invalid host {host:?}"
        )));
    }
    if host
        .bytes()
        .all(|byte| byte.is_ascii_digit() || byte == b'.')
        && host.contains('.')
        && host.parse::<std::net::Ipv4Addr>().is_err()
    {
        return Err(invalid_https(format!(
            "{label} has an invalid IPv4 host {host:?}"
        )));
    }
    Ok(())
}

/// Validate an HTTP authority without accepting userinfo or ambiguous ports.
fn validate_https_authority(authority: &str, port_required: bool, label: &str) -> Result<()> {
    if authority.is_empty() {
        return Err(invalid_https(format!("{label} has an empty authority")));
    }
    if authority
        .chars()
        .any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(invalid_https(format!(
            "{label} contains whitespace or control characters"
        )));
    }
    if authority.contains('@') {
        return Err(invalid_https(format!("{label} must not contain userinfo")));
    }
    if authority
        .bytes()
        .any(|byte| matches!(byte, b'/' | b'?' | b'#' | b'\\'))
    {
        return Err(invalid_https(format!(
            "{label} is not a host[:port] authority: {authority:?}"
        )));
    }

    let (host, bracketed, port) = if authority.starts_with('[') {
        let close = authority
            .find(']')
            .ok_or_else(|| invalid_https(format!("{label} has an unterminated bracketed host")))?;
        let host = &authority[1..close];
        let rest = &authority[close + 1..];
        let port = if rest.is_empty() {
            None
        } else if let Some(port) = rest.strip_prefix(':') {
            Some(port)
        } else {
            return Err(invalid_https(format!(
                "{label} has invalid text after its bracketed host"
            )));
        };
        (host, true, port)
    } else {
        let mut parts = authority.split(':');
        let host = parts.next().unwrap_or("");
        let port = parts.next();
        if parts.next().is_some() {
            return Err(invalid_https(format!(
                "{label} has an ambiguous authority; bracket IPv6 hosts: {authority:?}"
            )));
        }
        (host, false, port)
    };
    validate_https_host(host, bracketed, label)?;
    if port_required && port.is_none() {
        return Err(invalid_https(format!(
            "{label} requires an explicit numeric port"
        )));
    }
    if let Some(port) = port {
        validate_https_port(port, label)?;
    }
    Ok(())
}

fn validate_repository_path(path: &str) -> Result<()> {
    if !path.starts_with('/') || path.len() == 1 {
        return Err(invalid_https(format!(
            "the positive control URL needs a nonempty repository path, got {path:?}"
        )));
    }
    if path.contains('?')
        || path.contains('#')
        || path.contains('\\')
        || path.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(invalid_https(format!(
            "the positive control URL has an invalid repository path {path:?}"
        )));
    }
    if path[1..]
        .split('/')
        .any(|component| component.is_empty() || matches!(component, "." | ".."))
    {
        return Err(invalid_https(format!(
            "the positive control URL has an invalid repository path {path:?}"
        )));
    }
    Ok(())
}

fn validate_https_url(url: &str) -> Result<()> {
    let rest = url.strip_prefix("https://").ok_or_else(|| {
        invalid_https(format!(
            "the positive control URL is not an HTTPS repository URL: {url:?}"
        ))
    })?;
    let authority_end = rest
        .find(|c| matches!(c, '/' | '?' | '#'))
        .unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    validate_https_authority(authority, false, "the positive control URL")?;
    validate_repository_path(&rest[authority_end..])
}

/// Validate a conservative, full Git ref used by the HTTPS positive control.
pub fn validate_https_ref(reference: &str) -> Result<()> {
    if reference.is_empty() {
        return Err(invalid_https("--https-public-ref is empty"));
    }
    if !reference.starts_with("refs/") || reference.len() == "refs/".len() {
        return Err(invalid_https(format!(
            "--https-public-ref must be a nonempty full ref under refs/: {reference:?}"
        )));
    }
    if reference
        .chars()
        .any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(invalid_https(format!(
            "--https-public-ref contains whitespace or control characters: {reference:?}"
        )));
    }
    if reference.contains("..") || reference.contains("@{") {
        return Err(invalid_https(format!(
            "--https-public-ref contains a forbidden ref sequence: {reference:?}"
        )));
    }
    for component in reference.split('/') {
        if component.is_empty()
            || matches!(component, "." | ".." | "@")
            || component.starts_with('.')
            || component.ends_with('.')
            || component.ends_with(".lock")
            || component
                .bytes()
                .any(|byte| matches!(byte, b'~' | b'^' | b':' | b'?' | b'*' | b'[' | b'\\'))
        {
            return Err(invalid_https(format!(
                "--https-public-ref has an invalid component in {reference:?}"
            )));
        }
    }
    Ok(())
}

/// Validate all supplied HTTPS control values before any backend observation.
/// Missing endpoints are handled separately as NOT SHOWN by probe 11.
pub fn validate_https_configuration(
    untrusted: Option<&str>,
    public: Option<&str>,
    public_ref: &str,
) -> Result<()> {
    if let Some(untrusted) = untrusted {
        validate_https_authority(untrusted, true, "--https-untrusted")?;
    }
    if let Some(public) = public {
        validate_https_url(public)?;
    }
    validate_https_ref(public_ref)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Pass,
    Fail,
    Infrastructure,
    NotShown,
}

pub struct Probe {
    pub number: u8,
    pub title: &'static str,
    pub verdict: Verdict,
    pub evidence: String,
}

impl Probe {
    fn new(
        number: u8,
        title: &'static str,
        verdict: Verdict,
        evidence: impl Into<String>,
    ) -> Probe {
        let mut probe = Probe {
            number,
            title,
            verdict,
            evidence: evidence.into(),
        };
        preserve_infrastructure(&mut probe);
        probe
    }

    fn pass(number: u8, title: &'static str, evidence: impl Into<String>) -> Probe {
        Probe::new(number, title, Verdict::Pass, evidence)
    }

    fn fail(number: u8, title: &'static str, evidence: impl Into<String>) -> Probe {
        Probe::new(number, title, Verdict::Fail, evidence)
    }

    fn infrastructure(number: u8, title: &'static str, evidence: impl Into<String>) -> Probe {
        Probe::new(number, title, Verdict::Infrastructure, evidence)
    }

    fn not_shown(number: u8, title: &'static str, evidence: impl Into<String>) -> Probe {
        Probe::new(number, title, Verdict::NotShown, evidence)
    }
}

/// Keep an explicit infrastructure marker authoritative after evidence has
/// been wrapped, aggregated, annotated, or returned as `Ok` evidence.
/// Candidate failures without the marker retain their original verdict.
pub fn preserve_infrastructure(probe: &mut Probe) {
    if crate::has_infrastructure_marker(&probe.evidence) {
        probe.verdict = Verdict::Infrastructure;
    }
}

fn setup_io<T>(context: impl std::fmt::Display, result: std::io::Result<T>) -> Result<T> {
    result.map_err(|e| control::infrastructure_error(format!("setup, {context}: {e}")))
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
    /// `host:port` of the HTTPS test server, whose certificate is not trusted.
    pub https_untrusted: Option<String>,
    /// A public repository over HTTPS whose certificate is valid.
    pub https_public: Option<String>,
    /// The ref that the positive control must find in that repository.
    pub https_public_ref: String,
    /// Whether the runner proved the HTTPS counters with a positive control.
    pub https_control: bool,
    /// Aggregate results from the host-side probe 3 Git controls.
    pub git_control_results: Option<GitControlResults>,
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
        setup_io(
            format!("create probe directory {}", path.display()),
            std::fs::create_dir_all(&path),
        )?;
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
        backend
            .push(
                local,
                &self.ssh(endpoint, pinned, None, None),
                oid,
                REMOTE_BRANCH,
                expected,
            )
            .and_then(crate::preserve_push_infrastructure)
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
        Err(e) if control::is_infrastructure(&e) => Probe::infrastructure(number, title, e.0),
        Err(SpikeError(e)) if e.starts_with("NOT SHOWN: ") => Probe::not_shown(number, title, e),
        Err(SpikeError(e)) => Probe::fail(number, title, e),
    }
}

/// Check a raw negative-path result before its error is formatted, matched by
/// candidate-specific text, or discarded. Ordinary errors remain aggregate
/// candidate evidence; only the explicit marker takes the infrastructure path.
fn preserve_infrastructure_error<T>(result: &Result<T>) -> Result<()> {
    match result {
        Err(e) if control::is_infrastructure(e) => Err(e.clone()),
        _ => Ok(()),
    }
}

fn with_note(mut probe: Probe, note: &str, text: &str) -> Probe {
    probe.evidence = format!("{} {note}: {text}", probe.evidence);
    preserve_infrastructure(&mut probe);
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
        let fetch_result = backend.fetch_counts(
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
        );
        preserve_infrastructure_error(&fetch_result)?;
        let fetch_result = fetch_result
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
            .and_then(crate::preserve_push_infrastructure);
        preserve_infrastructure_error(&push_result)?;
        let push_result = push_result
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
        let declined = backend.fetch_counts(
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
        );
        preserve_infrastructure_error(&declined)?;
        let declined = declined.err().map(|e| e.to_string());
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
        preserve_infrastructure_error(&accepted)?;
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

fn complete_wrong_key_fingerprints(counters: &Counters, wrong_fingerprint: &str) -> bool {
    let Ok(fingerprint_count) = u64::try_from(counters.auth_publickey_fingerprints.len()) else {
        return false;
    };
    counters.auth_publickey > 0
        && fingerprint_count == counters.auth_publickey
        && !counters.auth_publickey_fingerprints.is_empty()
        && counters
            .auth_publickey_fingerprints
            .iter()
            .all(|fingerprint| fingerprint == wrong_fingerprint)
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
        let wrong = crate::fresh_user_key().map_err(|e| {
            control::infrastructure_error(format!("could not generate the fresh wrong key: {e}"))
        })?;
        cx.fixture.reset_counters()?;
        let outcome = backend
            .push(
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
            )
            .and_then(crate::preserve_push_infrastructure);
        let counters = cx.fixture.counters()?;
        let remote = cx.remote_tip(&repo)?;
        let wrong_fingerprint = crate::fingerprint(&wrong.public);
        let offered_fingerprints = &counters.auth_publickey_fingerprints;
        let fingerprint_count = offered_fingerprints.len();
        if matches!(outcome, Ok(PushOutcome::Auth))
            && remote == Some(a.clone())
            && complete_wrong_key_fingerprints(&counters, &wrong_fingerprint)
            && counters.auth_ok == 0
            && counters.exec.is_empty()
            && counters.updates.is_empty()
        {
            Ok(format!(
                "the fresh key authenticated and pushed; wrong-key fingerprint {wrong_fingerprint} matched all {fingerprint_count} offered fingerprint(s) (auth_publickey={}); {} verified authentications and no Git command",
                counters.auth_publickey, counters.auth_ok
            ))
        } else {
            err(format!(
                "a wrong key gave {outcome:?}; offers {}, offered fingerprints {:?} (expected only {wrong_fingerprint}), verified {}, commands {:?}, updates {:?}; the remote holds {remote:?}",
                counters.auth_publickey,
                offered_fingerprints,
                counters.auth_ok,
                counters.exec,
                counters.updates
            ))
        }
    };
    let probe = finish(N, T, run());
    if !backend.key_from_memory() && matches!(probe.verdict, Verdict::Pass) {
        return Probe::fail(
            N,
            T,
            format!(
                "{} The library takes the key from a file, so the run's result does not count.",
                probe.evidence
            ),
        );
    }
    with_note(probe, "Key path", backend.key_path())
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

/// Sets environment variables, clears inherited Git state, and restores the
/// previous environment when dropped.
struct EnvGuard(Vec<(std::ffi::OsString, Option<std::ffi::OsString>)>);

impl EnvGuard {
    fn set(vars: &[(&'static str, Option<&str>)]) -> EnvGuard {
        let mut saved = BTreeMap::new();
        for (k, _) in vars {
            saved.insert(std::ffi::OsString::from(k), std::env::var_os(k));
        }
        let git_names: Vec<std::ffi::OsString> = std::env::vars_os()
            .map(|(name, _)| name)
            .filter(|name| crate::is_git_environment_variable(name))
            .collect();
        for k in git_names {
            let value = std::env::var_os(&k);
            saved.entry(k.clone()).or_insert(value);
            std::env::remove_var(&k);
        }
        for (k, v) in vars {
            match v {
                Some(v) => std::env::set_var(k, v),
                None => std::env::remove_var(k),
            }
        }
        EnvGuard(saved.into_iter().collect())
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

/// Whether the repository config holds one rewrite in the exact URL
/// subsection. Git compares section and variable names case-insensitively;
/// subsections and values, including repository paths, remain case-sensitive.
fn config_has_rewrite(text: &str, decoy: &str, kind: &str, bound: &str) -> bool {
    let mut in_url_section = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            let inner = &trimmed[1..trimmed.len() - 1];
            let mut parts = inner.splitn(2, char::is_whitespace);
            let section = parts.next().unwrap_or("");
            let subsection = parts.next().unwrap_or("").trim();
            let subsection = subsection
                .strip_prefix('"')
                .and_then(|value| value.strip_suffix('"'))
                .unwrap_or(subsection);
            in_url_section = section.eq_ignore_ascii_case("url") && subsection == decoy;
            continue;
        }
        if !in_url_section {
            continue;
        }
        if let Some((name, value)) = line.split_once('=') {
            if name.trim().eq_ignore_ascii_case(kind) && value.trim() == bound {
                return true;
            }
        }
    }
    false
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

impl GitControlResults {
    fn record(&mut self, control: Control) {
        match control {
            Control::Reached => self.reached += 1,
            Control::NotReached => self.not_reached += 1,
            Control::NoGit => self.no_git += 1,
        }
    }
}

/// Everything needed to reproduce one of the six host Git controls.
/// Candidate operations deliberately do not appear in this structure: the
/// host helper can therefore run exactly the same controls without a backend.
struct GitControlCase {
    source: ConfigSource,
    kind: &'static str,
    endpoint: Endpoint,
    bound: String,
    decoy: String,
    home: PathBuf,
    empty_home: PathBuf,
    empty_config: PathBuf,
    poison: PathBuf,
    work: PathBuf,
}

impl GitControlCase {
    fn environment(&self) -> EnvGuard {
        EnvGuard::set(&[
            (
                "XDG_CONFIG_HOME",
                Some(self.empty_home.to_str().unwrap_or("")),
            ),
            (
                "GIT_CONFIG_GLOBAL",
                match self.source {
                    ConfigSource::Home => None,
                    _ => Some(self.empty_config.to_str().unwrap_or("")),
                },
            ),
            (
                "GIT_CONFIG_SYSTEM",
                Some(match self.source {
                    ConfigSource::SystemVariable => self.poison.to_str().unwrap_or(""),
                    _ => self.empty_config.to_str().unwrap_or(""),
                }),
            ),
            ("GIT_CONFIG_NOSYSTEM", None),
            ("GIT_TERMINAL_PROMPT", Some("0")),
            ("SSH_AUTH_SOCK", None),
        ])
    }

    fn cleanup(&self) {
        if matches!(self.source, ConfigSource::Home) {
            // The file this iteration created. Never remove a preexisting file.
            std::fs::remove_file(&self.poison).ok();
        }
    }
}

struct GitControlWorkspace {
    work: PathBuf,
    empty_home: PathBuf,
    empty_config: PathBuf,
    process_home: PathBuf,
    global_config: PathBuf,
}

impl GitControlWorkspace {
    fn new(cx: &Ctx, tag: &str) -> Result<Self> {
        let work = cx.dir.join(format!("{tag}-work-{}", unique()));
        setup_io(
            format!("create {}", work.display()),
            std::fs::create_dir_all(&work),
        )?;
        // A home directory and an XDG directory without any Git config.
        let empty_home = work.join("empty-home");
        setup_io(
            format!("create {}", empty_home.display()),
            std::fs::create_dir_all(&empty_home),
        )?;
        let empty_config = work.join("empty-gitconfig");
        setup_io(
            format!("write {}", empty_config.display()),
            std::fs::write(&empty_config, b""),
        )?;
        // The library found the home directory when the process started. The
        // runner set HOME before that. Only the file in it changes here.
        // The runner sets HOME to a directory it made for the spike and puts a
        // marker file into it. Without the marker, this probe touches nothing:
        // the home directory could be the real one of the user.
        let process_home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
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
        Ok(Self {
            work,
            empty_home,
            empty_config,
            process_home,
            global_config,
        })
    }

    fn case(
        &self,
        cx: &mut Ctx,
        source: ConfigSource,
        kind: &'static str,
    ) -> Result<GitControlCase> {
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
                let poison = self.global_config.clone();
                let mut file = setup_io(
                    format!("create {}", poison.display()),
                    std::fs::OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .open(&poison),
                )?;
                setup_io(
                    format!("write {}", poison.display()),
                    std::io::Write::write_all(&mut file, text.as_bytes()),
                )?;
                (self.process_home.clone(), poison)
            }
            _ => {
                let poison = self.work.join(format!(
                    "poison-{}-{}-{}",
                    kind,
                    source.name().replace(' ', "-"),
                    unique()
                ));
                setup_io(
                    format!("write {}", poison.display()),
                    std::fs::write(&poison, &text),
                )?;
                (self.empty_home.clone(), poison)
            }
        };
        Ok(GitControlCase {
            source,
            kind,
            endpoint,
            bound,
            decoy,
            home,
            empty_home: self.empty_home.clone(),
            empty_config: self.empty_config.clone(),
            poison,
            work: self.work.clone(),
        })
    }
}

fn control_step(name: impl std::fmt::Display, error: impl std::fmt::Display) -> SpikeError {
    control::infrastructure_error(format!("control, {name}: {error}"))
}

const GIT_REPOSITORY_VARIABLES: [&str; 6] = [
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_COMMON_DIR",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
];

/// Start a Git child without any inherited Git repository or config state.
/// The caller adds only the `GIT_CONFIG_*` values intended for that case.
fn git_command(git: &str) -> std::process::Command {
    let mut command = std::process::Command::new(git);
    for (name, _) in std::env::vars_os() {
        if crate::is_git_environment_variable(&name) {
            command.env_remove(name);
        }
    }
    // Also pin the repository selectors when they are absent from the current
    // process environment. No setup command may rediscover an inherited repo.
    for name in GIT_REPOSITORY_VARIABLES {
        command.env_remove(name);
    }
    command
}

fn configure_git_command(case: &GitControlCase, git: &str) -> std::process::Command {
    let mut command = git_command(git);
    let system = match case.source {
        ConfigSource::SystemVariable => &case.poison,
        _ => &case.empty_config,
    };
    command
        .env("HOME", &case.home)
        .env("XDG_CONFIG_HOME", &case.empty_home)
        .env("GIT_CONFIG_SYSTEM", system)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env_remove("GIT_CONFIG_NOSYSTEM")
        .env_remove("SSH_AUTH_SOCK");
    if matches!(case.source, ConfigSource::Home) {
        // GIT_CONFIG_GLOBAL would replace the file in the home directory.
        command.env_remove("GIT_CONFIG_GLOBAL");
    } else {
        command.env("GIT_CONFIG_GLOBAL", &case.empty_config);
    }
    command
}

/// Launch Git while retaining the distinction between an absent executable
/// and every other launch failure. Setup output is captured so helper mode's
/// stdout remains exactly one machine-readable GIT_CONTROLS line.
fn git_output(
    command: &mut std::process::Command,
    name: &str,
) -> Result<Option<std::process::Output>> {
    for variable in GIT_REPOSITORY_VARIABLES {
        command.env_remove(variable);
    }
    match command.output() {
        Ok(output) => Ok(Some(output)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(control_step(name, e)),
    }
}

fn git_unsuccessful(name: &str, output: &std::process::Output) -> SpikeError {
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    control_step(
        name,
        format!(
            "git exited with {}; stdout={:?}; stderr={:?}",
            output.status,
            stdout.trim(),
            stderr.trim()
        ),
    )
}

/// Run a setup Git command. Only NotFound means that Git is absent; every
/// other launch error and every unsuccessful setup command is infrastructure.
fn git_setup_status(command: &mut std::process::Command, name: &str) -> Result<bool> {
    let Some(output) = git_output(command, name)? else {
        return Ok(false);
    };
    if output.status.success() {
        Ok(true)
    } else {
        Err(git_unsuccessful(name, &output))
    }
}

fn canonical_control_directory(path: &std::path::Path, name: &str) -> Result<PathBuf> {
    let metadata = std::fs::symlink_metadata(path)
        .map_err(|e| control_step(format!("inspect {name} {}", path.display()), e))?;
    if !metadata.file_type().is_dir() {
        return Err(control_step(
            format!("inspect {name} {}", path.display()),
            "not a real directory",
        ));
    }
    std::fs::canonicalize(path)
        .map_err(|e| control_step(format!("canonicalize {name} {}", path.display()), e))
}

/// Verify the repository Git actually selected before committing or writing
/// its config. The returned path is the only config directory we may use.
fn verify_control_repository(
    case: &GitControlCase,
    git: &str,
    dir: &Path,
) -> Result<Option<PathBuf>> {
    let mut command = configure_git_command(case, git);
    command
        .args(["rev-parse", "--absolute-git-dir"])
        .current_dir(dir);
    let Some(output) = git_output(&mut command, "git rev-parse --absolute-git-dir")? else {
        return Ok(None);
    };
    if !output.status.success() {
        return Err(git_unsuccessful(
            "git rev-parse --absolute-git-dir",
            &output,
        ));
    }
    let stdout = String::from_utf8(output.stdout).map_err(|e| {
        control_step(
            "git rev-parse --absolute-git-dir",
            format!("non-UTF-8 path: {e}"),
        )
    })?;
    let text = stdout.trim_end_matches(['\r', '\n']);
    if text.is_empty() || text.contains(['\r', '\n']) || !Path::new(text).is_absolute() {
        return Err(control_step(
            "git rev-parse --absolute-git-dir",
            format!("invalid absolute Git directory {text:?}"),
        ));
    }
    let actual = std::fs::canonicalize(text).map_err(|e| {
        control_step(
            "canonicalize the reported Git directory",
            format!("{text}: {e}"),
        )
    })?;
    let owned = canonical_control_directory(dir, "the owned control repository")?;
    let dot_git = dir.join(".git");
    let owned_git = match std::fs::symlink_metadata(&dot_git) {
        Ok(metadata) if metadata.file_type().is_dir() => Some(canonical_control_directory(
            &dot_git,
            "the owned control .git",
        )?),
        Ok(_) => {
            return Err(control_step(
                "inspect the owned control .git",
                format!("{} is not a real directory", dot_git.display()),
            ))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => {
            return Err(control_step(
                "inspect the owned control .git",
                format!("{}: {e}", dot_git.display()),
            ))
        }
    };
    if actual != owned && owned_git.as_ref() != Some(&actual) {
        return Err(control_step(
            "verify the control repository",
            format!(
                "git selected {}, expected exactly {} or {}",
                actual.display(),
                owned.display(),
                dot_git.display()
            ),
        ));
    }
    Ok(Some(actual))
}

/// Initialize and commit only in the owned scratch directory. In particular,
/// init/commit children have no inherited GIT_DIR, and rev-parse must confirm
/// the selected directory before the commit and before the config write.
fn prepare_control_repository(
    case: &GitControlCase,
    git: &str,
    dir: &Path,
) -> Result<Option<PathBuf>> {
    std::fs::create_dir_all(dir).map_err(|e| control_step("create the control repository", e))?;
    let mut init = configure_git_command(case, git);
    init.args(["init", "-q"]).current_dir(dir);
    if !git_setup_status(&mut init, "git init")? {
        return Ok(None);
    }
    let Some(git_dir) = verify_control_repository(case, git, dir)? else {
        return Ok(None);
    };
    let mut commit = configure_git_command(case, git);
    commit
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
        .current_dir(dir);
    if !git_setup_status(&mut commit, "git commit")? {
        return Ok(None);
    }
    Ok(Some(git_dir))
}

/// Prepare the isolated owned repository with one commit and build the
/// control command inside it. Every control runs in its own repository, so no
/// control reads or writes the caller's repository and an empty caller
/// working directory still reaches all six controls. Repository rewrites are
/// installed only in the repository-source case, after the repository
/// ownership was verified before its commit. Returns `None` when Git is
/// absent.
fn control_command(case: &GitControlCase, git: &str) -> Result<Option<std::process::Command>> {
    let dir = case
        .work
        .join(format!("control-repo-{}-{}", case.kind, unique()));
    let Some(git_dir) = prepare_control_repository(case, git, &dir)? else {
        return Ok(None);
    };
    let mut command = configure_git_command(case, git);
    if matches!(case.source, ConfigSource::Repository) {
        // The rewrite goes into the config of the owned repository.
        let path = git_dir.join("config");
        let mut config = std::fs::read_to_string(&path)
            .map_err(|e| control_step("read the control config", e))?;
        config.push_str(&format!(
            "[url {:?}]\n\t{} = {}\n",
            case.decoy, case.kind, case.bound
        ));
        std::fs::write(&path, config).map_err(|e| control_step("write the control config", e))?;
    }
    command.current_dir(&dir);
    if case.kind == "insteadOf" {
        command.args(["ls-remote", &case.bound]);
    } else {
        command.args([
            "push",
            "--dry-run",
            &case.bound,
            "HEAD:refs/heads/spike-control",
        ]);
    }
    Ok(Some(command))
}

/// Run the `git` command with a rewrite in place. A fetch rewrite is tried
/// with a fetch, a push rewrite with a push.
fn git_control(case: &GitControlCase, cx: &mut Ctx) -> Result<Control> {
    let mut version = git_command("git");
    version.arg("--version");
    let Some(output) = git_output(&mut version, "launch git --version")? else {
        return Ok(Control::NoGit);
    };
    if !output.status.success() {
        return Err(git_unsuccessful("git --version", &output));
    }
    let before = cx
        .fixture
        .counters()
        .map_err(|e| control_step("counters before", e))?
        .decoy;
    let Some(mut command) = control_command(case, "git")? else {
        return Ok(Control::NoGit);
    };
    if git_output(&mut command, "run git")?.is_none() {
        return Ok(Control::NoGit);
    }
    let after = cx
        .fixture
        .counters()
        .map_err(|e| control_step("counters after", e))?
        .decoy;
    Ok(if after > before {
        Control::Reached
    } else {
        Control::NotReached
    })
}

fn run_git_control(case: &GitControlCase, cx: &mut Ctx) -> Result<Control> {
    let _guard = case.environment();
    git_control(case, cx)
}

/// Run only the six host-side Git controls, without any candidate operation.
pub fn git_controls(cx: &mut Ctx) -> Result<GitControlResults> {
    let workspace = GitControlWorkspace::new(cx, "p3-host-control")?;
    let mut results = GitControlResults::default();
    for source in [
        ConfigSource::Home,
        ConfigSource::SystemVariable,
        ConfigSource::Repository,
    ] {
        for kind in ["insteadOf", "pushInsteadOf"] {
            let case = workspace.case(cx, source, kind)?;
            let control = run_git_control(&case, cx)?;
            results.record(control);
            case.cleanup();
        }
    }
    Ok(results)
}

/// Probe 3. One URL for fetch and push.
pub fn one_url(backend: &dyn Backend, cx: &mut Ctx) -> Probe {
    const N: u8 = 3;
    const T: &str = "one URL for fetch and push";
    let mut run = || -> Result<String> {
        let controls = cx.git_control_results.ok_or_else(|| {
            control::infrastructure_error(
                "probe 3 requires --git-control-results from the host Git control helper",
            )
        })?;
        if controls != GitControlResults::EXPECTED {
            return Err(control::infrastructure_error(format!(
                "inconsistent Git control results: got reached={} not-reached={} no-git={}; expected 6,0,0",
                controls.reached, controls.not_reached, controls.no_git
            )));
        }
        let pinned = cx.fixture.host_key()?;
        cx.fixture.authorize(&cx.user_key.public)?;
        let local = cx.local(backend, "p3")?;
        let [a, _b2, _c] = chain(backend, &local, ABC)?;
        let workspace = GitControlWorkspace::new(cx, "p3")?;
        let mut problems = Vec::new();
        let mut honored = Vec::new();
        for source in [
            ConfigSource::Home,
            ConfigSource::SystemVariable,
            ConfigSource::Repository,
        ] {
            for kind in ["insteadOf", "pushInsteadOf"] {
                let case = workspace.case(cx, source, kind)?;
                let guard = case.environment();
                let label = format!("{} in {}", case.kind, case.source.name());
                if matches!(case.source, ConfigSource::Repository) {
                    // The key is given to the backend without quotes. The backend
                    // and its library write the section. The probe reads the result.
                    backend.set_config(
                        &local,
                        &format!("url.{}.{}", case.decoy, case.kind),
                        Some(&case.bound),
                    )?;
                    let written = std::fs::read_to_string(local.join("config")).unwrap_or_default();
                    let holds_rewrite =
                        config_has_rewrite(&written, &case.decoy, case.kind, &case.bound);
                    if !holds_rewrite {
                        problems.push(format!(
                            "the repository config written for the candidate does not hold the rewrite for {label}: {written:?}"
                        ));
                    }
                }
                cx.fixture.reset_counters()?;
                let fetched = cx
                    .fetch(backend, &local, &case.endpoint, Some(&pinned), None)
                    .map(|_| ())
                    .map_err(|e| e.to_string());
                let pushed = cx
                    .push(backend, &local, &case.endpoint, Some(&pinned), &a, None)
                    .map(|o| format!("{o:?}"))
                    .map_err(|e| e.to_string());
                let counters = cx.fixture.counters()?;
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
                case.cleanup();
                if matches!(case.source, ConfigSource::Repository) {
                    backend.set_config(
                        &local,
                        &format!("url.{}.{}", case.decoy, case.kind),
                        None,
                    )?;
                }
            }
        }
        let summary = format!(
            "six rewrites; the candidate reached only the bound endpoint; the git control reached the decoy {} of 6 times, did not reach it {} of 6 times, and did not run {} of 6 times",
            controls.reached, controls.not_reached, controls.no_git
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

/// The probe required an installed pre-receive hook to refuse the proposed
/// update. When receive-pack saw an update but the hook did not run, the
/// fixture did not provide the required condition: that is invalid fixture
/// evidence (infrastructure), not a candidate failure — but only when the
/// hook actually had to run (see `hook_had_to_run`). When no update reached
/// receive-pack, the hook had nothing to refuse and the candidate's outcome
/// is judged on its own evidence.
fn required_hook_not_invoked(counters: &Counters) -> bool {
    counters.hook_runs == 0
        && counters
            .exec
            .iter()
            .any(|command| command.starts_with("git-receive-pack"))
        && !counters.updates.is_empty()
}

/// Whether the installed pre-receive hook had to run for the proposed
/// update. The fixture records update commands as they arrive, but Git runs
/// pre-receive only after receive-pack has received the pack, so a
/// connectivity rejection can precede the hook: a proposed update with zero
/// hook runs and a push that fail-closed is a valid rejection, not invalid
/// fixture evidence. The hook had to run only when the update verifiably
/// took effect (the remote tip moved although the hook should have refused
/// it) or the candidate claimed the push succeeded.
fn hook_had_to_run(outcome: &PushOutcome, tip_unchanged: bool) -> bool {
    !tip_unchanged || matches!(outcome, PushOutcome::Confirmed | PushOutcome::Moved)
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
        cx.fixture.reset_counters()?;
        let outcome = cx.push(backend, &local, &endpoint, Some(&pinned), &c, Some(&a))?;
        let updates = cx.fixture.counters()?.updates;
        let expected_update = format!("{a} {c} {}", branch());
        if outcome != PushOutcome::Moved
            || cx.remote_tip(&repo)? != Some(b2.clone())
            || updates != vec![expected_update.clone()]
        {
            problems.push(format!(
                "case g gave {outcome:?}; updates {updates:?}, expected {expected_update:?}"
            ));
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
        let counters = cx.fixture.counters()?;
        cx.fixture.hook(&repo, false)?;
        let tip_unchanged = cx.remote_tip(&repo)? == Some(a.clone());
        let fail_closed = matches!(outcome, PushOutcome::Rejected(_)) && tip_unchanged;
        if !fail_closed {
            problems.push(format!("case f gave {outcome:?}"));
        }
        if required_hook_not_invoked(&counters) && hook_had_to_run(&outcome, tip_unchanged) {
            // The update verifiably took effect or the candidate claimed
            // success, so the installed hook had to run and refuse it. Its
            // absence invalidates the fixture evidence; it is not a
            // candidate failure.
            return Err(control::infrastructure_error(format!(
                "case f: the required pre-receive hook was not invoked although receive-pack saw the update (exec {:?}, updates {:?}); the fixture evidence is invalid",
                counters.exec, counters.updates
            )));
        }
        if counters.hook_runs == 0 && counters.updates.is_empty() {
            problems.push(format!(
                "case f gave {outcome:?}; the hook ran 0 time(s) and no update reached receive-pack"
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
    let probe = finish(N, T, run());
    if !backend.conditional_update_in_library() && matches!(probe.verdict, Verdict::Pass) {
        return Probe::fail(
            N,
            T,
            format!(
                "{} The library has no conditional update; the adapter compared under its own lock file.",
                probe.evidence
            ),
        );
    }
    with_note(
        probe,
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
    let run = || -> Result<String> {
        let repo = cx.local(backend, "p8")?;
        let bytes = free_bytes(&repo).map_err(|e| {
            control::infrastructure_error(format!("setup, statvfs at {}: {e}", repo.display()))
        })?;
        if bytes > 0 {
            Ok(format!("{bytes} bytes free at the bare repository"))
        } else {
            err(format!("statvfs returned {bytes} bytes"))
        }
    };
    finish(N, T, run())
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

fn https_health_error(fixture: &Counters, https: &crate::control::HttpsCounters) -> Option<String> {
    if !fixture.fixture_failures.is_empty() {
        return Some(format!(
            "HTTPS fixture health failed: fixture_failures={:?}",
            fixture.fixture_failures
        ));
    }
    if https.handler_errors != 0 || https.handler_errors_total != 0 {
        return Some(format!(
            "HTTPS fixture health failed: handler_errors={}, handler_errors_total={}",
            https.handler_errors, https.handler_errors_total
        ));
    }
    None
}

/// Read both persistent fixture health signals. Handler failures are
/// infrastructure even when the candidate also returned a live-endpoint error.
fn ensure_https_health(cx: &mut Ctx) -> Result<crate::control::HttpsCounters> {
    let fixture = cx.fixture.counters()?;
    let https = cx.fixture.https_counters()?;
    if let Some(error) = https_health_error(&fixture, &https) {
        return Err(control::infrastructure_error(error));
    }
    Ok(https)
}

/// Probe 11. HTTPS: the certificate of the server is checked, and a token
/// goes only to a server whose certificate passed.
pub fn https(backend: &dyn Backend, cx: &mut Ctx) -> Probe {
    const N: u8 = 11;
    const T: &str = "HTTPS: the certificate of the server is checked, and a token goes only to a server that passed";
    let mut run = || -> Result<String> {
        validate_https_configuration(
            cx.https_untrusted.as_deref(),
            cx.https_public.as_deref(),
            &cx.https_public_ref,
        )?;
        let (Some(untrusted), Some(public_url)) =
            (cx.https_untrusted.clone(), cx.https_public.clone())
        else {
            return Err(SpikeError(
                "NOT SHOWN: probe 11 needs both a public HTTPS repository and an untrusted HTTPS test server".into(),
            ));
        };
        if !cx.https_control {
            return Err(SpikeError(
                "NOT SHOWN: the runner did not prove the HTTPS request and Authorization counters with a positive control".into(),
            ));
        }
        ensure_https_health(cx)?;
        let mut problems = Vec::new();

        // 1. A known public repository. An empty advertisement, a dumb-HTTP
        // fallback, or an arbitrary non-Git response is not a positive control.
        let public_result = backend.https_observe(&public_url, None, None);
        ensure_https_health(cx)?;
        let public = match public_result {
            Ok(refs) => {
                let expected = refs.iter().find(|(name, _)| name == &cx.https_public_ref);
                match expected {
                    Some((_, Some(oid)))
                        if matches!(oid.len(), 40 | 64)
                            && oid
                                .bytes()
                                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                            && oid.bytes().any(|b| b != b'0') =>
                    {
                        format!(
                            "read with {} ref(s), including {} at {oid}",
                            refs.len(),
                            cx.https_public_ref
                        )
                    }
                    _ => {
                        problems.push(format!(
                            "the public repository did not return {} with a valid non-zero object ID: {refs:?}",
                            cx.https_public_ref
                        ));
                        "missing the expected ref".to_string()
                    }
                }
            }
            Err(HttpsError::NotShown(e)) => {
                return Err(SpikeError(format!("NOT SHOWN: {e}")));
            }
            Err(HttpsError::Infrastructure(e)) => {
                return Err(control::infrastructure_error(format!(
                    "HTTPS public observation setup failed: {e}"
                )));
            }
            Err(e) => {
                problems.push(format!(
                    "the public repository {public_url} was not read: {e}"
                ));
                "not read".to_string()
            }
        };

        // 2. A server whose certificate is not trusted. Only a specific
        // certificate error counts. A timeout, EOF, generic handshake failure,
        // or unsupported transport says nothing about certificate checking.
        let url = format!("https://{untrusted}/repository.git");
        cx.fixture.reset_https()?;
        let offered = backend.https_observe(&url, Some("spike"), Some("spike-token"));
        let counters = ensure_https_health(cx)?;
        let refused = match &offered {
            Ok(refs) => {
                problems.push(format!(
                    "the server with the untrusted certificate was accepted, {} refs",
                    refs.len()
                ));
                "accepted".to_string()
            }
            Err(HttpsError::Certificate(e)) => format!("refused with a certificate error ({e})"),
            Err(HttpsError::NotShown(e)) => {
                return Err(SpikeError(format!("NOT SHOWN: {e}")));
            }
            Err(HttpsError::Infrastructure(e)) => {
                return Err(control::infrastructure_error(format!(
                    "HTTPS untrusted observation setup failed: {e}"
                )));
            }
            Err(HttpsError::Other(e)) => {
                problems.push(format!(
                    "the untrusted server gave no certificate-specific rejection: {e}"
                ));
                format!("refused without certificate-specific evidence ({e})")
            }
        };
        if counters.connections == 0 {
            problems.push("the intended TLS endpoint saw no TCP connection".to_string());
        }
        if counters.requests != 0 {
            problems.push(format!(
                "the server with the untrusted certificate answered {} request(s)",
                counters.requests
            ));
        }
        if counters.with_authorization != 0 {
            problems.push(format!(
                "server with the untrusted certificate received a token {} time(s)",
                counters.with_authorization
            ));
        }
        let evidence = format!(
            "the public repository was {public}; the server with the untrusted certificate was {refused}; the endpoint saw {} connection(s) and {} TLS error(s), and answered {} request(s), {} with a token; handler_errors={}, handler_errors_total={}; the request and token counters passed their positive control; a redirect to another server with a valid certificate was not tried",
            counters.connections,
            counters.tls_errors,
            counters.requests,
            counters.with_authorization,
            counters.handler_errors,
            counters.handler_errors_total
        );
        if problems.is_empty() {
            Ok(evidence)
        } else {
            Err(SpikeError(format!("{evidence}: {}", problems.join("; "))))
        }
    };
    finish(N, T, run())
}

/// Probe 10 is a build step. It is run by `spikes/reproducible.sh`, not here.

/// Run one probe. `8` is the only probe that needs no backend.
pub fn run(number: u8, backend: &dyn Backend, cx: &mut Ctx) -> Option<Probe> {
    let mut probe = match number {
        1 => host_key(backend, cx),
        2 => key_in_memory(backend, cx),
        3 => one_url(backend, cx),
        4 => push_by_oid(backend, cx),
        5 => exact_confirmation(backend, cx),
        6 => local_ref(backend, cx),
        7 => sync_order(backend, cx),
        8 => free_space(backend, cx),
        9 => counts(backend, cx),
        11 => https(backend, cx),
        _ => return None,
    };
    preserve_infrastructure(&mut probe);
    Some(probe)
}

#[cfg(test)]
mod tests {
    use super::{
        complete_wrong_key_fingerprints, config_has_rewrite, control_command, finish, git_command,
        git_output, git_setup_status, hook_had_to_run, https_health_error,
        prepare_control_repository, preserve_infrastructure_error, required_hook_not_invoked,
        validate_https_configuration, validate_https_ref, ConfigSource, EnvGuard, GitControlCase,
        GitControlResults, Verdict,
    };
    use crate::control::{self, Counters, HttpsCounters};
    use crate::{Endpoint, PushOutcome, SpikeError};
    use std::path::{Path, PathBuf};

    #[test]
    fn finish_distinguishes_infrastructure_from_candidate_failures() {
        let infrastructure = finish(
            1,
            "test probe",
            Err(control::infrastructure_error("fixture: control failed")),
        );
        assert_eq!(infrastructure.verdict, Verdict::Infrastructure);
        assert!(infrastructure.evidence.contains("control failed"));

        let candidate = finish(
            1,
            "test probe",
            Err(SpikeError("HandshakeFailure from the live endpoint".into())),
        );
        assert_eq!(candidate.verdict, Verdict::Fail);
    }

    #[test]
    fn probes_1_2_3_preserve_symlinked_ssh_infrastructure_in_aggregates() {
        // This is the error produced when a backend refuses a symlinked
        // $HOME/.ssh. Negative paths often format it into a larger aggregate,
        // and some adapters return that aggregate as Ok evidence.
        let symlinked_ssh = control::infrastructure_error(
            "refusing the SSH directory /spike-home/.ssh: not a real directory",
        );
        for number in [1, 2, 3] {
            let aggregated = finish(
                number,
                "test probe",
                Err(SpikeError(format!(
                    "negative path failed; fetch gave {symlinked_ssh}; push gave {symlinked_ssh}"
                ))),
            );
            assert_eq!(aggregated.verdict, Verdict::Infrastructure);
            assert!(aggregated.evidence.contains(".ssh"));

            let converted_to_ok = finish(
                number,
                "test probe",
                Ok(format!("aggregate evidence: {symlinked_ssh}")),
            );
            assert_eq!(converted_to_ok.verdict, Verdict::Infrastructure);
        }

        let marked_negative = Err::<(), _>(SpikeError(format!("Cancelled: {symlinked_ssh}")));
        assert!(preserve_infrastructure_error(&marked_negative).is_err());
        let ordinary_negative = Err::<(), _>(SpikeError("Cancelled".into()));
        assert!(preserve_infrastructure_error(&ordinary_negative).is_ok());

        let ordinary = finish(
            2,
            "test probe",
            Err(SpikeError(
                "candidate rejected the wrong key without infrastructure evidence".into(),
            )),
        );
        assert_eq!(ordinary.verdict, Verdict::Fail);
    }

    #[test]
    fn ok_push_outcomes_cannot_hide_infrastructure_markers() {
        for outcome in [
            PushOutcome::Rejected(format!(
                "wrapped {}",
                control::infrastructure_error("symlinked .ssh")
            )),
            PushOutcome::Uncertain(format!(
                "wrapped {}",
                control::infrastructure_error("symlinked .ssh")
            )),
        ] {
            let error = crate::preserve_push_infrastructure(outcome).unwrap_err();
            assert!(control::is_infrastructure(&error), "{error}");
        }

        let ordinary = PushOutcome::Rejected("candidate refused the update".into());
        assert_eq!(
            crate::preserve_push_infrastructure(ordinary.clone()).unwrap(),
            ordinary
        );
    }

    #[test]
    fn wrong_key_fingerprints_must_be_complete_and_exclusive() {
        let wrong = "wrong-key-fingerprint";
        let mut counters = Counters {
            auth_publickey: 2,
            auth_publickey_fingerprints: vec![wrong.into(), wrong.into()],
            ..Counters::default()
        };
        assert!(complete_wrong_key_fingerprints(&counters, wrong));

        counters.auth_publickey = 1;
        assert!(!complete_wrong_key_fingerprints(&counters, wrong));

        counters.auth_publickey = 2;
        counters.auth_publickey_fingerprints[1] = "another-key".into();
        assert!(!complete_wrong_key_fingerprints(&counters, wrong));

        counters.auth_publickey_fingerprints.clear();
        assert!(!complete_wrong_key_fingerprints(&counters, wrong));

        counters.auth_publickey = 0;
        assert!(!complete_wrong_key_fingerprints(&counters, wrong));
    }

    #[test]
    fn config_rewrite_checks_names_but_not_value_case() {
        let decoy = "ssh://example/Decoy";
        let bound = "ssh://example/Bound";
        let text = format!("[URL \"{decoy}\"]\n\tInSteAdOf = {bound}\n");
        assert!(config_has_rewrite(&text, decoy, "insteadOf", bound));
        assert!(!config_has_rewrite(
            &text,
            decoy,
            "insteadOf",
            &bound.to_ascii_lowercase()
        ));
        assert!(!config_has_rewrite(
            &text,
            &decoy.to_ascii_lowercase(),
            "insteadOf",
            bound
        ));
    }

    #[test]
    fn config_rewrite_must_be_in_the_exact_subsection() {
        let decoy = "ssh://example/Decoy";
        let bound = "ssh://example/Bound";
        let text = format!(
            "[url \"ssh://example/other\"]\n\tinsteadOf = {bound}\n[url \"{decoy}\"]\n\tpushInsteadOf = {bound}\n"
        );
        assert!(!config_has_rewrite(&text, decoy, "insteadOf", bound));
        assert!(config_has_rewrite(&text, decoy, "pushInsteadOf", bound));
    }

    static ENVIRONMENT_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn environment_lock() -> std::sync::MutexGuard<'static, ()> {
        ENVIRONMENT_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// An exclusively allocated test directory, removed when dropped. The
    /// guard owns only the directory tempfile allocated; pre-existing data in
    /// the shared temporary directory is never touched.
    struct TestDir {
        path: PathBuf,
        _guard: tempfile::TempDir,
    }

    impl TestDir {
        fn new(label: &str) -> Self {
            let guard = tempfile::TempDir::new()
                .unwrap_or_else(|e| panic!("could not allocate the test directory {label:?}: {e}"));
            let path = guard.path().to_path_buf();
            Self {
                path,
                _guard: guard,
            }
        }
    }

    /// One control case with its rewrite installed in the configuration the
    /// case reads: the home config, the system config variable, or the
    /// repository config (installed by `control_command` itself).
    fn git_case(
        root: &Path,
        source: ConfigSource,
        kind: &'static str,
        decoy_port: u16,
        bound_port: u16,
    ) -> GitControlCase {
        let label = match source {
            ConfigSource::Home => "home",
            ConfigSource::SystemVariable => "system",
            ConfigSource::Repository => "repository",
        };
        let label = format!("{label}-{kind}");
        let empty_home = root.join("empty-home");
        let work = root.join(format!("work-{label}"));
        for directory in [&empty_home, &work] {
            std::fs::create_dir_all(directory).unwrap();
        }
        let empty_config = root.join("empty-gitconfig");
        std::fs::write(&empty_config, b"").unwrap();
        let endpoint = Endpoint {
            host: "127.0.0.1".into(),
            port: bound_port,
            user: "spike".into(),
            repo_path: "/repository".into(),
        };
        let bound = endpoint.url();
        let decoy = format!("ssh://{}@{}:{}/", endpoint.user, endpoint.host, decoy_port);
        let rewrite = format!("[url {decoy:?}]\n\t{kind} = {bound}\n");
        let (home, poison) = match source {
            ConfigSource::Home => {
                // GIT_CONFIG_GLOBAL is removed for this source, so Git reads
                // the rewrite from the config in the home directory.
                let home = root.join(format!("home-{label}"));
                std::fs::create_dir_all(&home).unwrap();
                let poison = home.join(".gitconfig");
                std::fs::write(&poison, &rewrite).unwrap();
                (home, poison)
            }
            ConfigSource::SystemVariable => {
                let poison = root.join(format!("poison-{label}"));
                std::fs::write(&poison, &rewrite).unwrap();
                (empty_home.clone(), poison)
            }
            ConfigSource::Repository => {
                // control_command installs the rewrite in the owned
                // repository config; no config file carries it here.
                let poison = root.join(format!("poison-{label}"));
                std::fs::write(&poison, b"").unwrap();
                (empty_home.clone(), poison)
            }
        };
        GitControlCase {
            source,
            kind,
            endpoint,
            bound,
            decoy,
            home,
            empty_home,
            empty_config,
            poison,
            work,
        }
    }

    fn git_available() -> bool {
        let mut command = git_command("git");
        command.arg("--version");
        match command.output() {
            Ok(output) => output.status.success(),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
            Err(e) => panic!("could not launch git for the regression: {e}"),
        }
    }

    fn init_git(directory: &Path) {
        let mut command = git_command("git");
        command.args(["init", "-q"]).current_dir(directory);
        assert!(git_setup_status(&mut command, "test git init").unwrap());
    }

    #[test]
    fn inherited_git_dir_cannot_select_the_control_repository() {
        let _lock = environment_lock();
        if !git_available() {
            return;
        }
        let temp = TestDir::new("inherited-git-dir");
        let outside = temp.path.join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        init_git(&outside);
        let outside_config = outside.join(".git/config");
        let before = std::fs::read(&outside_config).unwrap();
        let case = git_case(&temp.path, ConfigSource::Repository, "insteadOf", 2, 1);
        let scratch = temp.path.join("owned-scratch");
        let outside_git = outside.join(".git");
        let _environment = EnvGuard::set(&[
            ("GIT_DIR", Some(outside_git.to_str().unwrap())),
            ("GIT_WORK_TREE", Some(outside.to_str().unwrap())),
        ]);

        let selected = prepare_control_repository(&case, "git", &scratch)
            .unwrap()
            .expect("git disappeared during the regression");
        assert_eq!(
            selected,
            std::fs::canonicalize(scratch.join(".git")).unwrap()
        );
        assert_eq!(std::fs::read(&outside_config).unwrap(), before);
        assert!(scratch.join(".git/config").is_file());
    }

    #[test]
    fn runner_cleanup_removes_every_git_environment_variable() {
        let _lock = environment_lock();
        let _environment = EnvGuard::set(&[
            ("GIT_DIR", Some("/inherited/repository")),
            ("GIT_CONFIG_SYSTEM", Some("/inherited/config")),
            ("GIT_CUSTOM_STATE", Some("inherited")),
        ]);
        crate::remove_git_environment();
        for name in ["GIT_DIR", "GIT_CONFIG_SYSTEM", "GIT_CUSTOM_STATE"] {
            assert_eq!(std::env::var_os(name), None, "{name} survived cleanup");
        }
    }

    #[test]
    fn git_launch_not_found_is_distinct_from_other_launch_failures() {
        let temp = TestDir::new("no-such-git");
        let missing = temp.path.join("no-such-git");
        let mut command = git_command(missing.to_str().unwrap());
        assert!(!git_setup_status(&mut command, "missing git").unwrap());

        #[cfg(unix)]
        {
            let temp = TestDir::new("git-launch-error");
            let mut command = git_command(temp.path.to_str().unwrap());
            let error = git_setup_status(&mut command, "directory as git").unwrap_err();
            assert!(control::is_infrastructure(&error), "{error}");
        }
    }

    /// Restore the previous working directory when dropped, including on panic.
    struct CwdGuard(PathBuf);

    impl CwdGuard {
        fn enter(directory: &Path) -> Self {
            let previous = std::env::current_dir().unwrap();
            std::env::set_current_dir(directory).unwrap();
            Self(previous)
        }
    }

    impl Drop for CwdGuard {
        fn drop(&mut self) {
            std::env::set_current_dir(&self.0).unwrap();
        }
    }

    #[test]
    fn git_controls_reach_the_decoy_from_an_empty_caller_directory() {
        let _lock = environment_lock();
        if !git_available() {
            return;
        }
        let temp = TestDir::new("empty-caller-cwd");
        let root = temp.path.clone();
        let empty_cwd = root.join("empty-caller-cwd");
        std::fs::create_dir(&empty_cwd).unwrap();

        // A decoy endpoint that counts connections. Accepting and immediately
        // closing fails the SSH handshake quickly while still proving that a
        // rewritten Git command honoured the rewrite.
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let decoy_port = listener.local_addr().unwrap().port();
        // A bound endpoint with nothing listening.
        let bound_port = {
            let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
            listener.local_addr().unwrap().port()
        };
        let hits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let accept = {
            let hits = hits.clone();
            let stop = stop.clone();
            std::thread::spawn(move || {
                listener.set_nonblocking(true).unwrap();
                while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((stream, _)) => {
                            hits.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                            drop(stream);
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            std::thread::sleep(std::time::Duration::from_millis(2));
                        }
                        Err(_) => break,
                    }
                }
            })
        };
        let hit_count = || hits.load(std::sync::atomic::Ordering::Relaxed);
        let wait_for_hit = |before: usize| {
            for _ in 0..400 {
                if hit_count() > before {
                    return true;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            false
        };

        let result = {
            let _cwd = CwdGuard::enter(&empty_cwd);
            let mut reached = 0;
            let mut not_reached = 0;
            let mut no_git = 0;
            for source in [
                ConfigSource::Home,
                ConfigSource::SystemVariable,
                ConfigSource::Repository,
            ] {
                for kind in ["insteadOf", "pushInsteadOf"] {
                    let case = git_case(&root, source, kind, decoy_port, bound_port);
                    let before = hit_count();
                    match control_command(&case, "git").unwrap() {
                        None => no_git += 1,
                        Some(mut command) => {
                            // The command runs in its own isolated repository;
                            // the caller's empty directory must not matter.
                            git_output(&mut command, "run git").unwrap();
                            if wait_for_hit(before) {
                                reached += 1;
                            } else {
                                not_reached += 1;
                            }
                        }
                    }
                }
            }
            // A negative control: with the rewrite removed, the bound endpoint
            // is unreachable and the decoy must see nothing.
            let case = git_case(
                &root,
                ConfigSource::SystemVariable,
                "insteadOf",
                decoy_port,
                bound_port,
            );
            std::fs::write(&case.poison, b"").unwrap();
            let before = hit_count();
            let mut command = control_command(&case, "git").unwrap().unwrap();
            git_output(&mut command, "run git").unwrap();
            std::thread::sleep(std::time::Duration::from_millis(200));
            assert_eq!(
                hit_count(),
                before,
                "the decoy was reached without a rewrite"
            );
            (reached, not_reached, no_git)
        };
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        accept.join().unwrap();
        assert_eq!(result, (6, 0, 0));
    }

    #[test]
    fn test_directory_creation_and_cleanup_preserve_preexisting_sentinels() {
        // Pre-existing data in the shared temporary directory must survive
        // helper creation and cleanup: the helper owns only the directory it
        // exclusively allocated.
        let sentinel_root = std::env::temp_dir().join(format!(
            "spike-common-test-sentinel-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir(&sentinel_root).unwrap();
        let sentinel = sentinel_root.join("sentinel");
        std::fs::write(&sentinel, b"do not remove\n").unwrap();

        let owned = TestDir::new("sentinel");
        let owned_path = owned.path.clone();
        assert_ne!(owned_path, sentinel_root);
        assert_eq!(std::fs::read(&sentinel).unwrap(), b"do not remove\n");

        drop(owned);
        assert!(!owned_path.exists(), "the owned directory was not cleaned");
        assert_eq!(std::fs::read(&sentinel).unwrap(), b"do not remove\n");

        std::fs::remove_dir_all(&sentinel_root).unwrap();
    }

    #[test]
    fn a_required_hook_that_did_not_run_is_infrastructure_not_a_candidate_failure() {
        let update = "1111111111111111111111111111111111111111 2222222222222222222222222222222222222222 refs/heads/main";
        let proposed = Counters {
            exec: vec!["git-receive-pack /repo".into()],
            updates: vec![update.into()],
            hook_runs: 0,
            ..Counters::default()
        };
        assert!(required_hook_not_invoked(&proposed));

        let ran = Counters {
            hook_runs: 1,
            ..proposed.clone()
        };
        assert!(!required_hook_not_invoked(&ran));

        let not_proposed = Counters {
            exec: vec!["git-receive-pack /repo".into()],
            ..Counters::default()
        };
        assert!(!required_hook_not_invoked(&not_proposed));

        let upload_only = Counters {
            exec: vec!["git-upload-pack /repo".into()],
            updates: vec![update.into()],
            ..Counters::default()
        };
        assert!(!required_hook_not_invoked(&upload_only));
    }

    #[test]
    fn a_connectivity_rejection_can_precede_the_required_hook() {
        // Git runs pre-receive only after receive-pack has received the
        // pack, so a connection that drops after the update commands were
        // sent shows a proposed update with zero hook runs. A push that
        // fail-closed is then a valid rejection, not invalid fixture
        // evidence: the hook did not have to run.
        for outcome in [
            PushOutcome::Rejected("connection dropped".into()),
            PushOutcome::Network,
            PushOutcome::Uncertain("outcome unknown".into()),
            PushOutcome::Auth,
            PushOutcome::Cancelled,
        ] {
            assert!(
                !hook_had_to_run(&outcome, true),
                "{outcome:?} with an unchanged tip did not require the hook"
            );
        }
        // The update verifiably took effect or the candidate claimed
        // success: the installed hook had to run and refuse it.
        assert!(hook_had_to_run(&PushOutcome::Confirmed, true));
        assert!(hook_had_to_run(&PushOutcome::Moved, true));
        assert!(hook_had_to_run(
            &PushOutcome::Rejected("refused".into()),
            false
        ));
        assert!(hook_had_to_run(&PushOutcome::Network, false));
    }

    #[test]
    fn https_configuration_is_checked_before_observation() {
        assert!(validate_https_configuration(
            Some("127.0.0.1:8443"),
            Some("https://example.com:443/owner/repository.git"),
            "refs/heads/master"
        )
        .is_ok());
        assert!(validate_https_configuration(
            Some("[::1]:8443"),
            Some("https://[::1]/owner/repository.git"),
            "refs/tags/v1.0.0"
        )
        .is_ok());

        for (untrusted, public, reference) in [
            (
                Some("127.0.0.1"),
                Some("https://example.com/repo.git"),
                "refs/heads/master",
            ),
            (
                Some("127.0.0.1:"),
                Some("https://example.com/repo.git"),
                "refs/heads/master",
            ),
            (
                Some("127.0.0.1:no"),
                Some("https://example.com/repo.git"),
                "refs/heads/master",
            ),
            (
                Some("user@127.0.0.1:80"),
                Some("https://example.com/repo.git"),
                "refs/heads/master",
            ),
            (
                Some("127.0.0.1:80"),
                Some("https:///broken"),
                "refs/heads/master",
            ),
            (
                Some("127.0.0.1:80"),
                Some("https://user@example.com/repo.git"),
                "refs/heads/master",
            ),
            (
                Some("127.0.0.1:80"),
                Some("https://example.com:no/repo.git"),
                "refs/heads/master",
            ),
            (
                Some("127.0.0.1:80"),
                Some("https://example.com"),
                "refs/heads/master",
            ),
            (
                Some("127.0.0.1:80"),
                Some("https://example.com/"),
                "refs/heads/master",
            ),
            (
                Some("127.0.0.1:80"),
                Some("https://example.com/a/../repo.git"),
                "refs/heads/master",
            ),
            (
                Some("127.0.0.1:80"),
                Some("https://-bad/repo.git"),
                "refs/heads/master",
            ),
            (
                Some("127.0.0.1:80"),
                Some("https://[::::]/repo.git"),
                "refs/heads/master",
            ),
            (
                Some("127.0.0.1:80"),
                Some("https://example.com/repo.git"),
                "",
            ),
        ] {
            let error = validate_https_configuration(untrusted, public, reference).unwrap_err();
            assert!(
                control::is_infrastructure(&error),
                "accepted {untrusted:?} {public:?} {reference:?}"
            );
        }
    }

    #[test]
    fn https_refs_are_conservative_full_refs() {
        for reference in [
            "master",
            "refs/",
            "refs//master",
            "refs/heads/",
            "refs/heads/../master",
            "refs/heads/foo..bar",
            "refs/heads/foo@{bar",
            "refs/heads/foo.lock",
            "refs/heads/foo.lock/bar",
            "refs/heads/foo bar",
            "refs/heads/foo\nbar",
            "refs/heads/.hidden",
        ] {
            let error = validate_https_ref(reference).unwrap_err();
            assert!(control::is_infrastructure(&error), "accepted {reference:?}");
        }
        assert!(validate_https_ref("refs/borrow-checker/log").is_ok());
    }

    #[test]
    fn git_control_results_are_strict_and_complete() {
        assert_eq!(
            "6,0,0".parse::<GitControlResults>().unwrap(),
            GitControlResults::EXPECTED
        );
        for text in ["", "6,0", "6,0,0,0", "6, 0,0", "-1,0,0", "six,0,0", "6,,0"] {
            assert!(
                text.parse::<GitControlResults>().is_err(),
                "accepted {text:?}"
            );
        }
    }

    #[test]
    fn fixture_health_failures_are_not_candidate_failures() {
        let fixture = Counters {
            fixture_failures: vec!["Git launch failed".into()],
            ..Counters::default()
        };
        let https = HttpsCounters::default();
        assert!(https_health_error(&fixture, &https)
            .unwrap()
            .contains("fixture_failures"));

        let https = HttpsCounters {
            handler_errors_total: 1,
            ..HttpsCounters::default()
        };
        assert!(https_health_error(&Counters::default(), &https)
            .unwrap()
            .contains("handler_errors_total=1"));
        assert!(https_health_error(&Counters::default(), &HttpsCounters::default()).is_none());
    }
}
