# Storage protocol

The exact rules every storage adapter follows. The [storage design](storage-design.md)
gives the reasons; this document is normative.

Status: draft, not implemented. Protocol version 1. Section 12 records the
wire-format decisions settled with the core. Section 13 lists what the spike and
the hardening tests must show. Version 1 is frozen only when section 13's open
list is empty and the remaining core decisions in the storage design are settled.

## 1. Canonical encoding

The canonical encoding turns a JSON value into bytes. Two independent
implementations must produce the same bytes for the same value.

### Serialization

A value is written at a depth. The top-level value has depth 1.

| Value | Bytes |
|---|---|
| Object with members | `{`, LF, the members, LF, two spaces per level of depth minus one, `}` |
| Member | Two spaces per level of depth, the key as a string, `: ` (colon and one space), the value at depth plus one |
| Array with elements | `[`, LF, the elements, LF, two spaces per level of depth minus one, `]` |
| Element | Two spaces per level of depth, then the value at depth plus one |
| Joining | Complete members, and complete elements, are joined by a comma and a LF |
| Empty object, empty array | `{}` and `[]` |
| `true`, `false` | The word |
| String | `"`, each character as written below, `"` |

Keys are sorted by Unicode code point, not by UTF-16 order. Equal keys are not
allowed.

A file is the top-level value, then one LF. The file is UTF-8 without a byte
order mark. It contains no other whitespace and no other line endings.

### Strings

