//! Durable journals and repository-config state, written before the state
//! they protect changes and removed only after that state is durable.
//!
//! Journals are single-line files in the repository directory (Git's own
//! convention for in-progress operation state, e.g. `MERGE_HEAD`):
//!
//! - `borrowchecker.integrate.pending`: URL, old log tip or `-`, new log tip,
//!   fetched tip, and — when the integration bumps the local revision — the
//!   old and new version (space-separated). The version intent is journaled
//!   before the ref moves and completed before the journal is removed, so a
//!   crash cannot under-count the local revision.
//! - `borrowchecker.push.pending`: URL, expected remote tip or `-`, pushed
//!   tip (space-separated).
//! - `borrowchecker.initialize.pending`: URL, expected remote tip or `-`,
//!   proposed tip, manifest dataset ID (space-separated) — the explicit
//!   initializer's distinct journal.
//! - `borrowchecker.binding.pending`: URL, or `-` for an unbind.
//! - `borrowchecker.save.pending`: one JSON line — the durable local save
//!   transaction (old/new log tip, old/new revision, exact receipt and
//!   session intent).
//!
//! Binding state lives in the repository config under `borrowchecker.remote.url`
//! (sanitized: no passwords, tokens or keys) and `borrowchecker.remote.blocked`
//! (`dataset-mismatch`, `rewritten` or `uncertain`).

use std::path::{Path, PathBuf};

use borrowchecker_storage::StorageError;
use git2::{ObjectFormat as HashAlgo, Oid as ObjectId};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::repo::{local_error, parse_oid};
use crate::state::{Receipt, atomic_write};

pub const INTEGRATE_JOURNAL: &str = "borrowchecker.integrate.pending";
pub const PUSH_JOURNAL: &str = "borrowchecker.push.pending";
pub const INITIALIZE_JOURNAL: &str = "borrowchecker.initialize.pending";
pub const BINDING_JOURNAL: &str = "borrowchecker.binding.pending";
pub const SAVE_JOURNAL: &str = "borrowchecker.save.pending";

/// The binding-journal value marking an unbind (no URL to complete).
pub const BINDING_UNBIND: &str = "-";

pub const CONFIG_SECTION: &str = "borrowchecker";
pub const CONFIG_SUBSECTION: &str = "remote";
pub const CONFIG_REMOTE_URL: &str = "url";
pub const CONFIG_BLOCKED: &str = "blocked";

pub const BLOCKED_DATASET_MISMATCH: &str = "dataset-mismatch";
pub const BLOCKED_REWRITTEN: &str = "rewritten";
pub const BLOCKED_UNCERTAIN: &str = "uncertain";

/// An integration that has not completed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IntegrateJournal {
    pub url: String,
    pub old_tip: Option<ObjectId>,
    pub new_tip: ObjectId,
    pub fetched_tip: ObjectId,
    /// The durable version transition this integration must complete
    /// (old, new), journaled before the ref moves so a crash cannot
    /// under-count the local revision. `None` for journals written before
    /// the intent was recorded (recovered without a version completion).
    pub version: Option<(u64, u64)>,
}

/// A push whose delivery is not settled.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PushJournal {
    pub url: String,
    pub expected: Option<ObjectId>,
    pub pushed: ObjectId,
}

/// The explicit initializer's distinct journal: the expected old tip (or
/// absence), the proposed manifest-only tip, and the proposed manifest's
/// dataset ID. Zero event equality cannot confirm a manifest publication, so
/// confirmation matches the tip or a descendant retaining the exact manifest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InitializeJournal {
    pub url: String,
    pub expected: Option<ObjectId>,
    pub proposed: ObjectId,
    pub dataset_id: Uuid,
}

