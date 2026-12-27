//! Remote transport selection: `ssh://` / scp-style → `SshTransport` (puressh),
//! `https://` → `HttpTransport` with PAT basic auth, local path / `file://` →
//! puregit's loopback `LocalTransport` (also used by tests).

use std::path::{Path, PathBuf};

use puregit::error::{Error, Result};
use puregit::server::LocalTransport;
use puregit::transport::http::HttpTransport;
use puregit::transport::ssh::SshTransport;
use puregit::transport::Transport;
use puregit::{HashAlgo, Repository};

use crate::creds::RemoteCredentials;

/// How to reach the remote. `None`/local paths mean a loopback transport over a
/// repository on disk (used by tests and by purely local repos).
pub enum Remote {
    Local(PathBuf),
    Url(String),
}

impl Remote {
    pub fn parse(url: &str) -> Self {
        if url.starts_with("ssh://")
            || url.starts_with("https://")
            || url.starts_with("http://")
            || url.contains('@') && url.contains(':') && !url.contains("://")
        {
            Remote::Url(url.to_string())
        } else {
            let path = url.strip_prefix("file://").unwrap_or(url);
            Remote::Local(PathBuf::from(path))
        }
    }
}

/// Run `f` with a connected transport for the configured remote.
pub fn with_transport<R>(
    remote: &Remote,
    creds: &RemoteCredentials,
    algo: HashAlgo,
    f: impl FnOnce(&mut dyn Transport) -> Result<R>,
) -> Result<R> {
    match remote {
        Remote::Local(path) => {
            let remote_repo = open_bare_repo(path)?;
            let mut transport = LocalTransport::new(&remote_repo);
            f(&mut transport)
        }
        Remote::Url(url) => {
            if url.starts_with("ssh://") || (url.contains('@') && url.contains(':') && !url.contains("://")) {
                let mut transport = SshTransport::from_url(url, algo)?;
                if let Some((key_path, passphrase)) = &creds.ssh_key {
                    transport = transport.with_key(
                        key_path.clone(),
                        passphrase.as_ref().map(|p| p.expose().to_string()),
                    );
                }
                f(&mut transport)
            } else if url.starts_with("https://") || url.starts_with("http://") {
                let mut transport = HttpTransport::new(url.clone(), algo);
                if let Some(token) = &creds.https_token {
                    let user = creds
                        .https_user
                        .clone()
                        .or_else(|| url_user(url))
                        .unwrap_or_else(|| "x-access-token".to_string());
                    transport = transport.with_basic_auth(&user, token.expose());
                }
                f(&mut transport)
            } else {
                Err(Error::Parse(format!("unsupported remote URL scheme: {url}")))
            }
        }
    }
}

fn url_user(url: &str) -> Option<String> {
    let after_scheme = url.split("://").nth(1)?;
    let at = after_scheme.find('@')?;
    let userinfo = &after_scheme[..at];
    Some(userinfo.split(':').next()?.to_string())
}

/// Open a bare repository at `path` (must already exist).
pub fn open_bare_repo(path: &Path) -> Result<Repository> {
    Repository::open(path)
}