| Character | Bytes |
|---|---|
| `"` | `\"` |
| `\` | `\\` |
| U+0008, U+0009, U+000A, U+000C, U+000D | `\b`, `\t`, `\n`, `\f`, `\r` |
| U+0000 to U+001F, others | `\u00xx`, two lowercase hex digits |
| Everything else | The character, in UTF-8 |

### Not allowed

Numbers, `null` and escape sequences other than those above. Section 8 makes
one exception for the header of an events file.

### Test vectors

The bytes of each vector are the content inside the fences, excluding the
fence lines. The closing brace is followed by exactly one LF; no additional
bytes follow. The vectors test canonical encoding, not domain validity; domain
validity depends on context and section 12.

Vector 1 is 356 bytes. Its SHA-256 is
`32280e4d8f76876059ab25e48593d6e607133e40de8ae714758a9d766cda26b1`.

```json
{
  "at": "2026-12-27T10:15:30Z",
  "by": "11111111-1111-4111-8111-111111111111",
  "change_id": "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaa1",
  "id": "7f2f9d3e-5c1b-4a8e-9d0a-2b3c4d5e6f70",
  "payload": {
    "entity_id": "11111111-1111-4111-8111-111111111111",
    "new_display_name": "Bo \"Bo\" Ångström"
  },
  "previous": [],
  "type": "entity.renamed"
}
```

Vector 2 is 786 bytes. Its SHA-256 is
`08e93c419fc3bf9c9e5df0037e0a3352cfa7c97204b719a4c2ac03bc495cb3e2`.

```json
{
  "at": "2026-12-27T09:15:30Z",
  "by": "11111111-1111-4111-8111-111111111111",
  "change_id": "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaa2",
  "corrects": "0a0b0c0d-0000-4000-8000-000000000008",
  "id": "0a0b0c0d-0000-4000-8000-000000000001",
  "payload": {
    "expense": {
      "amount": "12.5",
      "emoji": "😀",
      "flags": true,
      "note": "line1\nline2 \u0001\u001f \"quoted\" \\ back",
      "splits": []
    },
    "x_future": {
      "nested": [
        true,
        false,
        {
          "": "empty key",
          "é": "e-acute",
          "�": "U+FFFD. By code point it sorts before the non-BMP key.",
          "😀": "non-BMP key"
        }
      ]
    }
  },
  "previous": [
    "0a0b0c0d-0000-4000-8000-000000000009"
  ],
  "type": "expense.created"
}
```

## 2. Events

Each event is one file. Its bytes are the canonical encoding of the event.

### Content identity

The content identity of an event is the SHA-256 of its canonical bytes, as a
lowercase hex string. It is not stored. Two events have the same content when
their canonical bytes are equal.

### Rules

| Item | Rule |
|---|---|
| UUID | Lowercase, 8-4-4-4-12 hex digits |
| `id`, each item of `previous` | An event UUID |
| `change_id` | A change UUID. Events produced by one command share it; it groups their files in one Git commit and lets the core check that change before retrying. It does not replace the event `id`. |
| `corrects` | Optional change UUID of the complete change explicitly corrected or reversed. It references a `change_id`, not an event ID; `previous` separately references event IDs. |
| `by` | A UUID or the exact string `unknown` |
| `previous` | An array of distinct UUIDs. It may be empty. |
| `type` | Lowercase ASCII letters and underscores in dot-separated parts. At least two parts. At most 64 characters. Matches `[a-z]+(?:_[a-z]+)*(?:\.[a-z]+(?:_[a-z]+)*)+`. |
| `at` | The UTC profile below |
| `payload` | An object |
| `group_id` in `group.created` | A UUID |
| Required keys | `id`, `change_id`, `type`, `payload`, `at`, `by`, `previous` |
| Optional key | `corrects` |
| Unknown keys | Kept with their values |

One command has one actor and one timestamp. Events it produces therefore
share `change_id`, `by` and `at`, while each event keeps its own `id` and
payload. Imported history retains the change grouping of its source.

An independent append batch, events file, log tip, accepted tip or fetched tip
is one **identity source**. A **change group** is the set of events with one
`change_id`; it may be incremental and need not contain `group.created`. A
**group snapshot** is a log tip, accepted tip, fetched tip or events file. Every
nonempty snapshot has exactly one `group.created`. An incremental append batch
is not a snapshot and has no such requirement.

Within one identity source, storage records every raw event and duplicate ID
without returning an identity error early, and validates all raw envelopes and
source metadata, including shared `by` and `at` within each change. For
structural counting only, distinct event IDs are counted once regardless of
byte equality, while conflicting duplicates remain recorded as deferred
`IdConflict` evidence. Storage then applies the snapshot invariant when the
source is a snapshot and checks group identity. Complete change groups are compared across sources before log
duplicates are dropped, and deferred identity conflicts are returned only after
the structural and group checks. Thus a duplicate cannot mask those checks. A
flat source containing several events with one `change_id` represents one
complete change group, not overlapping retries. A change group's identity is
its `change_id` plus the set of event IDs and their canonical bytes; event order
is not part of that identity. An event ID may not be reassigned to a different
`change_id` across sources.

Storage structurally validates the envelope, including `at` and `by`. A
noncanonical envelope is `InvalidData`. Storage treats the payload as an object;
the payload-domain rules in section 12 belong to the core, which accepts or
refuses them with its own reason.

Existing events are never normalized in place. Their canonical bytes establish
their identity. Conversion rules apply when a core creates a new event, not when
storage reads an existing one. Unknown envelope and payload members retain their
values and remain part of content identity. The core refuses missing, mistyped,
or mixed known variant fields; unrelated unknown members are preserved.

The size of an event is not part of its validity.

The shared events are the types listed as shared in
[events.md](spec/events.md), and unknown types. A file of a type listed there
as a local session event is `InvalidData`.

A file that differs from the canonical encoding of its content, even in
whitespace, is `InvalidData`.

### UTC timestamp profile

`at` uses exactly this form:

```text
YYYY-MM-DDTHH:MM:SSZ
```

- `T` and `Z` are uppercase. Year, month, day, hour, minute, and second have
  exactly the widths shown and use ASCII digits.
- The value must be a valid RFC 3339 Gregorian calendar date and time, subject
  to these restrictions: a real month and day, hour `00` through `23`, and
  minute `00` through `59`.
- Numeric offsets and fractional seconds are forbidden in an incoming event. A
  core truncates subsecond clock precision when creating an event; it does not
  round. Storage never rewrites an existing timestamp.
- Seconds are `00` through `59`, except for the pinned positive leap-second
  table below. A second of `60` is valid only at `23:59:60Z` on a date in that
  table. Unknown future leap dates and negative leap seconds are rejected until
  a protocol and core update pins their policy.

The version 1 table is pinned to the public-domain IANA tzdb 2026f
`leap-seconds.list` (file expiration 28 June 2027), not to a library or a
network resource:

```text
1972-06-30  1972-12-31  1973-12-31  1974-12-31  1975-12-31
1976-12-31  1977-12-31  1978-12-31  1979-12-31  1981-06-30
1982-06-30  1983-06-30  1985-06-30  1987-12-31  1989-12-31
1990-12-31  1992-06-30  1993-06-30  1994-06-30  1995-12-31
1997-06-30  1998-12-31  2005-12-31  2008-12-31  2012-06-30
2015-06-30  2016-12-31
```

Source: <https://data.iana.org/time-zones/tzdb-2026f/leap-seconds.list>. Every
implementation uses this exact table. A later announced leap second requires an
explicit table update; implementations must not consult different local
leap-second databases.

Accepted: `2016-12-31T23:59:60Z` and `2026-12-27T09:15:30Z`. Rejected:
`2017-12-31T23:59:60Z` (not in the pinned table), `2026-12-27T23:59:60Z`,
`2026-02-29T10:15:30Z` (not a calendar date), `2026-12-27T24:00:00Z` (invalid
hour), `2026-12-27T10:15:30+01:00`, and `2026-12-27T10:15:30.5Z`.

When constructing an event, a core converts an offset timestamp to UTC; for
example, `2026-12-27T10:15:30+01:00` becomes `2026-12-27T09:15:30Z`.

### Unknown actor

`by` is either a lowercase UUID in the 8-4-4-4-12 form or the exact string
`unknown`. The marker is reserved for imported history whose actor cannot be
established. A core must not create it for a new local action; new actions name
the acting entity, and self-registration uses the newly created entity ID.
Storage cannot determine provenance, so it accepts the marker structurally and
the core applies the emission rule in its import and command paths.

### Duplicates

Two events with one ID are handled by their content:

| Content | Result |
|---|---|
| Equal | One event. The other copy is dropped. |
| Different | `IdConflict`. Nothing is appended or integrated. |

This holds within one identity source and across sources.

A `change_id` follows the same identity rule at complete-group granularity. A
retry is identical when its group has the same set of event IDs with equal
canonical bytes; event order does not change that identity. An identical retry
is a no-op. The same `change_id` with a different complete group, or an event
ID assigned to a different `change_id`, is `IdConflict`. The conflicting
append, import or integration attempt changes nothing; stages completed
earlier in the same sync remain effective. Comparisons across sources happen
before identical log duplicates are dropped, so a conflicting event cannot be
hidden from core validation.

## 3. Repository

| Item | Rule |
|---|---|
| Branch in use | `refs/heads/main`. Other branches are ignored. |
| Events | `events/<type>/<id>.json`, one event per file |
| Path | Must match the `type` and `id` of the event in the file |
| `events` | A directory. It may be absent when there are no events. |
| Type directory | Mode `040000`. Not empty. |
| Event file | Mode `100644` |
| Root files | Regular files directly in the root, mode `100644` |
| Root directories | Only `events` |
| Refused | Any other path or mode: symlinks, submodules, executable files |
| Event ID | Occurs once in a tree. Twice in one tree is `InvalidData`. |

The app writes nothing outside `events/`. Root files are copied from the
remote.

### Tips

| Term | Meaning |
|---|---|
| Log tip | The commit of `refs/borrow-checker/log`. A log without this ref has no tip and no events. |
| Remote tip | The commit of `main` on the remote. A remote without `main` has no tip. |
| Empty | No events under `events/`. A log, a remote or a tree can be empty. Remote emptiness is asserted only after authoritative discovery; a remote can be empty with or without a `main`. |

### The group invariant

Every nonempty **group snapshot** has exactly one `group.created`. The resulting
candidate union has the same rule when it is nonempty; an empty union is allowed
and can produce `NotFound` on attachment. An incremental append batch is not a
snapshot and need not contain `group.created`.

For the union's structural check only, each event ID is counted once; this does
not drop duplicates or hide their content from identity classification.
Genuinely different group IDs are `GroupMismatch` before this union check.
Commits between two tips are not checked.

Every distinct `group.created` event ID counts once in every flat source and in
the union, independently of byte equality. The same creation ID with different
bytes therefore still counts once for the invariant, then produces deferred
`IdConflict` after the structural and group checks. Different creation event
IDs count separately, even when their group UUIDs match. A repeated path in a
Git tree is always `InvalidData`, regardless of whether its bytes match.

An events-file header's `group_id` must equal the `group_id` of every raw
`group.created` in that file; a mismatch is source-structure `InvalidData`. When
creation events are present in an incremental append batch, all supplied
creation UUIDs must agree, matching the log when the log supplies one; a batch
may supply no creation. Different supplied UUIDs are `GroupMismatch` before the
resulting-union invariant. A snapshot with multiple creation IDs is
source-structure `InvalidData` before cross-source group comparison.

## 4. Local store

| Item | Rule |
|---|---|
| Repository | Bare. One per group, in a directory the host provides. |
| Config | No system or global config. No URL rewrites. The bound URL is used for fetch and push alike. |
| Local log tip | `refs/borrow-checker/log` |
| Accepted remote tip | `refs/borrow-checker/remote` |

Every local ref update is conditional on its expected object ID and holds the
appropriate Git locks. Before every rename or deletion, the adapter verifies
lockfile existence, regular-file type, and descriptor/path device and inode
identity. It aborts and reports a replacement or disappearance, and cleanup
never unlinks a replacement lock. Deletion coordinates the loose-ref and
`packed-refs` locks, or fails closed when packed state cannot be locked and
checked. For cooperating Git writers, a packed value must not reappear after a
loose ref was deleted. Non-cooperating pathname tampering is detected and
reported where observed; the protocol claims neither atomic protection nor
rollback against it.

The adapter keeps its state in the repository config:

| Key | Values | Meaning |
|---|---|---|
| `borrowchecker.remote.url` | Absent, or a sanitized URL without passwords, tokens or private keys | The bound remote |
| `borrowchecker.remote.phase` | `prepare`, `sync` | Whether the history was prepared for the bound remote |
| `borrowchecker.remote.blocked` | Absent, `group-mismatch`, `rewritten`, `uncertain` | Why syncing stopped |

And in journals, each a single line of space-separated values:

| Key | Values | Meaning |
|---|---|---|
| `borrowchecker.integrate.pending` | URL, old log tip, new log tip, fetched tip | An integration that has not completed |
| `borrowchecker.push.pending` | URL, expected remote tip or `-`, pushed tip | A push whose delivery is not settled |
| `borrowchecker.binding.pending` | URL | A binding that has not completed |

A journal is written to disk before the state it protects changes. That state
is written to disk before the journal is removed. A blocked remote has no push
journal.

### Commits

One commit per appended change. The commit holds every event file of that
change; the events share `change_id`, `by` and `at`.

| Item | Rule |
|---|---|
| Message | Exactly `change <change ID>\n\n<type1>, <type2>\n`: the subject, one blank line, then event types separated by comma and one space, and one trailing LF. Types use batch order; prepared history uses the event order defined below. |
| Author and committer | For the shared UUID `by`: name is the UUID and email is that UUID then `@events.borrowchecker.invalid`. For shared `by: "unknown"`: name is `unknown` and email is `unknown@events.borrowchecker.invalid`. |
| Time | The later of the shared `at` and 1970-01-01T00:00:00Z. Whole seconds. UTC. A leap second is written as the fifty-ninth second. |
| Parent | The previous local log tip. None for the first commit. |
| Tree | The tree of the parent, plus every event file of the change. The first commit has only those event files. |

An integration commit differs in five items:

| Item | Rule |
|---|---|
| Message | Exactly `sync <fetched tip>\n`, with the full object ID and one trailing LF; there is no body. |
| Author and committer | Name: `BorrowChecker`. Email: `sync@events.borrowchecker.invalid`. |
| Time | The time of the integration, in whole seconds, UTC |
| Parents | The local log tip, then the fetched tip |
| Tree | The union tree built in integrate step 4: events from both tips and root files from the fetched tip |

A prepared history has one commit per change. The change containing
`group.created` comes first. The other changes follow in the order of their
shared exact stored `at` string (equivalently, their earliest event's `at`),
then `change_id`, before Git-time conversion. Thus a stored leap second remains
distinct and sorts after second `59` and before the next day. Events within a
prepared change retain events-file order by `at`, then `id`. This group-first
exception is specific to prepared Git history; events files retain their
separate section 8 ordering by `at`, then `id`. Git commit time alone never
determines event order. The commits follow the rules for appended changes. A
prepared history has no root files.

## 5. Local operations

### Observing a remote

Observing reads the branches of the remote and, when `main` exists, its tip
and its tree, using the connection and authoritative-discovery rules in
section 6.
Ambiguous or fallback emptiness is `InvalidData`, never proof of absence.
Observing runs no recovery. It changes no state. It is used by fetch, by
reconciliation and by the tests.

### Recovery

The adapter runs recovery before every operation on a store except binding:
load, append, fetch, integrate and push. Binding runs the recovery named in its
own procedure. Recovery uses no operation that runs recovery.
It repeats these steps, in this order, until each is complete:

1. **Log tip.** Read the log tip. If the ref cannot be read, stop with `Io`.
2. **Blocked remote.** If the remote is blocked, remove its push journal.
3. **Binding.** If `borrowchecker.binding.pending` exists, do steps 4 to 6 of
   "Binding".
4. **Integration.** For `borrowchecker.integrate.pending`, when its URL is the
   bound URL:
   - The log tip is the new log tip. Move the accepted remote tip to the
     fetched tip.
   - The log tip is the old log tip, and the new log tip is a commit. Move the
     log tip, then move the accepted remote tip.
   - The log tip is the old log tip, and the new log tip is not a commit.
     Nothing moved.
   - Anything else. Stop with `Io`.
   Then remove the journal.
5. **Push.** For `borrowchecker.push.pending`, when its URL is the bound URL,
   settle delivery as under "Reconcile a push".

A journal of another URL is removed.

- If recovery stops in step 1, 2, 3 or 4, the operation fails with that error.
  Until recovery succeeds, only three operations are available: the integrity
  check, the export of the events that are still readable, and the replacement
  of the store. They are described in the storage design.
- Step 5 needs the network. If it fails, load and append still work. Sync does
  not. Binding another URL does. Binding the same URL does not.

Recovery export is a **salvage artifact**, not a section 8 events file or a
valid backup. It may lack `group.created` or contain only part of a damaged
change. Incomplete changes must be reported explicitly, and partial recovery
must not be imported or presented as a valid backup.

### Load

Load returns the events of the log tip, the log revision and the pending
events. The log revision is the object ID of the log tip, or `-` when there is
no tip. Pending are the events of the log tip that are not in the accepted
remote tip's tree with equal bytes. Without an accepted remote tip, all are
pending.

### Append

1. The revision must equal the current log revision. Otherwise `StaleLog`.
2. Validate every raw event and the batch metadata against sections 2 and 3,
   including shared `by` and `at` within each change. The incremental batch
   need not contain `group.created`; the log, as a snapshot, must satisfy its
   invariant. A structural failure is `InvalidData`. Record duplicates without
   returning an identity error yet.
3. When creation events are present, all their group UUIDs must agree. If those
   UUIDs differ, or if the batch and log supply different group IDs, return
   `GroupMismatch` before evaluating the union invariant. A batch may supply no
   creation and therefore no group ID.
4. Evaluate the resulting union's group invariant when it is nonempty, counting
   each distinct event ID once, regardless of byte equality, for this
   structural check only. Two different `group.created` event IDs are
   `InvalidData`, even when their group UUIDs match. This check does not drop duplicates or hide their content for step 5.
5. Compare complete event and change identities across the batch and log before
   dropping duplicates. Different content under one event ID, reassignment of
   an event ID to another `change_id`, or different complete groups under one
   `change_id` is `IdConflict`. Drop only identical duplicates.
6. If no events remain, return success with no change. Otherwise group the
   remaining events by `change_id`, preserving the order in which each change
   first appears in the batch, and write one commit per change.
7. Move the log tip from the old tip to the last commit. Only if it is still
   at the old tip.
8. Read the log tip. At the last commit: success. At the old tip: `Io`, and
   nothing was saved. Unreadable: `Io`. The next load or append runs recovery
   step 1 and reads the tip again. At the last commit, the batch counts as
   saved.

**Append validation boundary.** Core has already validated the command before
calling append, as shown in [events.md](spec/events.md). Storage repeats the
structural and identity checks above but does not call core a second time. The
core gates in fetch and import are separate and occur before those candidate
unions are merged.

## 6. Sync

The four stages are in the [storage design](storage-design.md#remote-exchange).

### Connections

Every fetch, push, observation and reconciliation connection follows these
rules.

1. **Isolation.** The adapter uses the bound URL's direct connection
   coordinates, not ambient SSH config, URL rewrites, an inherited agent or a
   credential helper. During app initialization, before workers start, it points
   `HOME` once at its private app-owned directory and removes `SSH_AUTH_SOCK`.
   It never mutates those process-wide variables per connection. For SSH only,
   the explicit private key is written to an exclusively created temporary 0600
   file for each SSH connection and removed afterwards. Temporary key paths are
   tracked for removal on teardown and during next-start recovery after a crash;
   the no-persistent-key guarantee also requires crash-recovery evidence in the
   hardening tests.
2. **SSH host keys.** The QR invitation supplies the complete host public key,
   its declared algorithm, the host and port, and its fingerprint. Before
   modifying a pin or connecting, the app requires all of these to agree:
   - The invitation endpoint exactly matches the bound URL after normalizing
     DNS host letter case and the default SSH port 22.
   - The declared algorithm matches the algorithm decoded from the public-key
     blob.
   - The fingerprint is base64 without padding of SHA-256 over that decoded
     public-key blob, and matches the invitation's fingerprint.
   Missing, malformed or mismatched material is `InvalidData`. Only then does
   the app write the corresponding host-specific entry to its app-owned
   `known_hosts`. A valid key that conflicts with an existing pin is
   `HostKeyChanged`; the existing pin is never silently replaced. The host key
   is checked before any authentication. There is no first-contact prompt. A
   missing or changed pin is `HostKeyChanged`; a refused login is `Auth`,
   recognized from the library's error text.
3. **HTTPS.** The library validates the server certificate before any token is
   sent. A valid certificate is required, and HTTPS is available only when the
   implementation also provides authoritative branch discovery.
4. **Other transports.** `file://` is available for local repositories and
   tests. Plain `http://` and every other transport are `Unsupported`.
