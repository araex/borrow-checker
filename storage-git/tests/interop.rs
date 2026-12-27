//! Interop with the canonical git CLI: repos written by this adapter must be
//! fully readable by `git` (canonical `events/<type>/<id>.json` layout plus
//! the root `borrowchecker.json` manifest), and history written through the
//! adapter round-trips through git plumbing. Skipped when no git binary
//! exists.

mod common;

use std::path::Path;
use std::process::Command;

use borrowchecker_storage::testing;
use borrowchecker_storage::{HistoryScope, Storage};
use common::*;
use puregit::odb::ObjectDatabase as _;
use uuid::Uuid;

fn have_git() -> bool {
    Command::new("git")
        .arg("--version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("--git-dir")
        .arg(dir)
        .args(args)
        .output()
        .expect("git binary");
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

#[test]
fn adapter_repo_is_readable_by_git_cli() {
    if !have_git() {
        eprintln!("no git binary, skipping");
        return;
    }
    let dir = temp_dir("interop");
    let repo_dir = dir.join("repo");
    let storage = local_adapter(&repo_dir);
    let creator = Uuid::new_v4();
    let group = Uuid::new_v4();
    let c1 = testing::create_group_change(Uuid::new_v4(), group, creator, 0);
    let c2 = testing::create_group_change(Uuid::new_v4(), Uuid::new_v4(), creator, 1);
    storage.commit(&c1).unwrap();
    storage.commit(&c2).unwrap();

    // The log ref holds one commit per change plus the manifest metadata
    // commit; git sees the canonical layout.
    let log = git(&repo_dir, &["log", "--oneline", "refs/borrow-checker/log"]);
    assert_eq!(log.lines().count(), 3, "git log: {log}");
    let ls = git(
        &repo_dir,
        &["ls-tree", "-r", "--name-only", "refs/borrow-checker/log"],
    );
    assert!(ls.contains("borrowchecker.json"), "ls-tree: {ls}");
    for entry in c1.events.iter().chain(c2.events.iter()) {
        let path = format!("events/{}/{}.json", entry.event_type, entry.id);
        assert!(ls.contains(&path), "missing {path} in: {ls}");
    }
    // The manifest is valid JSON with the dataset identity.
    let manifest = git(
        &repo_dir,
        &["show", "refs/borrow-checker/log:borrowchecker.json"],
    );
    assert!(manifest.contains("borrowchecker.dataset"), "{manifest}");
    let loaded_manifest = storage.load().unwrap().unwrap().manifest.unwrap();
    assert!(manifest.contains(&loaded_manifest.dataset_id.to_string()));
    // An event file round-trips byte-exactly through git.
    let first = &c1.events[0];
    let blob = git(
        &repo_dir,
        &[
            "show",
            &format!(
                "refs/borrow-checker/log:events/{}/{}.json",
                first.event_type, first.id
            ),
        ],
    );
    let envelope = borrowchecker_storage::Envelope::from_entry(first).unwrap();
    assert_eq!(
        blob.as_bytes(),
        envelope.canonical_bytes(),
        "git show must return the exact canonical bytes"
    );
    // Commit messages follow the change format.
    let message = git(
        &repo_dir,
        &["log", "--format=%s", "-1", "refs/borrow-checker/log"],
    );
    assert!(message.starts_with("change "), "{message}");
    git(&repo_dir, &["fsck", "--strict"]);
    cleanup(&dir);
}

#[test]
fn git_cli_reads_synced_remote_history() {
    if !have_git() {
        eprintln!("no git binary, skipping");
        return;
    }
    let dir = temp_dir("interop-sync");
    let remote = init_remote(&dir);
    let a = bound_adapter(&dir.join("a"), &remote);
    let b = bound_adapter(&dir.join("b"), &remote);
    a.initialize_dataset().unwrap();
    b.sync().unwrap();
    let creator = Uuid::new_v4();
    let ca = testing::create_group_change(Uuid::new_v4(), Uuid::new_v4(), creator, 1);
    a.commit(&ca).unwrap();
    a.sync().unwrap();
    b.sync().unwrap();

    // git reads the remote main exactly like the adapter does.
    let ls = git(
        &remote,
        &["ls-tree", "-r", "--name-only", "refs/heads/main"],
    );
    assert!(ls.contains("borrowchecker.json"), "ls-tree: {ls}");
    for entry in &ca.events {
        let path = format!("events/{}/{}.json", entry.event_type, entry.id);
        assert!(ls.contains(&path), "missing {path} in: {ls}");
    }
    assert_eq!(
        b.read_history(HistoryScope::All).unwrap().len(),
        ca.events.len()
    );
    git(&remote, &["fsck", "--strict"]);
    cleanup(&dir);
}

#[test]
fn git_blobs_are_byte_identical_to_json_file_persistence() {
    // Cross-adapter byte equality: the JSON-file adapter persists each
    // envelope through the shared local-document codec
    // (`adapter_ops::encode_local_document` / `decode_local_document`) as
    // one JSON string of its exact canonical bytes, and the git adapter
    // persists the same bytes as blobs. The storage-json crate cannot be a
    // dev-dependency of this crate without a Cargo.lock change, so the
    // JSON-file side runs through the shared commit path and codec the
    // JsonFile adapter is built on (`adapter_ops::apply_commit`).
    let dir = temp_dir("interop-json");
    let repo_dir = dir.join("repo");
    let storage = local_adapter(&repo_dir);
    let creator = Uuid::new_v4();
    let group = Uuid::new_v4();
    let c1 = testing::create_group_change(Uuid::new_v4(), group, creator, 0);
    let mut expense = testing::entry(Uuid::new_v4(), Uuid::new_v4(), group, "expense.created");
    expense.payload = serde_json::json!({
        "amount": "12.5",
        "expense_id": Uuid::new_v4().to_string(),
        "paid_by": creator.to_string(),
    });
    expense
        .unknown
        .insert("note".to_string(), serde_json::json!("dinner"));
    let c2 = testing::change(expense.change_id, 1, vec![expense]);
    storage.commit(&c1).unwrap();
    storage.commit(&c2).unwrap();

    // The git side: per-event blob bytes keyed by event ID.
    let git_history = storage.read_history(HistoryScope::All).unwrap();
    let repo = borrowchecker_storage_git::repo::open_or_init(&repo_dir).unwrap();
    let tip =
        borrowchecker_storage_git::repo::read_ref(&repo, borrowchecker_storage_git::repo::LOG_REF)
            .unwrap()
            .unwrap();
    let entries = borrowchecker_storage_git::repo::leaf_entries(&repo, &tip).unwrap();
    let mut git_bytes: std::collections::BTreeMap<Uuid, Vec<u8>> = Default::default();
    for envelope in &git_history {
        let path = borrowchecker_storage_git::repo::event_path(envelope);
        let blob_id = entries
            .iter()
            .find(|(p, _, _)| p == &path)
            .map(|(_, _, id)| *id)
            .unwrap();
        git_bytes.insert(envelope.id(), repo.objects().read(&blob_id).unwrap().1);
    }

    // The JSON-file side: the same changes through the shared commit path,
    // persisted with the shared local-document codec.
    let mut doc = None;
    borrowchecker_storage::adapter_ops::apply_commit(&mut doc, &c1).unwrap();
    borrowchecker_storage::adapter_ops::apply_commit(&mut doc, &c2).unwrap();
    let encoded =
        borrowchecker_storage::adapter_ops::encode_local_document(doc.as_ref().unwrap()).unwrap();
    let decoded = borrowchecker_storage::adapter_ops::decode_local_document(&encoded).unwrap();

    // Same events, byte-identical content on both adapters.
    assert_eq!(decoded.history.len(), git_history.len());
    for envelope in &decoded.history {
        let git_envelope = git_history
            .iter()
            .find(|e| e.id() == envelope.id())
            .unwrap();
        assert_eq!(envelope.canonical_bytes(), git_envelope.canonical_bytes());
    }

    // The persisted JSON document carries each envelope as one string of
    // its exact canonical bytes; those strings are byte-identical to the
    // git blobs.
    let value: serde_json::Value = serde_json::from_slice(&encoded).unwrap();
    let mut json_bytes: std::collections::BTreeMap<Uuid, Vec<u8>> = Default::default();
    for item in value["history"].as_array().unwrap() {
        let text = item.as_str().unwrap();
        let envelope =
            borrowchecker_storage::Envelope::from_canonical_bytes(text.as_bytes()).unwrap();
        json_bytes.insert(envelope.id(), text.as_bytes().to_vec());
    }
    assert_eq!(git_bytes, json_bytes);
    cleanup(&dir);
}
