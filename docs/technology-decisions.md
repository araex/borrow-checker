# Technology Decisions — Candidate Matrix

**Status: candidate matrix with decisions recorded in the relevant sections.**
This document collects the candidate technologies for each decision area and
evaluates them against the agreed requirements.

- Date: 2026-12 (written while preparing for 40C3)
- Scope: greenfield re-implementation of BorrowChecker per [spec/](spec/index.md)
- Related: [spec/index.md](spec/index.md) (behavior spec), [spec/working/divergences.md](spec/working/divergences.md)

> **This is a rewrite, not a migration.** The existing codebase (Tauri/Svelte/Bun) and its
> gitignored build artifacts (`/target`, `/dist`, `/gen` in `.gitignore`) are reference
> material only. No candidate below gets credit for "we already use it" — every option is
> evaluated from zero incumbency.

## 1. Agreed requirements (inputs to every evaluation)

Settled with the team before candidate research:

| # | Requirement | Detail |
|---|---|---|
| R1 | Greenfield rewrite | Rebuild from `docs/spec/` alone; the existing app is reference only — zero constraints, zero incumbency |
| R2 | Platforms | **Android (primary) + Linux desktop (required)**; macOS = bonus criterion, not required for v1 |
| R3 | Min Android API | API 33 (Android 13) — pinned to Sailfish OS 6's Android layer (AppSupport 13, shipped 2025-10-30 with Jolla C2 / Mind2). Sailfish itself is *not* a target, only an API-level reference |
| R4 | Core language | **Rust** (domain/event logic + backend adapters) |
| R5 | Architecture | Event/effect core (Crux-style, per spec OD-1) **preferred, not binding** |
| R6 | Hard filters | 100 % FOSS dependencies; **no Google Play Services / Firebase / proprietary SDKs**; reproducible builds (F-Droid readiness) |
| R7 | Distribution | v1 sideload; later **Flatpak (Linux, hard requirement) + F-Droid (Android)**; no internal auto-updater |
| R8 | Offline-first | Fully offline-capable; git repo is the primary serverless backend (per spec) |
| R9 | NFRs to score | Developer experience; mature/adopted projects (stars, big users); upstream CI coverage; small install size & fast startup; emulator-first testing; CI-friendly builds for all targets |
| R10 | Timeline / scope | Small team, tight timeline: **all nine user flows on Android + Linux demoable at 40C3 (Dec 27–30)** |
| R11 | License | Open-source FOSS, exact license TBD |
| R12 | Toolchain | cargo for Rust; a JS package manager/bundler **only if a webview stack is chosen** — native stacks need cargo alone (see D5) |
| R13 | Comparison constraint | **Max 2 web UI frameworks** in the comparison; native UI solutions (GPUI, Slint, Makepad, …) must be included — web UI is considered to explode in frameworks/complexity |

## 2. Decision areas

D0 (UI strategy) gates D1/D2; D1 and D2 are **coupled** — combinations are listed in §3.
D3–D5 are independent-ish.

**Shell note:** native UI toolkits (Slint, GPUI, Makepad, iced, GTK4/Relm4, Compose, Flutter)
ship their own windowing + rendering, so **no separate app framework is needed** for them —
the "shell" is just the OS. Only webview-based UI needs a shell (Tauri, Dioxus-webview,
Electron…). A webview stack adds layers (shell + web framework + JS package manager +
bundler + webview runtime + IPC bridge); a native Rust-UI stack is cargo only, with the
Rust core called **in-process** (no FFI). See the layer count per stack in §3.

### D0 — UI strategy: one cross-platform framework vs per-platform native builds

Meta-decision on top of D1/D2. It decides which D2 rows are even eligible.

| | **U1 — one UI framework for all targets** | **U2 — different build per platform** |
|---|---|---|
| Idea | One UI codebase runs on Android + Linux (+ macOS bonus) | Native UI per platform: e.g. Jetpack Compose on Android; GPUI or iced (community-backed), Slint-desktop or egui on Linux |
| Shared code | UI **and** core — core in-process for Rust UIs, via FFI for webview/Kotlin/Dart shells | Only the **Rust core** (always shared, R4) + domain logic/view-models; UI code duplicated per platform |
| Reasonable when | Always eligible; minimizes UI work under R10 (40C3) | **Only if the shareable code is large relative to the UI code** — i.e. the app's value sits in the core (events, validation, settlement math, git sync) and the UI is thin. Otherwise U2 is pure duplication overhead |
| D2 candidates | Slint, Makepad, Flutter (discarded as proposal), CMP, Tauri-webview (+Svelte 5/React), Dioxus, iced | Android: Compose. Linux rows: GPUI, iced, egui, Xilem (GTK4/Relm4 removed per decision) — combined as stack H |
| Toolchain layers (§3) | cargo only (native Rust UI) up to 5+ layers (webview) | cargo + Kotlin/Gradle + FFI codegen on Android; cargo only on Linux |
| Native feel | Good, but "lowest common denominator" UX on each platform | Best per platform (Material on Android, GNOME HIG on Linux) |
| Timeline risk (R10) | Lowest — one UI to build by 40C3 | Highest — two UIs under a tight deadline |
| Distribution fit (R6/R7) | All fit; webview needs webkit2gtk-4.1 runtime watch-item | Flatpak fine without webkit (own GPU renderer on Linux); F-Droid fine |

### D1 — Application framework (how the app runs on Android + Linux)

