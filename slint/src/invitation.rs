//! Storage invitation payload: the shareable subset of the local app-state,
//! carried as a QR code from a device that already has access to a device
//! being set up (spec: features.md "QR onboarding", user-flows.md flow 9 —
//! `config.exported` / `config.imported`).
//!
//! Current shape (version 2, compact — dense QR codes scan more reliably):
//!
//! ```text
//! BC2{"b":"git","url":"https://…","token":"…","user":"…"}
//! ```
//!
//! - The `BC`-prefix carries format + version (`BC` + [`INVITATION_VERSION`]),
//!   replacing the verbose v1 `format`/`version` envelope fields.
//! - Always present: the backend tag `b` (the storage type).
//! - Storage-dependent: the remaining keys, interpreted per `b`. For `git`:
//!   `url` (required), `token` and `user` (optional, omitted when absent).
//!   Device-local fields (`repo_dir`, `home_dir`, the JSON state path) are
//!   never shared; the receiving device regenerates them on import.
//! - Version 2 carries git HTTPS remotes with a PAT only, like v1 did. SSH
//!   key material and host-key invitations are deliberately NOT exported yet
//!   (storage-git already verifies and pins `HostKeyInvitation` material when
//!   it arrives). Key material must never be serialized as JSON byte arrays
//!   (measured 3.6× inflation) — base64 or a binary section when SSH lands.
//! - Plaintext by design: the QR image is itself the secret — anyone who
//!   scans it gets access. The payload and the rendered path are never logged.
//!
//! Decoding accepts both the current compact shape and the legacy v1 envelope
//! (below), so invitations rendered before this format existed still import:
//!
//! ```json
//! {"format":"borrowchecker.storage-invitation","version":"1",
//!  "backend":"git",
//!  "config":{"remote_url":"https://…","credentials":{"https_token":"…"}}}
//! ```

use std::fmt::Write as _;

use serde_json::{Map, Value};

use crate::config::{self, BackendConfig};

/// The invitation format version this build encodes (compact `BC`-prefixed
/// shape). Bump when the payload shape changes; the decoder keeps accepting
/// older versions.
pub const INVITATION_VERSION: &str = "2";
/// The payload prefix tagging format + version: `BC` + [`INVITATION_VERSION`].
/// Keep in sync with the version constant (asserted in tests).
pub const INVITATION_PREFIX: &str = "BC2";
/// Legacy v1 envelope tags, accepted on decode only.
pub const LEGACY_FORMAT: &str = "borrowchecker.storage-invitation";
/// Legacy v1 envelope version, accepted on decode only.
pub const LEGACY_VERSION: &str = "1";

/// The QR quiet zone: modules of light border on each side, per the QR spec.
const QUIET_ZONE: usize = 4;

fn is_https(url: &str) -> bool {
    url.to_ascii_lowercase().starts_with("https://")
}

/// Would [`encode_invitation`] succeed for this app-state? Drives the invite
/// card's visibility on the storage-settings page.
pub fn is_shareable(app_state: &BackendConfig) -> bool {
    match app_state {
        BackendConfig::Git(git) => git.remote_url.as_deref().is_some_and(|url| {
            let url = url.trim();
            !url.is_empty() && is_https(url)
        }),
        BackendConfig::Json(_) => false,
    }
}

/// Encode the shareable subset of `app_state` as invitation payload bytes
/// (compact v2 shape: [`INVITATION_PREFIX`] + a flat JSON object).
///
/// Only what another device needs to open the same storage is included:
/// the remote URL and the HTTPS credentials. Device-local paths and SSH
/// material never leave the device.
pub fn encode_invitation(app_state: &BackendConfig) -> Result<Vec<u8>, String> {
    match app_state {
        BackendConfig::Git(git) => {
            let remote_url = git.remote_url.as_deref().unwrap_or("").trim();
            if remote_url.is_empty() {
                return Err("This storage has no remote to share.".to_string());
            }
            if !is_https(remote_url) {
                return Err(
                    "Only HTTPS git remotes can be shared by QR code in this version.".to_string(),
                );
            }
            let mut body = Map::new();
            body.insert("b".to_string(), Value::from("git"));
            body.insert("url".to_string(), Value::from(remote_url));
            if let Some(token) = &git.credentials.https_token {
                body.insert("token".to_string(), Value::from(token.expose()));
            }
            if let Some(user) = &git.credentials.https_user {
                body.insert("user".to_string(), Value::from(user.as_str()));
            }
            let json = serde_json::to_vec(&Value::Object(body))
                .map_err(|e| format!("Could not encode the invitation: {e}"))?;
            let mut payload = INVITATION_PREFIX.as_bytes().to_vec();
            payload.extend_from_slice(&json);
            Ok(payload)
        }
        BackendConfig::Json(_) => Err(
            "The local JSON file backend is device-local and cannot be shared by QR code."
                .to_string(),
        ),
    }
}

