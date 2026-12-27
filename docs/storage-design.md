# Storage design

How BorrowChecker stores and syncs a dataset's Group histories. The [behavior spec](spec/index.md)
is the source of truth. This document records the storage decisions behind it,
against requirements R1 to R13 in [technology-decisions.md](technology-decisions.md).

Status: design, not implemented. The exact rules are in the
[storage protocol](storage-protocol.md).

## Goals

- The event log is the only source of truth for accounting. The core folds it on every load.
  v1 keeps no snapshot cache.
- Storage unions events by ID. It never decides conflicts or validates domain
  rules.
- Ship-ready on Android and Linux.
- Hundreds of events per Group. Several Groups per storage dataset.
- Writers are trusted. Files are readable JSON, not hand-editable, plaintext.

## Two capabilities

A store is built from two capabilities:

| Capability | Holds | Used for |
|---|---|---|
| Event log | The dataset's events on this device | Load and append |
| Remote exchange | The remote bound to that log | Fetch, integrate, push |

Both are blocking. The host runs them on a worker thread, one operation at a
time per store. Nothing in the API assumes a single group per device.

These are capabilities of the object-safe `Storage` trait, not separate public
interfaces. The API keeps a monotonic local version and conditional `commit`
with `expected_version`; Git refs also have their own expected object IDs.

- A stale save fails with `VersionMismatch` and changes nothing. Save
  acknowledgment covers shared history, local session state and the durable
  operation receipt. Session-only changes create no Git commits or pending
  entries.
- An identical complete change is a no-op. Reusing an event or change ID
  with different content rejects the whole batch with `IdConflict`.
- Each independent input forms complete changes with shared `group_id`, `by`,
  `at` and causal `basis`. Different complete changes under one `change_id`, or reassignment of an
  event ID to another change, is `IdConflict` before duplicates are dropped or
  core is called. Mixed metadata within one change is `InvalidData`.
- Append receives an already command-validated batch from core. Storage repeats
  structural and identity checks but does not call core again; fetch and import
  have their own pre-merge core gates. Incremental batches need no
  `group.created`.
- Storage checks that every Group represented in a full snapshot or candidate
  union has exactly one distinct `group.created`. Invalid scope is
  `InvalidData`. Core validates the causal graph and Group-local actor, member,
  record, predecessor and correction references, and enforces causal closure on
  the complete candidate: all causal dependencies must be present regardless of
  file or time order, and genuinely incomplete history is rejected before
  integration. Storage's coverage checks are opaque structural checks only,
  labeled as such. Event and change identities
  are dataset-wide.
- An envelope keeps unknown fields with their values. The content identity of
  an event is the hash of the canonical encoding of all its fields, known and
  unknown. It does not depend on spelling or whitespace. This lets a later
  version add fields to new events. Existing events are never extended, because
  any change alters their identity. Canonical bytes are authoritative across
  all adapters and transfer paths: deep unknown values are kept as exact
  standalone bytes (Envelope-only persistence with a flat canonical value),
  never reparsed recursively through `serde_json::Value`.
- A Group gets its ID from the app at creation (`group.created`). The dataset's
  persistent UUID is storage metadata, not a Group ID, a credential or part of
  event content. Repository access normally exposes all Groups in the dataset.

Fetch, integration and push are internal stages of the adapter's public
`sync()` operation. It calls the injected core reducer before integration.

## Remote exchange

One sync runs four stages. Every adapter, Git or not, runs the same four.

| Stage | Run by | What happens |
|---|---|---|
| 1. Fetch | Adapter | Download the remote tip for the selected local revision. Reject a stale revision with `VersionMismatch`. Hand the core the checked, deduplicated candidate events. The local log is unchanged. |
| 2. Validate | Core | Fold local plus fetched candidates. Accept, or refuse with the core's own reason. |
| 3. Integrate | Adapter | Build the union of both tips by event and change identity. Move the local log to it and record the fetched tip as accepted, unless the log is no longer at that revision (`VersionMismatch`). |
| 4. Push | Adapter | Push the integrated log with the expected remote tip. Read the result for that branch. If the remote moved, start again at fetch, a bounded number of times. If the outcome is unclear, reconcile by event ID and content. |