5. **Credential containment.** Passwords, tokens and private keys never appear
   in persisted URLs, config or journals. An SSH username is allowed. HTTPS
   userinfo, token query parameters and token fragments are `InvalidData`.
   Journals contain only the sanitized bound URL.
6. **Failure boundary.** Host-key and certificate failures happen before
   credentials or event data are sent. Push requires authoritative discovery
   before any update. A fresh journal for the current attempt is removed after
   a definite pre-send failure, including ambiguous discovery, because this
   attempt sent no update or event data. An older unresolved reconciliation journal is retained
   on observation ambiguity. A definitive negative acknowledgment removes the
   fresh journal; an ambiguous post-send failure preserves it for reconciliation.

### Fetch

1. If the remote is blocked, the result is the error it is blocked with. The
   adapter does not contact the remote.
2. Connect using the bound URL under "Connections".
3. Observe the remote and obtain authoritative branch-discovery evidence. An
   ambiguous advertisement, a parser fallback, or an empty result without
   evidence that the repository is genuinely empty is `InvalidData`. It must
   not authorize publication or a rewrite determination.

| Discovery result | Result |
|---|---|
| No `main`, accepted remote tip present | `RemoteRewritten`. Block with `rewritten`, even when other branches exist. |
| No `main`, no accepted tip, other branches present | `Unsupported` |
| No branch at all, no accepted tip | An authoritative empty remote without a tip. Go to step 4. |
| `main` present | A remote tip. Continue. |
| Ambiguous or unreliable discovery | `InvalidData`. No publication, integration or rewrite determination. |

On fetch, an accepted tip takes priority: missing `main` is `RemoteRewritten`
regardless of other branches. Only without an accepted tip does another-branch-
only discovery produce `Unsupported`. Push retains its pre-send `Unsupported`
rule for that advertisement, and reconciliation independently treats
authoritative absence of `main` as `Uncertain`.

4. The log must be at the revision the core loaded. Otherwise `StaleLog`.
5. Without an authoritatively observed remote tip: before returning an empty
   remote, validate the local snapshot and the local-only candidate's structure
   and complete identities as in first-sync step 1. Only then return the empty
   remote for the core gate. No integration or publication follows before core
   accepts.
6. Download the objects.
7. Validate every raw event and each snapshot's metadata and group invariant
   against sections 2 and 3, including shared `by` and `at`. Every event ID
   must occur once in the fetched tree. A structural failure is `InvalidData`.
   Record duplicates without returning an identity error yet.