/// Decode and validate invitation payload bytes into a [`BackendConfig`] ready
/// for [`config::open_storage`] — the same shape the setup form produces, so
/// importing reuses the whole open/validate flow unchanged.
///
/// Dispatches on the prefix: `BC`-prefixed payloads take the compact path
/// ([`decode_compact`]); anything else is tried as the legacy v1 envelope
/// ([`decode_legacy`]).
pub fn decode_invitation(bytes: &[u8]) -> Result<BackendConfig, String> {
    if bytes.starts_with(b"BC") {
        decode_compact(bytes)
    } else {
        decode_legacy(bytes)
    }
}

/// Decode the compact shape: `BC<version>` + a flat JSON object whose `b` tag
/// selects the per-backend fields.
fn decode_compact(bytes: &[u8]) -> Result<BackendConfig, String> {
    let rest = &bytes[2..]; // strip "BC" (dispatch guarantees it)
    let digits = rest.iter().take_while(|b| b.is_ascii_digit()).count();
    if digits == 0 {
        return Err("The invitation prefix is malformed (expected BC<version>).".to_string());
    }
    let version = std::str::from_utf8(&rest[..digits]).unwrap_or("");
    if version != INVITATION_VERSION {
        return Err(format!(
            "Invitation version {version:?} is not supported (expected {INVITATION_VERSION:?})."
        ));
    }

    let value: Value = serde_json::from_slice(&rest[digits..])
        .map_err(|_| "The invitation payload is not valid JSON.".to_string())?;
    let object = value
        .as_object()
        .ok_or_else(|| "The invitation payload must be a JSON object.".to_string())?;

    let backend = object
        .get("b")
        .and_then(Value::as_str)
        .ok_or_else(|| "The invitation payload has no backend tag \"b\".".to_string())?;
    if backend != "git" {
        return Err(format!(
            "Invitation backend {backend:?} is not supported in this version."
        ));
    }

    let remote_url = object
        .get("url")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if remote_url.is_empty() {
        return Err("The invitation has no remote URL.".to_string());
    }
    if !is_https(remote_url) {
        return Err(format!(
            "Only HTTPS remotes are supported in invitation version {INVITATION_VERSION}."
        ));
    }

    // Optional credentials with strict keys: unknown fields are refused, and
    // SSH material fails loudly instead of being silently dropped.
    let mut credentials = Map::new();
    for (key, value) in object {
        match key.as_str() {
            "b" | "url" => {}
            "token" | "user" => {
                let text = value
                    .as_str()
                    .ok_or_else(|| format!("The invitation field {key:?} must be a string."))?;
                let credential_key = if key == "token" {
                    "https_token"
                } else {
                    "https_user"
                };
                credentials.insert(credential_key.to_string(), Value::from(text));
            }
            "ssh_key" | "host_key" => {
                return Err(
                    "SSH key material in invitations is not supported in this version.".to_string(),
                );
            }
            other => {
                return Err(format!("Unknown invitation field {other:?}."));
            }
        }
    }

    finish_git_setup(remote_url, credentials)
}

