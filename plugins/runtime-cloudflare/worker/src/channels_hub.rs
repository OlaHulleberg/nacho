use super::*;
use crate::peer_threads::CfPeerThreads;
use nacho_channels::{ChannelRouter, ChannelsNativePlugin};
use nacho_kernel::{BoxFuture, PluginInstance};
use worker::{Method, RequestInit, send::SendWrapper};
const INTERNAL: &str = "x-nacho-internal";
const UPDATED: &str = "/internal/notify/channels-updated";
pub(super) fn zone(state: &State) -> Option<String> {
    storage_do::read_kv(&state.storage().sql(), "zone_hub", "zone_id")
        .ok()
        .flatten()
}
fn missing() -> KernelError {
    KernelError::plugin("channel_not_found", "Channel not found")
}
fn field<'a>(v: &'a Value, key: &str) -> Result<&'a str, KernelError> {
    v[key]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(missing)
}
struct CfChannelWake {
    env: Env,
    state: SendWrapper<Arc<State>>,
    peers: CfPeerThreads,
}
impl ChannelRouter for CfChannelWake {
    fn now_ms(&self) -> u64 {
        js_sys::Date::now() as u64
    }
    fn route<'a>(
        &'a self,
        method: &'a str,
        input: Value,
    ) -> BoxFuture<'a, Result<Value, KernelError>> {
        Box::pin(async move {
            match method {
                "lookup" => {
                    let id = field(&input, "id")?;
                    let row = account::get_thread(&self.env, id)
                        .await
                        .filter(|v| v["deleted"] != true && v["session_id"] == id)
                        .ok_or_else(missing)?;
                    Ok(json!({"id":id,"zone_id":row["zone_id"],"title":row["title"]}))
                }
                "forward" => self.forward(input).await,
                "wake" => self.wake(input).await,
                _ => Err(missing()),
            }
        })
    }
}
impl CfChannelWake {
    async fn forward(&self, mut input: Value) -> Result<Value, KernelError> {
        let a = &input["actor"];
        let z = field(a, "target")?.to_owned();
        let id = field(a, "id")?.to_owned();
        let caller = field(a, "zone")?.to_owned();
        if id != "user" && !id.starts_with("ext:") {
            let sql = self.state.storage().sql();
            let meta = turns::session_meta(&sql, &id)
                .filter(|m| m.zone_id == caller)
                .ok_or_else(missing)?;
            let owner = turns::session_root(&sql, &meta.id);
            if !self.peers.is_self_object(&owner)? {
                return Err(missing());
            }
            input["owner"] = json!(owner);
        }
        let target = format!("zone:{z}");
        post(
            &self.env,
            &target,
            "/internal/channels/apply",
            (&caller, &id),
            &input,
        )
        .await
    }
    async fn wake(&self, input: Value) -> Result<Value, KernelError> {
        let z = field(&input, "zone_id")?;
        if zone(&self.state).as_deref() != Some(z) {
            return Err(missing());
        }
        let id = field(&input, "session_id")?;
        let owner = self.peers.read_owner(id).await.or_else(|_| {
            storage_do::read_kv::<String>(
                &self.state.storage().sql(),
                "zone_hub",
                &format!("owner:{id}"),
            )?
            .ok_or_else(missing)
        })?;
        post(
            &self.env,
            &owner,
            "/internal/orchestration/channel-wake",
            (z, &format!("zone:{z}")),
            &input,
        )
        .await
    }
}
pub(super) async fn post(
    env: &Env,
    target: &str,
    path: &str,
    caller: (&str, &str),
    body: &Value,
) -> Result<Value, KernelError> {
    let ns = env
        .durable_object(SESSION_BINDING)
        .map_err(worker_failure)?;
    let stub = ns
        .id_from_name(target)
        .and_then(|v| v.get_stub())
        .map_err(worker_failure)?;
    let mut init = RequestInit::new();
    init.with_method(Method::Post);
    for (k, v) in [
        (INTERNAL, "1"),
        (CALLER_ZONE_HEADER, caller.0),
        (CALLER_SESSION_HEADER, caller.1),
        ("content-type", "application/json"),
    ] {
        init.headers.set(k, v).map_err(worker_failure)?;
    }
    init.with_body(Some(body.to_string().into()));
    let url = format!("https://nacho.internal{path}");
    let req = Request::new_with_init(&url, &init).map_err(worker_failure)?;
    let mut res = stub.fetch_with_request(req).await.map_err(worker_failure)?;
    let status = res.status_code();
    let raw = res.text().await.map_err(worker_failure)?;
    if status >= 400 {
        return Err(crate::peer_threads::parse_peer_error(status, &raw));
    }
    serde_json::from_str(&raw).map_err(|e| KernelError::Serialization(e.to_string()))
}
impl NachoSessionDo {
    pub(super) fn channels_plugin(&self, hub: bool) -> Arc<dyn PluginInstance> {
        let router = CfChannelWake {
            env: self.env.clone(),
            state: SendWrapper::new(self.state.clone()),
            peers: CfPeerThreads::new(self.state.clone(), self.env.clone(), self.origin.clone()),
        };
        Arc::new(ChannelsNativePlugin::routed(Arc::new(router), hub))
    }
    fn initialize_hub(&self, z: &str) -> Result<(), KernelError> {
        if !self.owns_name(&format!("zone:{z}")) {
            return Err(missing());
        }
        let sql = self.state.storage().sql();
        storage_do::ensure_tables(&sql)?;
        sql.exec(
            "INSERT OR IGNORE INTO kv(namespace,key,value) VALUES ('zone_hub','zone_id',?)",
            vec![json!(z).to_string().into()],
        )
        .map_err(worker_failure)?;
        if zone(&self.state).as_deref() != Some(z) {
            return Err(missing());
        }
        Ok(())
    }
    fn broadcast_channels(&self, z: String) {
        let env = self.env.clone();
        self.state.wait_until(async move {
            let caller = format!("zone:{z}");
            for target in [UI_OBJECT, account::edge::OBJECT] {
                let _ = post(&env, target, UPDATED, (&z, &caller), &json!({})).await;
            }
        });
    }
    pub(super) async fn channel_request(&self, req: &mut Request) -> Result<Response, KernelError> {
        let header = |name: &str| {
            req.headers()
                .get(name)
                .map_err(worker_failure)?
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(missing)
        };
        if req.method() != Method::Post || header(INTERNAL)? != "1" {
            return Err(missing());
        }
        let caller = header(CALLER_ZONE_HEADER)?;
        let sid = header(CALLER_SESSION_HEADER)?;
        if req.path() == UPDATED && self.role() == Role::Ui {
            self.kernel()
                .await?
                .emit(
                    nacho_contracts::topics::CHANNELS_UPDATED,
                    Payload::json(&json!({"zone_id":caller}))?,
                )
                .await?;
            return json_response(&json!({"ok":true}), 200);
        }
        if req.path() != "/internal/channels/apply" {
            return Err(missing());
        }
        let input: Value = read_json(req).await?;
        let z = verified_target(&input, &sid, &caller)?;
        self.initialize_hub(z)?;
        if sid != "user" && !self.authorized_channel(req, &input, z).await {
            return json_response(&json!({"code":"channel_not_found"}), 404);
        }
        if let Some(owner) = input["owner"].as_str() {
            self.record_owner(&sid, owner, &input)?;
        }
        let mut hub = self.clone();
        hub.role = Rc::new(std::cell::Cell::new(Role::Zone));
        let kernel = hub.kernel().await?;
        let output = kernel
            .call_service(services::CHANNELS, "_apply", Payload::json(&input)?)
            .await?;
        if matches!(
            field(&input, "method")?,
            "post" | "create" | "dm" | "join" | "leave" | "invite" | "manage"
        ) {
            self.broadcast_channels(z.into());
        }
        payload_response(output)
    }
    async fn authorized_channel(&self, req: &Request, input: &Value, z: &str) -> bool {
        let spec = nacho_contracts::channels::channel_permission(
            input["method"].as_str().unwrap_or_default(),
        );
        inbound::allowed(&self.state, &self.env, req, z, spec).await
            && (spec != "channels.dm"
                || input["actor"]["caller"] != "orchestration"
                || inbound::allowed(&self.state, &self.env, req, z, "orchestration.send").await)
            && (input["actor"]["all"] != true
                || inbound::allowed(&self.state, &self.env, req, z, "channels.mention_all").await)
    }
    fn record_owner(&self, sid: &str, owner: &str, input: &Value) -> Result<(), KernelError> {
        let sql = self.state.storage().sql();
        storage_do::write_rows(&sql, &[("zone_hub", &format!("owner:{sid}"), json!(owner))])?;
        if input["method"] == "invite" && input["actor"]["swarm"] == true {
            let member = field(&input["input"], "principal_id")?;
            if member.starts_with("swarm-") {
                storage_do::write_rows(
                    &sql,
                    &[("zone_hub", &format!("owner:{member}"), json!(owner))],
                )?;
            }
        }
        Ok(())
    }
}

fn verified_target<'a>(input: &'a Value, sid: &str, caller: &str) -> Result<&'a str, KernelError> {
    let a = &input["actor"];
    let z = field(a, "target")?;
    let bound = if sid == "user" {
        input["owner"].is_null()
    } else if let Some(ext) = sid.strip_prefix("ext:") {
        ext.split_once(':')
            .is_some_and(|(bridge, user)| bridge == caller && caller != "root" && !user.is_empty())
    } else {
        let owner = field(input, "owner")?;
        sid == owner || sid.starts_with("sub-") || sid.starts_with("swarm-")
    };
    if !bound || a["id"] != sid || a["zone"] != caller {
        return Err(missing());
    }
    Ok(z)
}