8. With an accepted remote tip: it must be an ancestor of the fetched tip, and
   every event of its tree must be in the fetched tree with equal bytes.
   Otherwise `RemoteRewritten`. Block with `rewritten`. This accepted-history
   check precedes group and identity-conflict classification.
9. If the log and the fetched tree both have events and their group IDs
   differ, the result is `GroupMismatch`. Block with `group-mismatch` before
   evaluating the union invariant.
10. Evaluate a nonempty candidate union's group invariant, counting each distinct event ID once, regardless of byte equality,
    for this structural check only. Two different `group.created` event IDs are
    `InvalidData`, even when their group UUIDs match. This check precedes
    identity-conflict classification and core, and does not hide duplicate
    content from step 11.
11. Compare complete event and change identities across the accepted tip, log
    and fetched tree before dropping duplicates or calling core. Different
    content under one event ID, reassignment of an event ID to another
    `change_id`, or different complete groups under one `change_id` is
    `IdConflict`. No integration or push follows. Only identical duplicates
    are collapsed.
12. Return the fetched tip and the checked candidate events. Core validates
    the local log together with the deduplicated candidates before any merge.

A blocked remote is not contacted until the user binds a remote again.

### Validate

The core accepts or refuses the fetched events. Its decision covers the bound
remote, the log revision and the fetched tip. A refusal ends the sync with the
core's reason. Nothing changes.

### Integrate

Integrate gets the log revision and the fetched tip.

1. The log must be at that revision. Otherwise `StaleLog`.
2. Recheck every raw event and each snapshot's structure and group invariant.
   If both group IDs are present and differ, return `GroupMismatch`. Otherwise
   evaluate a nonempty candidate union's invariant, counting each distinct event ID once, regardless of byte equality,
   for this structural check only; two different `group.created` IDs are
   `InvalidData`. These checks precede identity classification and do not hide
   duplicate content.
3. Recheck complete event and change identities across the full union before
   dropping duplicates. Different content or reassigned IDs are `IdConflict`;
   only identical copies are collapsed.
4. Build the tree. Events come from both sides. Root files come from the
   fetched tree.
5. If the fetched tree contains every event of the log, the new log tip is the
   fetched tip. Otherwise write an integration commit.
6. Write the journal: the bound URL, the old log tip, the new log tip and the
   fetched tip.
7. Move the log tip to the new log tip. Only if it is at the old log tip.
8. Move the accepted remote tip to the fetched tip.
9. Remove the journal.

The result of integrate is the new log tip.

### Push

Push gets the result of integrate, or the prepared tip for publication, and
the expected remote tip. The expected remote tip is the accepted remote tip,
or `-` when the remote has no `main`. Every connection follows "Connections".
Push's own advertisement must be authoritative before any update is sent. The
journal written in step 2 is fresh for this attempt. A failure before any update
bytes are sent, including ambiguous discovery or host-key/certificate
validation, removes that fresh journal and returns its error; it says nothing
about an older delivery. An older unresolved journal is not removed by
observation ambiguity. A definitive negative acknowledgment removes the fresh
journal. An ambiguous failure after update bytes are sent keeps it and remains
`Uncertain` until reconciliation. Observation during reconciliation follows the
same transport rules and leaves an existing journal in place on failure.

1. With an expected remote tip: if its tree contains every event of the pushed
   tip with equal bytes, there is nothing to push. Delivery is confirmed. The
   sync ends. Without an expected remote tip, go to step 2.
2. Write the push journal: the bound URL, the expected remote tip and the
   pushed tip.
3. Recheck the authoritative push advertisement's branch eligibility, then push
   the pushed tip to `refs/heads/main`, by object ID.
   - If `main` is absent but any other branch is present, return `Unsupported`
     and remove the fresh journal without sending an update. Other branches are
     ignored only when `main` exists.
   - With an expected remote tip: the remote must confirm the update from
     exactly that tip. The pushed tip must also descend from it.
   - With `-`: the remote must confirm the creation of `main`. It must refuse
     when `main` exists.
4. Read the result.

| Result | Action |
|---|---|
| Confirmed | Move the accepted remote tip to the pushed tip. Remove the fresh journal. |
| The remote tip moved, or `main` now exists | Remove the fresh journal. The sync starts again at fetch, with a new load and a new validation. At most three times. Then `RemoteBusy`. |
| Refused for another reason | Remove the fresh journal. `Rejected`. |
| Push advertisement has no `main` but has other branches | Remove the fresh journal. `Unsupported`; no update is sent. |
| Authentication failed before the update was sent | Remove the fresh journal. `Auth`. |
| Host-key or certificate failure before the update was sent | Remove the fresh journal. `HostKeyChanged` or `Network`. No credentials or event data were sent. |
| Ambiguous discovery before the update was sent | Remove the fresh journal. `InvalidData`. An older unresolved reconciliation journal is not removed. |
| No answer, or any ambiguity after the update was sent | Keep the journal. Reconcile. |

### Reconcile a push

Reconcile settles one question: was the pushed tip delivered? It changes only
the accepted remote tip, the blocked key and the journal.

1. Observe the remote under "Connections". If the observation fails for any
   reason, including ambiguous discovery, delivery is unconfirmed. The journal
   stays. The error is the reason, for example `InvalidData`, `Network`, `Auth`,
   `HostKeyChanged`, `Cancelled`, `NotFound` or `Io`.
2. Authoritative discovery shows no `main`. Delivery is unconfirmed. Block the
   remote with `uncertain`. Remove the journal.
3. The remote tip is the pushed tip. Delivery is confirmed. Move the accepted
   remote tip to the pushed tip. Remove the journal.
4. The remote tip is a descendant of the pushed tip. Every event of the pushed
   tip's tree must be in the remote tree with equal bytes.
   - It is. Delivery is confirmed. Move the accepted remote tip to the pushed
     tip. Remove the journal.
   - It is not. The remote was rewritten after the push. Block the remote with
     `rewritten`. Remove the journal. The error is `RemoteRewritten`.
5. Otherwise delivery did not hold. Remove the journal.

Reconcile integrates nothing and pushes nothing. Outside a sync, "did not
hold" ends the matter: the local events stay pending. Inside a sync, it means
the remote moved.

### Sync result

```rust
pub enum SyncFailure {
    Storage(StorageError),
    Core(CoreRefusal),
}

pub struct SyncResult {
    /// Events this sync added to the local log.
    pub integrated: usize,
    /// Delivery of every local event to the remote is confirmed.
    pub pushed: bool,
    pub failure: Option<SyncFailure>,
}
```

`pushed` is false when delivery is unconfirmed, even if the remote may hold
the events. `FetchedNotPushed` is not returned as an error. It names a sync
with `integrated` above zero and `pushed` set to false.

## 7. Binding

Binding a URL makes it the bound remote. It replaces the previous one.

1. Run recovery up to and including its step 4. It must complete.
2. If the URL is the bound URL and a push journal exists, settle delivery as
   under "Reconcile a push". If delivery stays unconfirmed, binding fails with
   that error.
3. Refuse credentials in the URL as `InvalidData` under "Connections". Write
   the binding journal with the sanitized URL.
4. Delete the accepted remote tip.
5. Write the sanitized URL. Set the phase to `prepare`. Remove the blocked key. Remove
   the push journal.
6. Remove the binding journal.

During steps 3 to 6, the adapter contacts no remote. A crash in these steps is
repaired by recovery step 3, which repeats the steps that are not complete.

Binding another URL abandons an unresolved push to the previous remote. The
local events stay pending.

### First sync with a bound remote

1. **Validate the local snapshot before preparation.** Check its raw structure,
   group invariant and complete event/change identities. A failure is
   `InvalidData` or `IdConflict`; no preparation, ref move, core call or
   publication follows.
2. **Prepare.** If the phase is `prepare`, build a new local history from the
   events alone. Write its commits, then move the log tip to its tip. Set the
   phase to `sync`. A log without events gets no commit. The core loads the
   log revision for the first fetch after this step.
3. **Fetch and check**, as in section 6.
4. **Compare.** The first row that applies decides:

