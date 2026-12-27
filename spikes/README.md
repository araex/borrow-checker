# Git library spike

Which Git library can implement the [storage protocol](../docs/storage-protocol.md)
on Android API 33 and on Linux: `git2` or `gix`? The result goes into
[technology-decisions.md](../docs/technology-decisions.md).

## Layout

A Cargo workspace at the root of the repository:

| Crate | Runs on | Content |
|---|---|---|
| `spikes/fixture` | The host only | A test SSH server. It runs the real `git-upload-pack` and `git-receive-pack`, and it counts what the clients did. |
| `spikes/common` | Host and target | The probes, written once, and the small backend trait they use. |
| `spikes/git2` | Host and target | A backend on `git2`. |
| `spikes/gix` | Host and target | A backend on `gix`. |
| `spikes/puregit` | Host and target | A backend on `puregit` 0.0.2. Added for the second decision, see below. |

The fixture and the candidates are separate processes. A candidate never
contains server code. The candidates get an endpoint and a fixture ID.

The fixture accepts only `git-upload-pack` and `git-receive-pack`, and only
for the repository of the run. It forwards the streams, the error output and
the exit code unchanged. It adds nothing to the Git protocol. It offers three
controls to the probes: read the refs of the repository, read its counters,
and move a ref. A move can be armed to run at a barrier: after the server sent
its list of refs in a push, and before it takes the update.

Each probe takes a backend and gives a result for each platform. The result
table has one column per platform: the development machine, Android API 33 and
Linux.

## What counts as a result

| Result | Meaning |
|---|---|
| pass | A run on that platform showed the expected behavior. |
| fail | A run on that platform completed and gave another result than expected. This includes a build for the target that fails because of the library. |
| not shown | The probe did not run on that platform, or it ran without giving an answer. A missing sandbox or emulator gives "not shown", never "fail". |

A statement in the documentation of a library does not count. A fail is one
experiment. It is not proof that no other implementation exists.

## Probes

| # | Probe | How a pass is shown |
|---|---|---|
| 1 | Host key checked before any authentication, on every connection | A control first: with the expected key, the client fetches and pushes. Then the server presents another key, once for a fetch and once for a push. Each time the server has received no request of the kinds it counts, and no Git command. It counts: a request without credentials, an offer of a public key, a password, and keyboard-interactive. A request of a kind it does not count would not be noticed. The client's callback has rejected the fingerprint that was presented, with the host and the port. The result is `HostKeyChanged`. A last case: no key is pinned yet, the user declines. The result is `Cancelled`. On that connection, the server has seen no authentication request and no Git command. The client has pinned nothing. |
| 2 | Key supplied in memory | A fresh key is made for each run. The client gets it as bytes. The server accepts only that public key. No agent and no stored credential is available. The client authenticates and pushes. The backend documents the path from the bytes to the authentication. A path that writes the key to a file on the way is a fail. A wrong key is refused. |
| 3 | One URL for fetch and push | The client's Git config rewrites URLs to a second endpoint that counts contacts. Three sources, one at a time: the global config, the config of the repository, and the system config through the environment variable `GIT_CONFIG_SYSTEM`. Each source is tried with `insteadOf` and with `pushInsteadOf`. A control with the `git` command on the host shows that each rewrite works. The candidate contacts only the bound endpoint, for fetch and for push. Whether the candidate honors a source is recorded. |
| 4 | Push by object ID | The client saves the object ID of commit B. It moves its local ref to commit C. It pushes the saved ID. The remote holds B. The local ref still holds C. |
| 5 | Exact confirmation by the remote | Seven cases. See below. |
| 6 | Local ref moves only from an expected commit | The candidate uses a conditional update of the library, not a read followed by a write. From the expected commit it succeeds. From another commit it fails and changes nothing. From an absent ref it creates the ref. Over an existing ref it fails. |
| 7 | Sync to disk in order | The candidate runs one sequence: objects, a config entry, a ref, a second ref, the removal of the first ref, the removal of the config entry. After each step it stops until every file it changed and the directory of every entry it changed are synced to disk. A removed entry needs its directory synced, and any file that the removal changed. It reports how: by an option of the library, or by the adapter syncing them. An option of the library counts only when the spike shows that it covers the file and the directory. Otherwise the step is "not shown". A step with neither is a fail. A power loss is not tested here. That stays in the hardening tests. |
| 8 | Free disk space | The free bytes can be read at the directory of the bare repository, before a fetch. |
| 9 | Counts after a fetch | A fixture with one merge commit, a commit that changes only a root file, event-file changes, and an accepted remote tip. The probe states the expected counts with and without the accepted tip. They come from reachability and from the difference of the trees, not from transfer statistics. It does not build a separate local log with a pending event; the deletion-counting limitation is listed below. |
| 10 | Reproducible build | Per target: a release build with locked inputs, from two clean build directories at different paths. The stripped client artifacts have the same SHA-256. |
| 11 | HTTPS: the certificate of the server is checked | A known public repository returns its expected ref and a valid object ID over HTTPS. A server whose certificate is not trusted, with a token offered, produces a certificate-specific rejection after reaching the intended TCP endpoint. It answers no HTTP request and receives no token; generic handshake, connectivity and protocol errors do not count. The runner proves the connection, request and Authorization counters with a positive control. A redirect to another server with a valid certificate is not tried. |

