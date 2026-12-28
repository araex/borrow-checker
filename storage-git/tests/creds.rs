//! Credential and transport rules: URL validation, SSH host-key invitation
//! verification, known_hosts pinning, temporary key files, and the
//! credential-home initializer. No live network connections: transport
//! fixtures are loopback-local only.

mod common;

use std::path::Path;

use borrowchecker_storage::Storage;
use borrowchecker_storage::StorageError;
use borrowchecker_storage_git::creds::{self, HostKeyInvitation, RemoteCredentials, SshKey};
use borrowchecker_storage_git::transport::Remote;
use common::*;
use sha2::{Digest, Sha256};

fn endpoint() -> borrowchecker_storage_git::transport::SshEndpoint {
    borrowchecker_storage_git::transport::SshEndpoint {
        user: "git".to_string(),
        host: "example.com".to_string(),
        port: 22,
        path: "repo.git".to_string(),
    }
}

/// A synthetic but well-formed SSH key blob: string "ssh-ed25519" + 32 bytes.
fn key_blob() -> Vec<u8> {
    let mut blob = Vec::new();
    let algorithm = b"ssh-ed25519";
    blob.extend_from_slice(&(algorithm.len() as u32).to_be_bytes());
    blob.extend_from_slice(algorithm);
    blob.extend_from_slice(&[7u8; 32]);
    blob
}

fn invitation_for(
    endpoint: &borrowchecker_storage_git::transport::SshEndpoint,
) -> HostKeyInvitation {
    let blob = key_blob();
    HostKeyInvitation {
        host: endpoint.host.clone(),
        port: endpoint.port,
        algorithm: "ssh-ed25519".to_string(),
        public_key: format!("ssh-ed25519 {}", creds::base64_encode(&blob)),
        fingerprint: creds::base64_nopad_encode(&Sha256::digest(&blob)),
    }
}

#[test]
fn url_scheme_rules_are_enforced() {
    // Plain HTTP is unsupported.
    assert!(matches!(
        Remote::parse("http://example.com/repo.git").unwrap_err(),
        StorageError::Unsupported(_)
    ));
    // HTTPS userinfo, query and fragment are refused (credential containment).
    for url in [
        "https://user:token@example.com/repo.git",
        "https://token@example.com/repo.git",
        "https://example.com/repo.git?token=abc",
        "https://example.com/repo.git#token",
    ] {
        assert!(
            matches!(
                Remote::parse(url).unwrap_err(),
                StorageError::InvalidData(_)
            ),
            "{url} must be refused"
        );
    }
    // Unknown schemes are unsupported.
    assert!(matches!(
        Remote::parse("ftp://example.com/repo.git").unwrap_err(),
        StorageError::Unsupported(_)
    ));
    // SSH URLs parse into direct coordinates; scp-style too.
    let Remote::Ssh(ep) = Remote::parse("ssh://git@example.com:2222/repo.git").unwrap() else {
        panic!("expected ssh remote")
    };
    assert_eq!(ep.port, 2222);
    assert_eq!(ep.user, "git");
    let Remote::Ssh(ep) = Remote::parse("git@example.com:group/repo.git").unwrap() else {
        panic!("expected scp-style ssh remote")
    };
    assert_eq!(ep.port, 22);
    assert_eq!(ep.path, "group/repo.git");
    // SSH URLs with passwords are refused.
    assert!(matches!(
        Remote::parse("ssh://user:secret@example.com/repo.git").unwrap_err(),
        StorageError::InvalidData(_)
    ));
    // file:// and plain paths are local.
    assert!(matches!(
        Remote::parse("file:///tmp/repo.git").unwrap(),
        Remote::Local(_)
    ));
    assert!(matches!(
        Remote::parse("/tmp/repo.git").unwrap(),
        Remote::Local(_)
    ));
    // A clean HTTPS URL parses and sanitizes to itself.
    let remote = Remote::parse("https://example.com/repo.git").unwrap();
    assert_eq!(remote.sanitized(), "https://example.com/repo.git");
}

#[test]
fn base64_roundtrips() {
    for bytes in [
        b"".as_slice(),
        b"f".as_slice(),
        b"fo".as_slice(),
        b"foo".as_slice(),
        b"foob".as_slice(),
        b"fooba".as_slice(),
        b"foobar".as_slice(),
        &[0u8, 1, 2, 250, 251, 252, 253, 254, 255],
    ] {
        let encoded = creds::base64_encode(bytes);
        assert_eq!(creds::base64_decode(&encoded).unwrap(), bytes);
        let nopad = creds::base64_nopad_encode(bytes);
        assert_eq!(creds::base64_decode(&nopad).unwrap(), bytes);
    }
    assert!(creds::base64_decode("!!!").is_err());
}