| Remote | Local log | Result |
|---|---|---|
| Authoritatively no `main` | No events | `NotFound` |
| Authoritatively no `main` | Events | Create `main` with the log tip. |
| Authoritatively empty, with `main` | No events | `NotFound` |
| Authoritatively empty, with `main` | Events | Integrate, for the root files. Then push against the remote tip. |
| Events | No events | Integrate. Both tips become the fetched tip. |
| Events of another group | Events | `GroupMismatch` |
| Events of the same group | Events | Continue as a normal sync |

5. **Validate, then apply.** Before any creation, adoption, integration or
   publication, core validates the local log together with the deduplicated
   candidate union. A refusal causes no ref moves in this step and leaves the
   log and accepted tip at their pre-validation values; completed preparation
   remains effective. The two `NotFound` rows need no validation.

If a step before integrate fails, the remote stays bound. The next sync starts
at the first step that has not completed.

## 8. Events file

One file, in the canonical encoding. The event objects follow section 2. The
file is a complete group snapshot: it contains at least one event and exactly
one `group.created`. An empty events file is `InvalidData` and is never produced
or accepted. The header is:

```json
{
  "events": [],
  "format": "borrowchecker.events",
  "group_id": "11111111-1111-4111-8111-111111111111",
  "version": 1
}
```

The empty array here is only a non-importable header illustration. Every valid
events file contains at least one event.

| Key | Rule |
|---|---|
| `format` | Exactly `borrowchecker.events`. Anything else is `InvalidData`. |
| `version` | `1`, written as this one digit. No fraction, no exponent. A higher number is `Unsupported`. |
| `group_id` | A UUID. It equals the `group_id` of the file's `group.created`. |
| `events` | The event objects, sorted by `at`, then `id` |
| Unknown keys | Ignored |

Import:

1. Require at least one event in the file. Check the header, every raw envelope,
   source metadata, shared `by` and `at`, and the file's group invariant. The
   header's `group_id` must equal the `group_id` of every raw `group.created` in
   the file. Validate the local log as a snapshot too, including its raw
   structure and group invariant, before any union or core call. A structural
   failure in either snapshot, including an empty file, header mismatch or
   malformed local log, is `InvalidData` or `Unsupported`. Record duplicates in
   both without returning an identity error yet.
2. Check the group ID against the local log. A mismatch is `GroupMismatch`
   before evaluating the union invariant. An empty local log adopts the group
   of the file.
3. Evaluate a nonempty candidate union's group invariant, counting each distinct event ID once, regardless of byte equality,
   for this structural check only. Two different `group.created` event IDs are
   `InvalidData`, even when their group UUIDs match. This precedes identity
   classification and core, and does not hide duplicate content from step 4.
4. Compare complete event and change identities within the file and against
   the local log before dropping duplicates or calling core. Different content
   under one event ID, reassignment to another `change_id`, or different
   complete groups under one `change_id` is `IdConflict`.
5. The core validates the local log together with the deduplicated events of
   the file. A refusal changes nothing.
6. Append all events of the file with the append procedure of section 5, which
   repeats the structural and identity checks as guards.

Import never starts a sync.

## 9. Failure model

