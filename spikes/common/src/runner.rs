//! Runs the probes against one backend and prints the result table.

use std::path::PathBuf;

use crate::control::{self, Fixture};
use crate::probes::{self, Ctx, GitControlResults, Probe, Verdict};
use crate::{Backend, Endpoint, Result};

fn parse<T: std::str::FromStr<Err: std::fmt::Display>>(text: &str) -> Result<T> {
    text.parse()
        .map_err(|e| crate::SpikeError(format!("{text} is not a number: {e}")))
}

#[derive(Debug)]
pub struct Options {
    /// Address of the control port of the fixture.
    pub control: String,
    pub host: String,
    pub ssh_port: u16,
    pub decoy_port: u16,
    pub user: String,
    pub platform: String,
    pub dir: PathBuf,
    /// Run only this probe.
    pub only: Option<u8>,
    /// `host:port` of the HTTPS test server, whose certificate is not trusted.
    pub https_untrusted: Option<String>,
    /// A public repository over HTTPS whose certificate is valid.
    pub https_public: Option<String>,
    /// The ref that the positive control must find in that repository.
    pub https_public_ref: String,
    /// The runner proved the HTTPS request and Authorization counters with a
    /// positive control before starting this candidate.
    pub https_control: bool,
    /// Run only the six host-side Git controls for probe 3.
    pub git_control_only: bool,
    /// Aggregate host-side Git control results supplied to a normal run.
    pub git_control_results: Option<GitControlResults>,
}

pub fn parse_args(app: &str) -> Result<Options> {
    parse_args_from(app, std::env::args().skip(1))
}

fn parse_args_from(app: &str, arguments: impl IntoIterator<Item = String>) -> Result<Options> {
    let mut control = None;
    let mut host = None;
    let mut ssh_port = None;
    let mut decoy_port = None;
    let mut user = Some("spike".to_string());
    let mut platform = None;
    let mut dir = None;
    let mut only = None;
    let mut https_untrusted = None;
    let mut https_public = None;
    let mut https_public_ref = "refs/heads/master".to_string();
    let mut https_control = false;
    let mut git_control_only = false;
    let mut git_control_results = None;
    let mut args = arguments.into_iter();
    let usage = format!(
        "usage: {app} --control HOST:PORT --host HOST --ssh-port N --decoy-port N [--user NAME] --platform NAME --dir DIR [--only N] [--https-untrusted HOST:PORT] [--https-public URL] [--https-public-ref REF] [--https-control-ok] [--git-control-only | --git-control-results REACHED,NOT_REACHED,NO_GIT]"
    );
    macro_rules! value {
        () => {{
            match args.next() {
                Some(v) => v,
                None => return crate::err(usage.clone()),
            }
        }};
    }
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--control" => control = Some(value!()),
            "--host" => host = Some(value!()),
            "--ssh-port" => ssh_port = Some(parse(&value!())?),
            "--decoy-port" => decoy_port = Some(parse(&value!())?),
            "--user" => user = Some(value!()),
            "--platform" => platform = Some(value!()),
            "--dir" => dir = Some(PathBuf::from(value!())),
            "--only" => only = Some(parse(&value!())?),
            "--https-untrusted" => https_untrusted = Some(value!()),
            "--https-public" => https_public = Some(value!()),
            "--https-public-ref" => https_public_ref = value!(),
            "--https-control-ok" => https_control = true,
            "--git-control-only" => git_control_only = true,
            "--git-control-results" => {
                let text = value!();
                git_control_results = Some(text.parse::<GitControlResults>().map_err(|e| {
                    control::infrastructure_error(format!(
                        "invalid --git-control-results {text:?}: {e}"
                    ))
                })?);
            }
            _ => return crate::err(usage.clone()),
        }
    }
    if let Some(number) = only {
        if !matches!(number, 1..=9 | 11) {
            return crate::err(format!(
                "unsupported probe number {number}; expected 1 through 9 or 11"
            ));
        }
    }
    if git_control_only && git_control_results.is_some() {
        return Err(control::infrastructure_error(
            "--git-control-only and --git-control-results are mutually exclusive",
        ));
    }
    if !git_control_only
        && (only == Some(11)
            || (only.is_none() && (https_untrusted.is_some() || https_public.is_some())))
    {
        probes::validate_https_configuration(
            https_untrusted.as_deref(),
            https_public.as_deref(),
            &https_public_ref,
        )?;
    }
    Ok(Options {
        control: control.ok_or_else(|| crate::SpikeError(usage.clone()))?,
        host: host.ok_or_else(|| crate::SpikeError(usage.clone()))?,
        ssh_port: ssh_port.ok_or_else(|| crate::SpikeError(usage.clone()))?,
        decoy_port: decoy_port.ok_or_else(|| crate::SpikeError(usage.clone()))?,
        user: user.unwrap(),
        platform: platform.ok_or_else(|| crate::SpikeError(usage.clone()))?,
        dir: dir.ok_or_else(|| crate::SpikeError(usage.clone()))?,
        only,
        https_untrusted,
        https_public,
        https_public_ref,
        https_control,
        git_control_only,
        git_control_results,
    })
}