/// The durable local save transaction: written before the conditional log
/// ref move and removed only after the durable metadata (sidecar) is saved.
/// Recovery accepts only matching old or new states and fails closed on any
/// mismatch.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SaveJournal {
    /// Old log tip hex, or `null` for expected absence.
    pub old_tip: Option<String>,
    /// New log tip hex, or `null` when the save moves no ref (session-only).
    pub new_tip: Option<String>,
    pub old_version: u64,
    pub new_version: u64,
    /// The exact receipt intent (`null` when the save adds no receipt, e.g.
    /// an import or restore).
    pub receipt: Option<Receipt>,
    /// The exact session the new durable state must carry.
    pub new_session: Option<serde_json::Value>,
}

fn journal_path(repo_dir: &Path, name: &str) -> PathBuf {
    repo_dir.join(name)
}

fn write_journal(repo_dir: &Path, name: &str, line: &str) -> Result<(), StorageError> {
    atomic_write(
        &journal_path(repo_dir, name),
        format!("{line}\n").as_bytes(),
    )
}

fn read_journal(repo_dir: &Path, name: &str) -> Result<Option<String>, StorageError> {
    let path = journal_path(repo_dir, name);
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(StorageError::Io(e)),
    };
    let text = String::from_utf8(bytes)
        .map_err(|_| StorageError::Corrupt(format!("journal {} is not UTF-8", path.display())))?;
    let line = text.trim_end_matches('\n');
    if line.contains('\n') {
        return Err(StorageError::Corrupt(format!(
            "journal {} has multiple lines",
            path.display()
        )));
    }
    Ok(Some(line.to_string()))
}

fn remove_journal(repo_dir: &Path, name: &str) -> Result<(), StorageError> {
    match std::fs::remove_file(journal_path(repo_dir, name)) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(StorageError::Io(e)),
    }
}

/// The repository's hash algorithm, read from the repository itself — never
/// hardcoded (a journal tip is only parseable with the repo's own algo).
fn repo_algo(repo_dir: &Path) -> Result<HashAlgo, StorageError> {
    Ok(git2::Repository::open(repo_dir)
        .map_err(local_error)?
        .object_format())
}

fn parse_tip(field: &str, what: &str, algo: HashAlgo) -> Result<Option<ObjectId>, StorageError> {
    if field == "-" {
        return Ok(None);
    }
    parse_oid(algo, field)
        .map(Some)
        .map_err(|_| StorageError::Corrupt(format!("journal has an invalid {what} tip {field:?}")))
}

fn format_tip(tip: Option<ObjectId>) -> String {
    tip.map(|id| id.to_string())
        .unwrap_or_else(|| "-".to_string())
}

pub fn write_integrate_journal(
    repo_dir: &Path,
    journal: &IntegrateJournal,
) -> Result<(), StorageError> {
    let line = match journal.version {
        Some((old_version, new_version)) => format!(
            "{} {} {} {} {} {}",
            journal.url,
            format_tip(journal.old_tip),
            journal.new_tip,
            journal.fetched_tip,
            old_version,
            new_version
        ),
        None => format!(
            "{} {} {} {}",
            journal.url,
            format_tip(journal.old_tip),
            journal.new_tip,
            journal.fetched_tip
        ),
    };
    write_journal(repo_dir, INTEGRATE_JOURNAL, &line)
}

pub fn read_integrate_journal(repo_dir: &Path) -> Result<Option<IntegrateJournal>, StorageError> {
    let Some(line) = read_journal(repo_dir, INTEGRATE_JOURNAL)? else {
        return Ok(None);
    };
    let algo = repo_algo(repo_dir)?;
    let fields: Vec<&str> = line.split(' ').collect();
    if fields.len() != 4 && fields.len() != 6 {
        return Err(StorageError::Corrupt(format!(
            "integrate journal has {} fields, expected 4 or 6",
            fields.len()
        )));
    }
    let version = if fields.len() == 6 {
        let parse_version = |field: &str, what: &str| -> Result<u64, StorageError> {
            field.parse::<u64>().map_err(|_| {
                StorageError::Corrupt(format!(
                    "integrate journal has an invalid {what} version {field:?}"
                ))
            })
        };
        Some((
            parse_version(fields[4], "old")?,
            parse_version(fields[5], "new")?,
        ))
    } else {
        None
    };
    Ok(Some(IntegrateJournal {
        url: fields[0].to_string(),
        old_tip: parse_tip(fields[1], "old log", algo)?,
        new_tip: parse_tip(fields[2], "new log", algo)?
            .ok_or_else(|| StorageError::Corrupt("integrate journal new tip is -".to_string()))?,
        fetched_tip: parse_tip(fields[3], "fetched", algo)?.ok_or_else(|| {
            StorageError::Corrupt("integrate journal fetched tip is -".to_string())
        })?,
        version,
    }))
}