### Probe 5: the seven cases

| Case | Setup | Expected result |
|---|---|---|
| a. Update from the expected tip | Remote at A. Client pushes B and expects A. | Confirmed. The remote holds B. |
| b. Expected tip, remote ahead | Remote at A, then B. Client pushes C, which descends from B, and expects A. | Not applied. Reported as a moved tip. The remote still holds B. |
| c. Not a fast-forward | Remote at A. Client pushes a commit that does not descend from A, and expects A. | Not applied. Reported as rejected. The remote still holds A. |
| d. Creation | No branch. The client creates it with commit B. | Confirmed. The created ref equals B. |
| e. Creation over an existing branch | The branch exists at A. The client tries to create it with B, which descends from A. | Not applied. Reported as a moved tip, because the protocol starts the sync again in this case. The remote still holds A. |
| f. Refusal by a server hook | Remote at A. A `pre-receive` hook refuses B, an update that is otherwise valid. | Not applied. Reported as rejected. The remote still holds A. The fixture has seen the hook run. |
| g. The remote moves after the server sent its refs | Remote at A. The client starts a push and expects A. The server sends its list of refs, which holds A. Only then does the fixture move the remote to B. The server takes the update from the client: C, which descends from B. | Not applied. Reported as a moved tip. The remote still holds B. |

Case g is the reason for this probe. The move happens between two messages of
one push. The client has read A from that very connection. It cannot learn B
before it sends its update. A client that only reads the remote and gives up
on its own passes case b and fails case g.

The Git protocol reports a failed update with a free-form text per branch. It
has no separate code for a moved tip. The spike records how each candidate
tells a moved tip (cases b, e and g) from a rejection (cases c and f). Parsing
text that the server may change is recorded as a weakness, not as a pass.

The remote ref is read from the fixture after each case. The return value of
the push alone is not enough.

## Not in this spike

- Whether the candidate reads key files on its own. Probe 2 covers the path
  the backend uses. File access by the library is not traced.
- A lost reply to a push, and a power loss.
- The acceptance matrix of the protocol.
- The app sandbox on Android, and Flatpak on Linux.
- Arbitrary non-cooperating same-user filesystem swaps. The accepted boundary
  is cooperating Git writers plus accidental replacement and tamper detection:
  Git lockfiles and descriptor identity are checked before destructive steps,
  and observed tampering is reported. Check-then-act is not atomic against a
  writer that ignores those locks, and post-operation checks cannot roll back a
  completed deletion.

## Platforms

- **Development machine.** For fast runs. It is not a release target.
- **Android API 33.** The client runs in the emulator, as the shell user, with
  a repository in a directory that user can write. The shell user is not an
  app sandbox. Compatibility with the app sandbox is not shown. The run
  records the ABI, the Android version and the libraries the client needs.
- **Linux.** The client runs in a container with no Git, no SSH client and no
  agent. A container is not evidence for Flatpak. The run records the
  libraries the client needs.

The emulator and the container reach the fixture on the host. The emulator
uses `10.0.2.2`.

## Results, 2026-12-27

The tables of every run are in `results/`. The crash trace is in
`results/android-startup-crash.md`. Versions: git2 0.22.0 with libgit2 2.0.0,
gix 0.91.0, russh 0.67.1.

| # | Probe | git2, dev machine | git2, Android API 33 (a) | git2, Linux | gix, all three |
|---|---|---|---|---|---|
| 1 | Host key before authentication | pass | pass | pass | fail |
| 2 | Key from memory | pass | pass | pass | fail |
| 3 | One URL for fetch and push | pass | pass | pass | fail |
| 4 | Push by object ID | pass | pass | pass | fail |
| 5 | Exact confirmation by the remote | pass | pass | pass | fail |
| 6 | Local ref from an expected commit | pass | pass | pass | pass |
| 7 | Sync to disk in order | pass | pass | pass | pass |
| 8 | Free disk space | pass | pass | pass | pass |
| 9 | Counts after a fetch | pass | pass | pass | fail |
| 10 | Reproducible build, stripped binaries | fail (b) | pass | pass | fail (b) / pass / pass |