/// Run the probes and print a Markdown table. Exits with code 0 when every
/// selected probe passed, 1 when a complete run had a failure, and 2 for usage,
/// infrastructure, or an incomplete run.
pub fn main_with(backend: &dyn Backend, app: &str) {
    crate::remove_git_environment();
    let options = match parse_args(app) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(2);
        }
    };
    match run(backend, &options) {
        Ok(failed) => std::process::exit(if failed { 1 } else { 0 }),
        Err(e) => {
            eprintln!("SPIKE_ERROR {} {e}", backend.name());
            std::process::exit(2);
        }
    }
}

pub fn run(backend: &dyn Backend, options: &Options) -> Result<bool> {
    // No candidate or host helper may inherit Git's repository, object, or
    // config selection. Probe 3 installs its intended config below.
    crate::remove_git_environment();

    // Probe 11 needs an HTTPS test server. It runs when the runner gave one.
    let numbers: Vec<u8> = options.only.map(|n| vec![n]).unwrap_or_else(|| {
        let mut numbers: Vec<u8> = (1..=9).collect();
        if options.https_untrusted.is_some() || options.https_public.is_some() {
            numbers.push(11);
        }
        numbers
    });
    // Reject bad HTTPS configuration only when this run actually includes
    // probe 11. Git-control helper mode and SSH-only selections do not inspect
    // irrelevant HTTPS arguments.
    if !options.git_control_only && numbers.contains(&11) {
        probes::validate_https_configuration(
            options.https_untrusted.as_deref(),
            options.https_public.as_deref(),
            &options.https_public_ref,
        )?;
    }
    if !options.git_control_only && numbers.contains(&3) {
        let results = options.git_control_results.ok_or_else(|| {
            control::infrastructure_error(
                "probe 3 requires --git-control-results from the host Git control helper",
            )
        })?;
        if results != GitControlResults::EXPECTED {
            return Err(control::infrastructure_error(format!(
                "inconsistent Git control results: got reached={} not-reached={} no-git={}; expected 6,0,0",
                results.reached, results.not_reached, results.no_git
            )));
        }
    }

    // puregit tries agent identities before its explicit key. No candidate run
    // may inherit an agent and accidentally satisfy the key probes with it.
    std::env::remove_var("SSH_AUTH_SOCK");
    std::fs::create_dir_all(&options.dir)?;
    let mut fixture = Fixture::connect(&options.control)?;
    let user_key = crate::fresh_user_key()?;
    let endpoint = Endpoint {
        host: options.host.clone(),
        port: options.ssh_port,
        user: options.user.clone(),
        repo_path: String::new(),
    };
    let mut cx = Ctx {
        fixture: &mut fixture,
        endpoint,
        decoy_port: options.decoy_port,
        user_key: &user_key,
        dir: &options.dir,
        https_untrusted: options.https_untrusted.clone(),
        https_public: options.https_public.clone(),
        https_public_ref: options.https_public_ref.clone(),
        https_control: options.https_control,
        git_control_results: options.git_control_results,
    };

    if options.git_control_only {
        // Do not print a candidate table in this mode: run.py consumes this
        // single machine-readable line and passes the counts to the target.
        let results = probes::git_controls(&mut cx)?;
        println!(
            "GIT_CONTROLS reached={} not-reached={} no-git={}",
            results.reached, results.not_reached, results.no_git
        );
        if results != GitControlResults::EXPECTED {
            return Err(control::infrastructure_error(format!(
                "host Git controls were incomplete: reached={} not-reached={} no-git={}; expected 6,0,0",
                results.reached, results.not_reached, results.no_git
            )));
        }
        return Ok(false);
    }

    let mut probes = Vec::new();
    for &number in &numbers {
        let probe = probes::run(number, backend, &mut cx);
        if let Some(p) = probe {
            probes.push(p);
        }
    }
    for probe in &mut probes {
        probes::preserve_infrastructure(probe);
    }
    print_table(backend, &options.platform, &probes);
    outcome(&numbers, &probes)
}