The codes are listed in the [storage design](storage-design.md#failure-model).

| Situation | Code |
|---|---|
| A refused push that is not a moved tip | `Rejected` |
| A push with no answer, and the remote cannot be observed | The reason. The push journal stays. |
| Reconciliation after a push with no answer, and authoritative discovery shows `main` is gone | `Uncertain`. The remote is blocked. |
| Reconciliation observation is ambiguous | `InvalidData`. The older journal stays; absence is not inferred. |
| A push with no answer, and a descendant of the pushed tip lost an event of it | `RemoteRewritten`. The remote is blocked. |
| A push with no answer, and delivery did not hold | None. The sync starts again. |
| Fetch with an accepted tip finds `main` missing, with or without other branches | `RemoteRewritten`, never `NotFound` |
| Fetch without an accepted tip finds no `main` but other branches | `Unsupported` |
| A pre-send push advertisement has no `main` but has other branches | `Unsupported`. The fresh journal is removed and no update is sent. |
| An empty events file, or export of an empty log | `InvalidData`. No file is produced or accepted; core is not called. |
| Plain `http://` or another unsupported transport | `Unsupported` |
| Ambiguous branch discovery | `InvalidData`. Absence is not inferred. A fresh pre-send journal is removed; an older unresolved reconciliation journal stays. |
| Missing, malformed or fingerprint-mismatched invitation material | `InvalidData`. No connection; an existing pin is preserved. |
| HTTPS certificate validation fails | `Network`, with the certificate error preserved as the cause. No token or event data is sent. |
| Different content under one event ID or `change_id` | `IdConflict` |
| No SSH host-key pin, or a key that differs from the pinned one | `HostKeyChanged`. No credentials or data are sent. |
| A refusal by the core | Not a storage error |

One failure, one code. After connection and download, fetch and attachment use
this precedence: source-structure `InvalidData`, then accepted-history
`RemoteRewritten`, then `GroupMismatch`, then candidate-union `InvalidData`,
then event/change `IdConflict`, then core validation. Import uses
source-structure `InvalidData`, then `GroupMismatch`, then candidate-union
`InvalidData`, then `IdConflict`, then core validation. Append starts at the
already command-validated boundary: source-structure `InvalidData`, then
`GroupMismatch`, then candidate-union `InvalidData`, then `IdConflict`, then
writing; core is not called again. Revision and transport failures occur at
their own steps. A conflicting append, import or integration attempt changes
nothing; stages completed earlier in the same sync remain effective.

## 10. Other adapters

An adapter without Git history applies every rule, with these replacements:

| Git rule | Replacement |
|---|---|
| Log revision is an object ID | An opaque token for one state of the log |
| Integration result is a commit | The revision after the integration |
| Accepted remote tip is a commit | The token of the last remote state that was integrated or confirmed |
| Ancestor of the fetched tip | Every event of the accepted state is in the fetched state with equal bytes |
| Descendant of the pushed tip | Every event of the pushed state is in the observed state with equal bytes |
| Branch, `main` absent or present | The remote state absent or present |
| Commits and root files | None |

A remote write takes the token of the remote state it updates. It returns the
token of the new state. That token becomes the accepted remote tip. Its
baseline is the set of events of the pushed state. A local token is never
compared with a remote token.

This compare-and-set is the cross-device lock for a non-Git adapter; a
device-local mutex is not a substitute. When two devices write from one expected
state, including expected absence, at most one succeeds. The other receives a
movement indication and restarts with a fresh fetch and validation. Git applies
the same rule through the conditional `refs/heads/main` update in section 6.

Two more replacements:

| Git rule | Replacement |
|---|---|
| Reconcile steps 3 and 4: the remote tip is the pushed tip or its descendant | Delivery is confirmed when the observed remote state contains every event of the pushed state with equal bytes. The accepted remote tip becomes the observed token. Its baseline is the events of the pushed state only. |
| Events beyond the baseline | They are not accepted by a reconciliation. They reach the log only through a later fetch and validation. |
| Use of the observed token for a write | Only after a fetch has returned it. |

The in-memory adapter is the reference for the contract tests.

## 11. Acceptance matrix

Every adapter must pass its cases. G: Git adapter. M: in-memory adapter. In
every case, an error leaves the last acknowledged state.

### Local log

| # | Before | Action | After | Adapter |
|---|---|---|---|---|
| 1 | Empty log | Append `group.created` | The log holds 1 event. Pending: 1. G: 1 commit. | G, M |
| 2 | Case 1 | Append the same event again | Unchanged. | G, M |
| 3 | Case 1 | Append the same ID with different content, unchanged group UUID and otherwise valid metadata | `IdConflict`. Unchanged. | G, M |
| 4 | Empty log | Append an `entity.added` | `InvalidData`. Unchanged. | G, M |
| 5 | Empty log | Append two different `group.created` event IDs with one group UUID in one batch | `InvalidData`. Unchanged. | G, M |
| 6 | Case 1 | Append with the revision of the empty log | `StaleLog`. Unchanged. | G, M |
| 7 | Case 1 | Append a batch of three events | The log holds 4 events. All three or none are visible. | G, M |
| 8 | Case 1 | Append a file with a number | `InvalidData`. Unchanged. | G, M |
| 9 | Case 1 | Append `entity.selected` | `InvalidData`. Unchanged. | G, M |
| 10 | Case 1 | Append `ledger.participant_added` | Saved. | G, M |
| 11 | Case 1 | Append an event whose `previous` names an unknown event | Saved. | G, M |
| 12 | Case 1 | Append three events in three distinct changes. Fail after the first change commit, before the single ref move | The log holds only the original event; none of the three new events is visible. | G |
| 13 | Case 1 | Append. The ref moves, then the read fails. The next operation reads the ref | The append counts as saved. | G |
| 14 | Log with root files from a remote | Append offline | The new commit's tree keeps the root files. | G |
| 15 | Case 1 | Append one event twice in one batch, equal content | The log holds 2 events. | G, M |
| 16 | Case 1 | Append one ID twice in one batch, different content | `IdConflict`. Unchanged. | G, M |
| 17 | Case 1 | Append two events in one change with shared `by` and `at` | Both events save atomically. G writes one commit holding both files, with the shared author and time. | G, M |
| 18 | Case 17 | Retry the complete change with its events in reverse order | Unchanged; event order does not alter complete-group identity. | G, M |
| 19 | Case 17 | Append only one event of the existing two-event change | `IdConflict`. Unchanged; a subset is not an identical retry. | G, M |

### Sync

A sync is one call. Cases use two devices, A and B, with the same group.

| # | Before | Action | After | Adapter |
|---|---|---|---|---|
| 20 | A and B have different events | A syncs, then B syncs, then A syncs | Both hold every event. Pending: 0. | G, M |
| 21 | Both hold the same event | Sync | One copy. Pending: 0. | G, M |
| 22 | Both hold one ID with different content | Sync | `IdConflict`. Nothing pushed. Local events stay pending. | G, M |
| 23 | A remote tree holds one ID under two types | Sync | `InvalidData`. | G |
| 24 | Two different `group.created` event IDs with one group UUID, on two devices | Sync | Candidate-union `InvalidData` before identity classification or core. Nothing pushed. | G, M |
| 25 | A and B | B's tip moves while A syncs | A starts again and converges. | G, M |
| 26 | A and B | B's tip moves four times | `RemoteBusy`. Local events stay pending. | G, M |
| 27 | A, B | The remote confirms A's push. The answer is lost | The next sync confirms it. Pending: 0. | G, M |
| 28 | A, B | The remote confirms B's commit, not A's. A's answer is lost | A's push did not hold. A syncs again and converges. | G |
| 29 | A, B | A descendant of A's push removes A's event. A's answer is lost | `RemoteRewritten`. The remote is blocked. A's event stays pending. | G |
| 30 | Remote unreachable | Sync | `Network`. Local events stay pending. | G, M |
| 31 | Remote refuses the push | Sync | `Rejected`. Local events stay pending. | G |
| 32 | Remote with wrong credentials | Sync | `Auth`. Local events stay pending. | G |
| 33 | A is at an old revision | Fetch or integrate | `StaleLog`. Unchanged. | G, M |
| 34 | Empty remote | Fetch with an old revision | `StaleLog`. | G, M |
| 35 | Fetched events | The core refuses them | The sync ends with the core's reason. Unchanged. | G, M |
| 36 | No remote is bound | Sync | No contact. All events stay pending. | G, M |
| 37 | The remote already holds every local event | Sync | Nothing is pushed. `pushed` is true. Pending: 0. | G, M |
| 38 | A fetch adds 2 events. Then the push fails | Sync | `integrated` is 2. `pushed` is false. The failure is `Storage`, with the cause. | G, M |
| 39 | A integrates. Then the core refuses a later fetch | Sync | `integrated` counts the first fetch. The failure is `Core`, with the reason. | G, M |

### Crashes

| # | Before | Action | After | Adapter |
|---|---|---|---|---|
| 40 | After step 7 of an integration | Append, without a restart | Recovery runs first. Then the append saves. Its event is pending. | G |
| 41 | After step 6 of an integration | Restart | Recovery moves both tips. | G |
| 42 | After step 2 of a push to an existing, unchanged branch, before sending | Restart, then sync | The push is sent again. It converges. | G |
| 43 | After the remote confirmed a push, before the ref moved | Restart, then sync | Reconcile confirms it. Pending: 0. | G |
| 44 | After the remote confirmed a push, before the ref moved | `main` is deleted. Restart, then sync | `Uncertain`. The remote is blocked. The branch is not recreated. | G |
| 45 | After the remote confirmed a push, before the ref moved | `main` is reset to the accepted tip. Restart, then sync | Delivery did not hold. The sync pushes again. | G |
| 46 | After the remote confirmed a push, before the ref moved | `main` is reset behind the accepted tip. Restart, then sync | The next fetch gives `RemoteRewritten`. | G |
| 47 | After step 4 of a binding | Restart | Recovery finishes the binding. The accepted remote tip is gone. | G |
| 48 | A push journal exists. The remote is unreachable | Append | The append saves. | G |
| 49 | A push journal exists. The remote is unreachable | Bind the same URL | Binding fails with `Network`. The binding and the journal are unchanged. | G |
| 50 | A push journal exists. The remote is unreachable | Bind another URL | The journal is removed. The local events stay pending. | G |
| 51 | Blocked with `group-mismatch` | Bind the same URL | The block is removed. The first sync runs again. | G |
| 52 | Blocked with `rewritten` | Bind the same URL | The block is removed. The first sync runs again. | G |
| 53 | Blocked with `uncertain`, and a crash left the push journal | Restart, then bind the same URL | Recovery removes the journal. The binding succeeds. | G |
| 54 | Recovery cannot read the log tip | Load, append, sync | `Io`. The integrity check and the export are still available. | G |
| 55 | After step 2 of a push that creates `main`, before sending | Restart, then sync | `Uncertain`. The remote is blocked. The user binds a remote again. | G |
| 56 | A push journal exists. The observation fails with `HostKeyChanged` | Sync | `HostKeyChanged`. The journal stays. | G |
| 57 | A push journal exists. The remote is unreachable | Bind another URL, then sync | The new remote receives the events. Pending: 0. | G |
| 58 | Case 1 | Append two distinct changes. Fail after both change commits, before the single ref move | The old log tip is unchanged; neither new change is visible. Unreferenced objects may remain. | G |
| 59 | No older journal exists; a fresh push journal is written for this attempt | SSH host-key or HTTPS certificate validation fails before authentication | The fresh journal is removed. No credentials or event data are sent; local events stay pending. | G |

### Remote content

| # | Remote | Result | Adapter |
|---|---|---|---|
| 60 | `main` is deleted after a tip was accepted | `RemoteRewritten`. Local work is kept. The branch is not recreated. | G |
| 61 | Rewritten history, identical event files | `RemoteRewritten`. | G |
| 62 | A new commit removes an accepted event | `RemoteRewritten`. | G |
| 63 | A new commit changes an accepted event | `RemoteRewritten`. | G, M |
| 64 | A README in the root | Accepted. The README is in the trees of integration and of later appends. | G |
| 65 | Another root directory, a symlink or a submodule | `InvalidData`. | G |
| 66 | An event file not in canonical encoding | `InvalidData`. | G |
| 67 | A path that does not match the event | `InvalidData`. | G |
| 68 | A `group.created` without `group_id` | `InvalidData`. | G, M |
| 69 | Events, but no `group.created` | `InvalidData`. | G, M |
| 70 | A remote of another group | `GroupMismatch`. Blocked until the user binds a remote again. | G, M |
| 71 | The local and fetched trees use one `change_id` with different complete event groups | `IdConflict` before core is called. Nothing is integrated or pushed. | G, M |
| 72 | A plain `http://` remote | `Unsupported`. No token or event data is sent. | G |
| 73 | A `master` branch, no `main`, and no accepted tip | `Unsupported`. | G |
| 74 | `main` and another branch | The other branch is ignored. | G |
| 75 | The host key changed | `HostKeyChanged`. No credentials and no data are sent. | G |
| 76 | A manually entered SSH URL has no trusted pin | `HostKeyChanged`. No first-contact prompt, credentials or data are sent. | G |
| 77 | The HTTPS server certificate is not trusted | `Network`, with the certificate error as cause. No token or event data is sent. | G |
| 78 | One fetched change group has mixed `by` or `at` values | `InvalidData` before core is called. Nothing is integrated or pushed. | G, M |
| 79 | Local and fetched trees assign one event ID to different `change_id` values | `IdConflict` before core is called. Nothing is integrated or pushed. | G, M |

### Attaching

| # | Remote | Local log | After | Adapter |
|---|---|---|---|---|
| 80 | No branch | Events | `main` is created and holds every local event. Pending: 0. | G |
| 81 | A README on `main`, no events | Events | `main` is updated. The README stays. Pending: 0. | G |
| 82 | Events | No events | The log holds the remote's events. Pending: 0. | G, M |
| 83 | Empty | No events | `NotFound`. | G, M |
| 84 | Events | No events | Preparation writes no commit. | G |
| 85 | Preparation fails, then the user syncs again | — | Preparation runs again. Nothing is published before it succeeds. | G |
| 86 | A new remote after `GroupMismatch` | — | The new remote receives only the group's events and its own root files. | G |
| 87 | No branch | A later `group.created` change and two other changes, one with two events and one sharing its `at` with another change | Preparation puts the `group.created` change first, orders the others by shared `at` then `change_id`, and writes one commit per change with shared metadata. | G |
| 88 | Events | No events; core refuses the candidate union on first attachment | No adoption, integration or publication. The pre-validation log and accepted tip are unchanged. | G, M |
| 89 | A previously bound remote | Attach a different remote | Preparation runs for the new binding and rebuilds history from events alone; no previous history or root files carry over. | G |

### Events file

| # | File | After | Adapter |
|---|---|---|---|
| 90 | 300 events of one group, into an empty log | The log holds 300 events. | G, M |
| 91 | Another group | `GroupMismatch`. Nothing is appended. | G, M |
| 92 | A newer version | `Unsupported`. Nothing is appended. | G, M |
| 93 | Events already in the log | Unchanged. | G, M |
| 94 | One ID with two contents | `IdConflict`. Nothing is appended. | G, M |
| 95 | One event twice, equal content | Appended once. | G, M |
| 96 | `group_id` differs from the `group.created` in the file | `InvalidData`. Nothing is appended. | G, M |
| 97 | A stale revision | `StaleLog`. Nothing is appended. | G, M |
| 98 | New events, into a log with a confirmed remote | The new events are pending. The next sync pushes them. | G, M |
| 99 | Import | No sync starts. | G, M |
| 100 | An otherwise complete group snapshot contains a change already in the log; the file remains sorted by `at`, then `id`, but that order differs from the original append order | Unchanged; the identical complete-group retry is a no-op and file sorting is preserved. | G, M |
| 101 | An otherwise complete group snapshot contains only a subset of a change already in the log | `IdConflict` before core is called. Nothing is appended. | G, M |
| 102 | The log and file use one `change_id` with different complete groups | `IdConflict` before core is called. Nothing is appended. | G, M |
| 103 | Events in one file change group have different `by` or `at` values | `InvalidData` before core is called. Nothing is appended. | G, M |
| 104 | The log and file assign one event ID to different `change_id` values | `IdConflict` before core is called. Nothing is appended. | G, M |

### Core decisions

Storage passes these through. The test core accepts them.

| # | Events | After | Adapter |
|---|---|---|---|
| 105 | Two entities with one name | Both are integrated and synced. | G, M |
| 106 | A resolution that arrives before the versions it names | Saved and synced. | G, M |

### Additional acceptance cases

| # | Before | Action | After | Adapter |
|---|---|---|---|---|
| 107 | Case 1 | Append two events in one change with different `by` or `at` values | `InvalidData`. No commit or ref move. | G, M |
| 108 | An existing trusted pin | Import a valid invitation whose key conflicts with that pin | `HostKeyChanged`. No connection; the existing pin is preserved. | G |
| 109 | An older unresolved reconciliation journal exists | Observation returns ambiguous discovery | `InvalidData`. The older journal stays; absence is not inferred. | G |
| 110 | A nonempty remote whose advertisement falls back to an ambiguous empty result | Attach or sync | `InvalidData`. No publication, integration or `RemoteRewritten` determination. | G |
| 111 | An existing trusted pin | Import an invitation with a missing key, wrong endpoint or algorithm, or a fingerprint that does not match its decoded key blob | `InvalidData`. No connection and no pin change. | G |
| 112 | An HTTPS URL containing a token in userinfo, query or fragment | Bind or sync | `InvalidData`. No contact and no credential-bearing URL or journal is persisted. | G |
| 113 | No branch; local events | Core refuses the candidate union on first publication | `main` is not created. The pre-validation log and accepted tip are unchanged. | G |
| 114 | A README-only `main`; local events | Core refuses the candidate union on first publication | The remote README tip is unchanged. No integration or push follows; the pre-validation log and accepted tip are unchanged. | G |
| 115 | Mixed source metadata, a changed accepted event, different group IDs and an identity conflict all coexist | Fetch | Source-structure `InvalidData` wins. Core is called zero times. | G, M |
| 116 | Accepted history changed, group IDs differ and an identity conflict coexists; source structure is valid | Fetch | `RemoteRewritten` wins. Core is called zero times. | G, M |
| 117 | Accepted history is valid, group IDs differ and an identity conflict coexists | Fetch | `GroupMismatch` wins before union invariant and identity classification. Core is called zero times. | G, M |
| 118 | Two different `group.created` event IDs have one group UUID, and an identity conflict coexists | Fetch | Candidate-union `InvalidData` wins before identity classification. Core is called zero times. | G, M |
| 119 | The import file and local log together have two different `group.created` event IDs with one group UUID | Import | Candidate-union `InvalidData` wins before identity classification. Core is called zero times; nothing is appended. | G, M |
| 120 | A file has conflicting duplicate IDs and mixed change metadata | Import | Source-structure `InvalidData` wins before deferred `IdConflict`. Core is called zero times. | G, M |
| 121 | A file has conflicting duplicate IDs, valid source metadata and a different local group ID | Import | `GroupMismatch` wins before deferred `IdConflict`. Core is called zero times. | G, M |
| 122 | Creation of `main` is expected, but the authoritative push advertisement now shows `master` and no `main` | Push | `Unsupported` before any update. The fresh journal is removed; no event data is sent. | G |
| 123 | A fresh push journal exists; authentication may already have completed | Push discovery is ambiguous | `InvalidData`. No update or event data is sent and the fresh journal is removed; credentials may already have been sent. | G |
| 124 | A flat batch or file repeats one `group.created` with identical ID and canonical bytes | Append or import | The distinct creation ID is counted once for structural counting before identity classification; the identical duplicate collapses only afterward. | G, M |
| 125 | A Git tree contains the same event path twice, even with identical bytes | Fetch | `InvalidData`; tree-path uniqueness is independent of content equality. | G |
| 126 | Core refuses a command before persistence | Attempt to persist the command | Storage append is not called and the log is unchanged. | G, M |
| 127 | A direct append batch breaks structural rules | Append after the command-validation boundary | `InvalidData`. No commit or ref move; core is not called again. | G, M |
| 128 | An accepted tip exists; authoritative discovery has `master` but no `main` | Fetch | `RemoteRewritten`, not `Unsupported`. The remote is blocked with `rewritten`. | G |
| 129 | No accepted tip exists; authoritative discovery has `master` but no `main` | Fetch | `Unsupported`. | G |
| 130 | A flat file repeats one creation ID and group UUID with different non-UUID bytes | Import | The creation counts once for structure, then deferred `IdConflict` is reported after structural and group checks. Core is called zero times. | G, M |
| 131 | A file repeats one creation ID with a group UUID that differs from its header | Import | Source-structure `InvalidData` for the header mismatch. Core is called zero times. | G, M |
| 132 | One incremental append batch supplies two different group UUIDs | Append | `GroupMismatch` before the resulting-union invariant. No commit or ref move. | G, M |
| 133 | An events file contains zero events | Import | `InvalidData`. Core is called zero times and nothing is appended. | G, M |
| 134 | The local log is empty | Export an events file | `InvalidData`. No file is produced and core is called zero times. | G, M |
| 135 | The local snapshot is malformed and the remote is authoritatively absent | First attachment | `InvalidData` before preparation, core or publication. | G, M |
| 136 | A test-only raw memory-log injection contains an otherwise valid nonempty snapshot with one non-creation event ID duplicated with different payload only and unchanged `change_id`, `by` and `at`; the remote is authoritatively absent | First attachment | `IdConflict` before core or publication. The injection is at the raw local representation, before snapshot validation. | M |
| 137 | An append batch repeats one creation ID and group UUID with different non-UUID bytes | Append | The creation counts once for structure, then deferred `IdConflict` is reported after group checks. No commit or ref move. | G, M |
| 138 | No accepted tip exists; local and fetched snapshots repeat one creation ID and group UUID with different non-UUID bytes | Fetch | The creation counts once for structure, then deferred `IdConflict` is reported after group and union checks. Core is called zero times. | G, M |
| 139 | A fault-injected raw local Git tree contains a duplicate event ID; the remote is authoritatively absent | First attachment | Structural `InvalidData` before preparation, core or publication. | G |
| 140 | A nonempty local log snapshot is missing its `group.created`; the import file is valid | Import | Local-snapshot `InvalidData` before union evaluation or core. Core is called zero times and nothing is appended. | G, M |
| 141 | A damaged store has readable pending events that lack `group.created` or form only part of a change | Recovery export | The salvage is labeled incomplete and not importable; it is not presented as a valid backup. | G, M |

## 12. Core wire format

The core emits and validates these payload forms. Storage retains the payload
without deciding these domain rules. A core refusal uses the core's own reason,
not a storage error.

### Decimal and fraction spelling

A decimal is a JSON string in canonical base-10 form:

- An optional ASCII minus sign, an integer part, and an optional fractional
  part. Only ASCII digits `0` through `9` are allowed.
- The integer part is `0` or a nonzero digit followed by digits. Leading zeroes
  are forbidden.
- A fractional part starts with `.` and contains at least one digit. Its last
  digit is nonzero, so trailing zeroes are forbidden.
- Plus signs, exponent notation, a trailing decimal point, and negative zero
  are forbidden.
- The core uses arbitrary-precision decimal arithmetic, never an IEEE float.

Examples: `"0"`, `"12.5"`, `"0.001"`, `"-2.75"`. Not canonical: `"12.50"`,
`"01"`, `"1."`, `"1e2"`, `"+1"`, `"-0"`, and non-ASCII digits.

This encoding applies to `Expense.amount`, a fixed split's `amount`, and both
`Settlement.amount` and `Settlement.obligation_amount`. The core, not storage,
validates positivity and, for settlement amounts, whole multiples of the
respective payable units. Normalizing spelling does not round a value.

A fraction is an object with these known required members:

```json
{
  "denominator": "2",
  "numerator": "1"
}
```

- `numerator` and `denominator` are JSON strings containing canonical base-10
  ASCII integers: no leading zeroes, plus signs, decimal points, or exponents;
  `-0` is forbidden.
- The numerator may be negative at the encoding layer. The denominator is
  positive. Domain rules require a positive fraction where the domain model
  does.
- The fraction is reduced to lowest terms using arbitrary-precision integers.
  A zero numerator therefore has denominator `1`.
- Examples that are not canonical: numerator `"2"` with denominator `"4"`, a
  zero denominator, or numerator `"+1"`.

This encoding applies to a ratio split's `fraction` and to
`Settlement.exchange_rate`. For rate one, the required known members are:

```json
{
  "denominator": "1",
  "numerator": "1"
}
```

Canonical JSON sorts the object keys, so `denominator` precedes `numerator` in
encoded bytes regardless of construction order.

### Fixed amount versus ratio in a split

A split has `entity_id` and an explicit `kind` tag. The required known members
are selected by that tag.

Fixed amount:

```json
{
  "amount": "20",
  "entity_id": "11111111-1111-4111-8111-111111111111",
  "kind": "fixed"
}
```

- `kind` is exactly `fixed`.
- `amount` is a canonical decimal string in the expense currency.
- `fraction` is forbidden on this variant.

Ratio:

```json
{
  "entity_id": "11111111-1111-4111-8111-111111111111",
  "fraction": {
    "denominator": "2",
    "numerator": "1"
  },
  "kind": "ratio"
}
```

- `kind` is exactly `ratio`.
- `fraction` uses the canonical fraction form above.
- `amount` is forbidden on this variant.

A split containing both `amount` and `fraction`, either field with the wrong
variant, or an unknown `kind` is refused by the core. The core validates
participant membership, positivity, and share coverage.

### Replacement and deletion in an expense resolution

`expense.resolved` keeps `expense_id` and has a tagged `outcome` object.

- `kind` is exactly `replacement` or `deletion`.
- A replacement requires `expense`; unrelated unknown members remain preserved.
  The core checks that the full Expense has the required ID and ledger.
- A deletion forbids `expense`.
- No `null` or string-only sentinel represents deletion.
- When creating a local resolution, the set of UUIDs in `previous` must equal
  the set of all current heads being resolved. Array order gives no priority.
  Replay preserves an existing resolution even when the current heads differ; a
  new head requires fresh review and confirmation before another local
  resolution is created.

The following are alternative complete fixtures, not two events to append
together. They use the same expense ID and reviewed heads, and those two heads
are all the current heads in the fixture. Ana, Bo, and Charlie are assumed to be
entities and participants in the ledger. The replacement has a valid mixed
fixed/ratio allocation covering CHF 120.

Replacement:

```json
{
  "at": "2026-12-27T10:15:30Z",
  "by": "11111111-1111-4111-8111-111111111111",
  "change_id": "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaa3",
  "id": "cccccccc-cccc-4ccc-8ccc-ccccccccccc3",
  "payload": {
    "expense_id": "55555555-5555-4555-8555-555555555555",
    "outcome": {
      "expense": {
        "amount": "120",
        "currency": "CHF",
        "datetime": "2026-12-27T09:00:00Z",
        "description": "Dinner resolved",
        "id": "55555555-5555-4555-8555-555555555555",
        "ledger_id": "44444444-4444-4444-8444-444444444444",
        "paid_by": "11111111-1111-4111-8111-111111111111",
        "splits": [
          {
            "amount": "20",
            "entity_id": "11111111-1111-4111-8111-111111111111",
            "kind": "fixed"
          },
          {
            "entity_id": "22222222-2222-4222-8222-222222222222",
            "fraction": {
              "denominator": "2",
              "numerator": "1"
            },
            "kind": "ratio"
          },
          {
            "entity_id": "33333333-3333-4333-8333-333333333333",
            "fraction": {
              "denominator": "2",
              "numerator": "1"
            },
            "kind": "ratio"
          }
        ]
      },
      "kind": "replacement"
    }
  },
  "previous": [
    "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaa1",
    "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbb2"
  ],
  "type": "expense.resolved"
}
```

Deletion:

```json
{
  "at": "2026-12-27T10:15:30Z",
  "by": "11111111-1111-4111-8111-111111111111",
  "change_id": "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaa4",
  "id": "dddddddd-dddd-4ddd-8ddd-ddddddddddd4",
  "payload": {
    "expense_id": "55555555-5555-4555-8555-555555555555",
    "outcome": {
      "kind": "deletion"
    }
  },
  "previous": [
    "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaa1",
    "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbb2"
  ],
  "type": "expense.resolved"
}
```

## 13. Spike and hardening criteria

### Criteria used by the spike

Criterion numbers in this section are independent of the probe numbers in
[spikes/README.md](../spikes/README.md#probes). On Android and Linux, with the
chosen library:

1. The host key is checked before any authentication, on every connection.
2. The key is supplied in memory.
3. Fetch and push use the same URL. No config rewrite changes it.
4. A push can be made by object ID.
5. The remote confirms an update from exactly one expected tip. It confirms
   the creation of an absent branch. It reports a tip that moved separately
   from other refusals.
6. A local ref moves only from one expected commit.
7. Free disk space can be read before a fetch.
8. New commits and new events can be counted after a fetch, with "new" as
   defined by [spike probe 9](../spikes/README.md#probes).
9. Each write of section 4 is durable in order: objects, then a journal, then
   the state it protects, then the removal of the journal.
10. HTTPS validates the server certificate before offering a token. A known
    public repository returns its expected ref, and an untrusted certificate
    produces a certificate-specific refusal without an HTTP request or token.

D6 records the owner's accepted deviations for `puregit`: criteria 1, 2 and 6
above remain failed, not passes. Its temporary key file, app-written
`known_hosts` and adapter-side conditional ref lock are explicit design
consequences. The current probe 11 also fails; see D6 and the spike results.

### Open until the hardening tests pass

- Current `puregit` binaries repeat every probe on Android and Linux, and
  every remaining failure is either fixed or explicitly accepted by the owner.
  Historical pre-HTTPS results do not satisfy this item.
- HTTPS reads a known nonempty public repository and proves certificate
  rejection with specific evidence on every release target.
- The transfer of one fetch stays within a resource budget. This covers a
  history with large files that are no longer in the tip, and a device with
  little free space.
- Every case of the acceptance matrix passes with failures injected between
  any two writes, and after a power loss.
