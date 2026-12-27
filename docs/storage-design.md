# Storage design

How BorrowChecker stores and syncs a group's events. The [behavior spec](spec/index.md)
is the source of truth. This document records the storage decisions behind it,
against requirements R1 to R13 in [technology-decisions.md](technology-decisions.md).

Status: design, not implemented. The exact rules are in the
[storage protocol](storage-protocol.md).

## Goals

- The event log is the only source of truth. The core folds it on every load.
  v1 keeps no snapshot cache.
- Storage unions events by ID. It never decides conflicts or validates domain
  rules.
- Ship-ready on Android and Linux.
- Hundreds of events per group. One group per device in v1; several later.
- Writers are trusted. Files are readable JSON, not hand-editable, plaintext.

## Two capabilities

A store is built from two capabilities:

| Capability | Holds | Used for |
|---|---|---|
| Event log | The group's events on this device | Load and append |
| Remote exchange | The remote bound to that log | Fetch, integrate, push |

Both are blocking. The host runs them on a worker thread, one operation at a
time per store. Nothing in the API assumes a single group per device.

The following trait is a conceptual capability example, not the port's literal
API. The port keeps the rewrite's `Storage` trait names and `expected_version`
counter where they are equivalent.

```rust
pub trait EventLog: Send + Sync {
    /// All events, which of them are pending, and a log revision,
    /// read at one point in time.
    fn load(&self) -> Result<LogSnapshot, StorageError>;
    /// Atomic and idempotent, conditional on the revision.
    fn append(&self, revision: &LogRevision, events: &[Envelope]) -> Result<AppendReport, StorageError>;
}
```

- `LogRevision` identifies the log as it was when loaded. An append with an
  older revision fails with `StaleLog` and changes nothing.
- The same event ID with the same content is a no-op. The same ID with different
  content rejects the whole batch with `IdConflict`.
- Each independent input forms complete change groups with shared `by` and
  `at`. Different complete groups under one `change_id`, or reassignment of an
  event ID to another change, is `IdConflict` before duplicates are dropped or
  core is called. Mixed metadata within one group is `InvalidData`.
- Append receives an already command-validated batch from core. Storage repeats
  structural and identity checks but does not call core again; fetch and import
  have their own pre-merge core gates. Incremental batches need no
  `group.created`.
- Every non-empty log has exactly one `group.created`. An append that would
  break this is refused with `InvalidData`.
- An envelope keeps unknown fields with their values. The content identity of
  an event is the hash of the canonical encoding of all its fields, known and
  unknown. It does not depend on spelling or whitespace. This lets a later
  version add fields to new events. Existing events are never extended, because
  any change alters their identity.
- A group gets its ID from the app at creation (`group.created`). A remote is
  attached later and is never the group's identity.

The remote exchange has one operation for each adapter stage below: fetch,
integrate and push.

## Remote exchange

One sync runs four stages. Every adapter, Git or not, runs the same four.

| Stage | Run by | What happens |
|---|---|---|
| 1. Fetch | Adapter | Download the remote tip for the log revision the core loaded. If the log is not at that revision, return `StaleLog`. Run the checks under "Checks on every fetch". Hand the core the checked, deduplicated candidate events. The local log is unchanged. |
| 2. Validate | Core | Fold local plus fetched candidates. Accept, or refuse with the core's own reason. |
| 3. Integrate | Adapter | Build the union of both tips by event and change identity. Move the local log to it and record the fetched tip as accepted, unless the log is no longer at that revision (`StaleLog`). |
| 4. Push | Adapter | Push the integrated log with the expected remote tip. Read the result for that branch. If the remote moved, start again at fetch, a bounded number of times. If the outcome is unclear, reconcile by event ID and content. |

- **One bound remote.** A store has at most one bound remote. The host binds a
  remote when the user attaches it. This replaces the previous one. Every
  operation of a sync belongs to one binding. The host does not attach a remote
  while a sync runs on that store.
- **Validation is bound to what was read.** The core's decision covers the
  bound remote, one local revision and one remote tip. The push sends exactly
  the integration result built from them. If the log moved, the core loads
  again and checks its command against the new state before it retries.
