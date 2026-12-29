# Auth decision record — GCP direct IAM

- **ID:** AUTH-1
- **Date:** 2026-12-28, revised 2026-12-29
- **Status:** Direct IAM accepted for GCP. Spike gate A BLOCKED at A.1 (Android, document review, 2026-12-29); storage and authorship cases NOT RUN — see [spike results](cloud-storage.md#spike-exit-criteria).
- **Baseline:** `origin/main` at `d294b6dc1b10c3ffa0dc5569308533b466c09e05`
- **Related:** [GCP storage plan](cloud-storage.md), [architecture](architecture.md), [storage contract](../storage/src/lib.rs), [history rules](spec/history.md)

## Decision

For the native GCP backend:

1. Each member authenticates as a Google identity or an explicitly configured,
   Google-Cloud-supported federated principal.
2. The admin grants that principal access through GCP IAM at the validated
   storage boundary. Google Identity/federation **authenticates**; IAM
   **authorizes**.
3. The host owns sign-in, credential acquisition, refresh, revocation handling
   and secure storage. It supplies a short-lived access token with the minimum
   API scopes. A user's token may reach other resources that IAM grants them.
   The adapter constructs requests only for the bound dataset at fixed Google
   endpoints. The host keeps refresh tokens out of the adapter.
4. No app-owned token broker or app-minted member credential is part of the
   selected model.
5. Admin provisioning and storage-access revocation are separate privileged
   operations from ordinary member sign-in.

## Consequences

- Members need a supported Google or federated identity. Arbitrary OAuth
  providers are not automatically GCP principals; exact providers and native
  flows remain open.
- OIDC identity assertions and GCP API access tokens are different artifacts
  with different purposes and lifetimes. Request only the claims and scopes
  needed for each purpose.
- GCP QR/config payloads carry non-secret locator and configuration data only.
  Possession of that payload must not grant access.
- Offline local commits continue. Authentication failure retains pending work;
  account switching or revocation never triggers an automatic push under a
  different principal.
- Direct IAM cannot verify event `by` or enforce BorrowChecker domain rules.
  An authorized writer can use another client to submit invalid history.
- One storage holds a multi-group dataset, and the current spec says storage
  access exposes every group in it. The spike must validate the dataset/IAM
  boundary; finer per-group isolation requires separate datasets/storage
  locations or an explicit spec change.
- Local sign-out forgets the local credential. Revoking Google's OAuth grant
  can invalidate that user's other clients in the same OAuth project. Removing
  dataset IAM access takes time to propagate and cannot erase offline copies.
  Removing a group Member changes none of these permissions.

## Authorship hypothesis to test

For the spike, use Google accounts and assume collaborators trust one another
to select the correct [Member](spec/user-flows.md#flow-2--pick-or-create-your-identity).
The authenticated account owns the local workspace. Within it the selected
Member UUID in each group supplies `by`. Switching Members affects future
changes only. Multiple devices may select the same Member. Imported history
retains its original authors.

Partition caches, sessions, pending work and recovery records by canonical
resource, dataset UUID and validated Google issuer/`sub` (see
[OpenID Connect](https://developers.google.com/identity/openid-connect/openid-connect)).
Keep account identifiers local. Never infer identity from a display name or
email. A local selection provides no proof of authorship or exclusive claim
to a Member. A fresh device also has no independent record of earlier remote
history. Record whether these limits are acceptable before implementation.
If verified attribution or protection against malicious writers is required,
revisit the trust model.

## Alternatives considered

| Option | Disposition |
|---|---|
| Direct Google/federated IAM | **Selected** |
| App-owned token broker | Not selected; it would change the trust boundary and add a service to operate |
| Per-member service-account keys in QR | Rejected for this design; long-lived secret distribution and revocation risks |
| Firebase Auth/security rules | Not selected; it is a different auth model and current R6 constraints still apply |
| Existing Git SSH/PAT auth | Unchanged; this decision is GCP-specific |

## Current-`main` constraints

- Current code and the synchronized spec already define the dataset identity
  (`DatasetManifest.dataset_id`, `storage/src/lib.rs:93-94`; spec "Dataset"
  section, `docs/spec/domain-model.md:11-19`), `Group.id`
  (`core/src/domain.rs:36-37`) and envelope `group_id`. One storage holds any
  number of groups. Preserve those identities and the multi-group contract;
  do not derive them from the storage locator or assume one group per storage.
  The stored wire format is now `STORAGE_FORMAT_VERSION = 5` (nested `money`
  payloads from the FX milestone, `storage/src/lib.rs:53`).
- `Document.session`, `Change.session`, session-derived receipts and
  `VersionedState.pending` stay local. See the [storage boundary](cloud-storage.md#local-and-remote-data).
- `StorageError::Auth` already exists. Permission denial, cancellation,
  credential-store failure and transient provider failure need explicit
  mapping without collapsing them into network errors.
- Use [SecretString](../core/src/secret.rs) for GCP secrets in the host.
  It redacts `Debug` and `Display` but **serializes as plaintext**. Keep
  credentials out of core events, app-state JSON, logs, QR codes, exports and
  shared storage. Store only an opaque credential reference in configuration.
  Existing [Git credential persistence](../slint/src/config.rs) is separate work.
- Current R6 still forbids Google Play Services, Firebase and proprietary SDKs
  (`docs/technology-decisions.md:29`). The proposed GCP-specific relaxation is
  unratified; FOSS browser OAuth and plain REST are the baseline spike.
- The [BC2 Git invitation](../slint/src/invitation.rs) can include a PAT.
  GCP needs a separate, strictly validated set of fields.

## Open decisions and implementation gate

Record the authorship decision here after testing. Use the
[spike exit criteria](cloud-storage.md#spike-exit-criteria) for the remaining
decisions and the go/no-go record. A documented blocker closes an investigation
but leaves implementation gated.
