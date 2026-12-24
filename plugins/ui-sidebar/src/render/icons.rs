use super::*;

#[derive(Default)]
pub(super) struct ThreadIcons {
    active: String,
    icons: BTreeMap<String, String>,
    providers: BTreeMap<String, Option<String>>,
}

impl ThreadIcons {
    pub(super) async fn load<H: Host>(host: &H, drawer: bool) -> Self {
        if drawer {
            return Self::default();
        }
        let request = KvListReq {
            namespace: "thread_model".into(),
            prefix: String::new(),
        };
        let (Ok(state), Ok(models)) = join2(
            call_json::<_, _, ProviderStateRes>(
                host,
                services::PROVIDERS,
                "get_state",
                &Value::Null,
            ),
            call_json::<_, _, KvListRes>(host, services::STORAGE, "kv_list", &request),
        )
        .await
        else {
            return Self::default();
        };
        Self {
            active: state.active_provider_id,
            icons: state
                .providers
                .into_iter()
                .filter_map(|p| {
                    let icon = p.icon.filter(|icon| !icon.trim().is_empty())?;
                    Some((p.id, icon))
                })
                .collect(),
            providers: models
                .entries
                .into_iter()
                .map(|entry| {
                    let id = state::payload_string(&entry.value, "provider_id");
                    (entry.key, id)
                })
                .collect(),
        }
    }

    pub(super) fn for_thread(&self, session_id: &str) -> Option<&str> {
        let provider = match self.providers.get(session_id) {
            Some(saved) => saved.as_deref()?,
            None => &self.active,
        };
        self.icons.get(provider).map(String::as_str)
    }
}
