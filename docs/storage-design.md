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
| 1. Fetch | Adapter | Download the remote tip within limits, for the log revision the core loaded. If the log is not at that revision, return `StaleLog`. Run the checks under "Checks on every fetch". Hand the core the events it does not have yet. The local log is unchanged. |
| 2. Validate | Core | Fold local plus fetched events. Accept, or refuse with the core's own reason. |
| 3. Integrate | Adapter | Build the union of both tips by event ID. Move the local log to it and record the fetched tip as accepted, unless the log is no longer at that revision (`StaleLog`). |
| 4. Push | Adapter | Push the integrated log with the expected remote tip. Read the result for that branch. If the remote moved, start again at fetch, a bounded number of times. If the outcome is unclear, reconcile by event ID and content. |

- **One bound remote.** A store has at most one bound remote. The host binds a
  remote when the user attaches it. This replaces the previous one. Every
  operation of a sync belongs to one binding. The host does not attach a remote
  while a sync runs on that store.
- **Validation is bound to what was read.** The core's decision covers the
  bound remote, one local revision and one remote tip. The push sends exactly
  the integration result built from them. If the log moved, the core loads
  again and checks its command against the new state before it retries.
- **Push gate.** Storage checks structure only: paths, event IDs, a single
  group and canonical encoding. The core applies its own rules. How the core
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

### Checks on every fetch

The adapter runs these checks before the core sees any fetched event. A failed
check ends that fetch attempt: no integration and no push follow it. Stages
that the same sync completed earlier stay effective. Local work is kept.

| Check | Result |
|---|---|
| A path, a ref or an encoding breaks the structural rules | `InvalidData` |
| The branch is missing, although a tip of it was accepted | `RemoteRewritten` |
| An accepted tip is no longer an ancestor of the fetched tip, or an accepted event is missing or changed | `RemoteRewritten` |
| Events on the remote, but not exactly one `group.created` | `InvalidData` |
| Both sides have events and their group IDs differ | `GroupMismatch` |

- The ancestry check is for Git. An adapter without ancestry checks only that
  every accepted event is still present, unchanged.
- After `GroupMismatch`, the adapter stops syncing with that remote. Syncing
  continues only after the user attaches a remote again.

### Attaching a remote

Attaching binds a remote. The first sync with a bound remote that has no
accepted tip runs three steps.

1. **Prepare the history.** If another remote was bound before, the adapter
   builds a new local history from the events alone. It contains only the
   group's events. Nothing from the history of the previous remote is carried
   over. The protocol defines how it is built.
2. **Fetch and check.** The checks under "Checks on every fetch" run.
3. **Compare.** The first row that applies decides:

| Remote | Local log | Result |
|---|---|---|
| No events | No events | Refuse (`NotFound`). Nothing to adopt. |
| No events | Events | Publish the local log. |
| Events | No events | Adopt the remote's events. |
| Events of another group | Events | Refuse (`GroupMismatch`). |
| Events of the same group | Events | Sync as usual. |

- An **empty remote** has no files under `events/`. A README or `.gitignore`
  does not make it non-empty.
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
  envelope's type.
- The adapter manages its own refs: the tip of the local log and the accepted
  remote tip of the bound remote. A bare clone has no remote-tracking refs.
- One commit per appended event. Message: `<event type> <record ID>`. The
  protocol lists the record ID of each event type. It also defines the author
  of an integration commit and of an event without a known actor. No commit
  contains a device user name.
- The adapter uses one branch, `main`. Other branches are ignored. The adapter
  never force-pushes and never rewrites history that was pushed to its bound
  remote.
- Files directly in the root, other than `events/`, are allowed, for example a
  README, a `.gitignore` or a license. The remote is authoritative for them:
  a tree the adapter builds takes these files unchanged from the latest fetched
  tip, or from the parent commit when nothing was fetched.
- `events` must be a directory. Any other path outside `events/`, and any
  symlink, is refused.

### Integrating

1. The checks under "Checks on every fetch" pass. This happens before any ref
   moves.
2. Build the union tree: every event of both tips, plus the root files of the
   fetched tip.
3. The same event ID with different content on the two sides aborts the sync.
   Nothing is pushed, local events stay pending, the result is `IdConflict`.
4. A union with other than exactly one `group.created` is refused with
   `InvalidData`. Nothing is pushed and no ref moves.