/// Decode the legacy v1 envelope (`format`/`version`/`backend`/`config`).
fn decode_legacy(bytes: &[u8]) -> Result<BackendConfig, String> {
    let value: Value = serde_json::from_slice(bytes)
        .map_err(|_| "The invitation payload is not valid JSON.".to_string())?;
    let object = value
        .as_object()
        .ok_or_else(|| "The invitation payload must be a JSON object.".to_string())?;

    match object.get("format").and_then(Value::as_str) {
        Some(LEGACY_FORMAT) => {}
        Some(other) => {
            return Err(format!(
                "Not a BorrowChecker storage invitation (format {other:?})."
            ));
        }
        None => return Err("The invitation payload has no format.".to_string()),
    }

    let version = object
        .get("version")
        .and_then(Value::as_str)
        .ok_or_else(|| "The invitation payload has no version.".to_string())?;
    if version != LEGACY_VERSION {
        return Err(format!(
            "Invitation version {version:?} is not supported (expected {LEGACY_VERSION:?})."
        ));
    }

    let backend = object
        .get("backend")
        .and_then(Value::as_str)
        .ok_or_else(|| "The invitation payload has no backend.".to_string())?;
    if backend != "git" {
        return Err(format!(
            "Invitation backend {backend:?} is not supported in this version."
        ));
    }

    let invite_config = object
        .get("config")
        .and_then(Value::as_object)
        .ok_or_else(|| "The invitation payload has no config object.".to_string())?;

    let remote_url = invite_config
        .get("remote_url")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if remote_url.is_empty() {
        return Err("The invitation has no remote URL.".to_string());
    }
    if !is_https(remote_url) {
        return Err(format!(
            "Only HTTPS remotes are supported in invitation version {LEGACY_VERSION}."
        ));
    }

    // Credentials are optional; v1 accepts the PAT pair only. SSH material is
    // refused explicitly so a future payload fails loudly instead of being
    // silently dropped.
    let mut credentials = Map::new();
    if let Some(value) = invite_config.get("credentials") {
        let object = value
            .as_object()
            .ok_or_else(|| "The invitation credentials must be an object.".to_string())?;
        for (key, value) in object {
            match key.as_str() {
                "https_token" | "https_user" => {
                    let text = value.as_str().ok_or_else(|| {
                        format!("The invitation credential {key:?} must be a string.")
                    })?;
                    credentials.insert(key.clone(), Value::from(text));
                }
                "ssh_key" | "host_key" => {
                    return Err(
                        "SSH key material in invitations is not supported in this version."
                            .to_string(),
                    );
                }
                other => {
                    return Err(format!("Unknown invitation credential field {other:?}."));
                }
            }
        }
    }

    finish_git_setup(remote_url, credentials)
}

/// Build the setup-form value for a git HTTPS remote and parse it into a
/// [`BackendConfig`] — the shared tail of both decode paths, so imported
/// invitations land exactly like hand-entered setup form data.
fn finish_git_setup(
    remote_url: &str,
    credentials: Map<String, Value>,
) -> Result<BackendConfig, String> {
    let mut setup = Map::new();
    setup.insert("remote_url".to_string(), Value::from(remote_url));
    if !credentials.is_empty() {
        setup.insert("credentials".to_string(), Value::Object(credentials));
    }
    config::backend_config_from_setup("git", &Value::Object(setup))
}

/// A QR code rendered as SVG path commands over a square viewbox, ready for
/// the Slint `Path` element. Dark modules are merged into horizontal runs;
/// the quiet zone is baked into the coordinates.
pub struct QrPath {
    /// SVG path commands in module units (quiet zone included).
    pub commands: String,
    /// The square viewbox size in modules (code width + 2 × quiet zone).
    pub viewbox: f32,
}