The last row, for `gix`: fail on the development machine, pass on Android and
on Linux. The other rows hold the same result for `gix` on all three.

(b) On the development machine the comparison of the stripped binaries failed
for both candidates. The two unstripped builds of each candidate are identical.
The diagnostic in `results/strip-macos.txt` covers the `gix` binary: three
identical copies gave three different stripped files, and the first two
stripped copies differ by three bytes. So the difference comes from the
`strip` tool of macOS, not from the build. The development machine is not a
platform that counts.

(a) The Android results for `git2` were taken with `OPENSSL_armcap=0` set.
Without that variable, its client does not start on the emulator.

## Third candidate: `puregit`

`origin/rewrite` built its Git adapter on `puregit` 0.0.2, a library in pure
Rust with no C dependency. The original SSH probes ran against it on all three
platforms on 2026-12-27. The current client, including probe 11, was rerun on
the development machine only.

| # | Probe | `puregit`, dev machine | `puregit`, Android API 33 | `puregit`, Linux |
|---|---|---|---|---|
| 1 | Host key before authentication | fail | fail | fail |
| 2 | Key from memory | fail | fail | fail |
| 3 | One URL for fetch and push | pass | pass | pass |
| 4 | Push by object ID | pass | pass | pass |
| 5 | Exact confirmation by the remote | pass | pass | pass |
| 6 | Local ref from an expected commit | fail | fail | fail |
| 7 | Sync to disk in order | pass | pass | pass |
| 8 | Free disk space | pass | pass | pass |
| 9 | Counts after a fetch | pass | pass | pass |
| 10 | Reproducible build (historical binary) | not a release target: different | pass | pass |
| 11 | HTTPS certificate checked | fail | not run | not run |

The tables are in `results/spike-puregit-*.md`. A run of this candidate alone
is started with `SPIKE_CANDIDATES=spike-puregit python3 spikes/run.py <platform>`.
The Android, Linux and reproducibility tables are historical pre-HTTPS runs:
their binaries predate probe 11 and the current dependency feature set. They
are not evidence for the current client. Probe 11 has only a development-machine
result; the current result and its controls are in `spike-puregit-local.md`.

Candidate exit 0 means a complete all-pass run, 1 means a complete run with a
probe failure, and 2 means incomplete or infrastructure failure. The Python
runner independently checks exact probe rows, verdicts, exit-code consistency,
child health and HTTPS handler errors. Incomplete evidence uses an
`infrastructure-failure` filename and never replaces a complete table. A run
with no public HTTPS control exited 2 and is saved as
`results/spike-puregit-local-only-11-tag-missing-public--infrastructure-failure.md`.
Empty-ref and plain-HTTP configurations also exited 2, preserved separately as
`results/spike-puregit-local-only-11-tag-empty-ref--infrastructure-failure.md`
and
`results/spike-puregit-local-only-11-tag-plain-http--infrastructure-failure.md`.
`SPIKE_RESULT_TAG` keeps those control artifacts distinct. Two further local
controls were observed but not preserved as tagged artifacts: OPTIONS with
Authorization was counted once with `handler_errors=0`, and killing the HTTPS
child forced exit 2 with an infrastructure-only filename.

Runner regression tests: `python3 spikes/tests/test_run_regressions.py` from
the repository root. They import `spikes/run.py` as a module and use mocks, a
mock `adb`, and local temporary directories; no emulator, device, or Docker is
involved. One test performs a real host `cargo` build of a tiny
dependency-free fixture. `SPIKE_TEST_SCRATCH` overrides the scratch directory
and `CARGO` the cargo binary used by that test.

Each run creates an exclusively owned temporary root for fixture data, candidate
HOME and repro builds; cleanup never recursively deletes an unowned path.
Setup and launch failures, fixture control errors, invalid control configuration,
and per-candidate child or handler failures are infrastructure, not candidate
failures. Health is checked after every candidate so a later reset cannot erase
an earlier error. Infrastructure artifacts include the reasons and any partial
candidate output.

