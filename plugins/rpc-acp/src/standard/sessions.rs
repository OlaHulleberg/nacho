use std::collections::HashMap;

use nacho_contracts::services;
use serde_json::{Value, json};

use super::{AcpConnection, Result, invalid, string};

impl AcpConnection {
    pub(super) async fn new_session(&self, params: &Value) -> Result<Value> {
        let cwd = string(params, "cwd")?;
        let session = self.rpc.session_new(json!({})).await?;
        let id = string(&session, "id")?;
        self.bind(id, cwd).await;
        Ok(json!({"sessionId":id}))
    }

    pub(super) async fn require_session(&self, session: &str) -> Result<()> {
        let info = self
            .rpc
            .call(services::SESSION, "get_session", json!({"id":session}))
            .await?;
        if info["session"].is_null() {
            return Err(invalid("Unknown sessionId"));
        }
        Ok(())
    }

    async fn bind(&self, session: &str, cwd: &str) {
        let Ok(project) = self
            .rpc
            .call(services::PROJECTS, "register", json!({"path":cwd}))
            .await
        else {
            return;
        };
        let _ = self
            .rpc
            .call(
                services::PROJECTS,
                "bind_session",
                json!({"session_id":session,"project_id":project["id"]}),
            )
            .await;
    }

    pub(super) async fn open_session(&self, params: &Value, load: bool) -> Result<Value> {
        let session = string(params, "sessionId")?;
        let cwd = string(params, "cwd")?;
        self.require_session(session).await?;
        self.bind(session, cwd).await;
        if load {
            let last = self.history(session, 0, true).await?;
            self.state().cursor.insert(session.to_owned(), last);
        }
        Ok(json!({}))
    }

    pub(super) async fn list_sessions(&self, params: &Value) -> Result<Value> {
        let listed = self
            .rpc
            .call(services::SESSION, "list_sessions", Value::Null)
            .await?;
        let paths = self
            .rpc
            .call(services::PROJECTS, "list", Value::Null)
            .await
            .unwrap_or_default();
        let assignments = self
            .rpc
            .call(services::PROJECTS, "list_session_projects", Value::Null)
            .await
            .unwrap_or_default();
        let paths: HashMap<_, _> = paths["projects"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|project| Some((project["id"].as_str()?, project["root_path"].as_str()?)))
            .collect();
        let filter = params["cwd"].as_str();
        let sessions = listed["sessions"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|meta| {
                let id = meta["id"].as_str()?;
                let cwd = assignments["assignments"][id]
                    .as_str()
                    .and_then(|project| paths.get(project))
                    .copied()
                    .filter(|path| !path.is_empty())
                    .unwrap_or("/");
                if filter.is_some_and(|path| path != cwd) {
                    return None;
                }
                Some(json!({"sessionId":id,"cwd":cwd,"title":meta["title"]}))
            })
            .collect::<Vec<_>>();
        Ok(json!({"sessions":sessions}))
    }
}
