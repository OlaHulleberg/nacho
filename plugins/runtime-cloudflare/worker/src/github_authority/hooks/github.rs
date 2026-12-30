use nacho_contracts::github::GithubAuthorityApiReq;

use super::*;

struct Client<'a, H> {
    host: &'a H,
    db: &'a Db,
    change: &'a Change,
}

fn upstream(status: u16) -> AuthorityError {
    let message = match status {
        401 | 403 | 404 => {
            "Check repository access and grant Webhooks: read and write to the connected GitHub App or token in Settings → GitHub."
        }
        422 => {
            "GitHub rejected the webhook. Check the event names, public Worker address and repository webhook limit."
        }
        _ => "Could not synchronize the GitHub webhook. Retry the listener change.",
    };
    AuthorityError::new(status, "github_webhook", message)
}

impl<H: AuthorityHost> Client<'_, H> {
    async fn request(&self, method: &str, suffix: &str, body: Option<Value>) -> Result<Value> {
        let change = self.change;
        let req = GithubAuthorityApiReq {
            accept: None,
            method: method.into(),
            relative_path: format!("/repos/{}/hooks{suffix}", change.repository),
            body,
            expected_generation: Some(change.expected_generation),
            expected_policy_revision: Some(change.expected_policy_revision),
        };
        let res = if change.active && !change.delete {
            service::api_request(self.host, self.db, req).await
        } else {
            service::authorized_request(self.host, self.db, req).await
        }
        .map_err(|error| {
            if error.status == 409 {
                conflict()
            } else {
                upstream(error.status)
            }
        })?;
        match res.status {
            204 => Ok(Value::Null),
            200 | 201 => {
                serde_json::from_str(res.body.as_deref().unwrap_or("")).map_err(|_| upstream(502))
            }
            status => Err(upstream(status)),
        }
    }

    async fn recover(&self, url: &str) -> Result<Option<u64>> {
        let list = self.request("GET", "?per_page=100", None).await?;
        let rows = list.as_array().ok_or_else(|| upstream(502))?;
        let mut matches = rows.iter().filter(|row| row["config"]["url"] == url);
        let id = matches.next().map(hook_id).transpose()?;
        if matches.next().is_some() || rows.len() == 100 {
            return Err(conflict());
        }
        Ok(id)
    }

    async fn existing(&self, hook: &Hook, url: &str) -> Result<Option<u64>> {
        if let Some(id) = hook.github_id {
            match self.request("GET", &format!("/{id}"), None).await {
                Ok(row) if row["config"]["url"] == url && row["id"] == id => return Ok(Some(id)),
                Ok(_) => return Err(conflict()),
                Err(error) if error.status != 404 => return Err(error),
                _ => {}
            }
        }
        let recovered = self.recover(url).await?;
        if hook.github_id.is_some() && recovered.is_some() && hook.github_id != recovered {
            return Err(conflict());
        }
        Ok(recovered)
    }
}

fn hook_id(value: &Value) -> Result<u64> {
    value["id"]
        .as_u64()
        .filter(|id| *id != 0)
        .ok_or_else(|| upstream(502))
}

pub(super) async fn sync(
    host: &impl AuthorityHost,
    db: &Db,
    change: &Change,
    hook: &Hook,
    retry: bool,
) -> Result<Option<u64>> {
    let client = Client { host, db, change };
    let url = format!("{}/hooks/github/{}", change.origin, hook.route);
    let id = if retry {
        client.existing(hook, &url).await?
    } else {
        None
    };
    if change.delete {
        if let Some(id) = id {
            client.request("DELETE", &format!("/{id}"), None).await?;
        }
        return Ok(None);
    }
    if !change.active {
        if let Some(id) = id {
            client
                .request("PATCH", &format!("/{id}"), Some(json!({"active":false})))
                .await?;
        }
        return Ok(id);
    }
    let mut body = json!({
        "config":{"url":url,"secret":hook.secret,"content_type":"json","insecure_ssl":"0"},
        "active":change.active, "events":change.events,
    });
    let row = if let Some(id) = id {
        client
            .request("PATCH", &format!("/{id}"), Some(body))
            .await?
    } else {
        body["name"] = json!("web");
        client.request("POST", "", Some(body)).await?
    };
    let assigned = hook_id(&row)?;
    if id.is_some_and(|id| assigned != id) || row["config"]["url"] != url {
        return Err(conflict());
    }
    Ok(Some(assigned))
}