- **Probe 1.** `SshTransport` checks the key of the server against
  `$HOME/.ssh/known_hosts` and has no callback. The backend wrote the pinned
  key into that file, in the owned home directory the runner made. Symlinked
  HOME, `.ssh` and `known_hosts` paths are rejected. A changed key was refused
  before any authentication. The client cannot see a key before it is pinned,
  so nobody can be asked at a first contact.
- **Probe 2.** `SshTransport::with_key` takes a file path. The backend writes
  the key to an exclusively created `NamedTempFile` with mode 0600 for each
  connection. The behavioral control authenticated with the fresh key, offered
  the wrong key once with a matching recorded fingerprint, and saw no verified
  wrong-key authentication or Git command. Fingerprint count must equal the
  offer count. The probe still fails because the key path uses a file.
- **Probe 6.** The library has no conditional update of a ref. The backend
  compares under a lock file of its own. The six updates behaved as expected
  and the result does not count. Cleanup is disarmed after a rename so it
  cannot remove another writer's lock. Deletion rejects every ref present in
  `packed-refs` and holds `packed-refs.lock` through checking and unlinking, so
  a packed value cannot reappear.
- **Probe 5.** The backend compares the advertised tip with the expected one
  and builds the update from the protocol parts of the library. It negotiates
  report-status v1 and requires one unambiguous unpack and branch result;
  incomplete or contradictory evidence after sending is `Uncertain`. Case g
  also requires the fixture to record the exact A-to-C update. `client::push`
  of the library is not used: a control with remote B and expected A showed
  that it applies C from the unexpected tip.
- **Android, historical binary.** The client started without
  `OPENSSL_armcap` and needed `libdl.so` and `libc.so`. The current client has
  not been rerun on Android.
- **HTTPS, current local result: fail.** The earlier pass is withdrawn. An
  independent `git ls-remote` found `refs/heads/master` at
  `7fd1a60b01f91b314f59955a4e4d4e80d8edf11d` in the public control repository,
  but `puregit` returned an empty advertisement. GitHub sends a service banner
  before `version 2`; the library's v2 parser rejects that ordering and its
  dumb-HTTP fallback turns the body into an empty result. The untrusted server
  saw one TCP connection and answered no HTTP request and no token, but the
  client returned generic `HandshakeFailure`, not a certificate-specific
  error. That does not prove certificate checking. The runner's positive
  control proved the connection, request and Authorization counters. A
  separate plain-HTTP configuration was rejected as infrastructure in
  `results/spike-puregit-local-only-11-tag-plain-http--infrastructure-failure.md`.
- **git2 HTTPS.** An earlier run failed because that build had no TLS stream.
  It was not investigated and has not been rerun with the current probe.

### How each historical platform run was made

| Platform | Where | Startup without `OPENSSL_armcap` |
|---|---|---|
| Development machine | macOS on Apple silicon, Rust 1.101.0 | Not used. The original SSH probes ran without it. |
| Android API 33 | Emulator `BorrowChecker_API_33`, arm64-v8a, the shell user, Rust 1.101.0, NDK 30.0.16248370 | The recorded startup check said yes. The original SSH probes ran with `OPENSSL_armcap=0`. |
| Linux | Container `debian:trixie-slim`, linux/aarch64, built in `rust:1.100.1`. No `git` and no `ssh` in the container | The client started. The original SSH probes ran without it. |

- These rows describe the earlier binaries, not the current HTTPS-capable
  client. Android and Linux have not been rerun since probe 11 and the feature
  changes were added.
- Rust 1.100.1 was used on Linux because no image for 1.101 existed.
- The control with the `git` command for probe 3 ran on the development
  machine and reached the decoy 6 of 6 times. Android and the Linux container
  have no `git`, so it did not run there.

### Why gix fails

Its backend made no connection. For each of these probes it returned an error
that says the operation is not supported, instead of a result. The reasons are
in its source code, version 0.91.0:

- It has no code to push. `gix-protocol` 0.69.0 has code only for fetch,
  handshake, listing refs and progress. `gix/src/push.rs` holds only the
  `push.default` setting. Probes 1, 2, 4, 5 and 9 need a push.
- Its stock blocking SSH transport starts an external `ssh` program
  (`gix-transport` 0.63.0, `client/blocking_io/ssh/mod.rs`, `connect` returns
  `SpawnProcessOnDemand`). That interface gives a backend no callback for the
  host key before authentication and no way to pass a private key as bytes.
  Probes 1 and 2 fail for this reason too. An external `ssh` program can check
  a host key. This spike did not try another transport with `gix`.
- Probe 3 did not test URL rewriting with `gix`, and probe 9 did not test its
  counts, because neither could connect.

### What git2 needs

