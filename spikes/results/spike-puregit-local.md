
### puregit on local

| # | Probe | Result on local | Evidence |
|---|---|---|---|
| 1 | host key checked before authentication, on every connection | fail | during the refused fetch the client saw []; during the refused push the client saw []; a declined key at first contact gave Some("HostKeyChanged: io error: ssh: HostKeyRejected"); a declined key at first contact: the callback was not called; an accepted key at first contact did not lead to a fetch |
| 2 | key supplied in memory | fail | the fresh key authenticated and pushed; wrong-key fingerprint k5bOQ1VwEce5hZnhLTYp+SLZ4WSl887TDEXKq/eYnKo matched all 1 offered fingerprint(s) (auth_publickey=1); 0 verified authentications and no Git command The library takes the key from a file, so the run's result does not count. |
| 3 | one URL for fetch and push | pass | six rewrites; the candidate reached only the bound endpoint; the git control reached the decoy 6 of 6 times, did not reach it 0 of 6 times, and did not run 0 of 6 times Config isolation: SshTransport::new receives host, port, user and path directly; the library applies no URL rewrite and reads no Git configuration for the transport. The library's only configuration inputs are $HOME/.ssh/known_hosts, which this backend writes with the pinned key, and $HOME/.ssh/config, which SshTransport::from_url would read and which is therefore not used. Whether a rewrite is honored is shown by the run. |
| 4 | push by object ID | pass | the remote holds B (d195b7a9); the local ref holds C (913cf4d6) |
| 5 | exact confirmation by the remote | pass | cases a to g as expected Classification: The backend reads the advertisement of the push connection and compares the advertised tip with expected before it sends anything; a difference is Moved. The update, including one whose old and new IDs are equal, is then sent on that same connection with the advertised tip as the old value, and Confirmed requires its validated report-status. A per-ref refusal is classified by reading the tip again on a new connection, not by parsing server text. client::push of the library is not used: it takes the old value from its own advertisement and has no parameter for an expected tip. |
| 6 | a local ref moves only from an expected commit | fail | six conditional updates as expected The library has no conditional update; the adapter compared under its own lock file. |
| 7 | sync to disk in order | pass | objects: by the adapter, config entry: by the adapter, ref: by the adapter, second ref: by the adapter, ref removal: by the adapter, config removal: by the adapter |
| 8 | free disk space at the repository | pass | 238288666624 bytes free at the bare repository |
| 9 | counts after a fetch | pass | counts as expected, with and without an accepted tip |
| 11 | HTTPS: the certificate of the server is checked, and a token goes only to a server that passed | fail | the public repository was missing the expected ref; the server with the untrusted certificate was refused without certificate-specific evidence (io error: io error: tls: HandshakeFailure); the endpoint saw 1 connection(s) and 1 TLS error(s), and answered 0 request(s), 0 with a token; handler_errors=0, handler_errors_total=0; the request and token counters passed their positive control; a redirect to another server with a valid certificate was not tried: the public repository did not return refs/heads/master with a valid non-zero object ID: []; the untrusted server gave no certificate-specific rejection: io error: io error: tls: HandshakeFailure |

@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@
@    WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED!     @
@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@
IT IS POSSIBLE THAT SOMEONE IS DOING SOMETHING NASTY!
Someone could be eavesdropping on you right now (man-in-the-middle attack)!
It is also possible that a host key has just been changed.
The fingerprint for the ED25519 key sent by the remote host is
SHA256:0RVFe9lJbIL9BLO8AMtw0FtYA3avqfbeatzHtLZpVQc.
Please contact your system administrator.
@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@
@    WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED!     @
@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@
IT IS POSSIBLE THAT SOMEONE IS DOING SOMETHING NASTY!
Someone could be eavesdropping on you right now (man-in-the-middle attack)!
It is also possible that a host key has just been changed.
The fingerprint for the ED25519 key sent by the remote host is
SHA256:0RVFe9lJbIL9BLO8AMtw0FtYA3avqfbeatzHtLZpVQc.
Please contact your system administrator.