/// Render `payload` as a QR code (error correction level M) into path commands.
pub fn render_qr_path(payload: &[u8]) -> Result<QrPath, String> {
    let code = qrcode::QrCode::with_error_correction_level(payload, qrcode::EcLevel::M)
        .map_err(|_| "The invitation is too large to fit in a QR code.".to_string())?;
    let width = code.width();
    let colors = code.to_colors();
    let mut commands = String::new();
    for y in 0..width {
        let mut x = 0;
        while x < width {
            if colors[y * width + x] == qrcode::Color::Dark {
                let start = x;
                while x < width && colors[y * width + x] == qrcode::Color::Dark {
                    x += 1;
                }
                let run = x - start;
                // One subpath per horizontal run of dark modules, in module
                // units offset by the quiet zone.
                write!(
                    commands,
                    "M {} {} h {} v 1 h -{} z ",
                    start + QUIET_ZONE,
                    y + QUIET_ZONE,
                    run,
                    run
                )
                .expect("writing to a String cannot fail");
            } else {
                x += 1;
            }
        }
    }
    Ok(QrPath {
        commands,
        viewbox: (width + 2 * QUIET_ZONE) as f32,
    })
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use borrowchecker_storage_git::GitConfig;
    use borrowchecker_storage_git::creds::{RemoteCredentials, Secret, SshKey};

    use super::*;

    const HTTPS_URL: &str = "https://example.com/group/repo.git";

    fn git_app_state(extra_credentials: serde_json::Value) -> BackendConfig {
        let mut config = serde_json::json!({ "remote_url": HTTPS_URL });
        if !extra_credentials.is_null() {
            config["credentials"] = extra_credentials;
        }
        config::backend_config_from_setup("git", &config).expect("git setup config")
    }

    /// The legacy v1 envelope for the same data, built the way v1 encoders
    /// emitted it (used to prove decode compatibility and size savings).
    fn legacy_v1_payload(remote_url: &str, token: &str, user: Option<&str>) -> Vec<u8> {
        let mut credentials = serde_json::json!({ "https_token": token });
        if let Some(user) = user {
            credentials["https_user"] = serde_json::json!(user);
        }
        serde_json::to_vec(&serde_json::json!({
            "format": LEGACY_FORMAT,
            "version": LEGACY_VERSION,
            "backend": "git",
            "config": { "remote_url": remote_url, "credentials": credentials },
        }))
        .unwrap()
    }

    #[test]
    fn prefix_stays_in_sync_with_the_version() {
        assert_eq!(INVITATION_PREFIX, format!("BC{INVITATION_VERSION}"));
    }

    #[test]
    fn encode_emits_compact_v2_shape() {
        let app_state = git_app_state(serde_json::json!({
            "https_token": "test-pat",
            "https_user": "oauth2",
        }));
        let payload = encode_invitation(&app_state).expect("encode");
        assert!(
            payload.starts_with(INVITATION_PREFIX.as_bytes()),
            "payload must start with the {INVITATION_PREFIX:?} prefix"
        );

        let body = &payload[INVITATION_PREFIX.len()..];
        let value: Value = serde_json::from_slice(body).unwrap();
        assert_eq!(value["b"], "git");
        assert_eq!(value["url"], HTTPS_URL);
        assert_eq!(value["token"], "test-pat");
        assert_eq!(value["user"], "oauth2");
        // The verbose v1 envelope keys are gone, and device-local fields
        // never leave the device.
        for gone in [
            "format", "version", "backend", "config", "repo_dir", "home_dir",
        ] {
            assert!(value.get(gone).is_none(), "v2 payload keeps key {gone:?}");
        }
    }

    #[test]
    fn encode_decode_roundtrip_https_pat() {
        let app_state = git_app_state(serde_json::json!({ "https_token": "test-pat" }));
        let payload = encode_invitation(&app_state).expect("encode");

        match decode_invitation(&payload).expect("decode") {
            BackendConfig::Git(git) => {
                assert_eq!(git.remote_url.as_deref(), Some(HTTPS_URL));
                assert_eq!(
                    git.credentials.https_token.as_ref().unwrap().expose(),
                    "test-pat"
                );
                // Device-local fields are regenerated on the receiving device.
                assert_eq!(git.repo_dir, config::default_repo_dir(HTTPS_URL));
                assert_eq!(git.home_dir, Some(config::credential_home_dir()));
            }
            other => panic!("expected git backend, got {other:?}"),
        }
    }

    #[test]
    fn encode_without_token_omits_the_token_key() {
        let app_state = git_app_state(serde_json::Value::Null);
        let payload = encode_invitation(&app_state).expect("encode");
        let body = &payload[INVITATION_PREFIX.len()..];
        let value: Value = serde_json::from_slice(body).unwrap();
        assert!(value.get("token").is_none());
        assert!(value.get("user").is_none());
        match decode_invitation(&payload).expect("decode") {
            BackendConfig::Git(git) => assert!(git.credentials.https_token.is_none()),
            other => panic!("expected git backend, got {other:?}"),
        }
    }

    #[test]
    fn encode_roundtrips_https_user() {
        let app_state = git_app_state(serde_json::json!({
            "https_token": "test-pat",
            "https_user": "oauth2",
        }));
        let payload = encode_invitation(&app_state).expect("encode");
        match decode_invitation(&payload).expect("decode") {
            BackendConfig::Git(git) => {
                assert_eq!(git.credentials.https_user.as_deref(), Some("oauth2"));
                assert_eq!(
                    git.credentials.https_token.as_ref().unwrap().expose(),
                    "test-pat"
                );
            }
            other => panic!("expected git backend, got {other:?}"),
        }
    }

    #[test]
    fn encode_never_exports_ssh_material() {
        // A https remote whose stored credentials also carry SSH material
        // (an odd but possible app-state): only the PAT pair is exported.
        let app_state = BackendConfig::Git(Box::new(GitConfig {
            repo_dir: config::default_repo_dir(HTTPS_URL),
            remote_url: Some(HTTPS_URL.to_string()),
            credentials: RemoteCredentials {
                ssh_key: Some(SshKey {
                    private_key: b"secret-key-bytes".to_vec(),
                    passphrase: Some(Secret::new("secret-passphrase")),
                }),
                host_key: None,
                https_token: Some(Secret::new("test-pat")),
                https_user: None,
            },
            home_dir: Some(config::credential_home_dir()),
        }));
        let payload = encode_invitation(&app_state).expect("encode");
        let text = String::from_utf8(payload).unwrap();
        assert!(!text.contains("ssh_key"), "payload leaks ssh_key: {text}");
        assert!(!text.contains("host_key"), "payload leaks host_key: {text}");
        assert!(
            !text.contains("secret-key-bytes"),
            "payload leaks key bytes: {text}"
        );
        assert!(
            !text.contains("secret-passphrase"),
            "payload leaks passphrase: {text}"
        );
    }

    #[test]
    fn unshareable_states_are_refused() {
        // JSON backend: device-local file, nothing to share.
        let json = config::backend_config_from_setup("json", &serde_json::json!({})).unwrap();
        assert!(!is_shareable(&json));
        assert!(encode_invitation(&json).is_err());

        // Git without a remote: purely local storage.
        let local = BackendConfig::Git(Box::new(GitConfig {
            repo_dir: config::default_repo_dir("local"),
            remote_url: None,
            credentials: RemoteCredentials::default(),
            home_dir: None,
        }));
        assert!(!is_shareable(&local));
        assert!(encode_invitation(&local).is_err());

        // SSH remotes (scp-style and ssh://) are not shareable in this version.
        for url in [
            "git@example.com:group/repo.git",
            "ssh://git@example.com/group/repo.git",
            "/tmp/local-repo.git",
        ] {
            let app_state =
                config::backend_config_from_setup("git", &serde_json::json!({ "remote_url": url }))
                    .unwrap();
            assert!(!is_shareable(&app_state), "{url} must not be shareable");
            assert!(
                encode_invitation(&app_state).is_err(),
                "{url} must be refused"
            );
        }

        // An HTTPS remote is shareable.
        let https = git_app_state(serde_json::json!({ "https_token": "test-pat" }));
        assert!(is_shareable(&https));
    }

    #[test]
    fn decode_accepts_legacy_v1_payloads() {
        let legacy = legacy_v1_payload(HTTPS_URL, "test-pat", Some("oauth2"));
        match decode_invitation(&legacy).expect("legacy v1 decode") {
            BackendConfig::Git(git) => {
                assert_eq!(git.remote_url.as_deref(), Some(HTTPS_URL));
                assert_eq!(
                    git.credentials.https_token.as_ref().unwrap().expose(),
                    "test-pat"
                );
                assert_eq!(git.credentials.https_user.as_deref(), Some("oauth2"));
            }
            other => panic!("expected git backend, got {other:?}"),
        }
    }

    #[test]
    fn decode_rejects_malformed_payloads() {
        let cases: Vec<(&[u8], &str)> = vec![
            // Legacy envelope cases (exercise the legacy decode path).
            (b"not json", "not valid JSON"),
            (b"[1, 2]", "must be a JSON object"),
            (b"{}", "no format"),
            (
                br#"{"format":"other","version":"1","backend":"git","config":{}}"#,
                "Not a BorrowChecker storage invitation",
            ),
            (
                br#"{"format":"borrowchecker.storage-invitation"}"#,
                "no version",
            ),
            (
                br#"{"format":"borrowchecker.storage-invitation","version":"2","backend":"git","config":{}}"#,
                "not supported",
            ),
            (
                br#"{"format":"borrowchecker.storage-invitation","version":"1"}"#,
                "no backend",
            ),
            (
                br#"{"format":"borrowchecker.storage-invitation","version":"1","backend":"json","config":{}}"#,
                "backend \"json\" is not supported",
            ),
            (
                br#"{"format":"borrowchecker.storage-invitation","version":"1","backend":"git"}"#,
                "no config object",
            ),
            (
                br#"{"format":"borrowchecker.storage-invitation","version":"1","backend":"git","config":{}}"#,
                "no remote URL",
            ),
            (
                br#"{"format":"borrowchecker.storage-invitation","version":"1","backend":"git","config":{"remote_url":"ssh://git@example.com/r.git"}}"#,
                "Only HTTPS remotes",
            ),
            (
                br#"{"format":"borrowchecker.storage-invitation","version":"1","backend":"git","config":{"remote_url":"https://example.com/r.git","credentials":"x"}}"#,
                "credentials must be an object",
            ),
            (
                br#"{"format":"borrowchecker.storage-invitation","version":"1","backend":"git","config":{"remote_url":"https://example.com/r.git","credentials":{"ssh_key":{"private_key":[]}}}}"#,
                "SSH key material",
            ),
            (
                br#"{"format":"borrowchecker.storage-invitation","version":"1","backend":"git","config":{"remote_url":"https://example.com/r.git","credentials":{"unknown":"x"}}}"#,
                "Unknown invitation credential field",
            ),
            // Compact v2 cases (exercise the compact decode path).
            (b"BC9{\"b\":\"git\"}", "not supported"),
            (b"BC{", "malformed"),
            (b"BC2not json", "not valid JSON"),
            (b"BC2[1, 2]", "must be a JSON object"),
            (b"BC2{}", "no backend"),
            (br#"BC2{"b":"json"}"#, "backend \"json\" is not supported"),
            (br#"BC2{"b":"git"}"#, "no remote URL"),
            (
                br#"BC2{"b":"git","url":"ssh://git@example.com/r.git"}"#,
                "Only HTTPS remotes",
            ),
            (
                br#"BC2{"b":"git","url":"https://example.com/r.git","token":5}"#,
                "must be a string",
            ),
            (
                br#"BC2{"b":"git","url":"https://example.com/r.git","ssh_key":{}}"#,
                "SSH key material",
            ),
            (
                br#"BC2{"b":"git","url":"https://example.com/r.git","host_key":{}}"#,
                "SSH key material",
            ),
            (
                br#"BC2{"b":"git","url":"https://example.com/r.git","unknown":"x"}"#,
                "Unknown invitation field",
            ),
        ];
        for (bytes, expected) in cases {
            let error = decode_invitation(bytes).expect_err("payload must be refused");
            assert!(
                error.contains(expected),
                "error {error:?} should contain {expected:?}"
            );
        }
    }

    #[test]
    fn decode_encode_is_stable() {
        let app_state = git_app_state(serde_json::json!({
            "https_token": "test-pat",
            "https_user": "oauth2",
        }));
        let payload = encode_invitation(&app_state).expect("encode");
        let decoded = decode_invitation(&payload).expect("decode");
        let re_encoded = encode_invitation(&decoded).expect("re-encode");
        assert_eq!(payload, re_encoded, "decode→encode must be byte-stable");
    }

    #[test]
    fn legacy_v1_upgrades_to_compact_v2_on_reencode() {
        let legacy = legacy_v1_payload(HTTPS_URL, "test-pat", Some("oauth2"));
        let decoded = decode_invitation(&legacy).expect("legacy decode");
        let upgraded = encode_invitation(&decoded).expect("re-encode");
        assert!(
            upgraded.starts_with(INVITATION_PREFIX.as_bytes()),
            "re-encoded payload must use the compact prefix"
        );
        // Same data as encoding the equivalent app-state directly.
        let direct = encode_invitation(&git_app_state(serde_json::json!({
            "https_token": "test-pat",
            "https_user": "oauth2",
        })))
        .unwrap();
        assert_eq!(upgraded, direct);
    }

    #[test]
    fn compact_payload_beats_legacy_size() {
        // Realistic inputs: a GitHub HTTPS remote URL and a fine-grained PAT.
        let url = "https://github.com/Wuestenschiff/bc-40c3-test.git";
        let token = format!("github_pat_{}Aa", "A1b2C3d4".repeat(10));
        let app_state = config::backend_config_from_setup(
            "git",
            &serde_json::json!({
                "remote_url": url,
                "credentials": { "https_token": token },
            }),
        )
        .unwrap();

        let compact = encode_invitation(&app_state).expect("encode compact");
        let legacy = legacy_v1_payload(url, &token, None);

        assert!(
            compact.len() < legacy.len(),
            "compact {} bytes must beat legacy {} bytes",
            compact.len(),
            legacy.len()
        );
        assert!(
            compact.len() <= 200,
            "compact payload is {} bytes, over the 200-byte density budget",
            compact.len()
        );
        // Both shapes decode to the same storage.
        for payload in [&compact, &legacy] {
            match decode_invitation(payload).expect("decode") {
                BackendConfig::Git(git) => {
                    assert_eq!(git.remote_url.as_deref(), Some(url));
                    assert_eq!(
                        git.credentials.https_token.as_ref().unwrap().expose(),
                        token
                    );
                }
                other => panic!("expected git backend, got {other:?}"),
            }
        }
    }

    /// Parse the generated path commands back into the set of dark modules
    /// (in quiet-zone-offset coordinates) they cover.
    fn dark_modules(commands: &str) -> HashSet<(usize, usize)> {
        let mut modules = HashSet::new();
        for subpath in commands.split("z ").filter(|s| !s.trim().is_empty()) {
            let tokens: Vec<&str> = subpath.split_whitespace().collect();
            // "M x y h run v 1 h -run"
            assert_eq!(tokens.len(), 9, "unexpected subpath {subpath:?}");
            assert_eq!(tokens[0], "M");
            assert_eq!(tokens[3], "h");
            assert_eq!(tokens[5], "v");
            assert_eq!(tokens[6], "1");
            assert_eq!(tokens[7], "h");
            let x: usize = tokens[1].parse().unwrap();
            let y: usize = tokens[2].parse().unwrap();
            let run: usize = tokens[4].parse().unwrap();
            let back = tokens[8]
                .strip_prefix('-')
                .unwrap()
                .parse::<usize>()
                .unwrap();
            assert_eq!(run, back, "run and return length must match");
            for dx in 0..run {
                modules.insert((x + dx, y));
            }
        }
        modules
    }

    #[test]
    fn render_qr_path_covers_exactly_the_dark_modules() {
        let payload = encode_invitation(&git_app_state(serde_json::json!({
            "https_token": "test-pat",
        })))
        .unwrap();
        let qr = render_qr_path(&payload).expect("render");

        let code =
            qrcode::QrCode::with_error_correction_level(&payload, qrcode::EcLevel::M).unwrap();
        let width = code.width();
        assert_eq!(qr.viewbox, (width + 2 * QUIET_ZONE) as f32);

        let colors = code.to_colors();
        let mut expected = HashSet::new();
        for y in 0..width {
            for x in 0..width {
                if colors[y * width + x] == qrcode::Color::Dark {
                    expected.insert((x + QUIET_ZONE, y + QUIET_ZONE));
                }
            }
        }
        assert!(!expected.is_empty());
        assert_eq!(
            dark_modules(&qr.commands),
            expected,
            "path commands must cover exactly the dark modules"
        );

        // Deterministic: same payload renders the same path.
        let again = render_qr_path(&payload).expect("render again");
        assert_eq!(qr.commands, again.commands);
        assert_eq!(qr.viewbox, again.viewbox);
    }

    #[test]
    fn render_qr_path_rejects_oversized_payloads() {
        // Version 40 at EC level M holds at most 2331 bytes in byte mode.
        let oversized = vec![0xAB; 5000];
        assert!(render_qr_path(&oversized).is_err());
    }
}