/// Validate a complete set of rows before interpreting its verdicts. An error
/// makes `main_with` exit 2 rather than reporting an incomplete run as a probe
/// failure or a success.
fn outcome(expected: &[u8], probes: &[Probe]) -> Result<bool> {
    if probes.is_empty() {
        return crate::err("no probes ran; refusing to report an empty run as success");
    }
    let mut problems = Vec::new();
    for number in expected {
        let rows = probes.iter().filter(|p| p.number == *number).count();
        if rows == 0 {
            problems.push(format!("missing probe row {number}"));
        } else if rows > 1 {
            problems.push(format!("duplicate probe row {number} ({rows} rows)"));
        }
    }
    for probe in probes {
        if !expected.contains(&probe.number) {
            problems.push(format!("unexpected probe row {}", probe.number));
        }
    }
    if !problems.is_empty() {
        return crate::err(format!("incomplete run: {}", problems.join("; ")));
    }
    let infrastructure: Vec<String> = probes
        .iter()
        .filter(|p| {
            matches!(p.verdict, Verdict::Infrastructure)
                || crate::has_infrastructure_marker(&p.evidence)
        })
        .map(|p| p.number.to_string())
        .collect();
    if !infrastructure.is_empty() {
        return crate::err(format!(
            "incomplete run: infrastructure failure in probe(s) {}",
            infrastructure.join(", ")
        ));
    }
    let not_shown: Vec<String> = probes
        .iter()
        .filter(|p| matches!(p.verdict, Verdict::NotShown))
        .map(|p| p.number.to_string())
        .collect();
    if !not_shown.is_empty() {
        return crate::err(format!(
            "incomplete run: probe(s) {} not shown",
            not_shown.join(", ")
        ));
    }
    Ok(probes.iter().any(|p| matches!(p.verdict, Verdict::Fail)))
}

fn print_table(backend: &dyn Backend, platform: &str, probes: &[Probe]) {
    println!();
    println!("### {} on {}", backend.name(), platform);
    println!();
    println!("| # | Probe | Result on {platform} | Evidence |");
    println!("|---|---|---|---|");
    for p in probes {
        let verdict = match p.verdict {
            Verdict::Pass => "pass",
            Verdict::Fail => "fail",
            Verdict::Infrastructure => "infrastructure",
            Verdict::NotShown => "not shown",
        };
        println!(
            "| {} | {} | {verdict} | {} |",
            p.number,
            p.title,
            p.evidence.replace('|', "/")
        );
    }
    println!();
}

#[cfg(test)]
mod tests {
    use super::{outcome, parse_args_from};
    use crate::control;
    use crate::probes::{GitControlResults, Probe, Verdict};

    fn row(number: u8, verdict: Verdict) -> Probe {
        Probe {
            number,
            title: "test probe",
            verdict,
            evidence: String::new(),
        }
    }