pub fn remove_integrate_journal(repo_dir: &Path) -> Result<(), StorageError> {
    remove_journal(repo_dir, INTEGRATE_JOURNAL)
}

pub fn write_push_journal(repo_dir: &Path, journal: &PushJournal) -> Result<(), StorageError> {
    let line = format!(
        "{} {} {}",
        journal.url,
        format_tip(journal.expected),
        journal.pushed
    );
    write_journal(repo_dir, PUSH_JOURNAL, &line)
}

pub fn read_push_journal(repo_dir: &Path) -> Result<Option<PushJournal>, StorageError> {
    let Some(line) = read_journal(repo_dir, PUSH_JOURNAL)? else {
        return Ok(None);
    };
    let algo = repo_algo(repo_dir)?;
    let fields: Vec<&str> = line.split(' ').collect();
    if fields.len() != 3 {
        return Err(StorageError::Corrupt(format!(
            "push journal has {} fields, expected 3",
            fields.len()
        )));
    }
    Ok(Some(PushJournal {
        url: fields[0].to_string(),
        expected: parse_tip(fields[1], "expected remote", algo)?,
        pushed: parse_tip(fields[2], "pushed", algo)?
            .ok_or_else(|| StorageError::Corrupt("push journal pushed tip is -".to_string()))?,
    }))
}

pub fn remove_push_journal(repo_dir: &Path) -> Result<(), StorageError> {
    remove_journal(repo_dir, PUSH_JOURNAL)
}

// ---------- the initializer's distinct journal ----------

pub fn write_initialize_journal(
    repo_dir: &Path,
    journal: &InitializeJournal,
) -> Result<(), StorageError> {
    let line = format!(
        "{} {} {} {}",
        journal.url,
        format_tip(journal.expected),
        journal.proposed,
        journal.dataset_id
    );
    write_journal(repo_dir, INITIALIZE_JOURNAL, &line)
}

pub fn read_initialize_journal(repo_dir: &Path) -> Result<Option<InitializeJournal>, StorageError> {
    let Some(line) = read_journal(repo_dir, INITIALIZE_JOURNAL)? else {
        return Ok(None);
    };
    let algo = repo_algo(repo_dir)?;
    let fields: Vec<&str> = line.split(' ').collect();
    if fields.len() != 4 {
        return Err(StorageError::Corrupt(format!(
            "initialize journal has {} fields, expected 4",
            fields.len()
        )));
    }
    let dataset_id = Uuid::parse_str(fields[3]).map_err(|_| {
        StorageError::Corrupt(format!(
            "initialize journal has an invalid dataset ID {:?}",
            fields[3]
        ))
    })?;
    Ok(Some(InitializeJournal {
        url: fields[0].to_string(),
        expected: parse_tip(fields[1], "expected remote", algo)?,
        proposed: parse_tip(fields[2], "proposed", algo)?.ok_or_else(|| {
            StorageError::Corrupt("initialize journal proposed tip is -".to_string())
        })?,
        dataset_id,
    }))
}

pub fn remove_initialize_journal(repo_dir: &Path) -> Result<(), StorageError> {
    remove_journal(repo_dir, INITIALIZE_JOURNAL)
}

// ---------- the durable local save transaction journal ----------