#[test]
fn invitation_verification_checks_endpoint_algorithm_and_fingerprint() {
    let ep = endpoint();
    let invitation = invitation_for(&ep);
    let (algorithm, blob) = creds::verify_invitation(&ep, &invitation).unwrap();
    assert_eq!(algorithm, "ssh-ed25519");
    assert_eq!(blob, key_blob());

    // Host case-insensitivity is normalized.
    let mut upper = invitation.clone();
    upper.host = "EXAMPLE.com".to_string();
    assert!(creds::verify_invitation(&ep, &upper).is_ok());

    // Wrong endpoint.
    let mut wrong_host = invitation.clone();
    wrong_host.host = "evil.com".to_string();
    assert!(matches!(
        creds::verify_invitation(&ep, &wrong_host).unwrap_err(),
        StorageError::InvalidData(_)
    ));
    let mut wrong_port = invitation.clone();
    wrong_port.port = 2222;
    assert!(matches!(
        creds::verify_invitation(&ep, &wrong_port).unwrap_err(),
        StorageError::InvalidData(_)
    ));

    // Declared algorithm must match the blob.
    let mut wrong_alg = invitation.clone();
    wrong_alg.algorithm = "ssh-rsa".to_string();
    assert!(matches!(
        creds::verify_invitation(&ep, &wrong_alg).unwrap_err(),
        StorageError::InvalidData(_)
    ));

    // Fingerprint must match the decoded blob.
    let mut wrong_fp = invitation.clone();
    wrong_fp.fingerprint = creds::base64_nopad_encode(&Sha256::digest(b"other"));
    assert!(matches!(
        creds::verify_invitation(&ep, &wrong_fp).unwrap_err(),
        StorageError::InvalidData(_)
    ));

    // Malformed key line.
    let mut malformed = invitation.clone();
    malformed.public_key = "not-a-key".to_string();
    assert!(matches!(
        creds::verify_invitation(&ep, &malformed).unwrap_err(),
        StorageError::InvalidData(_)
    ));
}

#[test]
fn pin_write_and_conflict_detection() {
    let dir = temp_dir("creds-pin");
    let home = dir.join("home");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir(home.join(".ssh")).unwrap();
    let ep = endpoint();
    let invitation = invitation_for(&ep);
    let (algorithm, blob) = creds::verify_invitation(&ep, &invitation).unwrap();

    // First pin write succeeds and produces an OpenSSH-format line.
    creds::pin_host_key(&home, &ep, &algorithm, &blob).unwrap();
    let known_hosts = std::fs::read_to_string(home.join(".ssh/known_hosts")).unwrap();
    assert!(
        known_hosts.starts_with("example.com ssh-ed25519 "),
        "{known_hosts}"
    );
    assert!(creds::has_pin(&home, &ep).unwrap());

    // Re-pinning the same key is idempotent.
    creds::pin_host_key(&home, &ep, &algorithm, &blob).unwrap();

    // A conflicting key is HostKeyChanged and the existing pin is preserved.
    let other_blob = {
        let mut blob = key_blob();
        if let Some(last) = blob.last_mut() {
            *last = 9;
        }
        blob
    };
    assert!(matches!(
        creds::pin_host_key(&home, &ep, &algorithm, &other_blob).unwrap_err(),
        StorageError::HostKeyChanged
    ));
    let known_hosts_after = std::fs::read_to_string(home.join(".ssh/known_hosts")).unwrap();
    assert_eq!(
        known_hosts, known_hosts_after,
        "pin never silently replaced"
    );

    // A non-default port uses the [host]:port form.
    let ep2222 = borrowchecker_storage_git::transport::SshEndpoint {
        port: 2222,
        ..ep.clone()
    };
    creds::pin_host_key(&home, &ep2222, &algorithm, &blob).unwrap();
    let known_hosts = std::fs::read_to_string(home.join(".ssh/known_hosts")).unwrap();
    assert!(
        known_hosts.contains("[example.com]:2222 ssh-ed25519 "),
        "{known_hosts}"
    );

    // A symlinked known_hosts is refused, never followed.
    let dir2 = temp_dir("creds-pin-symlink");
    let home2 = dir2.join("home");
    std::fs::create_dir_all(home2.join(".ssh")).unwrap();
    let outside = dir2.join("outside");
    std::fs::write(&outside, b"outside\n").unwrap();
    std::os::unix::fs::symlink(&outside, home2.join(".ssh/known_hosts")).unwrap();
    assert!(creds::pin_host_key(&home2, &ep, &algorithm, &blob).is_err());
    assert_eq!(std::fs::read_to_string(&outside).unwrap(), "outside\n");
    cleanup(&dir);
    cleanup(&dir2);
}

