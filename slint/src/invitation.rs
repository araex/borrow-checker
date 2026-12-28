//! Storage invitation payload: the shareable subset of the local app-state,
//! carried as a QR code from a device that already has access to a device
//! being set up (spec: features.md "QR onboarding", user-flows.md flow 9 —
//! `config.exported` / `config.imported`).
//!
//! Payload shape (one compact JSON document):
//!
//! ```json
//! {"format":"borrowchecker.storage-invitation","version":"1",
//!  "backend":"git",
//!  "config":{"remote_url":"https://…","credentials":{"https_token":"…"}}}
//! ```
//!
//! - Always present: `format`, `version`, `backend` (the storage type).
//! - Storage-dependent: `config` — only the shareable fields of that backend.
//!   Device-local fields (`repo_dir`, `home_dir`, the JSON state path) are
//!   never shared; the receiving device regenerates them on import.
//! - Version 1 carries git HTTPS remotes with a PAT only. SSH key material
//!   and host-key invitations are deliberately NOT exported yet (storage-git
//!   already verifies and pins `HostKeyInvitation` material when it arrives).
//! - Plaintext by design in v1: the QR image is itself the secret — anyone
//!   who scans it gets access. The payload and the rendered path are never
//!   logged.

use std::fmt::Write as _;

use serde_json::{Map, Value};

use crate::config::{self, BackendConfig};

/// The invitation `format` tag.
pub const INVITATION_FORMAT: &str = "borrowchecker.storage-invitation";
/// The invitation `version` this build encodes and accepts.
pub const INVITATION_VERSION: &str = "1";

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

/// Encode the shareable subset of `app_state` as invitation payload bytes.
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
            let mut credentials = Map::new();
            if let Some(token) = &git.credentials.https_token {
                credentials.insert("https_token".to_string(), Value::from(token.expose()));
            }
            if let Some(user) = &git.credentials.https_user {
                credentials.insert("https_user".to_string(), Value::from(user.as_str()));
            }
            let mut invite_config = Map::new();
            invite_config.insert("remote_url".to_string(), Value::from(remote_url));
            if !credentials.is_empty() {
                invite_config.insert("credentials".to_string(), Value::Object(credentials));
            }
            let payload = serde_json::json!({
                "format": INVITATION_FORMAT,
                "version": INVITATION_VERSION,
                "backend": "git",
                "config": Value::Object(invite_config),
            });
            serde_json::to_vec(&payload)
                .map_err(|e| format!("Could not encode the invitation: {e}"))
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
pub fn decode_invitation(bytes: &[u8]) -> Result<BackendConfig, String> {
    let value: Value = serde_json::from_slice(bytes)
        .map_err(|_| "The invitation payload is not valid JSON.".to_string())?;
    let object = value
        .as_object()
        .ok_or_else(|| "The invitation payload must be a JSON object.".to_string())?;

    match object.get("format").and_then(Value::as_str) {
        Some(INVITATION_FORMAT) => {}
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
    if version != INVITATION_VERSION {
        return Err(format!(
            "Invitation version {version:?} is not supported (expected {INVITATION_VERSION:?})."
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
        return Err("Only HTTPS remotes are supported in invitation version 1.".to_string());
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

    #[test]
    fn encode_decode_roundtrip_https_pat() {
        let app_state = git_app_state(serde_json::json!({ "https_token": "test-pat" }));
        let payload = encode_invitation(&app_state).expect("encode");

        let value: Value = serde_json::from_slice(&payload).unwrap();
        assert_eq!(value["format"], INVITATION_FORMAT);
        assert_eq!(value["version"], INVITATION_VERSION);
        assert_eq!(value["backend"], "git");
        assert_eq!(value["config"]["remote_url"], HTTPS_URL);
        assert_eq!(value["config"]["credentials"]["https_token"], "test-pat");
        // Device-local fields never leave the device.
        assert!(value["config"].get("repo_dir").is_none());
        assert!(value["config"].get("home_dir").is_none());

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
    fn encode_without_token_omits_credentials() {
        let app_state = git_app_state(serde_json::Value::Null);
        let payload = encode_invitation(&app_state).expect("encode");
        let value: Value = serde_json::from_slice(&payload).unwrap();
        assert!(value["config"].get("credentials").is_none());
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

        // SSH remotes (scp-style and ssh://) are not shareable in v1.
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
    fn decode_rejects_malformed_payloads() {
        let cases: Vec<(&[u8], &str)> = vec![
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
                br#"{"format":"borrowchecker.storage-invitation","version":"1","backend":"git","config":{"remote_url":"git@example.com:r.git"}}"#,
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
                br#"{"format":"borrowchecker.storage-invitation","version":"1","backend":"git","config":{"remote_url":"https://example.com/r.git","credentials":{"host_key":{"host":"example.com"}}}}"#,
                "SSH key material",
            ),
            (
                br#"{"format":"borrowchecker.storage-invitation","version":"1","backend":"git","config":{"remote_url":"https://example.com/r.git","credentials":{"https_token":5}}}"#,
                "must be a string",
            ),
            (
                br#"{"format":"borrowchecker.storage-invitation","version":"1","backend":"git","config":{"remote_url":"https://example.com/r.git","credentials":{"unknown":"x"}}}"#,
                "Unknown invitation credential field",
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
