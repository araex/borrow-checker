//! Redacting formatters for logging [`Event`]s and [`Effect`]s.
//!
//! Secret-typed fields (`SecretString`) redact themselves via their `Debug`
//! impl, so `format!("{event:?}")` is already safe for them. The remaining
//! leak vector is free text that may embed a URL with `user:token@` userinfo
//! (remote URLs, error strings), which [`scrub_url_userinfo`] removes. Effects
//! are formatted variant-by-variant: `OpenBackend`'s config blob carries the
//! credentials, so it is re-serialized with `credentials` replaced, and the
//! `Persist`/`LookupChange` operations are summarized by IDs instead of
//! dumping the whole embedded `Model`.

use crate::{
    Effect, Event, LookupChangeOperation, OpenBackendOperation, PersistOperation,
    ReloadModelOperation,
};

/// Remove `user:pass@` userinfo from any `scheme://…@host` URLs in `text`.
pub fn scrub_url_userinfo(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(pos) = rest.find("://") {
        let after = &rest[pos + 3..];
        let at = after.find('@');
        let path_start = after.find(['/', '?', '#']);
        let has_userinfo = match (at, path_start) {
            (Some(at), Some(end)) => at > 0 && at < end,
            (Some(at), None) => at > 0,
            _ => false,
        };
        if has_userinfo {
            let at = at.unwrap_or(0);
            out.push_str(&rest[..pos + 3]);
            out.push_str("<redacted>@");
            rest = &after[at + 1..];
        } else {
            out.push_str(&rest[..pos + 3]);
            rest = after;
        }
    }
    out.push_str(rest);
    out
}

/// A loggable rendering of an event: full `Debug`, with URL userinfo scrubbed.
/// Secret-typed fields are already redacted by their own `Debug` impl. The
/// Splitwise prepare event carries the whole CSV export as free text (names,
/// descriptions, amounts), so only its size is logged, not the content.
pub fn redacted_event(event: &Event) -> String {
    if let Event::PrepareSplitwiseImport { group_id, csv } = event {
        return format!(
            "PrepareSplitwiseImport {{ group_id: {group_id}, csv: <{} bytes> }}",
            csv.len()
        );
    }
    scrub_url_userinfo(&format!("{event:?}"))
}

/// A loggable, compact rendering of an effect. Never dumps credentials or the
/// full model embedded in persist operations.
pub fn redacted_effect(effect: &Effect) -> String {
    match effect {
        Effect::Render(_) => "Render".to_string(),
        Effect::Persist(request) => fmt_persist(&request.operation),
        Effect::LookupChange(request) => fmt_lookup_change(&request.operation),
        Effect::ReloadModel(request) => fmt_reload_model(&request.operation),
        Effect::ReadHistory(request) => {
            format!("ReadHistory(generation={})", request.operation.generation)
        }
        Effect::ReadGroup(request) => {
            let op = &request.operation;
            format!(
                "ReadGroup(group_id={}, generation={})",
                op.group_id, op.generation
            )
        }
        Effect::Notify(request) => {
            format!(
                "Notify({:?})",
                scrub_url_userinfo(&request.operation.message)
            )
        }
        Effect::Sync(request) => format!("Sync(attempt_id={})", request.operation.attempt_id),
        Effect::OpenBackend(request) => fmt_open_backend(&request.operation),
        Effect::FetchFxRates(request) => {
            format!("FetchFxRates(base={})", request.operation.base)
        }
    }
}

fn fmt_persist(op: &PersistOperation) -> String {
    format!(
        "Persist(change_id={}, attempt_id={}, expected_version={}, events={})",
        op.change_id,
        op.attempt_id,
        op.expected_version,
        op.events.len()
    )
}

fn fmt_lookup_change(op: &LookupChangeOperation) -> String {
    format!(
        "LookupChange(change_id={}, attempt_id={})",
        op.change_id, op.attempt_id
    )
}

fn fmt_reload_model(op: &ReloadModelOperation) -> String {
    format!(
        "ReloadModel(change_id={}, attempt_id={}, allow_empty={})",
        op.change_id, op.attempt_id, op.allow_empty
    )
}

