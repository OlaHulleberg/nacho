use nacho_contracts::session::TitleSource;

use super::*;

impl FakeHost {
    pub(super) fn set_title(&self, input: Value) -> Result<Value, HostError> {
        let request: SetTitleReq = decode(input)?;
        let mut sessions = self
            .sessions
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let session = sessions.iter_mut().find(|meta| meta.id == request.id);
        self.title_requests
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .push(request.clone());
        let Some(meta) = session else {
            return Ok(json!({"updated":false,"session":null}));
        };
        meta.title = request.title;
        meta.title_source = request.source;
        Ok(json!({"updated":true,"session":meta}))
    }

    pub(super) fn status(&self) -> Result<Value, HostError> {
        self.kernel_status
            .clone()
            .ok_or_else(|| HostError::new("missing", "No status"))
    }

    pub(super) fn regenerate(&self, input: Value) -> Result<Value, HostError> {
        if !self.status()?["active_services"]
            .as_array()
            .is_some_and(|keys| keys.contains(&json!(services::THREAD_TITLES)))
        {
            return Err(HostError::new("missing", "Unavailable"));
        }
        self.regenerated
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .push(input);
        Ok(json!({"queued":true}))
    }
}

#[test]
fn rename_uses_manual_source_and_retires_only_the_selected_legacy_override() {
    let host = FakeHost::default();
    host.seed_session("s", "Seed", None);
    host.store.lock().expect("store").insert(
        ("ui_state".into(), "studio".into()),
        json!({"thread_titles":{"s":"Legacy", "other":"Keep"}}),
    );
    assert!(render(&host).contains("Legacy"));
    action(&host, "rename_thread", json!({"session_id":"s"}));
    assert!(action(&host, "save_title", json!({"value":"  New name  "})).ok);
    assert_eq!(
        *host.title_requests.lock().expect("requests"),
        [SetTitleReq {
            id: "s".into(),
            title: "New name".into(),
            source: TitleSource::Manual,
            only_if_not_manual: false,
            expected_title: None,
        }]
    );
    assert_eq!(host.studio()["thread_titles"], json!({"other":"Keep"}));
    assert!(render(&host).contains("New name"));
}

#[test]
fn failed_save_keeps_the_rename_editor_open() {
    let host = FakeHost::default();
    host.seed_session("s", "Original", None);
    action(&host, "rename_thread", json!({"session_id":"s"}));
    assert!(!action(&host, "save_title", json!({"value":"   "})).ok);
    assert!(host.title_requests.lock().expect("requests").is_empty());
    host.sessions.lock().expect("sessions").clear();
    assert!(!action(&host, "save_title", json!({"value":"New name"})).ok);
    assert_eq!(
        block_on(crate::state::load_sidebar_ui(&host))
            .rename
            .as_deref(),
        Some("s")
    );
    assert!(host.studio().get("thread_titles").is_none());
}