pub fn write_save_journal(repo_dir: &Path, journal: &SaveJournal) -> Result<(), StorageError> {
    let bytes = serde_json::to_vec(journal)
        .map_err(|e| StorageError::Corrupt(format!("save journal serialization: {e}")))?;
    atomic_write(&journal_path(repo_dir, SAVE_JOURNAL), &bytes)
}

pub fn read_save_journal(repo_dir: &Path) -> Result<Option<SaveJournal>, StorageError> {
    let path = journal_path(repo_dir, SAVE_JOURNAL);
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(StorageError::Io(e)),
    };
    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(|e| StorageError::Corrupt(format!("save journal {}: {e}", path.display())))
}

pub fn remove_save_journal(repo_dir: &Path) -> Result<(), StorageError> {
    remove_journal(repo_dir, SAVE_JOURNAL)
}

pub fn write_binding_journal(repo_dir: &Path, url: &str) -> Result<(), StorageError> {
    write_journal(repo_dir, BINDING_JOURNAL, url)
}

pub fn read_binding_journal(repo_dir: &Path) -> Result<Option<String>, StorageError> {
    read_journal(repo_dir, BINDING_JOURNAL)
}

pub fn remove_binding_journal(repo_dir: &Path) -> Result<(), StorageError> {
    remove_journal(repo_dir, BINDING_JOURNAL)
}

// ---------- repository config state ----------

fn config_path(repo_dir: &Path) -> PathBuf {
    repo_dir.join("config")
}

/// Reads one `borrowchecker.remote.*` config value. git2 is used only for
/// parsing; all writes below remain adapter-side atomic text replacements.
pub fn config_get(repo_dir: &Path, name: &str) -> Result<Option<String>, StorageError> {
    let path = config_path(repo_dir);
    let config = match git2::Config::open(&path) {
        Ok(config) => config,
        Err(e) if e.code() == git2::ErrorCode::NotFound => return Ok(None),
        Err(e) => return Err(local_error(e)),
    };
    let key = format!("{CONFIG_SECTION}.{CONFIG_SUBSECTION}.{name}");
    match config.get_string(&key) {
        Ok(value) => Ok(Some(value)),
        Err(e) if e.code() == git2::ErrorCode::NotFound => Ok(None),
        Err(e) => Err(local_error(e)),
    }
}

/// Sets or removes one `borrowchecker.remote.*` config value, rewriting the
/// config file atomically. Keeping the write adapter-side preserves the
/// journal durability and tamper-evidence rules instead of delegating them
/// to libgit2's config lock and rename behavior.
pub fn config_set(repo_dir: &Path, name: &str, value: Option<&str>) -> Result<(), StorageError> {
    let path = config_path(repo_dir);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(StorageError::Io(e)),
    };
    let new_text = match value {
        Some(value) => set_in_config(&text, CONFIG_SECTION, Some(CONFIG_SUBSECTION), name, value),
        None => remove_from_config(&text, CONFIG_SECTION, Some(CONFIG_SUBSECTION), name),
    };
    atomic_write(&path, new_text.as_bytes())
}

/// Encodes one config value as a quoted Git config string.
fn config_value(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for c in value.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            other => out.push(other),
        }
    }
    out.push('"');
    out
}

/// Returns whether one config line assigns `name`.
fn is_config_assignment(line: &str, name: &str) -> bool {
    let trimmed = line.trim_start();
    trimmed
        .split_once('=')
        .is_some_and(|(left, _)| left.trim().eq_ignore_ascii_case(name))
        || (trimmed.eq_ignore_ascii_case(name) && !trimmed.contains('='))
}

