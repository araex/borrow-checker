//! Regression tests for the vendored puregit patch: a v2 capability
//! advertisement prefixed by a v1 `# service=` banner (as GitHub's Babel
//! sends it) must still parse as v2. Parser-level, no network.

use puregit::protocol::pktline::Packet;
use puregit::protocol::v2::parse_capability_advertisement;

fn data(s: &str) -> Packet {
    Packet::Data(s.as_bytes().to_vec())
}

#[test]
fn v2_advertisement_with_v1_service_banner_is_accepted() {
    // Exactly what GitHub returns for GET info/refs?service=git-upload-pack
    // with header `Git-Protocol: version=2`.
    let packets = vec![
        data("# service=git-upload-pack\n"),
        Packet::Flush,
        data("version 2\n"),
        data("agent=git/github-41e648c30e1d-Linux\n"),
        data("ls-refs=unborn\n"),
        data("fetch=shallow filter\n"),
        Packet::Flush,
    ];
    let caps = parse_capability_advertisement(&packets).expect("banner-prefixed v2 must parse");
    assert!(caps.iter().any(|c| c.starts_with("agent=git/")));
    assert!(caps.iter().any(|c| c == "ls-refs=unborn"));
}

#[test]
fn plain_v2_advertisement_still_parses() {
    let packets = vec![
        data("version 2\n"),
        data("agent=git/2.43\n"),
        Packet::Flush,
    ];
    let caps = parse_capability_advertisement(&packets).unwrap();
    assert_eq!(caps, vec!["agent=git/2.43".to_string()]);
}

#[test]
fn v0_advertisement_still_rejected_so_caller_falls_back() {
    // v0 smart advertisement: banner + flush + `<sha> HEAD\0caps` ref line.
    // Must NOT parse as v2, so discover() falls back to parse_smart_advertisement.
    let packets = vec![
        data("# service=git-upload-pack\n"),
        Packet::Flush,
        data("4d8cdbdc83430cc1d5f894caefef6f9669b39279 HEAD\0multi_ack thin-pack\n"),
        Packet::Flush,
    ];
    assert!(parse_capability_advertisement(&packets).is_err());
}

/// Live check against a public repo (run explicitly: `cargo test -p
/// borrowchecker-storage-git --test protocol_v2_banner -- --ignored`).
#[test]
#[ignore]
fn live_https_fetch_public_repo_over_github() {
    use borrowchecker_storage::Storage;
    let dir = std::env::temp_dir().join(format!("bc-v2-live-{}", uuid::Uuid::new_v4()));
    let cfg = borrowchecker_storage_git::GitConfig {
        repo_dir: dir.clone(),
        remote_url: Some("https://github.com/araex/borrow-checker.git".to_string()),
        branch: "main".to_string(),
        author_name: "T".into(),
        author_email: "t@t".into(),
        credentials: Default::default(),
    };
    let storage = borrowchecker_storage_git::GitStorage::open(
        cfg,
        borrowchecker_storage::testing::dummy_reducer(),
    )
    .unwrap();
    // open() pulls on open when a remote is configured: the tip must be adopted.
    let repo = borrowchecker_storage_git::repo::open_or_init(&dir).unwrap();
    assert!(
        borrowchecker_storage_git::repo::head(&repo, "main").is_some(),
        "GitHub's main branch must be fetched on open"
    );
    // A second pull is then a no-op.
    assert!(!storage.pull().unwrap().remote_changed);
    let _ = std::fs::remove_dir_all(&dir);
}
