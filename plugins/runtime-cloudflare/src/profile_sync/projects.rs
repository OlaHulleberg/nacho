use super::*;
use collections::write;

fn normalize(input: &Value) -> Option<String> {
    let raw = input.as_str()?.trim().split(['?', '#']).next()?;
    let (authority, path) = match raw.split_once("://") {
        Some(("ssh" | "http" | "https" | "git", rest)) => rest.split_once('/')?,
        Some(_) => return None,
        None => raw.split_once(':')?,
    };
    let host = authority.rsplit('@').next()?.to_ascii_lowercase();
    let path = path.trim_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path);
    if host.is_empty()
        || host.contains(['/', '\\'])
        || host.contains(char::is_whitespace)
        || path.is_empty()
        || path.contains(['@', '\\'])
        || path.contains(char::is_control)
    {
        return None;
    }
    Some(format!("https://{host}/{path}"))
}

fn portable(v: &Value) -> Value {
    json!({"id":v["id"],"name":v["name"],"remote_url":normalize(&v["remote_url"])})
}

async fn load(host: &impl Host) -> Result<Vec<Value>, HostError> {
    Ok(store::get(host, "projects", "list")
        .await?
        .unwrap_or_default())
}

pub(super) fn remote(state: &Baseline, id: &str) -> String {
    state
        .aliases
        .iter()
        .find(|(_, v)| *v == id)
        .map_or_else(|| id.to_owned(), |(k, _)| k.clone())
}

pub(super) fn local(state: &Baseline, v: &Value) -> Value {
    v.as_str()
        .and_then(|id| state.aliases.get(id))
        .map_or_else(|| v.clone(), |s| json!(s))
}

pub(super) async fn snapshot(
    host: &impl Host,
    state: &Baseline,
    rows: &mut Rows,
) -> Result<(), HostError> {
    for project in load(host).await? {
        let id = remote(state, field(&project, "id")?);
        let mut value = portable(&project);
        value["id"] = json!(id);
        rows.insert(format!("projects:project:{id}"), value);
    }
    for (sid, id) in collections::list(host, "project_sessions").await? {
        if let Some(id) = id.as_str() {
            rows.insert(format!("projects:session:{sid}"), json!(remote(state, id)));
        }
    }
    Ok(())
}

pub(super) async fn apply(
    host: &impl Host,
    state: &mut Baseline,
    key: &str,
    value: Value,
) -> Result<(), HostError> {
    if let Some(sid) = key.strip_prefix("session:") {
        return write(host, "project_sessions", sid, &local(state, &value)).await;
    }
    let Some(id) = key.strip_prefix("project:") else {
        return Ok(());
    };
    let mut projects = load(host).await?;
    let current = local(state, &json!(id));
    if value.is_null() {
        projects.retain(|p| p["id"] != current);
        state.aliases.remove(id);
    } else {
        if field(&value, "id")? != id || !value["name"].is_string() {
            return Err(invalid());
        }
        let mut next = portable(&value);
        let url = normalize(&next["remote_url"]);
        let pos = projects
            .iter()
            .position(|p| p["id"] == current)
            .or_else(|| {
                projects
                    .iter()
                    .position(|p| url.is_some() && normalize(&p["remote_url"]) == url)
            });
        if let Some(i) = pos {
            let existing = field(&projects[i], "id")?;
            if existing != id {
                state.aliases.insert(id.into(), existing.into());
            }
            next["id"] = json!(existing);
            next["root_path"] = projects[i]["root_path"].clone();
            projects[i] = next;
        } else {
            next["root_path"] = json!("");
            projects.push(next);
        }
    }
    store::put(host, "projects", "list", &projects).await
}
