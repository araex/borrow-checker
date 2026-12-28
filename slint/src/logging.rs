//! Process-wide logging setup for the Slint shell.
//!
//! Stack: `tracing` + `tracing-subscriber` (fmt + EnvFilter). Level selection,
//! highest precedence first:
//!
//! 1. CLI: `--log-level <off|error|warn|info|debug|trace>` (or `--log-level=…`),
//!    `-v`/`--verbose` = debug, `-vv` = trace. Args are only read here; Slint's
//!    own argv parsing is untouched.
//! 2. `BORROWCHECKER_LOG` env var with the same values (the only override on
//!    Android, which has no argv).
//! 3. Default: `info`.
//!
//! Output: stderr on every platform (journal / `flatpak run` on desktop).
//! When `BORROWCHECKER_LOG_FILE=<path>` is set, lines are additionally appended
//! to that file (used e.g. on the Android emulator, where process stderr is
//! invisible). No log file is written unless explicitly requested.
//!
//! Content rules: `info!` is reserved for important lifecycle events (see
//! `log_event` and `run()`); `debug!` logs every event/effect at the Crux
//! boundary, always through the redacting formatters in `borrowchecker_core::logfmt`
//! — secrets never appear in logs.

use std::io::{IsTerminal, Write};
use std::sync::Mutex;

use borrowchecker_core::logfmt::{redacted_effect, redacted_event, scrub_url_userinfo};
use borrowchecker_core::{Event, ManagementOperationKind, ManagementOutcome};
use tracing_subscriber::EnvFilter;
use tracing_subscriber::fmt::MakeWriter;

/// Install the global subscriber. Idempotent: tests and repeated calls (e.g.
/// `android_main` → `run()`) must not panic, so this uses `try_init` and
/// ignores an already-set global default.
pub fn init() {
    let _ = try_init();
}

fn try_init() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let directive = cli_log_level()
        .or_else(|| std::env::var("BORROWCHECKER_LOG").ok())
        .unwrap_or_else(|| "info".to_string());
    let filter = EnvFilter::try_new(&directive).unwrap_or_else(|_| EnvFilter::new("info"));
    let file = std::env::var("BORROWCHECKER_LOG_FILE")
        .ok()
        .and_then(|path| {
            std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)
                .ok()
        })
        .map(Mutex::new);
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(TeeWriter { file })
        .with_ansi(std::io::stderr().is_terminal())
        .try_init()
}

/// Read the log level from argv without consuming it: `--log-level X`,
/// `--log-level=X`, `-v`/`--verbose` (debug), `-vv` (trace).
fn cli_log_level() -> Option<String> {
    let args: Vec<String> = std::env::args_os()
        .skip(1)
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    level_from_args(&args)
}

fn level_from_args(args: &[String]) -> Option<String> {
    let mut explicit: Option<String> = None;
    let mut verbose = 0u8;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if arg == "-v" || arg == "--verbose" {
            verbose = verbose.saturating_add(1);
        } else if arg == "-vv" {
            verbose = 2;
        } else if arg == "--log-level" {
            if let Some(value) = iter.next() {
                explicit = Some(value.clone());
            }
        } else if let Some(value) = arg.strip_prefix("--log-level=") {
            explicit = Some(value.to_string());
        }
    }
    explicit.or(match verbose {
        0 => None,
        1 => Some("debug".to_string()),
        _ => Some("trace".to_string()),
    })
}

/// Log one event at the shell→core boundary: `info!`/`error!` for the
/// important lifecycle events, `debug!` (redacted) for every event.
pub fn log_event(event: &Event) {
    match event {
        Event::SelectIdentity {
            group_id,
            member_id,
        } => tracing::info!(%group_id, %member_id, "identity selected"),
        Event::ResetIdentity { group_id } => tracing::info!(%group_id, "identity cleared"),
        Event::SwitchGroup(group_id) => tracing::info!(%group_id, "group selected"),
        Event::BackendOpened { ok, error } => {
            if *ok {
                tracing::info!("backend opened");
            } else {
                tracing::error!(error = ?error.as_deref().map(scrub_url_userinfo), "backend open failed");
            }
        }
        Event::Synced {
            integrated, error, ..
        } => {
            if let Some(error) = error {
                tracing::error!(%integrated, error = %scrub_url_userinfo(error), "sync failed");
            } else if *integrated > 0 {
                tracing::info!(integrated, "sync integrated remote changes");
            }
        }
        Event::SaveFailed { failure, .. } => {
            tracing::error!(?failure, "save failed");
        }
        Event::SaveUnknown { .. } => tracing::warn!("save outcome unknown"),
        Event::LoadFailed(_) => tracing::error!(event = %redacted_event(event), "load failed"),
        Event::ReconcileFailed { .. } | Event::GroupLoadFailed { .. } => {
            tracing::error!(event = %redacted_event(event), "reconcile/group load failed");
        }
        _ => {}
    }
    tracing::debug!(event = %redacted_event(event), "dispatch event");
}

/// Log one effect coming out of the core (post-processing), redacted.
pub fn log_effect(effect: &borrowchecker_core::Effect) {
    tracing::debug!(effect = %redacted_effect(effect), "core effect");
}

/// Log a published management outcome at info only when it is lifecycle-
/// level (group creation); rename/member changes live in the history.
pub fn log_management_outcome(
    kind: &ManagementOperationKind,
    outcome: &ManagementOutcome,
    target_id: &uuid::Uuid,
) {
    if *outcome == ManagementOutcome::Published
        && matches!(kind, ManagementOperationKind::CreateGroup)
    {
        tracing::info!(%target_id, "group created");
    } else {
        tracing::debug!(?kind, ?outcome, %target_id, "management outcome");
    }
}

struct TeeWriter {
    file: Option<Mutex<std::fs::File>>,
}

impl<'a> MakeWriter<'a> for TeeWriter {
    type Writer = Tee<'a>;

    fn make_writer(&'a self) -> Self::Writer {
        Tee {
            file: self.file.as_ref(),
        }
    }
}

struct Tee<'a> {
    file: Option<&'a Mutex<std::fs::File>>,
}

impl Write for Tee<'_> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        std::io::stderr().write_all(buf)?;
        if let Some(file) = self.file {
            // A failing log file must never take the app down.
            let _ = file.lock().map(|mut guard| guard.write_all(buf));
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        std::io::stderr().flush()?;
        if let Some(file) = self.file {
            let _ = file.lock().map(|mut guard| guard.flush());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn init_is_idempotent() {
        // android_main and run() both call init(); try_init must not panic
        // on the second install.
        init();
        init();
    }
}