fn fmt_open_backend(op: &OpenBackendOperation) -> String {
    format!("OpenBackend({})", redacted_open_backend_config(&op.config))
}

/// Serialize an `OpenBackend` config for logging: `credentials` is replaced
/// with a placeholder and URL userinfo is scrubbed.
pub(crate) fn redacted_open_backend_config(config: &serde_json::Value) -> String {
    let mut config = config.clone();
    if let Some(backend_config) = config.get_mut("backend_config")
        && let Some(credentials) = backend_config.get_mut("credentials")
    {
        *credentials = serde_json::json!("<redacted>");
    }
    scrub_url_userinfo(&config.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{SaveStaging, SecretString};
    use uuid::Uuid;

    #[test]
    fn scrub_removes_url_userinfo_but_keeps_plain_urls() {
        assert_eq!(
            scrub_url_userinfo("https://user:token@example.com/r.git"),
            "https://<redacted>@example.com/r.git"
        );
        assert_eq!(
            scrub_url_userinfo("git@example.com:group/repo.git"),
            "git@example.com:group/repo.git"
        );
        assert_eq!(
            scrub_url_userinfo("https://example.com/r.git"),
            "https://example.com/r.git"
        );
        assert_eq!(
            scrub_url_userinfo("failed to reach https://u:p@h/x and http://a:b@c/y?q=1"),
            "failed to reach https://<redacted>@h/x and http://<redacted>@c/y?q=1"
        );
    }

    #[test]
    fn redacted_event_hides_secret_payloads_but_keeps_the_variant() {
        let event = Event::SetSetupSecret(SecretString::new("canary-secret-payload"));
        let rendered = redacted_event(&event);
        assert!(
            rendered.contains("SetSetupSecret"),
            "variant visible: {rendered}"
        );
        assert!(
            !rendered.contains("canary-secret-payload"),
            "secret leaked into log rendering: {rendered}"
        );
        assert!(rendered.contains("<redacted>"));

        // A URL with userinfo inside an event payload is scrubbed too.
        let event = Event::SetSetupRemoteUrl("https://user:canary-token@example.com/r.git".into());
        let rendered = redacted_event(&event);
        assert!(
            !rendered.contains("canary-token"),
            "userinfo leaked: {rendered}"
        );
    }

    #[test]
    fn redacted_event_summarizes_the_splitwise_csv_payload() {
        let event = Event::PrepareSplitwiseImport {
            group_id: Uuid::new_v4(),
            csv: "Datum,Beschreibung,Kosten,Währung,canary-name,10.00,EUR,5.00,-5.00\n".to_string(),
        };
        let rendered = redacted_event(&event);
        assert!(rendered.contains("PrepareSplitwiseImport"), "{rendered}");
        assert!(
            !rendered.contains("canary-name"),
            "csv content leaked into log rendering: {rendered}"
        );
        assert!(rendered.contains("bytes"), "{rendered}");
    }

    #[test]
    fn open_backend_config_hides_credentials_and_url_userinfo() {
        let config = serde_json::json!({
            "backend": "git",
            "backend_config": {
                "remote_url": "https://user:canary-token@example.com/r.git",
                "credentials": { "https_token": "canary-token" }
            }
        });
        let rendered = redacted_open_backend_config(&config);
        assert!(!rendered.contains("OpenBackend")); // config only, no wrapper
        assert!(rendered.contains("\"backend\":\"git\""), "{rendered}");
        assert!(
            !rendered.contains("canary-token"),
            "credentials leaked into log rendering: {rendered}"
        );
        assert!(rendered.contains("<redacted>"));
    }

    #[test]
    fn persist_summary_uses_ids_and_never_dumps_the_model() {
        let op = PersistOperation {
            change_id: Uuid::new_v4(),
            attempt_id: 7,
            staging: SaveStaging::Staged,
            expected_version: 3,
            model: {
                let mut model = crate::Model::default();
                model.session.setup_secret = SecretString::new("canary-in-model");
                model
            },
            events: vec![],
        };
        let rendered = fmt_persist(&op);
        assert!(rendered.starts_with("Persist(change_id="), "{rendered}");
        assert!(rendered.contains("attempt_id=7"), "{rendered}");
        assert!(!rendered.contains("canary-in-model"));
    }
}
