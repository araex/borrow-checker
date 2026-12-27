//! Interop with the canonical git CLI: repos written by this adapter must be
//! fully readable by `git`, and commits written by `git` readable by the adapter.
//! Skipped when no git binary exists.

use std::io::Write;
use std::path::Path;

use borrowchecker_storage::testing;
use borrowchecker_storage::{HistoryScope, Storage};
use borrowchecker_storage_git::{open, GitConfig};
use uuid::Uuid;

fn have_git() -> bool {
    std::process::Command::new("git")
        .arg("--version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .arg("-C")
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

fn git_stdin(dir: &Path, args: &[&str], input: &str) -> String {
    let mut child = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "git {:?} failed", args);
    String::from_utf8(out.stdout).unwrap()
}

fn adapter(repo_dir: &Path) -> borrowchecker_storage_git::GitStorage {
    open(
        GitConfig {
            repo_dir: repo_dir.to_path_buf(),
            remote_url: None,
            branch: "main".to_string(),
            author_name: "Test".to_string(),
            author_email: "test@localhost".to_string(),
            credentials: Default::default(),
        },
        testing::dummy_reducer(),
    )
    .unwrap()
}

#[test]
fn adapter_repo_is_readable_by_git_cli() {
    if !have_git() {
        eprintln!("no git binary, skipping");
        return;
    }
    let dir = std::env::temp_dir().join(format!("borrowchecker-git-interop-{}", Uuid::new_v4()));
    let repo = dir.join("repo");
    let s = adapter(&repo);

    let c1 = testing::change(Uuid::new_v4(), 0, vec![testing::entry(Uuid::new_v4(), "expense.created", None)]);
    let c2 = testing::change(Uuid::new_v4(), 1, vec![testing::entry(Uuid::new_v4(), "expense.updated", None)]);
    s.commit(&c1).unwrap();
    s.commit(&c2).unwrap();

    let log = git(&repo, &["log", "--oneline", "main"]);
    assert_eq!(log.lines().count(), 2, "git log: {log}");
    let ls = git(&repo, &["ls-tree", "-r", "--name-only", "main"]);
    assert!(ls.contains(&format!("changes/{}.json", c1.change_id)), "ls-tree: {ls}");
    assert!(ls.contains(&format!("changes/{}.json", c2.change_id)), "ls-tree: {ls}");
    let blob = git(&repo, &["show", &format!("main:changes/{}.json", c1.change_id)]);
    assert!(blob.contains(&c1.change_id.to_string()));
    git(&repo, &["fsck", "--strict"]);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn git_cli_written_commit_is_readable_by_adapter() {
    if !have_git() {
        eprintln!("no git binary, skipping");
        return;
    }
    let dir = std::env::temp_dir().join(format!("borrowchecker-git-interop2-{}", Uuid::new_v4()));
    let repo = dir.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "--bare", "."]);

    let change_id = Uuid::new_v4();
    let event_id = Uuid::new_v4();
    let by = Uuid::new_v4();
    let content = format!(
        "{{\"change_id\":\"{change_id}\",\"events\":[{{\"id\":\"{event_id}\",\"event_type\":\"ledger.created\",\"at\":\"2025-01-01T00:00:00Z\",\"by\":\"{by}\",\"previous\":[],\"payload\":{{}},\"change_id\":\"{change_id}\"}}]}}"
    );
    let tmp = dir.join("change.json");
    std::fs::write(&tmp, &content).unwrap();
    let blob_id = git(&repo, &["hash-object", "-w", tmp.to_str().unwrap()]);
    let blob_id = blob_id.trim();
    // mktree builds one level: changes/ subtree first, then the root tree.
    let sub = git_stdin(
        &repo,
        &["mktree"],
        &format!("100644 blob {blob_id}\t{change_id}.json\n"),
    );
    let tree_id = git_stdin(
        &repo,
        &["mktree"],
        &format!("040000 tree {}\tchanges\n", sub.trim()),
    );
    let tree_id = tree_id.trim();
    let commit_id = {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(&repo)
            .arg("commit-tree")
            .arg(tree_id)
            .arg("-m")
            .arg("change via cli")
            .env("GIT_AUTHOR_NAME", "CLI")
            .env("GIT_AUTHOR_EMAIL", "cli@localhost")
            .env("GIT_COMMITTER_NAME", "CLI")
            .env("GIT_COMMITTER_EMAIL", "cli@localhost")
            .output()
            .unwrap();
        assert!(out.status.success(), "commit-tree: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    };
    git(&repo, &["update-ref", "refs/heads/main", &commit_id]);

    let s = adapter(&repo);
    let loaded = s.load().unwrap().expect("doc");
    assert_eq!(loaded.version, 1);
    assert_eq!(loaded.state, serde_json::json!({ "events": 1 }));
    let history = s.read_history(HistoryScope::All).unwrap();
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].id, event_id);
    assert_eq!(history[0].change_id, change_id);

    let _ = std::fs::remove_dir_all(&dir);
}
