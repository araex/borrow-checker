# GCP storage feasibility spike

**Status: gate A BLOCKED at A.1 (Android, document review, 2026-12-29); all
dependent cases NOT RUN — see [Spike exit criteria](#spike-exit-criteria).**
[AUTH-1](auth-decisions.md) selects direct IAM. Can a
member use BorrowChecker on Android and Linux, share a multi-group dataset
without exposing credentials, and sync offline work with **no paid overage**?

Baseline: `origin/main` at `d294b6dc1b10c3ffa0dc5569308533b466c09e05`,
2026-12-29. Recheck the [technology requirements](technology-decisions.md),
[architecture](architecture.md) and provider documentation before running.

## Scope and order

Start with Google accounts, manual admin setup, FOSS browser OAuth and REST.
Try Firestore Native Standard, one `(default)` database per dedicated unbilled
project, one [dataset](spec/domain-model.md#dataset) per database. Access
covers **all groups**. These are hypotheses for a disposable prototype.

| Order | Question | Minimum evidence |
|---|---|---|
| A | Can the required platforms authorize Google API calls under R6? | Supported Android flow first, then Linux; real sign-in and refresh. |
| B | Can ordinary members share data with zero billing exposure? | Live unbilled project, API calls under distinct users, denied operations and revocation. |
| C | Does the trust model fit? | Recorded decision on dataset-wide access, unverified authorship and recovery. |
| D | Can the storage contract survive concurrent edits and failures? | Local contract suite plus a two-client remote prototype and reproducible fault tests. |
| E | Can the host use this safely? | Minimal Slint integration on both platforms, including account changes and restart. |

Check provider support before creating resources. Stop at the first blocker
and record it. A may use a read-only probe against an authorized, unbilled
test fixture; B must prove access to the actual store. Use synthetic
expenses and test accounts only. Remove test grants, credentials and disposable
resources after the run. Never enable billing to complete a test.

Defer federation, provisioning automation, Git credential migration and
production UI. Cloud Storage is a fallback only if a documented mechanism
prevents paid overages. A budget alert, trial credit or usage estimate cannot
meet that requirement. If reconsidered, test generation preconditions, overwrite
permissions, retained versions, soft delete and egress before building a second
prototype. Realtime Database remains outside the direct-IAM shortlist.

## A. Native authorization

1. **Android first.** Find current Google documentation supporting the exact
   client type, redirect and token exchange. Google's desktop guide rules out
   Android custom schemes and deprecates mobile loopback; the recommended
   Android library uses Play Services. If no supported FOSS flow exists under
   R6, stop. A desktop client on Android, an embedded webview, a broker or a
   sign-in that yields only an ID token cannot pass.
2. On a local Android API 33 device or accelerated emulator without Play
   Services, then Linux desktop, use the system browser and platform-specific
   registration. Demonstrate consent, callback validation, an authenticated
   API request, process restart, access-token expiry, refresh and another
   request as the same user. CI builds the APK on push and provides no
   Android runtime evidence.
3. Record the OAuth project owner separately from the dataset admin, client
   types, signing/redirect requirements, PKCE and state checks, validated
   identity claims, requested/granted scopes, token lifetimes, consent
   audience and production verification requirements. Exercise partial
   consent, cancellation, invalid callback and expired/revoked refresh access.
   Account for the seven-day refresh-token expiry for external apps in
   Testing with storage scopes.

## B. Billing and IAM

Use the console or gcloud for provisioning only. Record reproducible steps,
region, edition, billing status, exact permissions and grant scope. Check for
inherited grants. Configure restrictive access for non-IAM clients. Use
minimal fixture documents and the app's user OAuth tokens for live member
probes; an admin token, service account or emulator cannot establish member
access. Restore the writer grants after testing revocation for the later cases.

| Probe | Required observation |
|---|---|
| Create the default database and enable required APIs | No linked billing account, paid feature, trial dependency or prohibited SDK. Verify billing status again at teardown. |
| Admin initializes; writers A and B open, append and read back | Both see the same dataset UUID and both groups. Ordinary users cannot change IAM, administer the database or access a separate private fixture without a grant. |
| Give a third user only the locator, then grant read-only access | Unauthenticated and ungranted reads/writes fail. A reader can pull but cannot publish. Verify via the API. |
| Try a writer role with read and create permissions only | Record whether creating a publication works and whether replacing/deleting accepted data is denied. Document any extra permissions and their consequences for C. |
| Remove A's grant | Measure propagation with an existing token and a refreshed token. A eventually loses remote access and B retains it. Record the observation window; unresolved access stays blocked for review. |

Record current free allowances, reset windows, document/request limits,
regional constraints and recovery costs with dated sources. Define a target
workload (devices, sync frequency, history growth and retention period) before
measuring it in D. Managed Firestore backup and restore require billing.

## C. Trust decision

Review the [authorship hypothesis](auth-decisions.md#authorship-hypothesis-to-test)
against B's observed permissions. Record whether trusted writers, access to
all groups, offline copies after revocation and exposure of expense data to
the provider are acceptable. Use a disposable fixture to show what an
authorized client bypassing the app can write. Specify who can recover a
corrupt publication and test that procedure in D. Decide
whether stronger attribution, group isolation or client-side encryption is
required. If required guarantees are missing, stop and revise the design.

## D. Storage prototype

### Local and remote data

Use the current [Storage trait](../storage/src/lib.rs) and wire format
(`STORAGE_FORMAT_VERSION = 5`). Reuse [adapter operations](../storage/src/adapter_ops.rs)
and [validation](../storage/src/validate.rs). Keep `DatasetManifest.dataset_id`,
group IDs and canonical envelope bytes independent of resource names.

| Boundary | Required behavior |
|---|---|
| Local `commit`, `lookup_change`, `current_version` | Atomically save manifest, events, full frozen receipt, session and pending state. Compare the receipt before the expected local version. Include session-only saves. The local version is independent of the remote revision. |
| Local `load`, `read_history` | Rebuild all groups through the injected `Reducer`; return pending event IDs. Preserve dataset/group/record scopes, deletions, `previous`, `basis` and `corrects`. |
| Local transfer and `clear` | Export/import each group without changing the target manifest. Backup/restore preserves dataset identity on a pristine unbound target. Exclude credentials, session and journals. `clear` affects local data only. |
| Explicit initialization and `sync` | Share only the manifest, complete canonical changes and publication metadata. Track accepted history and uncertain operations durably on the device. Derive pending work against accepted canonical bytes. |

`adapter_ops::exportable` clears `session` but retains receipts whose hashes
include session content. Use a separate remote encoding. Session-only changes
must produce no remote writes. Reconcile remote delivery by comparing complete
change groups, independently of local save receipts.

### First layout to test

Try a manifest and an ordered log of immutable publications. After fetching
through sequence N, validate both snapshots, accepted history, dataset identity
and the complete candidate union through the real reducer. Integrate locally.
If any group has an open conflict, report it and withhold the entire push.
If changes remain to publish and there are no conflicts, atomically create
the next publication with `exists: false`. An unchanged sync writes nothing.
On contention, refetch and repeat validation with bounded retries.

Test this protocol on the live service with two independent caches. Document
how readers detect gaps, concurrent pagination and incomplete batches. For
oversized publications, prove atomic visibility of a complete validated set,
including any conflict resolution. If a valid change cannot be published,
retain it locally and record the blocking limit. Never expose a partial change
or an unresolved intermediate state.

### Required cases

Run the [shared contract suite](../storage/src/testing.rs) on the unbound
adapter (`exercise_contract` expects local-only sync). Run the
[history scenarios](spec/history.md#acceptance-scenarios) with a bound pair.
Use deterministic fault injection for crash timing and provider errors.

| Case | Pass condition |
|---|---|
| Concurrent initialization, including a lost reply | One manifest wins. A pristine cache may adopt the verified winner. Ordinary sync and member onboarding never initialize a dataset, even on a missing manifest. A manifest-only dataset loads; backup refuses it. |
| Offline save, restart, duplicate retry, changed session | Identical retry is a no-op even at a stale version. Changed frozen content is rejected. Session-only lookup survives restart. |
| A publishes, loses the reply, B publishes, A restarts and syncs twice | Both converge to identical canonical history with each event once. Clear pending only after proving delivery. A reused ID with different bytes or an incomplete change is rejected. |
| Two writers race on different groups and on the same expense | Independent edits survive. Disjoint fields merge. Competing money edits require review. A new edit between review and publication forces revalidation. Exhausted retries report `RemoteBusy`. |
| Pull succeeds, then write fails or the app exits | Reopen with integrated changes, local edits and accurate pending IDs. Report partial progress. Distinguish auth, denial, quota, transient failure and uncertain delivery; reconcile before retry. |
| Wrong dataset, missing sequence, malformed data, or older backup under the same UUID | Reject before mutating local state or pushing. Detect loss or alteration of previously accepted history as `RemoteRewritten`; require explicit recovery. |
| Transfer both groups, migrate a backup, then clear locally | Compare exact canonical bytes and IDs across backends. Reject non-pristine restore. Remote data survives local clear. |
| Recover a corrupt publication | Restore an application backup to a fresh target. Verify accepted history against the backup, identify any missing work and require explicit rebinding. |
| Exercise the workload from B and inject quota exhaustion | Measure operations, stored bytes and transfer for initial load, unchanged sync, publication, contention and restore. Show headroom or flag the first exceeded limit. Preserve pending work and resume after quota reset. |

## E. Host and invitations

- The [Slint shell](../slint/src/lib.rs) currently calls `sync()` synchronously.
  Demonstrate responsive sign-in and sync on Android and Linux, including
  Flatpak browser launch and secure-store access. Cancel, recreate the Android
  activity and switch accounts/backends mid-request. Discard stale callbacks;
  reconcile any already-sent write only in its original workspace.
- Let A save offline, then sign B into the same dataset. B cannot see A's
  private cache or publish A's pending changes. Returning to A recovers them.
  Switch Members and have another device remove the selected Member; preserve
  historical `by` and require a valid selection for new edits.
- Test local sign-out, IAM removal during offline edits, OAuth revocation and
  unavailable/locked credential storage separately. Retain pending work and
  require explicit recovery before publication after revocation. Demonstrate
  secure persistence on each platform and offline saves in an established
  workspace without plaintext fallback. Check app state, logs, errors, history,
  transfers and invitations for test secret markers. Never capture live secrets
  as evidence.
- Try a [BC2](../slint/src/invitation.rs) GCP variant with a backend tag,
  structured resource identifiers and expected dataset UUID. Reject extra
  credentials, arbitrary endpoints, unsupported versions and mismatches.
  Validate before replacing the current backend. Keep Git v1/v2 imports
  working. When adopting a schema, reconcile [features](spec/features.md),
  [flows 1 and 9](spec/user-flows.md) and [divergences](spec/working/divergences.md).

## Spike exit criteria

Append results here or link a checked-in report. Record each case separately:

```text
Gate / case | PASS, FAIL, BLOCKED or NOT RUN | live, simulated or document review
Date, revision, platform/build, fixture and preconditions
Reproduction command or steps | expected result | observed result | redacted evidence
Official source and access date | remaining risk or blocker | decision
```

**Go** requires all cases to pass, including the target workload, live evidence
for A, B and the two-client protocol, runtime evidence for E and explicit
acceptance of C. Record D1 store and IAM boundary,
D2 identity and authorship in [AUTH-1](auth-decisions.md),
D3 provisioning and recovery, D4 supported clients and credential storage,
and D5 invitation schema and user-visible failure handling. Update affected
spec flows before implementing the production adapter.

**No-go** for a failed or blocked requirement. Record the smallest change
needed to reconsider it and leave dependent cases `NOT RUN`. Missing evidence
keeps implementation gated. Do not waive R6, accept charges or drop a platform
as part of the spike.

### Run 2026-12-29 — gate A blocked at A.1 (document review)

Date/revision: 2026-12-29, `origin/main` at `9cfd21d`. Preconditions: none —
no GCP resources were created, no accounts or credentials were used, and no
personal data appears below. Evidence type for every observation: document
review of current official sources, all accessed 2026-12-29.

| Gate / case | Result | Evidence type |
|---|---|---|
| A.1 Android: supported FOSS authorization flow under R6 | **BLOCKED** | document review |
| A.1 Linux (context only, not a case result) | NOT RUN | document review found a documented desktop flow; no live test — the plan stops at the first blocker |
| A.2 on-device sign-in, restart, expiry, refresh | NOT RUN | — |
| A.3 client registration, claims, scopes, edge cases | NOT RUN | — |
| B billing and IAM | NOT RUN | — |
| C trust decision | NOT RUN | — |
| D storage prototype | NOT RUN | — |
| E host and invitations | NOT RUN | — |

**A.1 reproduction and observed result.** Expected per A.1: current Google
documentation supporting the exact client type, redirect and token exchange
for an Android flow that satisfies R6 (`technology-decisions.md:29`: no
Google Play Services, Firebase or proprietary SDKs). Observed: no such
documentation exists; every documented Android path requires Play Services
or an excluded broker. Sources:

- [Android authorization guide](https://developer.android.com/identity/authorization)
  (last updated 2025-10-27 UTC) documents exactly one flow:
  `Identity.getAuthorizationClient(...)` from
  `com.google.android.gms:play-services-auth:22.0.0` — a Play Services
  dependency R6 forbids. Its server-side variant sends `getServerAuthCode()`
  to "your backend" and requires a "Web application" client ID "to identify
  your backend server" (a broker, excluded by this plan and AUTH-1 decision
  4); app-ownership verification requires Play Console admin.
- [Loopback IP address flow migration guide](https://developers.google.com/identity/protocols/oauth2/resources/loopback-migration)
  (last updated 2026-11-19 UTC): "The loopback IP address flow is being
  deprecated for iOS, Android, and Chrome OAuth application types, but will
  continue to be supported on desktop apps." Compliance dates include
  "October 21, 2022 - all existing clients are blocked (including exempted
  clients)", applicable to "Testing & In Production" and "Internal &
  External". The documented Android migration target is the recommended SDK
  (Google Identity Services Android library — Play Services).
- [OAuth 2.0 for Desktop Apps](https://developers.google.com/identity/protocols/oauth2/native-app)
  scopes itself to "applications running on Windows, macOS, or Linux, or
  command-line interface (CLI) tools" and says "For mobile apps, see the
  Android and iOS authorization guides." It documents loopback only as
  "Loopback IP address (macOS, Linux, Windows desktop)", and its error
  reference states "Custom URI scheme is not supported on Android or Chrome
  apps".
- [Custom URI scheme restrictions announcement](https://developers.googleblog.com/en/improving-user-safety-in-oauth-flows-through-new-oauth-custom-uri-scheme-restrictions/)
  (2023-10-02): custom URI schemes "will no longer be supported for Android
  apps by default"; the named alternative is the Google Identity Services for
  Android SDK. It mentions an opt-in in the console's "Advanced Settings".
- The older [Setting up OAuth 2.0](https://support.google.com/googleapi/answer/6158849)
  article carries a "This page is no longer up-to-date" banner pointing to
  Manage OAuth Clients; its "Advanced settings → Custom URI scheme" opt-in
  text ("aren't recommended and are disabled by default on Android because
  they are vulnerable to app impersonation") survives only in that deprecated
  article and the 2023 announcement. The current
  [Manage OAuth Clients](https://support.google.com/cloud/answer/15549257)
  article (fetched in full) documents Android client creation (package name +
  SHA-1 fingerprint) but contains no custom-scheme setting at all.
- [OAuth 2.0 policies](https://developers.google.com/identity/protocols/oauth2/policies)
  (last modified 2026-08-05): "You must choose the client type that best
  matches the platform. For instance, you should not use a 'web' client type
  for your native Android or iOS app", and "A developer must not direct a
  Google OAuth 2.0 authorization request to an embedded user-agent under the
  developer's control" — ruling out a desktop/web client type on Android and
  embedded webviews.
- [Making Google OAuth interactions safer](https://developers.googleblog.com/making-google-oauth-interactions-safer-by-using-more-secure-oauth-flows/)
  (2022-02-16) deprecated loopback and OOB for Android; the only named
  migration targets are the platform SDKs ("Android clients: Google Sign-In
  for Android SDK").

Caveats: the desktop guide's "App redirect methods" body subsections could
not be read in full (page fetch truncated; archive access blocked) — the
conclusion rests on the Android-specific sources above, which are decisive on
their own. An untrusted search synthesis claimed HTTPS app links (claimed
domains) are a supported Android redirect; no primary source fetched supports
that claim, so it was not relied on. Context for the unrun A.3: external-user-type
projects in "Testing" receive refresh tokens expiring in 7 days when scopes
beyond name/email/profile are requested
([expiration](https://developers.google.com/identity/protocols/oauth2#expiration)).

**Linux context (not a case result).** Document review found a documented
desktop flow — Desktop app client type, loopback IP redirect, PKCE, system
browser — which the migration guide says "will continue to be supported on
desktop apps". No live sign-in was attempted: A requires Android first and
stops at the first blocker, and no resources may be created before provider
support is established.

**Decision.** No-go at gate A per the exit criteria above; implementation
remains gated. Remaining risk/blocker: Android has no supported FOSS
authorization path to Google APIs under R6 as documented today. Smallest
change needed to reconsider: ratify the proposed GCP-specific R6 relaxation
for Android (Google Play Services / Google Identity Services), noted as
unratified in [AUTH-1](auth-decisions.md), or select a provider with a
documented FOSS Android flow. Waiving R6 or dropping Android inside the spike
is not permitted; either is a team decision outside it.

## Provider references

Reviewed 2026-12-29. Recheck at execution time.

- [OAuth policy](https://developers.google.com/identity/protocols/oauth2/policies),
  [desktop redirects](https://developers.google.com/identity/protocols/oauth2/native-app),
  [Android authorization](https://developer.android.com/identity/authorization),
  [refresh expiry](https://developers.google.com/identity/protocols/oauth2#expiration)
- [Free tier](https://docs.cloud.google.com/free/docs/free-cloud-features),
  [spend cap eligibility](https://docs.cloud.google.com/billing/docs/how-to/budgets-spend-caps#eligible-services),
  [Firestore pricing](https://cloud.google.com/firestore/pricing) and
  [limits](https://docs.cloud.google.com/firestore/native/docs/quotas)
- Firestore [database setup](https://docs.cloud.google.com/firestore/native/docs/manage-databases),
  [REST authentication](https://docs.cloud.google.com/firestore/native/docs/use-rest-api),
  [IAM](https://docs.cloud.google.com/firestore/native/docs/security/iam),
  [atomic commit](https://docs.cloud.google.com/firestore/docs/reference/rest/v1/projects.databases.documents/commit)
  and [preconditions](https://docs.cloud.google.com/firestore/docs/reference/rest/v1/Precondition)
- Cloud Storage [scopes](https://docs.cloud.google.com/storage/docs/oauth-scopes),
  [permissions](https://docs.cloud.google.com/storage/docs/access-control/iam-permissions),
  [generation checks](https://docs.cloud.google.com/storage/docs/request-preconditions)
  and [soft delete](https://docs.cloud.google.com/storage/docs/soft-delete)
