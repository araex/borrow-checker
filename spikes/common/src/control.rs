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
//! | `RESETC` | `ok`. Resets attempt evidence and forgets recorded receive-pack connections, but retains fixture failures. |
//! | `HTTPSC` | `connections N`, `tls_errors N`, `handler_errors N`, `handler_errors_total N`, `requests N`, `with_authorization N` |
//! | `HTTPSR` | `ok`. Appends a `reset` generation marker to the HTTPS test server's log. |
//!
//! Counters: `auth_none`, `auth_publickey` (a key was offered, with or without a
//! signature), `auth_key_fingerprints` (fingerprints of offered keys, joined by `;`),
//! `auth_ok` (the server verified a signature), `auth_other` (any other request, such
//! as a password), `exec` (the commands the server ran, joined by `;`), `updates`
//! (commands from the most recent receive-pack connection, joined by `;`), `hook_runs`
//! (the refusing hook ran), `decoy` (a connection reached the decoy port), and
//! `fixture_failures` (persistent sanitized fixture-internal failures, joined by `;`).
//! HTTPS counters describe accepted TCP connections, TLS handshake errors, non-TLS handler
//! failures in the current generation and across all generations, answered HTTP requests, and
//! answered requests carrying an Authorization header.

use std::collections::BTreeSet;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;
use std::time::Duration;

use crate::{Oid, Result, SpikeError};

const CONTROL_IO_TIMEOUT: Duration = Duration::from_secs(5);

/// Infrastructure classification is defined with the shared error type so
/// backends and probes use exactly the same marker and wrapping rules.
pub use crate::{
    has_infrastructure_marker, infrastructure_error, is_infrastructure,
    INFRASTRUCTURE_MARKER as INFRASTRUCTURE_PREFIX,
};