| Candidate | What it is / license | Android | Linux desktop + Flatpak | macOS | FOSS / F-Droid / reproducible fit | Maturity & adoption (approx. stars, Dec 2026) | DX & timeline risk | Key pros | Key cons / risks | Sources |
|---|---|---|---|---|---|---|---|---|---|---|
| **Tauri 2** | Rust shell + system webview (wry/tao), MIT/Apache-2.0 | Stable since 2.0 | Yes; uses WebKitGTK 4.1 (GTK3) — Flatpak needs a GNOME runtime that still ships webkit2gtk-4.1 (GNOME 51 is the last, EOL ~Sep 2027; webkitgtk-6.0 port in progress) | Yes (bonus criterion) | FOSS; system webview on F-Droid ROMs; small bundles (<1 MB core) — reproducible-friendly | ~111–114k stars; 1,400+ dependents with 100+ stars; huge plugin ecosystem; strong upstream CI | Low risk — Android stable, iOS alpha | One web codebase for Android+Linux(+macOS); tiny install size; native Rust core via commands; rich official plugin ecosystem (barcode scanner, dialog, os) | Webview UI on Android (system WebView, varies by ROM); Linux Flatpak runtime dependency on webkit2gtk-4.1 aging; webview not "native feel" | v2.tauri.app, github.com/tauri-apps/tauri |
| **Flutter** | Google UI toolkit, Dart, BSD | Stable, excellent | Yes, Linux desktop is stable since Flutter 3.x | Yes | FOSS; F-Droid-buildable; reproducible builds supported | ~181k stars (largest of the candidates); Google-backed; used by big apps | Medium — new language (Dart) for the team, but Rust core stays via FFI (D3) | One codebase Android+Linux+macOS; native performance & feel; best mobile UX; mature ecosystem | Dart UI layer means UI logic not in Rust; Linux desktop still "third" platform vs mobile; bigger bundles than Tauri | docs.flutter.dev, github.com/flutter/flutter |
| **Compose Multiplatform (Kotlin/JVM shell)** | JetBrains, Apache-2.0; Jetpack Compose UI shared Android + desktop (JVM) | Yes (native Compose) | Yes — Linux desktop via JVM/Skiko, Flatpak-able as a JVM app | Yes | FOSS; no Google services needed; F-Droid-friendly (Compose minSdk 23+, we need 33 anyway) | ~12k stars for compose-multiplatform; Jetpack Compose itself is the standard Android UI, huge adoption | Medium — Kotlin shell is a second language next to Rust core, but Crux/UniFFI have Kotlin bindings (D3) | Native look & feel on Android; one Compose codebase for Android + Linux desktop; Crux officially supports Kotlin shells | Two UI platforms but one codebase only via CMP; JVM bundle size for Flatpak larger; Skiko Linux rendering less battle-tested than Windows/macOS | github.com/JetBrains/compose-multiplatform, kotlinlang.org/docs/multiplatform |
| **Dioxus 0.7** | Rust fullstack UI framework, MIT/Apache; web + desktop + mobile | Mobile supported (webview-based shell on Android in 0.6/0.7; native renderer `dioxus-native` still maturing) | Yes (webview via wry on Linux, or dioxus-native) | Yes | FOSS; webview on Linux has the same webkit2gtk consideration as Tauri | ~30k stars; v0.7 released Oct 2025, very active but younger | Higher — whole UI in Rust is attractive, but mobile story is less mature than Tauri's | Entire app (core + UI) in Rust; webview on desktop, mobile via wry | Mobile support younger than Tauri; native renderer not ready → still webview on Android | github.com/DioxusLabs/dioxus, dioxuslabs.com/blog/release-070 |
| **Electron** | Chromium+Node shell, MIT | **No Android support — ruled out by R2** | Yes, but huge bundles | Yes | FOSS but Chromium bundle hurts F-Droid/reproducibility and install size (R9) | ~120k+ stars | — | — | Fails R2 (no Android) and weak on R9 (install size) | github.com/electron/electron |
| **Native split (Compose on Android + separate Linux UI, e.g. iced/egui)** | — | Yes | Yes | Yes | FOSS | iced/egui each ~10–20k stars | High — two UI codebases under a tight deadline (R10) | Fully native everywhere, Rust UI possible on Linux | Two UIs to build & maintain; risky for 40C3 | — |

### D2 — UI framework (component layer)

Native-first per R13. Coupled to D1: webview shells (Tauri, Dioxus-webview) use one of the
**max 2 web frameworks** listed at the bottom; native toolkits are standalone (own shell).