- **One bound remote.** A store has at most one bound remote. Opening another
  backend selects its own dataset, not an implicit transfer. A backend switch
  is staged: the new backend is opened and its hydration validated before the
  handle is replaced, dataset-specific revision, history and selection are
  reset and old callbacks invalidated, unresolved saves block the switch, and
  credentials never carry over across endpoints. Every
  operation of a sync belongs to one binding. The host does not attach a remote
  while a sync runs on that store.
- **Validation is bound to what was read.** The core's decision covers the
  bound remote, one local revision and one remote tip. The push sends exactly
  the integration result built from them. If the log moved, the core loads
  again and checks its command against the new state before it retries.
- **Push gate.** Storage checks structure only: paths, event and change
  identities, shared change metadata, Group scope and canonical encoding.
  Core validates the whole candidate before integration. A failure can block
  sync for every Group in the dataset; Group badges only filter pending events.
- **Accepted remote tip.** The last tip confirmed on the bound remote. After
  integrate it is the fetched tip. After a confirmed push it is the pushed tip.
  It only moves forward. It is dropped when another remote is bound.
- **Pending** means local event IDs missing from the accepted remote tip.
  Without an accepted remote tip, every local event is pending.
- **Partial sync.** If events were integrated and the push then failed, the
  fetched events stay saved, the fetched tip stays accepted and local events
  stay pending. The result is `Ok` with `failure` set to the cause and
  `pushed` false — success-with-failure, not an error — and the caller
  hydrates from the retained integration even on failed publication. `pushed`
  means confirmed delivery of the outgoing events, not an attempted update.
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
| 2 | An accepted tip is no longer an ancestor, an accepted event is missing or changed, or valid source structure no longer contains an accepted manifest | `RemoteRewritten` |
| 3 | The manifest's valid UUID differs from the expected dataset UUID | `DatasetMismatch` |
| 4 | A represented Group in the candidate union does not have exactly one distinct creation event ID | `InvalidData`, before identity classification or core |
| 5 | An event ID has different content or a different `change_id`, or a `change_id` has different complete event groups across the full union | `IdConflict`, before duplicates are dropped or core is called |

Duplicate IDs are recorded without an early identity return, so they cannot
mask structural or dataset-binding checks.

- The ancestry check is for Git. An adapter without ancestry still checks for
  loss of accepted metadata or event bytes.
- After `DatasetMismatch`, the adapter stops syncing with that remote. Syncing
  continues only after the user attaches a remote again.

### Opening or initializing a remote

A new connection fetches and adopts an existing valid manifest and history
after validation. An existing dataset binding requires the expected UUID,
even if the repository has no events. Validate local snapshot structure and
complete identities before any preparation or publication.

An uninitialized remote authoritatively has neither a manifest nor events.
Allowed root files such as a README do not prevent initialization. An explicit
initialization publishes only the manifest, preserving those root files and
using compare-and-set against the observed tip or expected branch absence.
Initialization has its own journal, distinct from the push journal: the
expected old tip or absence, the proposed tip and the manifest. Zero event
equality cannot confirm manifest publication; confirmation requires the
proposed tip or a descendant retaining the exact manifest. An unknown reply
retains the journal and blocks Group writes. An unbound client losing that
race fetches and adopts the winner's UUID before publishing any Group events,
and a definite race loser adopts only from a pristine cache. An already
identified dataset never changes its UUID or implicitly transfers events to a
different dataset. Ambiguous discovery or events without a valid manifest
cannot authorize initialization. Ordinary sync never initializes a remote.
An established cached backend reopens offline: load and append work with an
unresolved push journal, sync does not.

Once a tip is accepted, a missing branch or lost accepted history is
`RemoteRewritten`; neither reopening nor the no-migration decision authorizes
replacing a remote. After integration, the normal partial-sync rule applies.

## Git adapter

### Local store

- A bare repository (no working tree) in app data, one per dataset.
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
- The manifest is a reserved root file and must not change the dataset's
  identity. Other regular root files are allowed, for example a
  README, a `.gitignore` or a license. The remote is authoritative for those files:
  a tree the adapter builds takes these files unchanged from the latest fetched
  tip, or from the parent commit when nothing was fetched.