#[test]
fn temporary_key_files_are_exclusive_0600_and_cleaned() {
    let dir = temp_dir("creds-keyfile");
    let home = dir.join("home");
    std::fs::create_dir_all(&home).unwrap();
    let key = SshKey {
        private_key: b"private key bytes\n".to_vec(),
        passphrase: None,
    };
    let path = {
        let file = creds::KeyFile::write(&home, &key).unwrap();
        let path = file.path().to_path_buf();
        assert_eq!(std::fs::read(&path).unwrap(), b"private key bytes\n");
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        path
    };
    assert!(!path.exists(), "dropping the KeyFile removes only its file");

    // Startup cleanup removes leftovers from a crash but nothing else.
    let leftover = home.join(format!("{}12345-1-1", creds::KEY_FILE_PREFIX));
    std::fs::write(&leftover, b"stale key").unwrap();
    let foreign = home.join("foreign-file");
    std::fs::write(&foreign, b"do not touch").unwrap();
    creds::cleanup_startup_keys(&home).unwrap();
    assert!(!leftover.exists());
    assert_eq!(std::fs::read_to_string(&foreign).unwrap(), "do not touch");
    cleanup(&dir);
}

#[test]
fn credential_home_initializer_sets_home_once_and_sweeps_keys() {
    let dir = temp_dir("creds-home");
    let home = dir.join("home");
    let leftover = home.join(format!("{}999-1-1", creds::KEY_FILE_PREFIX));
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(&leftover, b"stale").unwrap();

    let home_before = std::env::var_os("HOME");
    creds::initialize_credential_home(&home).unwrap();
    assert!(creds::home_is_initialized(&home));
    assert!(home.join(creds::HOME_MARKER).is_file());
    assert!(home.join(".ssh").is_dir());
    assert!(!leftover.exists(), "startup sweep removed the stale key");
    assert!(std::env::var_os("SSH_AUTH_SOCK").is_none());
    // Regression: the process HOME must NOT be repointed at the credential
    // home — that would move the app's own XDG config/data/cache paths.
    assert_eq!(
        std::env::var_os("HOME"),
        home_before,
        "HOME must stay unchanged"
    );

    // A symlinked home is refused.
    let real = dir.join("real");
    std::fs::create_dir_all(&real).unwrap();
    let link = dir.join("link");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    assert!(creds::initialize_credential_home(&link).is_err());
    cleanup(&dir);
}

#[test]
fn ssh_without_home_or_invitation_is_refused_before_connecting() {
    let dir = temp_dir("creds-refusals");
    let remote = init_remote(&dir);
    // SSH remote without a credential home: refused before any connection.
    let config = borrowchecker_storage_git::GitConfig {
        repo_dir: dir.join("repo"),
        remote_url: Some("ssh://git@example.com/repo.git".to_string()),
        credentials: RemoteCredentials::default(),
        home_dir: None,
    };
    let storage =
        borrowchecker_storage_git::open(config, borrowchecker_storage::testing::dummy_reducer())
            .unwrap();
    let report = storage.sync().unwrap();
    assert!(
        matches!(report.failure, Some(StorageError::InvalidData(_))),
        "missing credential home must be InvalidData, got {:?}",
        report.failure
    );

    // With a home but no host-key invitation and no pin: HostKeyChanged
    // (no first-contact prompt), before any connection.
    let home = dir.join("home");
    creds::initialize_credential_home(&home).unwrap();
    let config = borrowchecker_storage_git::GitConfig {
        repo_dir: dir.join("repo2"),
        remote_url: Some("ssh://git@example.com/repo.git".to_string()),
        credentials: RemoteCredentials::default(),
        home_dir: Some(home.clone()),
    };
    let storage =
        borrowchecker_storage_git::open(config, borrowchecker_storage::testing::dummy_reducer())
            .unwrap();
    let report = storage.sync().unwrap();
    assert!(
        matches!(report.failure, Some(StorageError::HostKeyChanged)),
        "missing pin must be HostKeyChanged, got {:?}",
        report.failure
    );
    let _ = remote;
    let _ = Path::new(".");
    cleanup(&dir);
}