- **Push gate.** Storage checks structure only: paths, event and change
  identities, shared change metadata, a single group and canonical encoding.
  The core applies its own rules. How the core
  handles conflicts outside expenses is [open](spec/features.md#offline-first-sync-and-backends);
  storage does not block them.
- **Accepted remote tip.** The last tip confirmed on the bound remote. After
  integrate it is the fetched tip. After a confirmed push it is the pushed tip.
  It only moves forward. It is dropped when another remote is bound.
- **Pending** means local event IDs missing from the accepted remote tip.
  Without an accepted remote tip, every local event is pending.
- **Partial sync.** If events were integrated and the push then failed, the
  fetched events stay saved, the fetched tip stays accepted and local events
  stay pending. The result is `FetchedNotPushed` plus the cause.
- **Crash during an integration.** Afterwards the adapter presents the local
  log and the accepted remote tip either as they were before that integration
  or as they were after it. In both cases everything acknowledged before the
  crash is kept. A push with no clear result is reconciled before a result is
  reported. The protocol defines how.
- **Retries.** A failed push leaves local events pending. A later sync tries
  again, if the checks pass and the core accepts.
- **Cross-device write exclusion.** Storage, not only the host, must serialize
  successful writes to one shared remote state. The backend provides an atomic
  compare-and-set against the expected remote state, including expected absence,
  or an equivalent lock. For Git, the conditional update of `refs/heads/main`
  from exactly the expected tip or expected absence is this lock: one push wins,
  and the other starts again at fetch. A
  device-local mutex alone does not satisfy this rule. Every adapter passes the
  concurrent two-device push contract.

### Checks on every fetch

Discovery and branch eligibility are resolved before download. A failed check
ends that fetch attempt: no integration and no push follow it. Stages that the
same sync completed earlier stay effective. Local work is kept.

| Discovery order | Check | Result |
|---|---|---|
| 1 | Discovery is ambiguous, or claims absence without authoritative evidence | `InvalidData`; never publish or declare a rewrite |
| 2 | An accepted tip exists but `main` is missing, with or without other branches | `RemoteRewritten` |
| 3 | No accepted tip exists, `main` is missing, and other branches are present | `Unsupported` |

After download, the adapter runs these checks in order before core sees any
fetched event.

| Post-download order | Check | Result |
|---|---|---|
| 1 | A path, ref, encoding, raw event, snapshot group invariant or shared change metadata breaks the structural rules. Incremental append batches are not snapshots | `InvalidData` |
| 2 | An accepted tip is no longer an ancestor, or an accepted event is missing or changed | `RemoteRewritten` |
| 3 | Both sides have events and their group IDs differ | `GroupMismatch` |
| 4 | A nonempty candidate union has other than exactly one `group.created`, counting each distinct event ID once, regardless of byte equality, for this structural check. An empty union is allowed | `InvalidData`, before identity classification or core |
| 5 | An event ID has different content or a different `change_id`, or a `change_id` has different complete event groups across the full union | `IdConflict`, before duplicates are dropped or core is called |

Duplicate IDs are recorded without an early identity return, so they cannot
mask the structural and group checks above.

- The ancestry check is for Git. An adapter without ancestry checks only that
  every accepted event is still present, unchanged.
- After `GroupMismatch`, the adapter stops syncing with that remote. Syncing
  continues only after the user attaches a remote again.

### Attaching a remote

Attaching binds a remote. The first sync with a bound remote that has no
accepted tip runs five steps.

1. **Validate the local snapshot before preparation.** Check raw structure,
   group invariant and complete event/change identities. A malformed local
   snapshot stops before preparation, ref moves or publication, including when
   the remote is absent.
2. **Prepare the history.** For every new binding, the adapter builds a new
   local history from the events alone. It contains only the group's events.
   Nothing from the history of the previous remote is carried over. The
   protocol defines how it is built.
3. **Fetch and check.** The checks under "Checks on every fetch" run.
4. **Compare without moving refs.** The first row that applies decides the
   candidate action:

| Remote | Local log | Result |
|---|---|---|
| No events | No events | Refuse (`NotFound`). Nothing to adopt. |
| No events | Events | Publish the local log. |
| Events | No events | Adopt the remote's events. |
| Events of another group | Events | Refuse (`GroupMismatch`). |
| Events of the same group | Events | Sync as usual. |

5. **Validate, then apply.** Before any adoption, integration or publication,
   core validates the local log together with the deduplicated candidate
   union. A refusal leaves the log and accepted tip unchanged. The `NotFound`
   row for two empty logs needs no validation.

- An authoritatively **empty remote** has no files under `events/`. A README or
  `.gitignore` does not make it non-empty. Local-only candidates still pass the
  local structure and identity gate before publication.
- **Publishing** uses the normal integrate and push. There is one exception.
  When the remote has no branch yet, the adapter pushes the prepared local tip
  as it is. This is the only case in which a branch is created.
- Provision a remote for one group. If two groups publish to one empty remote
  at once, the slower push is rejected, but its events may have reached the
  server. On its next fetch, the slower device gets `GroupMismatch`.
- **Later syncs do not publish.** Once a tip was accepted, a missing branch,
  rewritten history and missing or changed accepted events are refused with
  `RemoteRewritten`.
- If a step before integrate fails, the remote stays bound without an
  accepted tip. Every local event stays pending. A later sync repeats the
  first step that has not completed for this binding, then continues from
  there. Preparation is repeated until it has completed. Nothing is published
  before the history was prepared for the bound remote.
- Once integrate has succeeded, the partial-sync rule applies, also while
  attaching.

## Git adapter

### Local store

- A bare repository (no working tree) in app data, one per group.
- One file per event: `events/<event-type>/<event-id>.json`. The event ID
  identifies the event across the whole tree. The path must match the
  envelope's type. The envelope's `change_id` groups the events of one command;
  identical change retries are no-ops and different content under one change ID
  is `IdConflict`.
- The adapter manages its own refs: the tip of the local log and the accepted
  remote tip of the bound remote. A bare clone has no remote-tracking refs.
  Updates are conditional on the expected object ID. Before every rename or
  deletion, the adapter verifies lockfile existence, regular-file type, and
  descriptor/path device and inode identity, aborting and reporting any
  replacement or disappearance; cleanup never unlinks a replacement lock.
  Deletion coordinates loose and packed-ref locks or fails closed. For
  cooperating Git writers, a packed value must not reappear after a loose ref
  was deleted; non-cooperating tampering is reported where observed, with no
  claim of atomic protection or rollback.
- One commit per appended change, holding all of its event files. The protocol
  defines the change message, the shared author and time, prepared-history
  ordering, and the author of an integration commit. No commit contains a
  device user name.
- The adapter uses one branch, `main`. Other branches are ignored only when
  `main` exists. On fetch, an accepted tip whose `main` disappeared is always
  `RemoteRewritten`, even when other branches exist; without an accepted tip,
  another-branch-only discovery is `Unsupported`. Push keeps its pre-send
  `Unsupported` rule for that advertisement, and reconciliation independently
  uses `Uncertain` for authoritative absence. The adapter never force-pushes
  and never rewrites history that was pushed to its bound remote.
- Files directly in the root, other than `events/`, are allowed, for example a
  README, a `.gitignore` or a license. The remote is authoritative for them:
  a tree the adapter builds takes these files unchanged from the latest fetched
  tip, or from the parent commit when nothing was fetched.
- `events` must be a directory. The adapter refuses every other path outside
  `events/`, every symlink, and every submodule.

### Integrating

1. The checks under "Checks on every fetch" pass. This happens before any ref
   moves.
2. Every raw source satisfies the structural rules. Different group IDs give
   `GroupMismatch`. Otherwise a nonempty candidate union must have exactly one
   `group.created`, counting each distinct event ID once, regardless of byte equality, for this structural check;
   otherwise `InvalidData`. An empty union is allowed. Nothing is pushed and no
   ref moves.
3. Complete event and change identities are compared across the full union
   before duplicates are dropped. Different content or reassigned IDs abort
   the sync with `IdConflict`. Nothing is pushed and local events stay pending.
   Only identical retries collapse.
4. Build the union tree: every event of both tips, plus the root files of the
   fetched tip.
5. If the fetched tip already contains every local event, the local log moves
   to it. Otherwise the adapter writes one commit with two parents.

The adapter never relies on `git merge`.

### Durability

- The adapter writes the objects first and moves the branch second.
- A save acknowledged to the core survives a process crash. Whether it survives
  a power loss depends on file-system syncing. The spike must show it.
- If a push or a ref update has no clear result, the adapter reconciles by event
  ID and content before it retries.

### Recovery

- Integrity check on demand.
- Export of the pending events that are still readable from a damaged store.
  Events that cannot be read are reported.
- A store is replaced only after its readable pending events were exported.
  The old store is kept until the user confirms its removal.

Recovery export is a **salvage artifact**, not an importable events file or a
valid backup. It may lack `group.created` or contain only part of a damaged
change. Incomplete changes must be reported explicitly, and partial recovery
must never be presented as a valid backup or imported through the events-file
procedure.

## Events file

- Export writes one versioned JSON file with a format version, the group ID and
  the group's events. Export requires a nonempty log and refuses an empty log
  with `InvalidData`, producing no file. The file contains at least one event
  and exactly one `group.created`; its header `group_id` equals that of every
  raw creation. The file is the interchange format between backends and the
  backup format. An empty events file is `InvalidData` and is never accepted.
- The events file is a complete group snapshot, not an incremental append
  batch. Import checks, in order:
  - the format version (`Unsupported`) and every raw envelope, source metadata
    and shared change `by` and `at` (`InvalidData`);
  - a nonempty file, its group invariant, and the header group ID against every
    raw `group.created`, plus the local log snapshot's raw structure and
    invariant (`InvalidData`), recording duplicates in both without an early
    identity return;
  - the group ID against the local log (`GroupMismatch`);
  - the candidate union's group invariant, counting each distinct event ID once,
    regardless of byte equality, for this structural check (`InvalidData`);
  - complete event and change identities within the file and against the local
    log before duplicates are dropped (`IdConflict`).
- The core validates the local log together with the deduplicated events of the
  file. Whether it accepts a file with gaps in the event links is the core's
  decision.
- Import appends in one step, conditional on the log revision. The resulting
  nonempty log has exactly one `group.created` (`InvalidData` otherwise). Events
  already present with the same content are skipped. The same event ID or
  `change_id` with different content rejects the whole file; an identical
  change retry is a no-op.
- Import never starts a sync by itself. Imported events stay pending until a
  sync confirms them on the remote.

See [events file](spec/events.md#events-file).

## Credentials and transports

The host owns credentials and device settings. The Git adapter uses `puregit`
0.0.2 as it is, including its own SSH transport; there is no workaround through
`puressh`.

- **SSH keys.** The host stores the key encrypted in app data and hands its
  bytes to the adapter. `puregit` accepts a key path only, so the adapter
  writes an exclusively created temporary 0600 file for each SSH connection and
  removes it afterwards. Temporary paths are also cleaned during next-start
  recovery after a crash; that recovery must be shown before claiming no
  persistent private-key file remains. The key is exportable because it travels
  by QR code.
- **Host key check.** The QR invitation supplies the complete host public key,
  its declared algorithm, the host and port, and its fingerprint. Before
  changing a pin or connecting, the app requires the normalized URL endpoint
  (including default port 22), declared and decoded algorithms, and base64-
  without-padding SHA-256 fingerprint of the decoded key blob to agree. A
  mismatch is `InvalidData`. Only then does it write the host-specific entry to
  `known_hosts` inside the already initialized app-owned `HOME`; invitation
  handling never changes `HOME` or `SSH_AUTH_SOCK`. A valid key conflicting
  with an existing pin is `HostKeyChanged`; the pin is never silently replaced.
  There is no first-contact prompt. Changed host keys and refused logins are
  recognized from the library's error text, the latter as `Auth`.
- **Connection isolation.** Fetch, push, observation and reconciliation use
  direct connection coordinates, never ambient SSH config, URL rewrites, an
  inherited agent or a credential helper. The app points `HOME` once at its
  private directory and removes `SSH_AUTH_SOCK` once during initialization,
  before workers start, never raced per connection. Failures definitely before an update is sent are distinguished
  from ambiguous post-send results; the protocol defines journal disposition.
- **Credential containment.** Passwords, tokens and private keys never appear
  in persisted URLs, config or journals. Journals contain only the sanitized
  bound URL.
- **HTTPS.** A token is offered next to SSH and is recommended when the server
  has a valid certificate. The library must validate that certificate before
  the token is sent, and discovery must be authoritative before absence is
  acted on. Ambiguous discovery is `InvalidData` and cannot authorize publication
  or `RemoteRewritten`; HTTPS remains unavailable until that gate is met. Plain
  `http://` is `Unsupported`; `file://` remains available for local repositories
  and tests. A certificate-validation failure is `Network`, with the certificate
  error preserved as its cause.

The spike and its accepted limitations are recorded in D6 of
[technology-decisions.md](technology-decisions.md).

## Failure model

| Code | Meaning |
|---|---|
| `NotFound` | The store or the remote does not exist, or an attach found nothing to adopt. |
| `InvalidData` | A file, ref, path, invitation or discovery result breaks the structural rules, including an absence claim without authoritative evidence. |
| `IdConflict` | One event ID or `change_id` has two different contents. |
| `GroupMismatch` | The events belong to another group. |
| `Auth` | Authentication failed. |
| `Network` | The remote cannot be reached, or HTTPS certificate validation fails; the cause is preserved. |
| `HostKeyChanged` | No host-key pin exists, or the host key differs from the pinned one. |
| `Unsupported` | The data or remote uses a format this version does not handle. |
| `Io` | A local file system operation failed. |
| `StaleLog` | The local log is not at the revision the core loaded. |
| `RemoteRewritten` | The remote lost its branch, the ancestry of an accepted tip, or an accepted event unchanged. |
| `Cancelled` | The host or the user cancelled the operation. |
| `Rejected` | The remote refused a push for another reason than a moved tip. |
| `RemoteBusy` | The remote moved too often. The sync stopped; nothing is lost. |
| `Uncertain` | The outcome is unknown. Reconcile before a retry. |
| `FetchedNotPushed` | Not an error. A sync integrated events, and delivery of the local events is not confirmed. |

- On fetch, a branch that is missing after its tip was accepted is
  `RemoteRewritten`, never `NotFound`. Pre-send push and reconciliation use
  their separate rules in the protocol.
- A refusal by the core in stage 2 is not a storage error. The core gives its
  own reason.
- A sync result reports progress separately from the cause of a failure.
- A failed step keeps the last acknowledged state.

## Depends on the core

Storage does not decide these. They must be settled before the event envelope
is frozen:

- Which name an author saw during a concurrent rename. History must show
  historical names. The envelope does not record them.
- What a union does to duplicate names and removed participants. The spec
  leaves this [open](spec/features.md#offline-first-sync-and-backends).
- A resolution that arrives before the versions it references. Storage keeps
  such events.

## Other providers

The API must allow these without a change:

| Provider | Event log | Remote exchange |
|---|---|---|
| In-memory, for tests | Events in a list | A second list in the same process |
| HTTP sync server | A local store | Fetch and push events by ID |
| Object storage (WebDAV, S3) | A local store | Event files and a manifest |
| SQL or NoSQL database | An events table | Fetch and push queries |

## Out of scope

- Import of legacy TOML data. A separate tool writes an events file.
- A snapshot cache.
- An authenticity layer. It may come later and is not a storage concern.
- Several groups per device.

## Implementation base

Implementation lives on `puregit-storage`, created from `origin/rewrite` at
`1779a3b`. Port our event layout, canonical bytes, validation gate, journals
and error behavior into its `storage-git`, then adapt core to validate fetched
events before they are merged. Where the approaches are equivalent, keep the
rewrite choices: device-local session state, the reducer called by storage on
load, the `Storage` trait names, `expected_version`, and one workspace with
core and UI.

## Breaking-data publication

After the ported writer passes its contract tests, use that writer to generate
a fresh test group; do not substitute a hand-built fixture or the old format.
Publish it to <https://github.com/Wuestenschiff/bc-40c3-test>. This is a
one-off operator procedure, not an exception available to the storage adapter:

1. Generate and verify the new-format history locally and capture its full tip
   `N`. In one remote observation, capture the full current `main` OID `O` and
   the state of `archive/legacy-format`. At decision time `O` was
   `d7df70c4cf004f312042920cc492bf94000c638b`; never assume it is unchanged.
2. Stop on any mismatch. If the newly observed `O` differs from the
   decision-time OID above, stop for explicit operator reapproval of the new OID
   and any intervening work; do not proceed under the earlier approval. Require
   `N != O` and require the archive to be absent; any existing archive stops the
   procedure, even if it holds `O`. There is no automatic idempotent retry. The
   subsequent update must still find `main` at `O`.
3. Update `main` from `O` to `N` and create the archive at `O` in one atomic
   push, with an explicit lease for `main` at `O` and expected absence of the
   archive. Both refs change in this transaction. Both client and server must
   enforce both conditions in that same transaction; an up-to-date porcelain
   result is not lease evidence and must not be relied on. If either side cannot
   enforce the atomic update and both leases, stop; do not fall back to
   sequential, up-to-date, or unconditional force pushes.
4. Independently read both remote refs and require `main == N` and
   `archive/legacy-format == O`. Then fetch the published `main` with the
   ported reader and verify its event files and change grouping before calling
   the publication complete. Stop and preserve the evidence on any mismatch.

## Crates

One Cargo workspace holds `core`, the UI, `storage` for the API and errors,
`storage-json`, `storage-git`, conformance tests and `import-legacy`.
