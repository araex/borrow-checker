//! Discovery-phase error classification: a deterministic auth or host-key
//! refusal surfaced as a puregit Protocol/Parse error must keep its
//! deterministic classification (`Auth` / `HostKeyChanged`) instead of being
//! misreported as ambiguous discovery (`InvalidData`), so it is not retried
//! and the user sees a sign-in error.

use borrowchecker_storage::StorageError;
use borrowchecker_storage_git::transport::map_discovery;
use puregit::error::Error as E;

fn protocol(msg: &str) -> E {
    E::Protocol(msg.to_string())
}

#[test]
fn http_401_during_discovery_is_auth() {
    assert!(matches!(
        map_discovery(protocol("info/refs returned HTTP 401")),
        StorageError::Auth
    ));
}

#[test]
fn http_403_during_discovery_is_auth() {
    assert!(matches!(
        map_discovery(protocol("info/refs returned HTTP 403")),
        StorageError::Auth
    ));
}

#[test]
fn auth_text_in_protocol_error_is_auth() {
    assert!(matches!(
        map_discovery(protocol("authentication failed for user")),
        StorageError::Auth
    ));
}

#[test]
fn host_key_rejection_in_protocol_error_is_host_key_changed() {
    assert!(matches!(
        map_discovery(protocol("ssh: HostKeyRejected: key changed")),
        StorageError::HostKeyChanged
    ));
}

#[test]
fn transient_protocol_error_remains_ambiguous_discovery() {
    match map_discovery(protocol("connection reset by peer")) {
        StorageError::InvalidData(msg) => {
            assert!(
                msg.starts_with("ambiguous remote discovery"),
                "unexpected message: {msg}"
            );
        }
        other => panic!("expected ambiguous-discovery InvalidData, got {other:?}"),
    }
}

#[test]
fn parse_error_remains_ambiguous_discovery() {
    match map_discovery(E::Parse("garbage pkt-line".to_string())) {
        StorageError::InvalidData(msg) => {
            assert!(
                msg.starts_with("ambiguous remote discovery"),
                "unexpected message: {msg}"
            );
        }
        other => panic!("expected ambiguous-discovery InvalidData, got {other:?}"),
    }
}

#[test]
fn io_error_goes_through_transport_classification() {
    // Not a Protocol/Parse variant, so it delegates to transport_error: the
    // text drives the classification and it must never be the
    // ambiguous-discovery InvalidData.
    match map_discovery(E::Io("connection refused".to_string())) {
        StorageError::Network(_) | StorageError::Auth => {}
        StorageError::InvalidData(msg) => {
            assert!(
                !msg.starts_with("ambiguous remote discovery"),
                "Io error misclassified as ambiguous discovery: {msg}"
            );
            panic!("unexpected InvalidData for Io error: {msg}");
        }
        other => panic!("unexpected classification for Io error: {other:?}"),
    }
}
