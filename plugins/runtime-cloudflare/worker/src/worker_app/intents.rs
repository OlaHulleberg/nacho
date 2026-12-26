use super::*;

fn ensure(sql: &SqlStorage) -> Result<(), KernelError> {
    sql.exec(crate::update_sql::INTENTS, vec![])
        .map_err(worker_failure)?;
    Ok(())
}
fn get(sql: &SqlStorage, id: &str) -> Result<Option<Value>, KernelError> {
    ensure(sql)?;
    let rows: Vec<Value> = sql
        .exec(
            "SELECT * FROM pending_turn_intents WHERE session_id=?",
            vec![id.into()],
        )
        .and_then(|c| c.to_array())
        .map_err(worker_failure)?;
    Ok(rows.into_iter().next())
}
fn clear(sql: &SqlStorage, id: &str) -> Result<(), KernelError> {
    ensure(sql)?;
    sql.exec(crate::update_sql::CLEAR, vec![id.into()])
        .map_err(worker_failure)?;
    Ok(())
}
fn checkpoint(sql: &SqlStorage, id: &str) -> Result<Value, KernelError> {
    Ok(storage_do::read_kv(sql, "checkpoints", id)?.unwrap_or_default())
}
fn turn_id(cp: &Value) -> u64 {
    cp["turn_id"].as_u64().unwrap_or_default()
}
fn set_update(sql: &SqlStorage, id: &str, update: &Value) -> Result<(), KernelError> {
    sql.exec(
        "UPDATE pending_turn_intents SET update_id=? WHERE session_id=?",
        vec![update.as_str().unwrap_or_default().into(), id.into()],
    )
    .map_err(worker_failure)?;
    Ok(())
}
fn input(row: &Value) -> Result<Value, KernelError> {
    serde_json::from_str(row["payload"].as_str().unwrap_or_default()).map_err(json_failure)
}
impl TurnHost {
    async fn arm(&self) -> Result<(), KernelError> {
        self.alarms
            .schedule_detached(crate::busy::timer("session", 90_000))
            .await
    }
    pub(super) async fn persist(
        &self,
        id: &str,
        method: &str,
        payload: &Payload,
        kind: &str,
    ) -> Result<(), KernelError> {
        let sql = self.sql();
        if get(&sql, id)?.is_some() {
            return Err(KernelError::plugin(
                "turn_busy",
                "Thread already has a pending turn",
            ));
        }
        let mut value = payload.parse_json::<Value>()?;
        if let Some(config) = value["model_config"].as_object_mut() {
            config.remove("api_key");
        }
        sql.exec(
            crate::update_sql::PERSIST,
            vec![
                id.into(),
                method.into(),
                value.to_string().into(),
                kind.into(),
                (turn_id(&checkpoint(&sql, id)?) as i64).into(),
            ],
        )
        .map_err(worker_failure)?;
        if let Err(e) = self.arm().await {
            clear(&sql, id)?;
            return Err(e);
        }
        Ok(())
    }
    pub(super) async fn admission(
        &self,
        id: &str,
        root: &str,
    ) -> Result<Option<Value>, KernelError> {
        let sql = self.sql();
        let Some(row) = get(&sql, id)? else {
            return Ok(None);
        };
        let request = if row["method"] == "run_turn" {
            input(&row)?
        } else {
            checkpoint(&sql, id)?
        };
        let provider = request["model_config"]["provider"]
            .as_str()
            .unwrap_or_default();
        let harness = provider
            .strip_prefix("acp:")
            .or_else(|| provider.strip_prefix("acp_"));
        let body = json!({"session_id":id,"root_id":root,"harness_id":harness,"kind":row["kind"]});
        let reply = crate::busy::try_gate_turn(&self.env, &body)
            .await
            .unwrap_or_default();
        if get(&sql, id)?.is_none() {
            if reply["admitted"] == true {
                crate::busy::finish_turn(&self.env, id).await;
            }
            return Ok(None);
        }
        if reply["admitted"] == true {
            return Ok(Some(body));
        }
        set_update(&sql, id, &reply["update_id"])?;
        storage_do::write_rows(
            &sql,
            &[(
                "loop_status",
                id,
                json!({"running":false,"paused_for_update":true,"detail":"Queued — waiting for runtime update…"}),
            )],
        )?;
        self.arm().await?;
        Ok(None)
    }
    pub(super) fn finish_intent(&self, id: &str) -> Result<bool, KernelError> {
        let sql = self.sql();
        let paused = storage_do::read_kv::<Value>(&sql, "loop_status", id)?
            .is_some_and(|v| v["paused_for_update"] == true);
        if paused {
            sql.exec(
                crate::update_sql::PAUSE,
                vec![json!({"session_id":id}).to_string().into(), id.into()],
            )
            .map_err(worker_failure)?;
        } else {
            clear(&sql, id)?;
        }
        Ok(paused)
    }
    pub(super) async fn stop_update(&self, kernel: &Kernel, id: &str) -> Result<(), KernelError> {
        let sql = self.sql();
        let queued = get(&sql, id)?.is_some_and(|r| r["kind"] != "paused_mid_turn");
        clear(&sql, id)?;
        if queued && !self.hub.is_root_session(id) {
            storage_do::write_rows(&sql, &[("loop_status", id, json!({"running":false}))])?;
        }
        let body = json!({"session_id":id});
        let _ = kernel
            .call_service(services::LOOP, "clear_pause", Payload::json(&body)?)
            .await;
        let env = self.env.clone();
        self.wait_until(async move {
            let _ = crate::sandbox_cf::pool_request::<_, Value>(
                &env,
                "https://nacho.internal/internal/update-unqueue",
                &body,
            )
            .await;
        });
        Ok(())
    }
    pub(crate) async fn update_endpoint(
        &self,
        kernel: &Kernel,
        body: &Value,
        pause: bool,
    ) -> Result<bool, KernelError> {
        let id = body["session_id"].as_str().unwrap_or_default();
        let sql = self.sql();
        let Some(row) = get(&sql, id)? else {
            if !pause
                && storage_do::read_kv::<Value>(&sql, "loop_pause", id)?
                    .is_some_and(|p| p["update_id"] == body["update_id"])
            {
                kernel
                    .call_service(services::LOOP, "clear_pause", Payload::json(body)?)
                    .await?;
            }
            return Ok(true);
        };
        if pause {
            if row["resumed_id"] == body["update_id"] || !self.hub.is_root_session(id) {
                return Ok(true);
            }
            set_update(&sql, id, &body["update_id"])?;
            self.arm().await?;
            if !get(&sql, id)?.is_some_and(|r| r["update_id"] == body["update_id"]) {
                return Ok(true);
            }
            kernel
                .call_service(services::LOOP, "pause_for_update", Payload::json(body)?)
                .await?;
            let _ = kernel
                .call_service(services::ACP_REMOTE, "pause_session", Payload::json(body)?)
                .await;
            return Ok(true);
        }
        if self.hub.is_root_session(id) {
            return Ok(row["resumed_id"] == body["update_id"] && row["update_id"] == "");
        }
        if row["update_id"] != "" && row["update_id"] != body["update_id"] {
            return Ok(true);
        }
        self.start_detached_resume(kernel, id, &row).await?;
        Ok(true)
    }
    async fn start_detached_resume(
        &self,
        kernel: &Kernel,
        id: &str,
        row: &Value,
    ) -> Result<(), KernelError> {
        let sql = self.sql();
        let root_id = session_root(&sql, id);
        let seq = account::root_seq(sql.clone(), id)?;
        let guard = self
            .hub
            .try_begin_logical_turn(id, &root_id, seq)
            .ok_or_else(|| KernelError::plugin("turn_busy", "Thread already running"))?;
        let method = approval_resume::restart_method(row, turn_id(&checkpoint(&sql, id)?));
        let req = json!({"session_id":id});
        let payload = if method == "resume" && row["method"] != "resume" {
            Payload::json(&req)?
        } else {
            Payload::json(&input(row)?)?
        };
        kernel
            .call_service(services::LOOP, "clear_pause", Payload::json(&req)?)
            .await?;
        self.arm().await?;
        if get(&sql, id)?.is_none() {
            return Ok(());
        }
        sql.exec(
            "UPDATE pending_turn_intents SET resumed_id=update_id,update_id='' WHERE session_id=?",
            vec![id.into()],
        )
        .map_err(worker_failure)?;
        if let Some(mut status) = storage_do::read_kv::<Value>(&sql, "loop_status", id)?
            && (status["running"] == true || status["paused_for_update"] == true)
        {
            status["running"] = json!(false);
            status["paused_for_update"] = json!(false);
            storage_do::write_rows(&sql, &[("loop_status", id, status)])?;
        }
        let turn = Turn {
            session_id: id.into(),
            root_id,
            method,
            payload,
            fallback_title: None,
        };
        let host = self.clone();
        let kernel = kernel.clone();
        self.wait_until(async move {
            host.execute_turn(kernel, turn, guard, oneshot::channel().0)
                .await;
        });
        Ok(())
    }
    pub(crate) async fn watchdog(&self, kernel: &Kernel) -> Result<(), KernelError> {
        let sql = self.sql();
        ensure(&sql)?;
        let rows: Vec<Value> = sql
            .exec(
                "SELECT session_id,update_id,kind FROM pending_turn_intents",
                vec![],
            )
            .and_then(|c| c.to_array())
            .map_err(worker_failure)?;
        if !rows.is_empty() {
            self.arm().await?;
        }
        for row in rows {
            let id = row["session_id"].as_str().unwrap_or_default();
            if self.hub.is_root_session(id) {
                continue;
            }
            let status = crate::sandbox_cf::pool_request::<_, Value>(
                &self.env,
                "https://nacho.internal/internal/update-status",
                &row,
            )
            .await;
            if matches!(status,Ok(v) if v["active"]==false) {
                self.update_endpoint(kernel, &row, false).await?;
            }
        }
        Ok(())
    }
}
