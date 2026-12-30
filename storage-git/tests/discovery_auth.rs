//! Discovery-phase error classification: a deterministic auth or host-key
//! refusal surfaced as a git2 error must keep its deterministic
//! classification (`Auth` / `HostKeyChanged`) instead of being misreported
//! as ambiguous discovery (`InvalidData`), so it is not retried and the
//! user sees a sign-in error. Network-class failures are retryable
//! `Network` errors; anything unclassifiable during discovery stays
//! ambiguous (`InvalidData`), never proof of absence.

use borrowchecker_storage::StorageError;
use borrowchecker_storage_git::transport::{
    HOST_KEY_MISMATCH_MARKER, map_discovery, transport_error,
};
use git2::{Error as E, ErrorClass, ErrorCode};

fn net(msg: &str) -> E {
    E::new(ErrorCode::GenericError, ErrorClass::Net, msg)
}

#[test]
fn http_401_during_discovery_is_auth() {
    assert!(matches!(
        map_discovery(net("info/refs returned HTTP 401")),
        StorageError::Auth
    ));
}

#[test]
fn http_403_during_discovery_is_auth() {
    assert!(matches!(
        map_discovery(net("info/refs returned HTTP 403")),
        StorageError::Auth
    ));
}

#[test]
fn auth_error_code_is_auth() {
    assert!(matches!(
        map_discovery(E::new(
            ErrorCode::Auth,
            ErrorClass::Net,
            "authentication required"
        )),
        StorageError::Auth
    ));
}

#[test]
fn auth_text_in_error_is_auth() {
    assert!(matches!(
        map_discovery(net("authentication failed for user")),
        StorageError::Auth
    ));
}

#[test]
fn data_phase_auth_error_is_auth() {
    assert!(matches!(
        transport_error(E::new(
            ErrorCode::Auth,
            ErrorClass::Net,
            "authentication failed"
        )),
        StorageError::Auth
    ));
}

#[test]
fn host_key_marker_is_host_key_changed() {
    // The certificate callback's stable marker takes precedence over all
    // other classification, in both the discovery and the data phase.
    assert!(matches!(
        map_discovery(net(&format!(
            "{HOST_KEY_MISMATCH_MARKER}: presented host key does not match the pinned key"
        ))),
        StorageError::HostKeyChanged
    ));
    assert!(matches!(
        transport_error(E::new(
            ErrorCode::GenericError,
            ErrorClass::Ssh,
            format!("{HOST_KEY_MISMATCH_MARKER}: key changed")
        )),
        StorageError::HostKeyChanged
    ));
}

#[test]
fn host_key_text_in_error_is_host_key_changed() {
    assert!(matches!(
        map_discovery(E::new(
            ErrorCode::GenericError,
            ErrorClass::Ssh,
            "ssh: HostKeyRejected: key changed"
        )),
        StorageError::HostKeyChanged
    ));
}

#[test]
fn certificate_error_is_network_with_cause_preserved() {
    match map_discovery(E::new(
        ErrorCode::Certificate,
        ErrorClass::Ssl,
        "certificate verify failed",
    )) {
        StorageError::Network(msg) => {
            assert!(msg.contains("certificate verify failed"), "{msg}")
        }
        other => panic!("expected Network with the cause, got {other:?}"),
    }
}

#[test]
fn transient_network_error_is_retryable_network() {
    // OS/network-class failures during discovery are retryable Network
    // failures, not ambiguous discovery and never proof of absence.
    match map_discovery(E::new(
        ErrorCode::GenericError,
        ErrorClass::Os,
        "connection reset by peer",
    )) {
        StorageError::Network(_) => {}
        other => panic!("expected retryable Network, got {other:?}"),
    }
    match map_discovery(net("connection refused")) {
        StorageError::Network(_) => {}
        other => panic!("expected retryable Network, got {other:?}"),
    }
}

#[test]
fn unclassified_error_remains_ambiguous_discovery() {
    // A discovery failure that is neither auth, host-key, nor network-class
    // is ambiguous: InvalidData, never proof of absence.
    match map_discovery(E::new(
        ErrorCode::GenericError,
        ErrorClass::Odb,
        "garbage pkt-line",
    )) {
        StorageError::InvalidData(msg) => {
            assert!(
                msg.starts_with("ambiguous remote discovery"),
                "unexpected message: {msg}"
            );
        }
        other => panic!("expected ambiguous-discovery InvalidData, got {other:?}"),
    }
}