/// Sets one variable while preserving unrelated config text and comments.
fn set_in_config(
    text: &str,
    section: &str,
    subsection: Option<&str>,
    name: &str,
    value: &str,
) -> String {
    let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
    let assignment = format!("{name} = {}", config_value(value));
    let mut section_start = None;
    let mut section_end = lines.len();
    for (index, line) in lines.iter().enumerate() {
        if !line.trim_start().starts_with('[') {
            continue;
        }
        if section_start.is_some() {
            section_end = index;
            break;
        }
        let matches = parse_header(line).is_some_and(|(s, sub)| {
            s.eq_ignore_ascii_case(section) && sub.as_deref() == subsection
        });
        if matches {
            section_start = Some(index);
        }
    }

    if let Some(start) = section_start {
        let mut replaced = false;
        let mut index = start + 1;
        while index < section_end {
            if is_config_assignment(&lines[index], name) {
                if replaced {
                    lines.remove(index);
                    section_end -= 1;
                    continue;
                }
                let indent = lines[index]
                    .chars()
                    .take_while(|c| c.is_whitespace())
                    .collect::<String>();
                lines[index] = format!("{indent}{assignment}");
                replaced = true;
            }
            index += 1;
        }
        if !replaced {
            lines.insert(section_end, assignment);
        }
    } else {
        if !lines.is_empty() && !lines.last().is_some_and(|line| line.is_empty()) {
            lines.push(String::new());
        }
        match subsection {
            Some(subsection) => lines.push(format!("[{section} \"{subsection}\"]")),
            None => lines.push(format!("[{section}]")),
        }
        lines.push(assignment);
    }

    let mut out = lines.join("\n");
    out.push('\n');
    out
}

/// Removes one variable from config text without disturbing unrelated lines.
fn remove_from_config(text: &str, section: &str, subsection: Option<&str>, name: &str) -> String {
    let mut out = String::new();
    let mut in_section = false;
    for line in text.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with('[') {
            let header = parse_header(line);
            in_section = header.as_ref().is_some_and(|(s, sub)| {
                s.eq_ignore_ascii_case(section) && sub.as_deref() == subsection
            });
            out.push_str(line);
            out.push('\n');
            continue;
        }
        if in_section {
            let is_target = trimmed
                .split_once('=')
                .is_some_and(|(left, _)| left.trim().eq_ignore_ascii_case(name))
                || (trimmed.eq_ignore_ascii_case(name) && !trimmed.contains('='));
            if is_target {
                continue;
            }
        }
        out.push_str(line);
        out.push('\n');
    }
    out
}

/// `[section]` or `[section "subsection"]` of one header line.
fn parse_header(line: &str) -> Option<(String, Option<String>)> {
    let inner = line
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim();
    let (section, subsection) = match inner.split_once(' ') {
        Some((section, rest)) => {
            let rest = rest.trim();
            let quoted = rest.strip_prefix('"').and_then(|r| r.strip_suffix('"'));
            (
                section,
                quoted.map(|s| s.replace("\\\"", "\"").replace("\\\\", "\\")),
            )
        }
        None => (inner, None),
    };
    Some((section.to_ascii_lowercase(), subsection))
}

/// The bound remote URL from config, if any.
pub fn bound_url(repo_dir: &Path) -> Result<Option<String>, StorageError> {
    config_get(repo_dir, CONFIG_REMOTE_URL)
}

/// The block reason from config, if any.
pub fn blocked(repo_dir: &Path) -> Result<Option<String>, StorageError> {
    config_get(repo_dir, CONFIG_BLOCKED)
}

/// Maps a stored block reason to its storage error.
pub fn blocked_error(reason: &str) -> StorageError {
    match reason {
        BLOCKED_DATASET_MISMATCH => StorageError::DatasetMismatch,
        BLOCKED_REWRITTEN => StorageError::RemoteRewritten,
        BLOCKED_UNCERTAIN => StorageError::Uncertain,
        other => StorageError::Corrupt(format!("unknown blocked reason {other:?}")),
    }
}

/// Validates that a URL is safe to persist in config and journals: no
/// whitespace (the journal line format is space-separated) and no control
/// characters.
pub fn validate_persisted_url(url: &str) -> Result<(), StorageError> {
    if url.is_empty() || url.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(StorageError::InvalidData(format!(
            "remote URL {url:?} must be non-empty and free of whitespace"
        )));
    }
    Ok(())
}
