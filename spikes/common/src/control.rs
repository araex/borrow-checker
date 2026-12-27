//! Client for the control port of the fixture.
//!
//! The protocol is one line per message. A request is one line. A reply is
//! one or more lines, ended by a line that holds only a dot. A reply that
//! starts with `ERR ` is an error.
//!
//! | Request | Reply |
//! |---|---|
//! | `NEW` | the path of a new empty bare repository on the host |
//! | `HOSTKEY` | the public key line of the server |
//! | `ROTATE` | the public key line the server uses from now on |
//! | `AUTH <public key line>` | `ok`. From now on, only this key authenticates. |
//! | `HOOK <repo> refuse` or `HOOK <repo> none` | `ok`. Sets or removes a refusing `pre-receive` hook. |
//! | `REFS <repo>` | one line per ref: `<ref> <oid or ->` |
//! | `MOVE <repo> <ref> <oid or ->` | `ok`. Moves the ref now. |
//! | `ARM <repo> <ref> <oid>` | `ok`. Moves the ref at the barrier of the next push. |
//! | `COUNTERS` | one line per counter: `<name> <value>` |
//! | `RESETC` | `ok`. Sets every counter to zero. |
//!
//! Counters: `auth_none`, `auth_publickey` (a key was offered, with or without a
//! signature), `auth_ok` (the server verified a signature), `auth_other` (any other
//! request, such as a password), `exec` (the commands
//! the server ran, joined by `;`), `hook_runs` (the refusing hook ran), `decoy`
//! (a connection reached the decoy port).

use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;

use crate::{Oid, Result, SpikeError};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Counters {
    pub auth_none: u64,
    pub auth_publickey: u64,
    pub auth_ok: u64,
    /// Any other request to authenticate, such as a password.
    pub auth_other: u64,
    pub exec: Vec<String>,
    pub hook_runs: u64,
    pub decoy: u64,
}

impl Counters {
    /// No attempt to authenticate and no Git command.
    pub fn quiet(&self) -> bool {
        self.auth_none == 0
            && self.auth_publickey == 0
            && self.auth_ok == 0
            && self.auth_other == 0
            && self.exec.is_empty()
    }
}

pub struct Fixture {
    stream: TcpStream,
}

impl Fixture {
    /// Connect to the control port.
    pub fn connect(address: &str) -> Result<Self> {
        let stream = TcpStream::connect(address)?;
        stream.set_nodelay(true).ok();
        Ok(Fixture { stream })
    }

    fn call(&mut self, request: &str) -> Result<Vec<String>> {
        let mut line = request.trim_end_matches('\n').to_string();
        line.push('\n');
        self.stream.write_all(line.as_bytes())?;
        self.stream.flush()?;
        let mut reader = BufReader::new(&self.stream);
        let mut out = Vec::new();
        loop {
            let mut buf = String::new();
            let n = reader.read_line(&mut buf)?;
            if n == 0 {
                return crate::err("the fixture closed the control connection");
            }
            let text = buf.trim_end_matches(['\r', '\n']);
            if text == "." {
                break;
            }
            if let Some(e) = text.strip_prefix("ERR ") {
                return Err(SpikeError(format!("fixture: {e}")));
            }
            out.push(text.to_string());
        }
        Ok(out)
    }

    fn call_ok(&mut self, request: &str) -> Result<()> {
        let reply = self.call(request)?;
        let first = reply.first().map(String::as_str).unwrap_or("");
        if first == "ok" {
            Ok(())
        } else {
            crate::err(format!("fixture answered `{first}` to `{request}`"))
        }
    }

    pub fn new_repo(&mut self) -> Result<String> {
        let reply = self.call("NEW")?;
        reply
            .first()
            .cloned()
            .ok_or_else(|| SpikeError("fixture gave no repository".into()))
    }

    pub fn host_key(&mut self) -> Result<String> {
        self.call("HOSTKEY")?
            .first()
            .cloned()
            .ok_or_else(|| SpikeError("fixture gave no host key".into()))
    }

    pub fn rotate_host_key(&mut self) -> Result<String> {
        self.call("ROTATE")?
            .first()
            .cloned()
            .ok_or_else(|| SpikeError("fixture gave no host key".into()))
    }

    pub fn authorize(&mut self, public_key: &str) -> Result<()> {
        self.call_ok(&format!("AUTH {}", public_key.trim()))
    }

    pub fn hook(&mut self, repo: &str, refuse: bool) -> Result<()> {
        self.call_ok(&format!(
            "HOOK {repo} {}",
            if refuse { "refuse" } else { "none" }
        ))
    }

    pub fn refs(&mut self, repo: &str) -> Result<Vec<(String, Option<Oid>)>> {
        let reply = self.call(&format!("REFS {repo}"))?;
        let mut refs = Vec::new();
        for line in reply {
            let (name, value) = line
                .split_once(' ')
                .ok_or_else(|| SpikeError(format!("fixture sent a bad ref line: {line}")))?;
            refs.push((
                name.to_string(),
                if value == "-" {
                    None
                } else {
                    Some(value.to_string())
                },
            ));
        }
        Ok(refs)
    }

    pub fn main_tip(&mut self, repo: &str) -> Result<Option<Oid>> {
        let name = format!("refs/heads/{}", crate::REMOTE_BRANCH);
        Ok(self
            .refs(repo)?
            .into_iter()
            .find(|(n, _)| n == &name)
            .and_then(|(_, v)| v))
    }

    pub fn move_ref(&mut self, repo: &str, name: &str, oid: Option<&str>) -> Result<()> {
        self.call_ok(&format!("MOVE {repo} {name} {}", oid.unwrap_or("-")))
    }

    pub fn arm_move(&mut self, repo: &str, name: &str, oid: &str) -> Result<()> {
        self.call_ok(&format!("ARM {repo} {name} {oid}"))
    }

    pub fn counters(&mut self) -> Result<Counters> {
        let reply = self.call("COUNTERS")?;
        let mut counters = Counters::default();
        for line in reply {
            let (name, value) = line
                .split_once(' ')
                .ok_or_else(|| SpikeError(format!("fixture sent a bad counter line: {line}")))?;
            match name {
                "exec" => {
                    counters.exec = value
                        .split(';')
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                        .collect()
                }
                "auth_none" => counters.auth_none = value.parse().unwrap_or(0),
                "auth_publickey" => counters.auth_publickey = value.parse().unwrap_or(0),
                "auth_ok" => counters.auth_ok = value.parse().unwrap_or(0),
                "auth_other" => counters.auth_other = value.parse().unwrap_or(0),
                "hook_runs" => counters.hook_runs = value.parse().unwrap_or(0),
                "decoy" => counters.decoy = value.parse().unwrap_or(0),
                _ => {}
            }
        }
        Ok(counters)
    }

    pub fn reset_counters(&mut self) -> Result<()> {
        self.call_ok("RESETC")
    }
}