5. If the fetched tip already contains every local event, the local log moves
   to it. Otherwise the adapter writes one commit with two parents.

The adapter never relies on `git merge`.

### Durability

- The adapter writes the objects first and moves the branch second.
- A save acknowledged to the core survives a process crash. Whether it survives
  a power loss depends on file-system syncing. The spike must show it.
- If a push or a ref update has no clear result, the adapter reconciles by event
  ID and content before it retries.

### Limits

- Limits protect the device from a remote or a file that is too large. They
  apply to incoming data. They never reject a local append and never reject an
  outgoing push on their own. A successful sync still needs an acceptable
  fetch.
- Three limits on incoming data: file size, event count per fetch and history
  depth per fetch. The protocol sets the numbers, far above hundreds of
  events.
- Data beyond a limit is refused with `LimitExceeded`, never truncated.
  Nothing is integrated.
- A group that outgrows a limit cannot sync until a newer version of the app
  raises the limit. Local work is kept and can be exported.
- Symlinks, submodules and unexpected paths are refused.

### Recovery

- Integrity check on demand.
- Export of the pending events that are still readable from a damaged store.
  Events that cannot be read are reported.
- Free-disk-space check before a fetch.
- A store is replaced only after its readable pending events were exported.
  The old store is kept until the user confirms its removal.

## Events file

- Export writes one versioned JSON file with a format version, the group ID and
  the group's events. The group ID equals the `group_id` of the file's
  `group.created` event. The file is the interchange format between backends
  and the backup format.
- Import checks:
  - the format version (`Unsupported`);
  - the structure (`InvalidData`);
  - the group ID equals the `group_id` of the file's `group.created`
    (`InvalidData`);
  - the group ID equals the one in the local log, or the local log is empty
    (`GroupMismatch`).
- The core validates the local events together with the events of the file.
  Whether it accepts a file with gaps in the event links is the core's
  decision.
- Import appends in one step, conditional on the log revision. The resulting
  log has exactly one `group.created` (`InvalidData` otherwise). Events
  already present with the same content are skipped. The same ID with different
  content rejects the whole file.
- Import never starts a sync by itself. Imported events stay pending until a
  sync confirms them on the remote.

See [events file](spec/events.md#events-file).

## Credentials

The host owns credentials and device settings. The Git adapter gets two small
ports from the host:

- **SSH keys.** The host stores the key encrypted in app data and hands it to
  the adapter in memory. The adapter never reads or writes key files. The key
  is exportable because it travels by QR code.
- **Host key check.** Before the first authentication, the host shows the
  fingerprint for that server and port. The host key is pinned only after the
  user confirms. A declined key aborts without pinning (`Cancelled`). A changed
  key later is a hard error (`HostKeyChanged`), not a prompt.

The Git library, `git2` or `gix`, is chosen by a spike, not in advance.

## Failure model

| Code | Meaning |
|---|---|
| `NotFound` | The store or the remote does not exist, or an attach found nothing to adopt. |
| `InvalidData` | A file, ref or path breaks the structural rules. |
| `IdConflict` | One event ID has two different contents. |
| `GroupMismatch` | The events belong to another group. |
| `Auth` | Authentication failed. |
| `Network` | The remote cannot be reached. |
| `HostKeyChanged` | The host key differs from the pinned one. |
| `Unsupported` | The data or remote uses a format this version does not handle. |
| `Io` | A local file system operation failed. |
| `StaleLog` | The local log is not at the revision the core loaded. |
| `RemoteRewritten` | The remote lost its branch, the ancestry of an accepted tip, or an accepted event unchanged. |
| `LimitExceeded` | A fetch or an incoming file is beyond a limit. |
| `Cancelled` | The host or the user cancelled the operation. |
| `Rejected` | The remote refused a push for another reason than a moved tip. |
| `RemoteBusy` | The remote moved too often. The sync stopped; nothing is lost. |
| `Uncertain` | The outcome is unknown. Reconcile before a retry. |
| `FetchedNotPushed` | Not an error. A sync integrated events, and delivery of the local events is not confirmed. |

- A branch that is missing after its tip was accepted is `RemoteRewritten`,
  never `NotFound`.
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
- The size of the events the core produces. They stay below the adapter's
  file-size limit, or other devices refuse to fetch them.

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

## Proposed crates

A Cargo workspace with `storage` for the API and errors, `storage-git`, a
conformance-test crate and `import-legacy`.