fn control_io_error(operation: &str, error: std::io::Error) -> SpikeError {
    if matches!(
        error.kind(),
        std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
    ) {
        infrastructure_error(format!("fixture control {operation} timed out: {error}"))
    } else {
        infrastructure_error(format!("fixture control {operation} failed: {error}"))
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Counters {
    pub auth_none: u64,
    pub auth_publickey: u64,
    /// Fingerprints of offered public keys, in offer order.
    pub auth_publickey_fingerprints: Vec<String>,
    pub auth_ok: u64,
    /// Any other request to authenticate, such as a password.
    pub auth_other: u64,
    pub exec: Vec<String>,
    /// `<old> <new> <ref>` commands sent on the most recent receive-pack connection.
    pub updates: Vec<String>,
    pub hook_runs: u64,
    pub decoy: u64,
    /// Fixture-internal failures that `RESETC` deliberately does not clear.
    pub fixture_failures: Vec<String>,
}

impl Counters {
    /// Record an offer and its fingerprint as one piece of evidence.
    pub fn record_publickey_offer(&mut self, fingerprint: String) {
        self.auth_publickey += 1;
        self.auth_publickey_fingerprints.push(fingerprint);
    }

    /// No attempt to authenticate and no Git command.
    pub fn quiet(&self) -> bool {
        self.auth_none == 0
            && self.auth_publickey == 0
            && self.auth_publickey_fingerprints.is_empty()
            && self.auth_ok == 0
            && self.auth_other == 0
            && self.exec.is_empty()
            && self.updates.is_empty()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HttpsCounters {
    pub connections: u64,
    pub tls_errors: u64,
    /// Non-TLS failures in the HTTP request handler in the current reset generation.
    pub handler_errors: u64,
    /// Handler failures in all reset generations, including the current one.
    pub handler_errors_total: u64,
    pub requests: u64,
    pub with_authorization: u64,
}

fn parse_auth_key_fingerprints(value: &str) -> Result<Vec<String>> {
    if value.is_empty() {
        return Ok(Vec::new());
    }
    value
        .split(';')
        .map(|fingerprint| {
            // spike_common::fingerprint returns unpadded base64 SHA-256.
            if fingerprint.len() != 43
                || !fingerprint
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'/'))
            {
                return Err(infrastructure_error(format!(
                    "fixture sent a bad auth key fingerprint `{fingerprint}`"
                )));
            }
            Ok(fingerprint.to_string())
        })
        .collect()
}

fn parse_fixture_failures(value: &str) -> Result<Vec<String>> {
    if value.is_empty() {
        return Ok(Vec::new());
    }
    value
        .split(';')
        .map(|failure| {
            if failure.is_empty()
                || failure.trim() != failure
                || failure.chars().any(char::is_control)
            {
                return Err(infrastructure_error(format!(
                    "fixture sent a bad fixture failure {failure:?}"
                )));
            }
            Ok(failure.to_string())
        })
        .collect()
}

pub struct Fixture {
    stream: TcpStream,
}

impl Fixture {
    /// Connect to the control port.
    pub fn connect(address: &str) -> Result<Self> {
        let stream = TcpStream::connect(address).map_err(|e| {
            infrastructure_error(format!(
                "cannot connect to fixture control at {address}: {e}"
            ))
        })?;
        stream.set_nodelay(true).map_err(|e| {
            infrastructure_error(format!(
                "cannot configure fixture control at {address}: {e}"
            ))
        })?;
        stream
            .set_read_timeout(Some(CONTROL_IO_TIMEOUT))
            .map_err(|e| {
                infrastructure_error(format!(
                    "cannot set fixture control read deadline at {address}: {e}"
                ))
            })?;
        stream
            .set_write_timeout(Some(CONTROL_IO_TIMEOUT))
            .map_err(|e| {
                infrastructure_error(format!(
                    "cannot set fixture control write deadline at {address}: {e}"
                ))
            })?;
        Ok(Fixture { stream })
    }

    fn call(&mut self, request: &str) -> Result<Vec<String>> {
        self.call_inner(request)
            .map_err(|e| infrastructure_error(format!("fixture control request {request:?}: {e}")))
    }

    fn call_inner(&mut self, request: &str) -> Result<Vec<String>> {
        let mut line = request.trim_end_matches('\n').to_string();
        line.push('\n');
        self.stream
            .write_all(line.as_bytes())
            .map_err(|e| control_io_error("write", e))?;
        self.stream
            .flush()
            .map_err(|e| control_io_error("flush", e))?;
        let mut reader = BufReader::new(&self.stream);
        let mut out = Vec::new();
        loop {
            let mut buf = String::new();
            let n = reader
                .read_line(&mut buf)
                .map_err(|e| control_io_error("read", e))?;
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
            Err(infrastructure_error(format!(
                "fixture answered `{first}` to `{request}`"
            )))
        }
    }

    pub fn new_repo(&mut self) -> Result<String> {
        let reply = self.call("NEW")?;
        reply
            .first()
            .cloned()
            .ok_or_else(|| infrastructure_error("fixture gave no repository in reply to NEW"))
    }

    pub fn host_key(&mut self) -> Result<String> {
        self.call("HOSTKEY")?
            .first()
            .cloned()
            .ok_or_else(|| infrastructure_error("fixture gave no host key in reply to HOSTKEY"))
    }

    pub fn rotate_host_key(&mut self) -> Result<String> {
        self.call("ROTATE")?
            .first()
            .cloned()
            .ok_or_else(|| infrastructure_error("fixture gave no host key in reply to ROTATE"))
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
            let (name, value) = line.split_once(' ').ok_or_else(|| {
                infrastructure_error(format!("fixture sent a bad ref line: {line}"))
            })?;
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
        Self::parse_counters(self.call("COUNTERS")?)
    }

    fn parse_counters(reply: Vec<String>) -> Result<Counters> {
        const REQUIRED: [&str; 10] = [
            "auth_none",
            "auth_publickey",
            "auth_key_fingerprints",
            "auth_ok",
            "auth_other",
            "exec",
            "updates",
            "hook_runs",
            "decoy",
            "fixture_failures",
        ];

        let mut counters = Counters::default();
        let mut seen = BTreeSet::new();
        let number = |name: &str, value: &str| -> Result<u64> {
            value.parse().map_err(|e| {
                infrastructure_error(format!("fixture sent a bad {name} counter `{value}`: {e}"))
            })
        };
        for line in reply {
            let (name, value) = line.split_once(' ').ok_or_else(|| {
                infrastructure_error(format!("fixture sent a bad counter line: {line}"))
            })?;
            if !seen.insert(name.to_string()) {
                return Err(infrastructure_error(format!(
                    "fixture sent duplicate counter {name}"
                )));
            }
            match name {
                "exec" => {
                    counters.exec = value
                        .split(';')
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                        .collect()
                }
                "updates" => {
                    counters.updates = if value.is_empty() {
                        Vec::new()
                    } else {
                        value
                            .split(';')
                            .map(|update| {
                                let fields: Vec<_> = update.split(' ').collect();
                                if fields.len() != 3 || fields.iter().any(|field| field.is_empty())
                                {
                                    return Err(infrastructure_error(format!(
                                        "fixture sent a bad update: {update}"
                                    )));
                                }
                                let valid_oid = |oid: &str| {
                                    matches!(oid.len(), 40 | 64)
                                        && oid.bytes().all(|byte| byte.is_ascii_hexdigit())
                                };
                                if !valid_oid(fields[0])
                                    || !valid_oid(fields[1])
                                    || fields[2].bytes().any(|byte| byte.is_ascii_control())
                                {
                                    return Err(infrastructure_error(format!(
                                        "fixture sent a bad update: {update}"
                                    )));
                                }
                                Ok(update.to_string())
                            })
                            .collect::<Result<Vec<_>>>()?
                    };
                }
                "auth_none" => counters.auth_none = number(name, value)?,
                "auth_publickey" => counters.auth_publickey = number(name, value)?,
                "auth_key_fingerprints" => {
                    counters.auth_publickey_fingerprints = parse_auth_key_fingerprints(value)?;
                }
                "auth_ok" => counters.auth_ok = number(name, value)?,
                "auth_other" => counters.auth_other = number(name, value)?,
                "hook_runs" => counters.hook_runs = number(name, value)?,
                "decoy" => counters.decoy = number(name, value)?,
                "fixture_failures" => {
                    counters.fixture_failures = parse_fixture_failures(value)?;
                }
                _ => {}
            }
        }
        for name in REQUIRED {
            if !seen.contains(name) {
                return Err(infrastructure_error(format!(
                    "fixture sent no {name} counter"
                )));
            }
        }
        let fingerprint_count = u64::try_from(counters.auth_publickey_fingerprints.len())
            .map_err(|e| infrastructure_error(format!("too many auth key fingerprints: {e}")))?;
        if counters.auth_publickey != fingerprint_count {
            return Err(infrastructure_error(format!(
                "fixture sent auth_publickey={} but {} auth key fingerprint(s)",
                counters.auth_publickey, fingerprint_count
            )));
        }
        Ok(counters)
    }

    pub fn reset_counters(&mut self) -> Result<()> {
        self.call_ok("RESETC")
    }

    /// Connections, TLS and handler failures, and requests observed by the HTTPS test server.
    pub fn https_counters(&mut self) -> Result<HttpsCounters> {
        Self::parse_https_counters(self.call("HTTPSC")?)
    }

    fn parse_https_counters(reply: Vec<String>) -> Result<HttpsCounters> {
        let value = |name: &str| -> Result<u64> {
            let prefix = format!("{name} ");
            let line = reply
                .iter()
                .find(|line| line.starts_with(&prefix))
                .ok_or_else(|| infrastructure_error(format!("fixture sent no {name}")))?;
            let value = &line[prefix.len()..];
            value.parse().map_err(|e| {
                infrastructure_error(format!("fixture sent a bad {name} counter `{value}`: {e}"))
            })
        };
        Ok(HttpsCounters {
            connections: value("connections")?,
            tls_errors: value("tls_errors")?,
            handler_errors: value("handler_errors")?,
            handler_errors_total: value("handler_errors_total")?,
            requests: value("requests")?,
            with_authorization: value("with_authorization")?,
        })
    }

    pub fn reset_https(&mut self) -> Result<()> {
        self.call_ok("HTTPSR")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auth_key_fingerprints_parse_empty_ordered_and_strictly() {
        let first = crate::fingerprint("ssh-ed25519 QUJD");
        let second = crate::fingerprint("ssh-ed25519 REVG");
        assert!(parse_auth_key_fingerprints("").unwrap().is_empty());
        assert_eq!(
            parse_auth_key_fingerprints(&format!("{first};{second}")).unwrap(),
            vec![first, second]
        );

        for malformed in [
            ";",
            "not-a-fingerprint",
            "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=",
        ] {
            assert!(
                parse_auth_key_fingerprints(malformed).is_err(),
                "accepted malformed fingerprints: {malformed:?}"
            );
        }
        assert!(parse_auth_key_fingerprints(&format!("{};", "A".repeat(43))).is_err());
    }

    #[test]
    fn quiet_rejects_recorded_auth_key_fingerprints() {
        let mut counters = Counters::default();
        assert!(counters.quiet());
        counters
            .auth_publickey_fingerprints
            .push(crate::fingerprint("ssh-ed25519 QUJD"));
        assert!(!counters.quiet());
    }

    #[test]
    fn publickey_offer_records_count_and_fingerprint_together() {
        let mut counters = Counters::default();
        let fingerprint = crate::fingerprint("ssh-ed25519 QUJD");
        counters.record_publickey_offer(fingerprint.clone());
        assert_eq!(counters.auth_publickey, 1);
        assert_eq!(counters.auth_publickey_fingerprints, vec![fingerprint]);
    }

    fn counter_reply() -> Vec<String> {
        [
            "auth_none 0",
            "auth_publickey 0",
            "auth_key_fingerprints ",
            "auth_ok 0",
            "auth_other 0",
            "exec ",
            "updates ",
            "hook_runs 0",
            "decoy 0",
            "fixture_failures ",
        ]
        .into_iter()
        .map(str::to_string)
        .collect()
    }

    #[test]
    fn missing_fingerprint_counter_is_an_infrastructure_error() {
        assert_eq!(
            Fixture::parse_counters(counter_reply()).unwrap(),
            Counters::default()
        );
        let reply = counter_reply()
            .into_iter()
            .filter(|line| !line.starts_with("auth_key_fingerprints "))
            .collect();
        let error = Fixture::parse_counters(reply).unwrap_err();
        assert!(is_infrastructure(&error));
        assert!(error.to_string().contains("auth_key_fingerprints"));
    }

    fn set_counter(reply: &mut [String], name: &str, value: &str) {
        let prefix = format!("{name} ");
        let line = reply
            .iter_mut()
            .find(|line| line.starts_with(&prefix))
            .unwrap();
        *line = format!("{prefix}{value}");
    }

    #[test]
    fn fixture_failures_are_required_and_parse_strictly() {
        let mut reply = counter_reply();
        set_counter(
            &mut reply,
            "fixture_failures",
            "Git launch failed;Git child wait failed",
        );
        assert_eq!(
            Fixture::parse_counters(reply.clone())
                .unwrap()
                .fixture_failures,
            vec!["Git launch failed", "Git child wait failed"]
        );

        for malformed in [
            ";", "one;", ";one", "one;;two", " one", "one ", "one\ntwo", "one\0two",
        ] {
            let mut reply = counter_reply();
            set_counter(&mut reply, "fixture_failures", malformed);
            let error = Fixture::parse_counters(reply).unwrap_err();
            assert!(is_infrastructure(&error));
            assert!(
                error.to_string().contains("fixture failure"),
                "unexpected error for {malformed:?}: {error}"
            );
        }

        let reply = counter_reply()
            .into_iter()
            .filter(|line| !line.starts_with("fixture_failures "))
            .collect();
        let error = Fixture::parse_counters(reply).unwrap_err();
        assert!(is_infrastructure(&error));
        assert!(error.to_string().contains("fixture_failures"));
    }

    #[test]
    fn publickey_count_must_match_the_fingerprint_evidence() {
        let mut missing = counter_reply();
        set_counter(&mut missing, "auth_publickey", "1");
        let error = Fixture::parse_counters(missing).unwrap_err();
        assert!(is_infrastructure(&error));
        assert!(error.to_string().contains("auth_publickey=1 but 0"));

        let fingerprint = crate::fingerprint("ssh-ed25519 QUJD");
        let mut extra = counter_reply();
        set_counter(&mut extra, "auth_key_fingerprints", &fingerprint);
        let error = Fixture::parse_counters(extra).unwrap_err();
        assert!(is_infrastructure(&error));
        assert!(error.to_string().contains("auth_publickey=0 but 1"));

        let mut complete = counter_reply();
        set_counter(&mut complete, "auth_publickey", "1");
        set_counter(&mut complete, "auth_key_fingerprints", &fingerprint);
        assert_eq!(
            Fixture::parse_counters(complete)
                .unwrap()
                .auth_publickey_fingerprints,
            vec![fingerprint]
        );
    }

    #[test]
    fn https_counters_include_the_cumulative_handler_error_total() {
        let reply = [
            "connections 2",
            "tls_errors 1",
            "handler_errors 3",
            "handler_errors_total 7",
            "requests 4",
            "with_authorization 2",
        ]
        .into_iter()
        .map(str::to_string)
        .collect();
        assert_eq!(
            Fixture::parse_https_counters(reply).unwrap(),
            HttpsCounters {
                connections: 2,
                tls_errors: 1,
                handler_errors: 3,
                handler_errors_total: 7,
                requests: 4,
                with_authorization: 2,
            }
        );

        let reply = [
            "connections 2",
            "tls_errors 1",
            "handler_errors 3",
            "requests 4",
            "with_authorization 2",
        ]
        .into_iter()
        .map(str::to_string)
        .collect();
        let error = Fixture::parse_https_counters(reply).unwrap_err();
        assert!(is_infrastructure(&error));
        assert!(error.to_string().contains("handler_errors_total"));
    }

    #[test]
    fn control_err_replies_are_infrastructure_errors() {
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let address = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(&stream);
            let mut request = String::new();
            reader.read_line(&mut request).unwrap();
            assert_eq!(request, "RESETC\n");
            stream.write_all(b"ERR fixture broke\n.\n").unwrap();
        });

        let mut fixture = Fixture::connect(&address.to_string()).unwrap();
        let error = fixture.reset_counters().unwrap_err();
        server.join().unwrap();
        assert!(is_infrastructure(&error));
        assert!(error.to_string().contains("fixture broke"));
    }

    #[test]
    fn control_deadlines_are_configured_and_read_timeouts_are_infrastructure() {
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let address = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream);
            let mut request = String::new();
            reader.read_line(&mut request).unwrap();
            assert_eq!(request, "RESETC\n");
            std::thread::sleep(Duration::from_millis(100));
        });

        let mut fixture = Fixture::connect(&address.to_string()).unwrap();
        assert_eq!(
            fixture.stream.read_timeout().unwrap(),
            Some(CONTROL_IO_TIMEOUT)
        );
        assert_eq!(
            fixture.stream.write_timeout().unwrap(),
            Some(CONTROL_IO_TIMEOUT)
        );
        fixture
            .stream
            .set_read_timeout(Some(Duration::from_millis(20)))
            .unwrap();
        let error = fixture.reset_counters().unwrap_err();
        server.join().unwrap();
        assert!(is_infrastructure(&error));
        assert!(error.to_string().contains("timed out"));
    }

    #[test]
    fn read_and_write_timeout_kinds_are_infrastructure_errors() {
        for operation in ["read", "write"] {
            for kind in [std::io::ErrorKind::TimedOut, std::io::ErrorKind::WouldBlock] {
                let error = control_io_error(operation, kind.into());
                assert!(is_infrastructure(&error));
                assert!(error.to_string().contains(operation));
                assert!(error.to_string().contains("timed out"));
            }
        }
    }

    #[test]
    fn closed_control_connections_are_infrastructure_errors() {
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let address = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream);
            let mut request = String::new();
            reader.read_line(&mut request).unwrap();
            assert_eq!(request, "RESETC\n");
        });

        let mut fixture = Fixture::connect(&address.to_string()).unwrap();
        let error = fixture.reset_counters().unwrap_err();
        server.join().unwrap();
        assert!(is_infrastructure(&error));
        assert!(error.to_string().contains("closed the control connection"));
    }
}