- **OpenSSL is compiled in on every target** (the feature
  `vendored-openssl` of `git2`, OpenSSL 4.1.0 from source). No OpenSSL has to be
  supplied separately.
- **Android.** No OpenSSL for the Android target was available in this build
  environment. The client needs `libz.so`, `libdl.so` and `libc.so` from the
  Android system.
- **Linux.** The client needs `libz.so.1`, `libgcc_s.so.1` and `libc.so.6`.
- **One small native call.** `git2` 0.22 does not expose the option of libgit2
  that skips URL rewrites. The backend calls `git_remote_create_with_opts`
  with `GIT_REMOTE_CREATE_SKIP_INSTEADOF` through a binding to `libgit2-sys`.
- **Telling a moved tip from a rejection.** No server text is parsed. Before
  the update is sent, the backend compares the tip the server advertised with
  the expected tip. After a refusal, it reads the remote tip again and
  compares. A limit of this: if another update lands between the refusal and
  the second read, the second read cannot tell why the first refusal happened.

### Open: a startup crash on the Android emulator

The `git2` client for Android crashes at startup on the API 33 emulator with
an illegal instruction. The trace is in `results/android-startup-crash.md`.

- The crash is in OpenSSL, in `OPENSSL_cpuid_setup`, at
  `_armv8_sve_get_vl_bytes`. The linker calls that code before `main`.
- In `crypto/armcap.c` of OpenSSL 4.1.0, lines 353 and 354 set the SVE2 flag
  when the capability flags of the process name SVE2. Lines 464 and 465 then
  call the SVE instruction with no guard.
- The emulator reports `sve2` in `/proc/cpuinfo`. The emulator `bc-test` with
  the same image reports the same.
- With `OPENSSL_armcap=0` set, the `git2` client started and passed the nine
  probes of the original spike. Probe 11 did not exist in that run.
- Not shown: whether a device does this. A device must be tested before a
  release. If it does, the app has to set `OPENSSL_armcap` before OpenSSL
  starts, or OpenSSL has to be built without that detection.

### Not shown

- The app sandbox on Android, and Flatpak on Linux.
- A real Android device.
- A power loss, and a lost reply to a push.
- Whether `git2` reads key files on its own.
- Reproducible stripped binaries on the development machine. See (b).
- Probe 9 counts with objects that are already in the local repository. It
  does not build a separate local log with a pending event. The fixture holds
  five commits and three events. The expected counts are 5 and 3 without a
  baseline, 3 and 2 from the accepted tip, and 0 and 0 from the fetched tip.
  The `git2` and `puregit` backends count a path that exists on only one side,
  including a deleted path, as a new event. The protocol counts only paths in
  the fetched tree. That difference must be settled before the counting code is
  reused.

## Original two-candidate decision (historical)

These rules and this outcome cover the original `git2`/`gix` comparison. They
do not include the later `puregit` candidate or probe 11.

The platforms that count are Android API 33 and Linux.

1. A candidate qualifies when every probe passes on both of them.
2. One candidate qualifies: that one.
3. Both qualify: the one with the smaller stripped Android client. If the
   larger one is at most one percent larger than the smaller one, the one with
   fewer shared libraries to ship for Android. If those are equal too, the
   owner decides.
4. No candidate qualifies, and each candidate has at least one probe that
   failed on a platform that counts: no-go. The owner decides whether to
   change the transport or to wait for a library.
5. In every other case the spike is inconclusive. It is repeated when the
   missing platform is available.

The fixture and its dependencies are never counted.

### Outcome

- `gix` does not qualify. On Android and on Linux, probes 1, 2, 3, 4, 5 and 9
  failed for it.
- `git2` qualified on Linux under the original rules. It qualified on Android
  in the configuration with `OPENSSL_armcap=0`. Without that variable its
  client did not start on the emulator.
- By rule 2, the original spike selected `git2`. That outcome is historical.

## Later owner decision: `puregit`

On 2026-12-27 the owner selected `puregit` 0.0.2 as it is, including its own
SSH transport, despite probes 1, 2 and 6 failing. The accepted consequences
are an app-written `known_hosts` file under an app-owned `HOME`, the complete
server public key and its verified fingerprint in the QR invitation instead of
a first-contact prompt, a temporary private-key file for each connection, and
recognition of changed host keys and refused logins from library error text. HTTPS with a token is
offered next to SSH and recommended with a valid certificate; plain HTTP is
disabled. This later decision supersedes the original rule-based outcome.
See [technology-decisions.md](../docs/technology-decisions.md), section D6.