| Candidate | Type | Android | Linux (Flatpak) | macOS | License | Maturity & adoption (Dec 2026) | Key pros | Key cons / risks | Sources |
|---|---|---|---|---|---|---|---|---|---|
| **Slint** | Declarative `.slint` markup + Rust logic in-process | Yes (supported target) | Yes (native) | Yes | Tri-license: **GPLv3** (free, any platform, app becomes GPL) / **Royalty-free** (**free for desktop+mobile+web**, incl. proprietary — needs "Made with Slint" attribution) / **Commercial** (paid, embedded only) — see D2.2 | ~25k stars; backed by Slint GmbH; used in production embedded+desktop apps | One codebase Android+Linux+macOS; native widgets; **Rust core called directly, no FFI**; Flatpak-friendly; **free for our targets (Android APK + Linux Flatpak are mobile/desktop, not embedded)** | Tri-license needs a legal read (GPLv3 if app is GPL; royalty-free attribution badge otherwise; commercial only if ever shipped on an embedded device); younger ecosystem than Qt/GTK | slint.dev, github.com/slint-ui/slint, slint.dev/pricing, slint/LICENSE.md + FAQ.md |
| **GPUI** (zed-industries) | GPU-accelerated Rust UI (immediate+retained), own repo v0.3.0 | **No — Android backend only in an open PR (#330); iOS experimental** → fails R2 today | Yes (native, Vulkan/GL) | Yes | Apache-2.0 | Standalone repo trending Dec 2026 (~3.5k+ stars, fast-growing); powers Zed (big adoption signal); pre-1.0, breaking changes | Fastest rendering, native feel, UI in Rust in-process (no FFI) | Pre-1.0 churn; **no working Android target yet** — a bet, not an option, for R2/R10 | github.com/zed-industries/gpui |
| **Makepad** | Rust native UI + IDE, custom DSL | Yes — via `cargo makepad android` toolchain (emulator supported), non-standard path | Yes (OpenGL) | Yes (Metal) | FOSS — see `makepad/LICENSE`, confirm OSI license for Flathub | 1.0 announced 2025; smaller community | Single Rust codebase, own renderer, no webview; live-reload studio | Mobile needs the extra `cargo-makepad` build tool; smaller ecosystem; desktop-first | github.com/makepad/makepad |
| **iced 1.x** | Retained-mode Rust UI, Elm architecture | Desktop yes; **Android NOT upstream** — only community ports (iced-mobile org, android-iced-example, 8nuoma 0.14 demo; upstream issues #117/#741) — see D2.1 sources; renderer-agnostic GL/Vulkan | Yes (winit) | Yes | MIT/Apache-2.0 | ~18k stars; 1.0+ stable | Elm architecture matches spec's event model; UI in Rust in-process | No first-class upstream Android; community ports are young — risk for R2 | github.com/iced-rs/iced |
| **egui** | Immediate-mode Rust UI | Weak (no first-class Android) | Yes (winit/eframe) | Yes | MIT/Apache-2.0 | ~20k stars; very popular for tools | Simple, fast to prototype, in-process Rust | Immediate mode is a poor fit for a touch-first mobile app UI; Android fails R2 alone | github.com/emilk/egui |
| **Xilem / Masonry** (linebender) | Experimental next-gen Rust UI (Raph Levien) | No | Yes | Yes | Apache-2.0/MIT | Experimental, pre-1.0 | Research-grade ideas (used by Druid lineage) | Too immature for R10 | github.com/linebender/xilem |
| **GTK4 / libadwaita via gtk-rs + Relm4** | Native GNOME look, Elm-inspired Rust wrapper | **No** → only in native-split stack (H) | Yes — *the* Flatpak-native Linux UI | No (GTK on macOS unofficial) | LGPL | Relm4 0.10; gtk-rs mature; many GNOME apps in production | Perfect Linux desktop/Flatpak fit, native HIG | No Android → needs a second UI (Compose) for R2 | gtk-rs.org, github.com/Relm4/Relm4 |
| **Jetpack Compose / CMP** | Declarative Kotlin UI | Yes (native) | Yes — CMP desktop via JVM/Skiko | Yes | Apache-2.0 | Standard Android UI, huge adoption; CMP ~12k stars | Native feel on Android; one Compose codebase Android+Linux desktop | Kotlin shell = second language; JVM Flatpak bundle bigger; needs FFI (D3) | developer.android.com, github.com/JetBrains/compose-multiplatform |
| **Flutter widgets** | Dart UI, own renderer (Skia/Impeller) | Yes | Yes (stable) | Yes | BSD | ~181k stars (Flutter) | One codebase all targets, native rendering | Dart UI layer; needs FFI (D3) | docs.flutter.dev |
| **Web: Svelte 5** *(1 of max 2 web frameworks, R13)* | Web framework for webview shells only | via webview | via webview | via webview | MIT | ~90k stars; top satisfaction in State of JS 2025 | Small bundles, gentle curve, runes fit event-driven UI | Adds full web toolchain (pm + bundler) + IPC bridge | github.com/sveltejs/svelte |
| **Web: React** *(2 of max 2 web frameworks, R13)* | Web framework for webview shells only | via webview | via webview | via webview | MIT | ~251k stars; ~85 % usage State of JS 2025; biggest ecosystem | Largest ecosystem/hiring/AI-tooling | Bigger bundles, more boilerplate; adds full web toolchain + IPC bridge | github.com/facebook/react |

*Vue 3 and SolidJS were dropped from the comparison per R13 (max 2 web frameworks).*
*Flutter stays listed as candidate info only — **discarded as a proposal** (team decision,
Dec 2026, see P3-alt). GTK4/Relm4 likewise removed from the proposals — replaced by GPUI,
with iced as the community-backed (non-company) alternative.*

### D2.1 — GPUI vs iced (head-to-head)

The two live native-Rust-UI candidates (P3 = GPUI everywhere; P4 Linux side = GPUI or
iced). Both call the **Crux core in-process** — the difference is the UI framework itself.

| | **GPUI** (zed-industries) | **iced** (iced-rs, community) |
|---|---|---|
| License / backing | Apache-2.0, but company-backed (Zed Industries); spun out as standalone repo Dec 2026 (v0.3.0) | MIT/Apache-2.0, community-driven — **no company backing** |
| Architecture | Reactive entities + observer notifications (not Elm); retained element tree | **Elm architecture** (Message → update → view) — mirrors the Crux event model 1:1 |
| Rendering | Own GPU pipeline: batched scenes, Taffy layout; Metal / DX12 / Vulkan+GL on Linux, WASM in browser | Renderer-agnostic runtime with two renderers: `iced_wgpu` (Vulkan/Metal/DX12/GL/WebGPU) and `iced_tiny_skia` (software fallback) |
| Platforms today | Linux, macOS, Windows, FreeBSD, browser (WASM); iOS experimental; **Android only in PR #330 — not merged** | Linux, macOS, Windows, web (WASM); **Android NOT upstream** — community ports only (iced-mobile org, `ibaryshnikov/android-iced-example`, `8nuoma/iced-android-demo` for 0.14; upstream issues iced-rs/iced#117, #741) |
| Maturity (Dec 2026) | ~3.5k+ stars on standalone repo, trending hard; pre-1.0 with breaking changes; production-proven via Zed | ~18k stars; **1.0+ stable**, calmer release cadence |
| Ecosystem | Young; awesome-gpui list; widgets growing | Mature widget set, `iced_aw` extras, large community |
| Crux fit (D3/D4) | in-process Rust shell — perfect | in-process Rust shell — perfect; Elm↔Crux mental model aligns |
| Flatpak (R7) | Own GPU renderer — **no webkit2gtk needed** | Own renderer — no webkit needed (tiny-skia works even without GPU) |
| Android (R2, API 33) | **fails today** — bet on PR #330 before 40C3 | no upstream support; community ports exist but unofficial and young — a risk for R2, needs a spike |
| Who uses it | Zed editor (large production app), Delta | Many community apps; long-standing choice for Rust desktop GUIs |
| Pick when… | max rendering performance matters and you accept pre-1.0 churn / Android risk | you want stability, community backing, and Elm-style code that matches the Crux core (Android only via community ports) |

*Sources: github.com/zed-industries/gpui (PR #330, #452), github.com/iced-rs/iced
(wgpu/tiny-skia renderers), 2026 comparison guides (gpui-starter.freeoxide.com).*

### D2.2 — Slint licensing (verified Dec 2026)

Tri-license (choice of one), per `slint/LICENSE.md`, `slint/FAQ.md`, `slint.dev/pricing`:

| License | Cost | Platforms covered | Conditions |
|---|---|---|---|
| **GPLv3** | free | **all, incl. embedded** | distributing the binary makes the combined product GPLv3 (your own source files may stay MIT/Apache); F-Droid/Flathub accept GPLv3 |
| **Royalty-free** | **free** | **desktop, mobile, web** (incl. closed-source apps) | attribution required: "Made with Slint" logo / `AboutSlint` widget in the app's about dialog |
| **Commercial** | paid (per-developer + device tiers, slint.dev/pricing) | **embedded systems** (single-purpose devices) + custom terms | only relevant if the app ever ships on an embedded device |

**For BorrowChecker (P1): free either way** — Android APK + Linux Flatpak are mobile/desktop,
so the Royalty-free license applies with just an attribution badge; GPLv3 is free too if the
project's own license (R11, TBD) is GPL-compatible. The paid Commercial license is
**not** triggered — that is only for embedded/single-purpose devices, not for phones or
desktops. Common misconception: it is *not* "free only for embedded" — it's the reverse.


### D3 — Rust core ↔ shell bindings (FFI)

Core language is fixed to Rust (R4); this decides how the UI shell calls it.
**With a native Rust UI (Slint, GPUI, Makepad, iced, Dioxus-native) no FFI/IPC is needed at
all — the core is called in-process.** The candidates below matter only for webview
(Tauri/Dioxus-webview) or Kotlin/Dart shells.

| Candidate | Mechanism | Shell languages | Maturity & adoption | Key pros | Key cons / risks | Sources |
|---|---|---|---|---|---|---|
| **UniFFI (mozilla/uniffi-rs)** | Generates typed bindings from a Rust UDL/proc-macro | Kotlin (incl. Kotlin Multiplatform via Gobley), Swift, Python, TS (experimental) | Used extensively in Firefox mobile+desktop (~9–10k stars); strong upstream CI | Battle-tested; static type checking across the FFI; Kotlin target fits Android+Linux-JVM shells | Kotlin shell means learning Kotlin; webview shells would need the TS bindings (less mature) | github.com/mozilla/uniffi-rs |
| **Crux FFI** | `crux_core` with serde; macro-generated types + managed effects across native FFI | Swift, Kotlin, **TypeScript** | redbadger/crux, ~2–3k stars; used in production apps by Red Badger; matches spec OD-1 wording directly | TypeScript shell → pairs with Tauri/webview (one JS codebase, Bun); managed effects = exactly the spec's event/effect model; core stays side-effect-free | Younger/smaller than UniFFI; effect plumbing adds concepts | redbadger.github.io/crux |
| **Tauri commands / IPC** | async `invoke` handlers with serde JSON over the webview bridge | any webview frontend (TS) | Part of Tauri (~111k stars); mature, well-documented pattern | Zero extra binding tech; fast to build; great DX | Webview-only (fine for Tauri shell); not usable from Kotlin/Flutter shells | v2.tauri.app |
| **flutter_rust_bridge v2** | Codegen Dart↔Rust bindings | Dart (Flutter) | ~10k stars; v2 actively maintained (2025–2026 releases) | Best-in-class if D1 = Flutter | Dart-only; irrelevant for webview/Kotlin shells | github.com/fzyzcjy/flutter_rust_bridge |
| **Raw JNI** | Hand-written Java/Kotlin JNI calls into Rust | Kotlin only | n/a (a technique, not a project) | No codegen dependency | Painful, error-prone, slow — only as fallback | — |

### D4 — State management / effect approach (spec OD-1 area)

| Candidate | What it is | Fit with spec | Key pros | Key cons / risks | Sources |
|---|---|---|---|---|---|
| **Crux** | Rust core, managed effects; shell executes effects (render, http, persist, …) | Directly implements the spec's "events in, effects out" model; spec OD-1 mentions Crux explicitly | Core fully testable in Rust; behavior shared across shells; audit/undo fall out naturally | New concept for the team; smaller ecosystem | redbadger.github.io/crux, docs/spec/index.md OD-1 |
| **Hand-rolled event/effect** | Own `Event` enum + `Effect` enum in Rust core, folded by the shell (spec's model, no framework) | Exactly what spec/events.md describes | Zero dependencies; full control; minimal learning curve; works with any D3 binding | Re-inventing serialization/effect plumbing; less community support | docs/spec/events.md, features.md |
| **Elm architecture / TEA** | Model-Update-View with commands | Classic fit for event/effect | Simple, well-understood | In Rust less ergonomic than Crux; in TS needs a webview shell | — |
| **Redux / XState (in web UI)** | Centralized store in TypeScript | Works only with webview shells; core still Rust via IPC | Huge ecosystem, devtools | State split across Rust core and TS store — two sources of truth; weak fit with Rust core | redux.js.org, xstate.js.org |

### D4.1 — Crux × native Rust UI shells: real adoption & integration rating (researched Dec 2026)

How many actual projects combine Crux with GPUI / iced, and how good is the
integration technically?

| Combination | Known public projects (Dec 2026) | Adoption signals | Integration quality | Effort / risk |
|---|---|---|---|---|
| **Crux + GPUI** | **0 found** — GitHub code/topic searches return only forks of redbadger/crux and an unrelated terminal app named "crux" that uses GPUI | GPUI itself is hot: topic `gpui` = **2,641 repos**, crate = **710k downloads (437k recent)**, standalone repo ~4.9k stars; apps: Arke file explorer (25.9k stars), logitech-options, gpui-component (Zed's widget lib), gpui-kit | ★★☆☆☆ — Crux officially supports **Rust shells in-process**, so it works, but there is **no official example or ready-made GPUI bridge**; you write the shell glue (event loop → `process_event` → render effects) yourself; plus pre-1.0 churn and **Android only via unmerged PR #330** | Medium effort, medium-high risk; Android leg is a bet |
| **Crux + iced** | **0 found** publicly; closest is Crux+Leptos (`uncle-counter`) | iced itself mature: ~18k stars, **163 crates.io reverse deps**, 1.0+ stable (0.14) | ★★★☆☆ — also a DIY Rust shell, but iced's **Elm architecture maps 1:1 onto Crux's Event→Effect model** (iced Message ≈ Crux Event), so the glue is conceptually trivial; iced Android is community-port-only (not upstream) | Low-medium effort; calm, stable base |
| Crux + official shells (TS / Kotlin / Swift) | Yes — `examples/counter`, `examples/weather` in redbadger/crux; Crux+Leptos counter | Crux in production at **Proton** (Ask Lumo, Proton News — Rust Nation 2026 with Red Badger); enterprise clients; crux_core 0.20.0 | ★★★★☆ — documented, example-backed, generated types across FFI | Lowest effort — this is why P2 (TS shell) and P4 (Kotlin shell) use official shells |

**Verdict:** GPUI and iced individually have real adoption, but **no public project yet
combines Crux with either** — for P1/P3 (native Rust UI) the Crux shell glue is unproven
and must be built in-house (budget a spike). iced is the better technical fit for Crux
(Elm↔Crux 1:1) and has Android today; GPUI is faster/prettier on desktop but pre-1.0 and
Android-blocked. The proven Crux integrations are the official TS/Kotlin/Swift shells.

### D5 — Build tooling, packaging & CI

| Sub-decision | Candidates | Notes / fit | Sources |
|---|---|---|---|
| JS package manager + bundler (R12) | **Only for webview stack A**: Bun / npm / pnpm + Vite (or Bun build/esbuild) | Native stacks (E–H in §3) need **cargo only** — no JS toolchain at all, which is the main complexity argument against web UI (R13). Bun: fastest, backed by Anthropic since Dec 2025; npm: most CI templates; pnpm: best disk/CI behavior | deployhq.com comparison 2026, vite.dev |
| Android native build | **cargo-ndk** (Rust→NDK) + Gradle/Android Studio; `tauri android` if D1=Tauri; KMP tooling if CMP | Emulator-first testing on GitHub Actions runners with KVM, arm64-v8a/x86_64 system images | github.com/bbqsrc/cargo-ndk, marketplace/actions/android-emulator-runner |
| Linux packaging | **flatpak-builder** + Flathub (R7); runtime: Freedesktop SDK or GNOME (mind the webkit2gtk-4.1 EOL ~Sep 2027 if D1=Tauri) | Flathub requires FOSS license + appdata metadata; keep runtime current | docs.flathub.org |
| Android distribution | **F-Droid** (R7): FOSS-only, reproducible builds, own metadata repo; sideload APK for v1 | No Google Play services (R6) — F-Droid forbids proprietary deps | f-droid.org docs |
| CI | **GitHub Actions**: jobs for `cargo test`, frontend build, Android APK + emulator smoke test (KVM), Flatpak build via flatpak-builder, F-Droid metadata lint | Upstream-CI-coverage criterion (R9) applies to candidates, our own CI mirrors it | docs.github.com/actions |

### D6 — Git library for the storage backend (revised 2026-12-27)

**Decision: `puregit` 0.0.2, used as it is.** Its own SSH transport stays;
there is no workaround through `puressh`. This supersedes the original
rule-based `git2` outcome. The original `git2`/`gix` comparison and the later
`puregit` evidence are retained in the [spike](../spikes/README.md) and
`spikes/results/`.

| Probe | `puregit`, current dev-machine run | Android API 33, historical pre-HTTPS binary | Linux, historical pre-HTTPS binary |
|---|---|---|---|
| Host key checked before authentication | fail | fail | fail |
| Key supplied in memory | fail | fail | fail |
| One URL for fetch and push | pass | pass | pass |
| Push by object ID | pass | pass | pass |
| Exact confirmation by the remote | pass | pass | pass |
| Local ref moves only from an expected commit | fail | fail | fail |
| Sync to disk in order | pass | pass | pass |
| Free disk space | pass | pass | pass |
| Counts after a fetch | pass | pass | pass |
| Reproducible build (historical binary for all columns) | not a release target: different | pass | pass |
| HTTPS certificate checked | fail | not run | not run |

The owner accepted these consequences instead of requiring the original probe
criteria to pass:

- The QR invitation supplies the complete host public key, its declared
  algorithm, the host and port, and its fingerprint. Before changing a pin or
  connecting, the app requires the normalized URL endpoint (including default
  port 22), declared and decoded algorithms, and base64-without-padding SHA-256
  fingerprint of the decoded key blob to agree. A mismatch is `InvalidData`.
  Only then does it write the host-specific entry to `known_hosts` inside the
  app-owned `HOME` initialized at startup. Separately, during initialization
  before workers start, the app points `HOME` once at its private directory and
  removes `SSH_AUTH_SOCK` once; invitation handling never mutates either
  variable. A valid key conflicting with an existing pin is `HostKeyChanged`;
  the pin is never silently replaced. There is no
  first-contact prompt. A missing or changed pin is `HostKeyChanged`.
- For SSH, the private key is written to an exclusively created temporary 0600
  file for every connection and removed afterwards. Next-start crash recovery
  must also remove abandoned temporary keys before the no-persistent-key claim
  is considered shown. Changed host keys and refused logins are recognized from
  library error text.
- HTTPS with a token is offered next to SSH and recommended with a valid
  certificate. Plain `http://` is disabled. Certificate-validation failure is
  `Network`, with the cause preserved. Discovery must be authoritative:
  ambiguous or fallback emptiness is `InvalidData` and cannot authorize
  publication or `RemoteRewritten`; HTTPS remains unavailable until reliable.
- The remote layout and event bytes use our formats: a storage-only dataset
  manifest and one canonical file per event named by type and event ID, with
  SHA-256 content identity. Group export/import and dataset backup/restore are
  separate. Each event carries `group_id` and `change_id`; one commit holds one
  change and may contain several event files. Each independent input forms
  complete changes with shared Group, actor, time and causal basis. Identical complete-change
  retries are no-ops; different content under one event or change ID is
  `IdConflict`, checked before core validation.
- Fetched events are validated in core before they are merged, with causal
  closure enforced on the complete candidate regardless of file or time order.
  The port starts
  from `origin/rewrite` and keeps its equivalent architectural choices.

Current limitations and open evidence:

- Probes 1, 2 and 6 fail by the original criteria: there is no host-key
  callback, the key path uses a file, and conditional ref update is implemented
  by the adapter rather than the library. These failures are accepted for the
  design, not reclassified as passes.
- The current probe 5 control requires strict report-status v1 evidence and
  records the exact update in case g. Post-send incomplete or contradictory
  evidence is `Uncertain`.
- The current probe 11 fails. The public control repository has `master` at
  `7fd1a60b01f91b314f59955a4e4d4e80d8edf11d`, but `puregit` returns no refs
  after GitHub's service-banner/`version 2` ordering falls through to its dumb
  HTTP parser. The untrusted endpoint sees a connection and no HTTP request or
  token, but generic `HandshakeFailure` is not certificate-specific evidence.
- Android, Linux and reproducibility rows are historical pre-HTTPS measurements,
  not evidence for the current binary. The Android app sandbox, Flatpak, a real
  device, and current-target HTTPS behavior remain unshown.

Licenses checked in the crate sources: `puregit` is MIT; `puressh` is MIT or
Apache-2.0. Other dependency licenses were not checked in this decision step.

## 3. Coupled candidate stacks (combinations of D0–D4; A–G are U1, H is U2)

| Stack | Shape | Toolchain layers (complexity) | One-line assessment against R1–R13 |
|---|---|---|---|
| **A. Webview: Tauri 2 + Svelte 5 *or* React (max 2 web fws, R13) + Tauri IPC / Crux-TS + cargo + JS pm + bundler** | Webview shell on Android+Linux; Rust core behind IPC bridge | **5+ layers**: cargo, JS package manager, bundler, webview runtime, IPC bridge | Smallest installs; Flatpak webkit2gtk-4.1 runtime aging is the main watch-item; highest toolchain complexity (R13 concern); Crux fits via its TS shell |
| **B. Flutter + flutter_rust_bridge + Rust core — DISCARDED (team decision, Dec 2026)** | Native Dart UI, Rust core via codegen FFI | cargo + Dart SDK + Gradle + FFI codegen | Kept for reference only; not going the Flutter/Dart route |
| **C. Compose Multiplatform (Kotlin) + UniFFI / Crux-Kotlin + Rust core** | Native Compose UI on Android + Linux desktop (JVM), Flatpak as JVM app | cargo + Kotlin/JVM + Gradle + FFI codegen | Native feel, one Compose codebase; Crux has an official Kotlin shell; larger Flatpak bundle; Skiko-on-Linux less proven |
| **D. Dioxus 0.7 (Rust UI, webview shell on mobile)** | Whole app in Rust, webview shell on Android/Linux | cargo + webview runtime (no JS pm for logic, but webview shell) | Max Rust reuse; mobile shell younger than Tauri — timeline risk for R10 |
| **E. Slint (native, Android+Linux+macOS) + Rust core in-process** | Declarative `.slint` UI, core called directly — **no FFI, no shell framework** | **cargo only** | Lowest complexity native option; one codebase for all three targets; **free licensing for our targets** (D2.2); Flatpak-native |
| **F. GPUI (native) + Rust core in-process** | GPU-accelerated Rust UI, no FFI | cargo only | Stunning performance, but **Android not available yet** (PR stage) — fails R2 today; a bet on upstream progress before 40C3 |
| **G. Makepad (native) + Rust core in-process** | Rust UI with own renderer | cargo + `cargo-makepad` tool for Android | Single Rust codebase; Android via extra build tool (non-standard path) |
| **H. Native split: Compose (Android) + GPUI or iced (Linux) + Crux core** | Two native UIs, one shared Crux core | cargo + Kotlin/Gradle + FFI on Android; in-process Rust UI on Linux | Best native fit per platform; **two UI codebases** — highest effort under R10; Linux side = GPUI (or community-backed iced) instead of GTK4 |

## 4. Proposals — four candidate stacks

Each proposal is a full combination across D0–D5. All four share the same non-UI
infrastructure: **Crux core** (the main architect's inspiration; R5 prefers the
event/effect model, and `docs/spec` OD-1 names Crux — so Crux is the **default** in
every proposal, hand-rolled remains only a D4 fallback), **Git backend on
`puregit` over SSH or HTTPS** (D6, per spec R8), **packaging** = sideload APK for v1 →
F-Droid + Flatpak later (R7), **CI** = GitHub Actions with `cargo test`, build of the
UI, Android emulator smoke test on KVM arm64/x86_64 images, flatpak-builder, F-Droid
metadata lint (D5). Reproducible Rust+NDK APK builds for F-Droid are documented and
work (fixed timestamps, pinned NDK).

**Crux is in all four proposals** — only the shell transport differs:

| Proposal | Crux shell / transport (D3) |
|---|---|
| P1 Slint | Rust shell, in-process (Crux supports Rust shells directly) |
| P2 Tauri webview | official **TypeScript** shell over the webview bridge |
| P3 GPUI | Rust shell, in-process (Crux supports Rust shells directly) |
| P3-alt Flutter (discarded) | gap: no official Dart shell — would need custom FRB transport |
| P4 native split | official **Kotlin** shell on Android (UniFFI-style FFI); Rust in-process on Linux |

Shared build/distribution pipeline:

```mermaid
flowchart LR
  Push[git push] --> CI[GitHub Actions]
  CI --> Test[cargo test + UI tests]
  Test --> APK[Android APK<br/>cargo-ndk + Gradle / tauri android]
  Test --> Flat[Flatpak<br/>flatpak-builder → Flathub]
  APK --> Emu[emulator smoke test KVM arm64]
  APK --> FD[F-Droid metadata + reproducible build]
  Flat --> Flathub[Flathub review]
```

### Summary comparison

| | **P1 — Slint native** | **P2 — Tauri webview** | **P3 — GPUI native** | **P4 — native split** |
|---|---|---|---|---|
| D0 strategy | U1 (one UI, all targets) | U1 | U1 | U2 (per-platform UI) |
| UI | Slint `.slint` (Rust) | Svelte 5 (alt: React, R13) in webview | **GPUI (Rust, GPU-accelerated)** | Compose (Android) + **GPUI or iced** (Linux) |
| Shell / app framework | Slint runtime (own renderer, winit desktop + android-activity) | Tauri 2 (system webview) | GPUI's own runtime (no webview) | OS-native (Android Activity / GPUI) |
| Core binding (D3) | **in-process, no FFI** | Crux-TS over Tauri IPC (serde) | **in-process, no FFI** | Crux Kotlin shell→FFI on Android; **in-process on Linux** |
| Languages | Rust only | Rust + TypeScript | Rust only | Rust + Kotlin |
| Toolchain layers | **1 (cargo only)** | 5+ (cargo, Bun, Vite, webview, IPC) | **1 (cargo only)** | 3+ (cargo, Kotlin/Gradle, FFI codegen) |
| Main repo stars (Dec 2026) | Slint ~25k | Tauri ~111k, Svelte ~90k | GPUI standalone ~3.5k+ and trending; powers Zed (large prod app) | Compose (Google, huge), GPUI/iced ~3.5k/~18k |
| Who else uses the combo | #MadeWithSlint showcase; Slint Viewer on F-Droid | create-tauri-app default is Tauri+Svelte; many desktop apps; Crux TS-shell examples | Zed editor (GPUI's origin, production at scale); awesome-gpui | Firefox uses UniFFI/Crux-Kotlin; iced community apps |
| 40C3 risk (R10) | low–medium (mobile backend newer) | low (known pattern) | **high** — Android backend only in PR #330 | **high** (two UIs) |

*Discarded variant: Flutter + flutter_rust_bridge (extra language + codegen layer; team
decision Dec 2026) — kept in full below as “P3-alt — DISCARDED” for reference.*

---

### P1 — Slint native UI + in-process Rust core ("cargo only")

| Layer | Choice |
|---|---|
| UI (D2) | Slint 1.x, `.slint` markup, Rust logic |
| Shell (D1) | Slint's own runtime — no webview, no webkit; desktop via winit, Android via `slint::android` (backend-android-activity) |
| Core (R4/D4) | **Crux core with Rust shell (default)** — architect inspiration, R5; hand-rolled fallback |
| Binding (D3) | none — core called in-process |
| Build (D5) | cargo + cargo-ndk (Android), flatpak-builder (Linux, Freedesktop SDK — **no webkit2gtk dependency**), F-Droid |
| CI | GitHub Actions + KVM emulator |

```mermaid
flowchart TB
  subgraph App["One app — Android / Linux / macOS"]
    UI["Slint UI (.slint) — shell renders"] -.->|event| Core["Crux core (Rust)<br/>Event in → fold → Effect out"]
    Core -.->|"effect: render"| UI
  end
  Core -->|"effect: persist / sync"| Git[("group git repo over SSH/HTTPS")]
  Core -->|"effect: http"| FX[FX rates API]
  Core -->|"effect: qr / ssh"| QR[QR onboarding / SSH keys]
```

- **Pros:** lowest complexity of all proposals — one language, one build tool, zero FFI,
  one UI codebase for Android+Linux+macOS (R2, macOS bonus R2); no webview → no
  webkit2gtk-4.1 Flatpak runtime problem, smaller attack surface, small binaries; core is
  trivially unit-testable in Rust; licensing is **free for our targets** — Royalty-free
  license (attribution badge) or GPLv3, both F-Droid/Flathub-OK (R6/R7, see D2.2).
- **Cons:** Slint's Android support is real (docs + F-Droid viewer app) but younger than
  its desktop story; tri-license needs one legal read but costs nothing for
  phone/desktop targets (D2.2); widget ecosystem smaller than Material/Compose;
  touch-first UX needs deliberate design.
- **Maturity:** ~25k stars, Slint GmbH backing, active releases + upstream CI,
  #MadeWithSlint showcase with production apps (embedded/automotive + desktop).
- **Who else uses this combo:** Slint showcase apps; Slint Viewer published on F-Droid.
- **40C3 fit:** low–medium risk — no integration plumbing to debug, but the whole UI is
  new `.slint` code.

---

### P2 — Tauri 2 webview + Svelte 5 (alt: React) + Crux-TS / Tauri IPC

| Layer | Choice |
|---|---|
| UI (D2) | Svelte 5 (or React — max 2 web frameworks, R13), Vite build, Bun package manager |
| Shell (D1) | Tauri 2 — Android system WebView, Linux WebKitGTK 4.1; Android stable, iOS alpha |
| Core (R4/D4) | **Crux core — default** (architect inspiration, R5, spec OD-1) |
| Binding (D3) | official **Crux TypeScript shell** over the Tauri webview bridge (serde); plain Tauri `invoke` + hand-rolled only as fallback |
| State (D4) | Crux managed effects, executed by the TS shell |
| Build (D5) | cargo + Bun + Vite + tauri CLI; Flatpak needs a runtime with webkit2gtk-4.1 (GNOME 51 last, EOL ~Sep 2027 — watch-item); F-Droid APK |
| CI | GitHub Actions + KVM emulator smoke test |

```mermaid
flowchart TB
  subgraph Shell["Tauri 2 shell (Android WebView / Linux WebKitGTK)"]
    UI["Svelte 5 web UI (Vite + Bun) + Crux TS shell — renders effects"]
  end
  UI -.->|"event (serde JSON over invoke)"| Core["Crux core (Rust)<br/>Event in → fold → Effect out"]
  Core -.->|"effect: render / notify"| UI
  Core -->|"effect: persist / sync"| Git[("group git repo over SSH/HTTPS")]
```

- **Pros:** most familiar pattern, huge ecosystems (Tauri ~111k stars, Svelte ~90k, React
  ~251k), smallest install size (<1 MB core), Tauri+Svelte is the default create-tauri-app
  combo with many CI templates; Crux-TS gives the spec's event/effect model with a web
  shell; barcode-scanner/dialog/os plugins exist.
- **Cons:** 5+ toolchain layers — exactly the framework/complexity explosion R13 warns
  about (cargo + Bun + Vite + webview + IPC bridge, 2 languages); system WebView quality
  varies by Android ROM; Linux Flatpak depends on aging webkit2gtk-4.1 (EOL ~Sep 2027);
  webview = larger attack surface (CSP), no true native feel on Android.
- **Maturity:** very high on desktop; Android stable since Tauri 2.0; F-Droid can build
  Tauri apps (documented recipe); reproducible Rust+NDK APKs for F-Droid documented.
- **Who else uses this combo:** numerous Tauri desktop apps; Crux ships TS-shell examples.
- **40C3 fit:** low risk — known pattern, but webview quirks on Android OEMs can eat time.

---

### P3 — GPUI native on all targets (Linux desktop + Android)

| Layer | Choice |
|---|---|
| UI (D2) | GPUI (Rust, GPU-accelerated, immediate+retained modes) |
| Shell (D1) | GPUI's own runtime — native Linux/macOS/Windows/FreeBSD today; **Android backend only in PR #330 (not merged)**; iOS experimental |
| Core (R4/D4) | **Crux core with Rust shell — default**, in-process (architect inspiration, R5) |
| Binding (D3) | none — in-process |
| Build (D5) | cargo; Android via cargo-ndk once the GPUI android backend merges; Flatpak (own GPU renderer, **no webkit2gtk dependency**); F-Droid |
| CI | GitHub Actions + KVM emulator (Android leg blocked until PR #330 merges) |

```mermaid
flowchart TB
  subgraph App["One app — Linux / macOS / Android (pending PR #330)"]
    UI["GPUI (Rust) — shell renders"] -.->|event| Core["Crux core (Rust)<br/>Event in → fold → Effect out"]
    Core -.->|"effect: render"| UI
  end
  Core -->|"effect: persist / sync"| Git[("group git repo over SSH/HTTPS")]
```

- **Pros:** fastest rendering of all candidates; true native feel; Rust-only, no FFI, no
  webview, cargo-only toolchain; Apache-2.0; production-proven at scale by the Zed editor;
  standalone repo (v0.3.0, Dec 2026) trending fast.
- **Cons:** pre-1.0 with breaking changes; **Android not available today** (PR stage) → fails
  R2 as of now — this proposal is a bet on upstream merging before 40C3; smaller ecosystem
  than Slint/Tauri; company-backed (Zed Industries) though fully Apache-2.0.
- **Maturity:** GPUI standalone ~3.5k+ stars and trending (Dec 2026); Zed itself is a large
  production app; active upstream CI.
- **Who else uses this combo:** Zed editor, Delta; awesome-gpui project list.
- **40C3 fit:** **high risk** — Android target depends on PR #330; a Linux-desktop-only demo
  by 40C3 is realistic, Android is not guaranteed.

---

### P3-alt — DISCARDED (team decision, Dec 2026): Flutter + flutter_rust_bridge v2 + Crux core — kept for reference

*Discarded because: extra language (Dart) + codegen layer, against the minimal-UI /
low-complexity direction (R13). Retained for reference only — do not build on this.*

| Layer | Choice |
|---|---|
| UI (D2) | Flutter widgets (Dart) |
| Shell (D1) | Flutter engine (Impeller/Skia) — Android + Linux desktop stable + macOS |
| Core (R4/D4) | Crux core — would need a custom Dart transport (no official Crux Dart shell) |
| Binding (D3) | flutter_rust_bridge v2 codegen (Dart ↔ Rust) |
| Build (D5) | cargo + Flutter/Dart SDK + Gradle (Android) with cargo-ndk; `flutter build linux` → deb/Flatpak; F-Droid |
| CI | GitHub Actions + KVM emulator |

```mermaid
flowchart TB
  UI["Flutter UI (Dart)"] -.->|"event via FRB codegen"| Core["Crux core (Rust)<br/>Event in → fold → Effect out"]
  Core -.->|"effect: render"| UI
  Core -->|"effect: persist / sync"| Git[("group git repo over SSH/HTTPS")]
```

- **Pros:** biggest adoption of all candidates (Flutter ~181k stars, Google-backed);
  best native mobile UX on Android (primary target R2) — real widgets, real touch UX;
  Linux desktop stable since Flutter 3.x; one codebase Android+Linux+macOS; FRB v2 is
  mature with codegen; money math stays in the Rust core.
- **Cons:** Dart is a second language — UI logic leaves Rust; Linux is Flutter's weakest
  desktop target (stable but least polished); FRB codegen adds a build step and generated
  code to review; bundle sizes bigger than P1/P2; F-Droid reproducible Flutter builds need
  extra care.
- **Maturity:** very high; FRB ~10k stars, v2 actively released 2025–2026.
- **Who else uses this combo:** ente (end-to-end encrypted photos) runs Flutter + Rust via
  flutter_rust_bridge in production; many apps on the FRB showcase.
- **40C3 fit:** medium risk — Dart learning curve + FRB/Gradle setup time under a tight
  deadline.

---

### P4 — native split: Jetpack Compose (Android) + GPUI or iced (Linux) + shared Crux core

| Layer | Choice |
|---|---|
| UI Android | Jetpack Compose (Kotlin, Material) |
| UI Linux | **GPUI on Linux** (native, works today) — or **iced** as the community-backed, non-company alternative (MIT/Apache-2.0, Elm architecture, ~18k stars); GTK4/Relm4 removed per team decision. Either way the Linux UI is Rust → **core called in-process, no FFI** |
| Binding (D3) | **Crux Kotlin shell (official)** on Android — UniFFI-style FFI; none on Linux |
| Core (R4/D4) | **Crux core — default**, shared; the whole point of U2 (D0): core dominates, UI thin |
| State (D4) | Crux Kotlin shell on Android; in-process on Linux |
| Build (D5) | cargo + Crux/UniFFI codegen + Gradle (Android); cargo + flatpak-builder (Linux, own GPU renderer — no webkit2gtk) |
| CI | GitHub Actions + KVM emulator (Android) + flatpak-builder CI |

```mermaid
flowchart TB
  subgraph ANDROID["Android app"]
    A["Jetpack Compose UI (Kotlin) + Crux Kotlin shell"] -.->|"event via FFI"| Core
    Core -.->|"effect: render"| A
  end
  subgraph LINUX["Linux app (Flatpak)"]
    L["GPUI (or iced) UI (Rust)"] -.->|event, in-process| Core
    Core -.->|"effect: render"| L
  end
  Core["Crux core (Rust)<br/>Event in → fold → Effect out"] -->|"effect: persist / sync"| Git[("group git repo over SSH/HTTPS")]
```

- **Pros:** best native feel per platform — Material on Android, GPUI/iced on Linux;
  Compose is the standard Android UI (minSdk 23+, we need API 33 anyway per R3); Crux has
  an official Kotlin shell → spec OD-1 natively on Android; on Linux the UI is Rust, so
  no FFI there; iced's Elm architecture mirrors the Crux event model; no webview anywhere.
- **Cons:** **two UI codebases** — highest effort and the main 40C3 risk (R10); only
  justified because the shared Crux core dominates the code (D0/U2 condition: events,
  validation, settlement math, git sync all in core, UI thin); Kotlin + Rust = 2 languages;
  FFI codegen step; feature parity across two UIs must be managed; if GPUI is used on
  Linux, its pre-1.0 churn adds risk (iced is the calmer choice).
- **Maturity:** Compose = Google standard (huge); iced ~18k stars, 1.0+ stable; GPUI young
  but production-proven via Zed; Crux Kotlin shell official.
- **Who else uses this combo:** Firefox (UniFFI/Crux→Kotlin Android); Zed (GPUI);
  iced community apps.
- **40C3 fit:** high risk unless the UI is kept truly thin; the nine flows must be
  implementable twice.

## 5. Identified but deferred (out of scope for this doc, per agreement)

The on-disk format and merge strategy are now recorded in
[storage-design.md](storage-design.md) and [storage-protocol.md](storage-protocol.md);
D6 selects `puregit`. Their implementation and hardening remain deferred.

- QR generation/scanning implementation stack on Android/Linux — later doc; the
  invitation and credential formats are decided in D6 and the storage design
- Testing strategy beyond "core unit tests + emulator smoke in CI" — later doc
- FX rates provider for `fetch_fx_rates` fallback — later doc
- Logging / crash reporting (F-Droid-compatible only) — later doc

## 6. Open questions for the decision session

1. **D0 first**: one cross-platform UI (U1: P1 Slint / P2 webview / P3 GPUI) vs per-platform builds (U2: P4 — only if the shared Crux core dominates the UI code). Stack B (Flutter) is discarded. Recorded lean: none; the matrix decides. Note the toolchain-layer count in §3 (webview = 5+ layers, native Rust UI = cargo only).
2. If A: which of the max 2 web frameworks — Svelte 5 vs React (R13)?
3. If native: Slint (E) vs Makepad (G) vs GPUI (F, Android-ready?) vs native split (H)?
4. Event/effect (D4): Crux is the default in all four proposals (architect inspiration, R5, spec OD-1) — confirm, or fall back to hand-rolled. Only open sub-point: P3 needs a custom Dart transport since Crux has no official Dart shell.
5. Only if A: JS package manager Bun vs npm vs pnpm (D5).
6. Flatpak runtime choice given webkit2gtk-4.1 EOL (~Sep 2027) if a webview shell (A/D) wins.
7. Exact FOSS license (R11) — does not constrain candidates, but Flathub/F-Droid metadata need it. If Slint (stack E / P1) is chosen, pick its GPLv3 option to match, or use the free Royalty-free license with the attribution badge (D2.2).

## 7. Sources (accessed Dec 2026)

- Tauri 2: https://v2.tauri.app — https://github.com/tauri-apps/tauri (~111–114k stars, star-history/gitranks Dec 2026); WebKitGTK 4.1 on Linux: v2.tauri.app/blog/tauri-2-0-0-alpha-3; GNOME 51 webkit2gtk-4.1 EOL ~Sep 2027: github.com/exodious/HoploDex/issues/129
- Electron: no Android target — github.com/electron/electron#9162, SO/technet experts (2024–2026)
- Flutter: Linux desktop stable — https://docs.flutter.dev/platform-integration/desktop; ~181k stars (osscharts/gitranks Dec 2026)
- Compose Multiplatform: https://github.com/JetBrains/compose-multiplatform; desktop Linux via Skiko — kotlinlang.org/docs/multiplatform
- Dioxus: v0.7 release Oct 2025, mobile via webview, dioxus-native maturing — dioxuslabs.com/blog/release-070, github.com/DioxusLabs/dioxus (~30k stars)
- Slint: slint.dev / github.com/slint-ui/slint (~25k stars, Dec 2026); targets desktop + Android + iOS + web + embedded; tri-license GPLv3 / Royalty-free (free for desktop+mobile+web, attribution required) / Commercial (paid, embedded only) — slint/LICENSE.md, slint/FAQ.md, slint.dev/pricing
- GPUI: github.com/zed-industries/gpui — standalone Apache-2.0 v0.3.0, trending Dec 2026; native macOS/Windows/Linux/FreeBSD + WASM; iOS experimental; Android only in open PR #330 (not ready)
- Makepad: github.com/makepad/makepad — Rust native UI, 1.0 (2025); Linux/Windows/macOS native, Android/iOS/wasm via `cargo makepad` build tool; license in repo LICENSE (confirm OSI for Flathub)
- iced: github.com/iced-rs/iced (~18k stars, 1.0+, renderer-agnostic wgpu/tiny-skia). **Android sources (verified Dec 2026): upstream does NOT support Android** — issues iced-rs/iced#117 and #741; support is community-only: github.com/iced-mobile (org + book + example, "not affiliated with the Iced project"), github.com/ibaryshnikov/android-iced-example (android-activity crate), github.com/8nuoma/iced-android-demo (iced 0.14, wgpu backend ladder [Vulkan, GL]), HN item 46350641. egui: github.com/emilk/egui (~20k stars), desktop-first, weak Android. Xilem: github.com/linebender/xilem (experimental)
- GTK4/libadwaita + Relm4: gtk-rs.org, github.com/Relm4/Relm4 (0.10) — Linux-native, no Android; Gear Lever (Relm4) ships on Flathub; awesome-gtk list
- Proposal adoption evidence: slint-ui/madewithslint showcase + Slint Viewer on F-Droid; ente runs Flutter+Rust via flutter_rust_bridge; mozilla/uniffi-rs used in Firefox (~5k+ stars); Crux TS/Kotlin shells + examples (redbadger/crux); F-Droid reproducible-builds docs + Rust/NDK reproducible APK recipes; F-Droid can build Tauri apps (documented recipe); CMP production-readiness discussion 2026 (KotlinConf 2026)
- UniFFI: github.com/mozilla/uniffi-rs — used extensively in Firefox; Kotlin/KMP (Gobley), Swift bindings
- flutter_rust_bridge v2: github.com/fzyzcjy/flutter_rust_bridge (~10k stars)
- Crux: redbadger.github.io/crux — Rust core + Swift/Kotlin/TypeScript shells, managed effects, generated types; examples `counter`/`weather`; production at Proton (Rust Nation 2026)
- Adoption evidence (Dec 2026): GitHub topic `gpui` = 2,641 repos; crates.io `gpui` = 710k downloads (437k recent), standalone repo ~4.9k stars, apps incl. Arke (25.9k stars), gpui-component, gpui-kit; crates.io `iced` = 163 reverse dependencies, repo ~18k stars; **no public Crux+GPUI or Crux+iced projects found** (code searches return only crux forks / Crux+Leptos `uncle-counter`) — native Rust-shell glue with Crux is DIY
- Sailfish OS 6: released 2025-10-30 (Jolla C2, Mind2; Xperia 10 IV/V beta), AppSupport 13 = Android 13 / API 33 for new devices — docs.sailfishos.org/Support/Supported_Devices, /Support/Releases
- F-Droid: FOSS-only + reproducible builds — f-droid.org docs; Flathub requirements — docs.flathub.org/docs/for-app-authors/requirements
- cargo-ndk: github.com/bbqsrc/cargo-ndk; Android emulator on GH Actions (KVM, arm64/x86_64) — github.com/marketplace/actions/android-emulator-runner
- Web UI frameworks: State of JavaScript 2025 (2025.stateofjs.com) — React ~85 % usage, Vue ~52 %, Svelte ~90k stars; npm weekly downloads (InfoWorld Mar 2025 snapshot); star counts Dec 2026: react ~251k, svelte ~90k, vuejs/core ~55k
- Package managers: deployhq.com / dev.to comparisons 2025–2026; Bun joined Anthropic Dec 2025

*Star counts and survey figures are point-in-time (Dec 2026) approximations — re-verify at decision time.*
