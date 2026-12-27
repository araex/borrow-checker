Historical pre-HTTPS run: this binary predates probe 11 and the current dependency feature set. It is not evidence for the current client.

needs:
  	libgcc_s.so.1 => /lib/aarch64-linux-gnu/libgcc_s.so.1 (0x0000ffffb60f0000)
  	libc.so.6 => /lib/aarch64-linux-gnu/libc.so.6 (0x0000ffffb5f30000)
starts without OPENSSL_armcap: exit-code 2
probes run with no OPENSSL_armcap variable

### puregit on linux

| # | Probe | Result on linux | Evidence |
|---|---|---|---|
| 1 | host key checked before authentication, on every connection | fail | fetch with a changed key: io error: ssh: HostKeyRejected; during the refused fetch the client saw []; push with a changed key: Network; during the refused push the client saw []; a declined key at first contact gave Some("io error: ssh: HostKeyRejected"); a declined key at first contact: the callback was not called; an accepted key at first contact did not lead to a fetch |
| 2 | key supplied in memory | fail | the fresh key authenticated and pushed; a wrong key was refused The library takes the key from a file, so the run's result does not count. |
| 3 | one URL for fetch and push | pass | six rewrites; the candidate reached only the bound endpoint; the git control reached the decoy 0 of 6 times, did not reach it 0 of 6 times, and did not run 6 of 6 times Config isolation: SshTransport::new receives host, port, user and path directly; the library applies no URL rewrite and reads no Git configuration for the transport. The library's only configuration inputs are $HOME/.ssh/known_hosts, which this backend writes with the pinned key, and $HOME/.ssh/config, which SshTransport::from_url would read and which is therefore not used. Whether a rewrite is honored is shown by the run. |
| 4 | push by object ID | pass | the remote holds B (d195b7a9); the local ref holds C (913cf4d6) |
| 5 | exact confirmation by the remote | pass | cases a to g as expected Classification: The backend reads the advertisement of the push connection and compares the advertised tip with expected before it sends anything; a difference is Moved. The update is then sent on that same connection, with the advertised tip as the old value. A per-ref refusal is classified by reading the tip again on a new connection, not by parsing server text. client::push of the library is not used: it takes the old value from its own advertisement and has no parameter for an expected tip. |
| 6 | a local ref moves only from an expected commit | fail | six conditional updates as expected The library has no conditional update; the adapter compared under its own lock file. |
| 7 | sync to disk in order | pass | objects: by the adapter, config entry: by the adapter, ref: by the adapter, second ref: by the adapter, ref removal: by the adapter, config removal: by the adapter |
| 8 | free disk space at the repository | pass | 451437887488 bytes free at the bare repository |
| 9 | counts after a fetch | pass | counts as expected, with and without an accepted tip |

@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@
@    WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED!     @
@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@
IT IS POSSIBLE THAT SOMEONE IS DOING SOMETHING NASTY!
Someone could be eavesdropping on you right now (man-in-the-middle attack)!
It is also possible that a host key has just been changed.
The fingerprint for the ED25519 key sent by the remote host is
SHA256:EtxfuPs1ugbgA/DwHSn5XijUNS3Q82eycImGAHo9MxQ.
Please contact your system administrator.
@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@
@    WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED!     @
@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@
IT IS POSSIBLE THAT SOMEONE IS DOING SOMETHING NASTY!
Someone could be eavesdropping on you right now (man-in-the-middle attack)!
It is also possible that a host key has just been changed.
The fingerprint for the ED25519 key sent by the remote host is
SHA256:EtxfuPs1ugbgA/DwHSn5XijUNS3Q82eycImGAHo9MxQ.
Please contact your system administrator.