    #[test]
    fn complete_rows_distinguish_success_from_failure() {
        let passed = vec![row(1, Verdict::Pass), row(2, Verdict::Pass)];
        assert!(!outcome(&[1, 2], &passed).unwrap());

        let failed = vec![row(1, Verdict::Pass), row(2, Verdict::Fail)];
        assert!(outcome(&[1, 2], &failed).unwrap());
    }

    #[test]
    fn incomplete_rows_are_not_candidate_results() {
        let cases = vec![
            (vec![1], vec![]),
            (vec![1, 2], vec![row(1, Verdict::Pass)]),
            (vec![1], vec![row(1, Verdict::Pass), row(1, Verdict::Fail)]),
            (vec![1], vec![row(1, Verdict::Pass), row(2, Verdict::Pass)]),
            (vec![1], vec![row(1, Verdict::NotShown)]),
            (vec![1], vec![row(1, Verdict::Infrastructure)]),
            (
                vec![1, 2],
                vec![row(1, Verdict::Fail), row(2, Verdict::NotShown)],
            ),
            (
                vec![1, 2],
                vec![row(1, Verdict::Fail), row(2, Verdict::Infrastructure)],
            ),
        ];
        for (expected, rows) in cases {
            assert!(outcome(&expected, &rows).is_err());
        }
    }

    #[test]
    fn infrastructure_markers_in_evidence_force_the_incomplete_run_path() {
        for verdict in [Verdict::Pass, Verdict::Fail, Verdict::NotShown] {
            let mut marked = row(1, verdict);
            marked.evidence = format!(
                "aggregate evidence: {}",
                control::infrastructure_error("symlinked .ssh was refused")
            );
            assert!(
                outcome(&[1], &[marked]).is_err(),
                "marker with {verdict:?} did not take the exit-2 path"
            );
        }

        // A candidate failure is not infrastructure merely because its row has
        // a failure verdict; it needs the explicit marker.
        assert!(outcome(&[1], &[row(1, Verdict::Fail)]).unwrap());
    }

    fn arguments(extra: &[&str]) -> Vec<String> {
        [
            "--control",
            "127.0.0.1:9000",
            "--host",
            "127.0.0.1",
            "--ssh-port",
            "9001",
            "--decoy-port",
            "9002",
            "--platform",
            "test",
            "--dir",
            "/tmp/spike-test",
        ]
        .into_iter()
        .chain(extra.iter().copied())
        .map(str::to_string)
        .collect()
    }

    #[test]
    fn git_control_flags_have_an_explicit_host_interface() {
        let helper =
            parse_args_from("test", arguments(&["--git-control-only", "--only", "1"])).unwrap();
        assert!(helper.git_control_only);
        assert!(helper.git_control_results.is_none());

        let normal =
            parse_args_from("test", arguments(&["--git-control-results", "6,0,0"])).unwrap();
        assert!(!normal.git_control_only);
        assert_eq!(
            normal.git_control_results,
            Some(GitControlResults::EXPECTED)
        );

        for extra in [
            &["--git-control-results", "6,0"][..],
            &["--git-control-only", "--git-control-results", "6,0,0"][..],
        ] {
            assert!(parse_args_from("test", arguments(extra)).is_err());
        }
    }

    #[test]
    fn malformed_https_controls_are_infrastructure_errors() {
        assert!(parse_args_from(
            "test",
            arguments(&["--git-control-only", "--https-public-ref", ""])
        )
        .is_ok());
        assert!(parse_args_from(
            "test",
            arguments(&["--only", "3", "--https-public-ref", ""])
        )
        .is_ok());
        for extra in [
            &["--https-public", "https:///broken"][..],
            &[
                "--https-public",
                "https://example.com/repository.git",
                "--https-public-ref",
                "",
            ][..],
            &["--https-untrusted", "127.0.0.1"][..],
            &["--https-untrusted", "127.0.0.1:not-a-port"][..],
        ] {
            let error = parse_args_from("test", arguments(extra)).unwrap_err();
            assert!(control::is_infrastructure(&error), "accepted {extra:?}");
        }
    }
}