- `events` must be a directory. The adapter refuses every other path outside
  `events/`, every symlink, and every submodule.

### Integrating

1. The checks under "Checks on every fetch" pass. This happens before any ref
   moves.
2. Every raw source satisfies the structural rules. A different valid dataset
   UUID gives `DatasetMismatch`. Every represented Group in the union must have
   exactly one distinct creation event ID (`InvalidData` otherwise). An empty
   union is allowed. A failed check prevents integration and push.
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
- A local save is its own durable transaction: objects, then a save journal
  recording the old and new log object IDs, the old and new local revisions
  and the exact receipt and session intent, then the conditional log ref move,
  then the durable metadata, then the journal removal. Recovery accepts only
  matching old or new states and fails closed otherwise. A session-only save
  atomically updates local metadata without creating a shared commit.
  Recovery and mutations are serialized across handles, and receipts are
  never inferred from the remote.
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

## Transfer formats

- **Group export/import** transfers one Group's complete history without
  changing the destination dataset's ID. Import validates the source and the
  whole destination union, including dataset-wide event and change identities,
  before a conditional save. Identical complete changes are no-ops; conflicting
  identities reject the whole operation.
- **Dataset backup/restore** transfers the manifest and all Group histories.
  Restore requires a pristine, unbound target and preserves the backed-up
  dataset ID. It does not replace remote history.
- Both preserve canonical event bytes and IDs. Both reject empty event files
  and empty exports (`InvalidData`). Imports and restores do not start a sync.
  Transferred events are pending until confirmed on a bound remote.

See [transfer formats](storage-protocol.md#8-transfer-formats).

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
| `NotFound` | The requested store, remote or record does not exist. |
| `InvalidData` | A file, ref, path, invitation or discovery result breaks the structural rules, including an absence claim without authoritative evidence. |
| `IdConflict` | One event ID or `change_id` has two different contents. |
| `DatasetMismatch` | A valid dataset UUID differs from the expected dataset UUID. Malformed Group scope is `InvalidData`, not a binding mismatch. |
| `Auth` | Authentication failed. |
| `Network` | The remote cannot be reached, or HTTPS certificate validation fails; the cause is preserved. |
| `HostKeyChanged` | No host-key pin exists, or the host key differs from the pinned one. |
| `Unsupported` | The data or remote uses a format this version does not handle. |
| `Io` | A local file system operation failed. |
| `VersionMismatch` | `expected_version` is not the current local version. |
| `RemoteRewritten` | The remote lost its branch, the ancestry of an accepted tip, an accepted manifest, or an accepted event unchanged. |
| `Cancelled` | The host or the user cancelled the operation. |
| `Rejected` | The remote refused a push for another reason than a moved tip. |
| `RemoteBusy` | The remote moved too often. The sync stopped; nothing is lost. |
| `Uncertain` | The outcome is unknown. Reconcile before a retry. |

- On fetch, a branch that is missing after its tip was accepted is
  `RemoteRewritten`, never `NotFound`. Pre-send push and reconciliation use
  their separate rules in the protocol.
- A refusal by the core in stage 2 preserves the reducer's reason in the API failure.
- A sync result reports progress separately from the cause of a failure.
- A failed step keeps the last acknowledged state.

## Depends on the core

Core owns the semantic Group checks and the replay policy for
[historical names](spec/history.md#what-to-keep). Per-record links cannot
prove which label an author observed. Duplicate names are allowed and removed
members remain in history.

## Other providers

The API must allow these without a change:

| Provider | Event log | Remote exchange |
|---|---|---|
| In-memory, for tests | Events in a list | A second list in the same process |
| HTTP sync server | A local store | Fetch and push events by ID |
| Object storage (WebDAV, S3) | A local store | Event files and a manifest |
| SQL or NoSQL database | An events table | Fetch and push queries |

## Out of scope

- Migration or compatibility with legacy data formats.
- A snapshot cache.
- An authenticity layer. It may come later and is not a storage concern.
- Multiple saved connections, Group transfer UI, and selective sync.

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
`storage-json`, `storage-git` and conformance tests.
