//! Runs the probes against one backend and prints the result table.

use std::path::PathBuf;

use crate::control::Fixture;
use crate::probes::{self, Ctx, Probe, Verdict};
use crate::{Backend, Endpoint, Result};

fn parse<T: std::str::FromStr<Err: std::fmt::Display>>(text: &str) -> Result<T> {
    text.parse()
        .map_err(|e| crate::SpikeError(format!("{text} is not a number: {e}")))
}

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
}

pub fn parse_args(app: &str) -> Result<Options> {
    let mut control = None;
    let mut host = None;
    let mut ssh_port = None;
    let mut decoy_port = None;
    let mut user = Some("spike".to_string());
    let mut platform = None;
    let mut dir = None;
    let mut only = None;
    let mut args = std::env::args().skip(1);
    let usage = format!(
        "usage: {app} --control HOST:PORT --host HOST --ssh-port N --decoy-port N [--user NAME] --platform NAME --dir DIR [--only N]"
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
            _ => return crate::err(usage.clone()),
        }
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
    })
}

/// Run the probes and print a Markdown table. Exits with code 1 when a probe
/// failed on this platform.
pub fn main_with(backend: &dyn Backend, app: &str) {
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
    };
    let numbers: Vec<u8> = options
        .only
        .map(|n| vec![n])
        .unwrap_or_else(|| (1..=9).collect());
    let mut probes = Vec::new();
    for number in numbers {
        let probe = probes::run(number, backend, &mut cx);
        if let Some(p) = probe {
            probes.push(p);
        }
    }
    print_table(backend, &options.platform, &probes);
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
