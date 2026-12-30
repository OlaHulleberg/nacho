use super::*;
use crate::git_cf::{binding::parse_origin, db::Db};
use futures_util::StreamExt;
use nacho_contracts::exec::RepoHydration;
use serde_json::json;
use worker::{Env, Fetch, Request, RequestInit, RequestRedirect};

const LIMIT: usize = 5 * 1024 * 1024;

#[derive(Deserialize)]
struct Tree {
    tree: Vec<Node>,
    truncated: bool,
}
#[derive(Deserialize)]
pub(super) struct Node {
    path: String,
    sha: String,
    size: Option<usize>,
    #[serde(rename = "type", default)]
    kind: String,
    #[serde(default)]
    mode: String,
}
#[derive(Deserialize)]
struct Blob {
    content: String,
}

pub(super) struct Base<'a> {
    db: &'a Store,
    env: &'a Env,
    repo: String,
    pub(super) revision: String,
    tree: std::cell::OnceCell<Vec<Node>>,
    session: String,
    binding: Option<u64>,
    cache_authorized: std::cell::OnceCell<()>,
    desktop: bool,
    authorization: std::cell::OnceCell<String>,
}

async fn fetch(repo: &str, path: &str, auth: Option<&str>) -> Result<Vec<u8>> {
    let mut init = RequestInit::new();
    init.redirect = RequestRedirect::Manual;
    init.headers.set("user-agent", "Nacho").map_err(err)?;
    init.headers
        .set("accept", "application/vnd.github+json")
        .map_err(err)?;
    if let Some(auth) = auth {
        init.headers.set("authorization", auth).map_err(err)?;
    }
    let request = Request::new_with_init(
        &format!("https://api.github.com/repos/{repo}/{path}"),
        &init,
    )
    .map_err(err)?;
    let mut response = crate::deadline::within(20000, Fetch::Request(request).send())
        .await
        .ok_or("GitHub timeout")?
        .map_err(err)?;
    if response.status_code() != 200 {
        return Err(format!(
            "GitHub base unavailable: HTTP {}",
            response.status_code()
        ));
    }
    let mut data = Vec::new();
    let mut stream = response.stream().map_err(err)?;
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(err)?;
        if data.len() + chunk.len() > LIMIT {
            return Err("GitHub object exceeds isolate budget".into());
        }
        data.extend(chunk);
    }
    Ok(data)
}

fn valid_sha(s: &str) -> bool {
    s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

impl<'a> Base<'a> {
    pub(super) async fn open(db: &'a Store, env: &'a Env, id: &str) -> Result<Option<Self>> {
        let hydration = super::durable::load_repo_hydration(db, id).unwrap_or_default();
        Self::for_source(db, env, id, &hydration, None).await
    }

    pub(super) async fn for_source(
        db: &'a Store,
        env: &'a Env,
        id: &str,
        hydration: &RepoHydration,
        origin: Option<&str>,
    ) -> Result<Option<Self>> {
        let binding = Db::from_sql(db.sql())
            .load_binding_for_workspace(id)
            .map_err(|e| e.message)?;
        let origin = origin
            .or_else(|| binding.as_ref().map(|b| b.origin.as_str()))
            .or(hydration.remote_url.as_deref());
        let Some(origin) = origin else {
            return Ok(None);
        };
        let Ok(parsed) = parse_origin(origin) else {
            return Ok(None);
        };
        let repo = format!("{}/{}", parsed.owner, parsed.repo);
        let mut base = Self {
            db,
            env,
            repo,
            revision: String::new(),
            tree: Default::default(),
            session: id.to_owned(),
            binding: binding
                .filter(|b| b.origin == parsed.canonical)
                .map(|b| b.binding_generation),
            cache_authorized: Default::default(),
            desktop: hydration.commit.is_some()
                || crate::workspace_commit::receipt(&db.sql(), id)
                    .map_err(err)?
                    .is_some_and(|r| !r.files.is_empty()),
            authorization: Default::default(),
        };
        base.revision = match base.pin(id, hydration).await {
            Err(e) if base.unavailable(&e) => return Ok(None),
            other => other?,
        };
        Ok(Some(base))
    }

    fn check_binding(&self) -> Result<()> {
        let binding = Db::from_sql(self.db.sql())
            .load_binding_for_workspace(&self.session)
            .map_err(|e| e.message)?;
        if !binding.is_some_and(|b| {
            Some(b.binding_generation) == self.binding
                && self
                    .repo
                    .eq_ignore_ascii_case(&format!("{}/{}", b.owner, b.repo))
        }) {
            return Err("Git repository binding changed".into());
        }
        Ok(())
    }

    async fn authorize(&self) -> Result<Option<&str>> {
        crate::storage_do::refresh_zones(self.env, &self.db.sql())
            .await
            .map_err(|e| e.to_string())?;
        let db = Db::from_sql(self.db.sql());
        let zone = db.session_zone(&self.session).map_err(|e| e.message)?;
        db.authorize_repo(&zone, self.repo.split_once('/'), false)
            .map_err(|e| e.message)?;
        if self.binding.is_none() {
            return Ok(None);
        }
        self.check_binding()?;
        if self.authorization.get().is_none() {
            let (owner, repo) = self.repo.split_once('/').ok_or("Invalid repository")?;
            let caller = crate::worker_app::turns::session_meta(&self.db.sql(), &self.session);
            let policy = crate::github_authority::internal::ui_call(
                self.env,
                caller.as_ref(),
                "/internal/github/effective-policy",
                json!({"owner":owner,"repo":repo}),
            )
            .await
            .map_err(|e| e.message)?;
            if policy.status != 200
                || !matches!(
                    policy.value["access"].as_str(),
                    Some("read_only" | "ask" | "full_access")
                )
            {
                return Err("Repository policy unavailable".into());
            }
            let response = crate::github_authority::internal::ui_call(
                self.env,
                caller.as_ref(),
                "/internal/github/upstream",
                json!({"owner":owner,"repo":repo}),
            )
            .await
            .map_err(|e| e.message)?;
            if response.status != 200 {
                return Err("Git authority unavailable".into());
            }
            let auth = match response.value["authorization"].as_str() {
                Some(auth) if !auth.is_empty() => auth,
                _ if response.value["anonymous"] == true => "",
                _ => return Err("Git authorization unavailable".into()),
            };
            self.check_binding()?;
            let _ = self.authorization.set(auth.to_owned());
        }
        Ok(self
            .authorization
            .get()
            .map(String::as_str)
            .filter(|a| !a.is_empty()))
    }

    async fn fetch(&self, path: &str) -> Result<Vec<u8>> {
        fetch(&self.repo, path, self.authorize().await?).await
    }

    async fn allow_cache(&self) -> Result<bool> {
        if self.authorize().await?.is_none() {
            return Ok(false);
        }
        if self.cache_authorized.get().is_none() {
            let bytes = self
                .fetch(&format!("commits/{}?per_page=1", self.revision))
                .await?;
            let commit: serde_json::Value = serde_json::from_slice(&bytes).map_err(err)?;
            if !commit["sha"]
                .as_str()
                .is_some_and(|sha| sha.eq_ignore_ascii_case(&self.revision))
            {
                return Err("GitHub commit inaccessible".into());
            }
            self.check_binding()?;
            let _ = self.cache_authorized.set(());
        }
        Ok(true)
    }

    async fn pin(&self, id: &str, h: &RepoHydration) -> Result<String> {
        let reference = h
            .commit
            .as_deref()
            .filter(|s| !s.is_empty())
            .or(h.branch.as_deref())
            .unwrap_or("HEAD");
        let source = format!("{}@{reference}", self.repo);
        if let Some(rev) = self
            .db
            .query(
                "SELECT revision AS data FROM workspace_base WHERE session_id=? AND source=?",
                &[id, &source],
            )?
            .pop()
        {
            return Ok(rev);
        }
        let rev = if valid_sha(reference) {
            reference.to_owned()
        } else {
            let path = format!(
                "commits/{}",
                nacho_boat_client::http::percent_encode(reference)
            );
            let data = self.fetch(&path).await?;
            let response: serde_json::Value = serde_json::from_slice(&data).map_err(err)?;
            response["sha"]
                .as_str()
                .filter(|s| valid_sha(s))
                .ok_or("invalid GitHub revision")?
                .to_owned()
        };
        self.db.query(
            "INSERT OR REPLACE INTO workspace_base VALUES(?,?,?)",
            &[id, &source, &rev],
        )?;
        Ok(rev)
    }

    async fn fetch_object(&self, path: &str) -> Result<Vec<u8>> {
        let data = self.fetch(path).await?;
        if path.starts_with("git/trees/") {
            let tree: Tree = serde_json::from_slice(&data).map_err(err)?;
            if tree.tree.iter().any(|node| {
                !valid_sha(&node.sha)
                    || normalize_workspace_path(&node.path) != Some(node.path.as_str())
            }) {
                return Err("Invalid Git tree".into());
            }
        } else {
            let mut blob: Blob = serde_json::from_slice(&data).map_err(err)?;
            blob.content.retain(|c| !c.is_ascii_whitespace());
            STANDARD.decode(blob.content).map_err(err)?;
        }
        Ok(data)
    }

    async fn object(&self, path: &str) -> Result<Vec<u8>> {
        if !self.allow_cache().await? {
            return self.fetch_object(path).await;
        }
        let bytes = self.cached_object(path).await?;
        self.check_binding()?;
        Ok(bytes)
    }

    async fn cached_object(&self, path: &str) -> Result<Vec<u8>> {
        let key = format!("git/{}/{}", self.repo, path);
        if let Ok(bucket) = self.env.bucket("NACHO_STORAGE") {
            if let Some(obj) = bucket.get(&key).execute().await.map_err(err)? {
                if obj.size() > LIMIT as u64 {
                    return Err("oversize cached Git object".into());
                }
                return obj
                    .body()
                    .ok_or("empty cached Git object")?
                    .bytes()
                    .await
                    .map_err(err);
            } else {
                let data = self.fetch_object(path).await?;
                bucket
                    .put(&key, data.clone())
                    .execute()
                    .await
                    .map_err(err)?;
                return Ok(data);
            }
        }
        let parts = self.db.query(
            "SELECT data FROM workspace_cache WHERE key=? ORDER BY part",
            &[&key],
        )?;
        if !parts.is_empty() {
            return STANDARD.decode(parts.concat()).map_err(err);
        }
        let bytes = self.fetch_object(path).await?;
        self.db.atomic(|| {
            for (n, chunk) in bytes.chunks(300000).enumerate() {
                self.db.query(
                    "INSERT OR REPLACE INTO workspace_cache VALUES(?,?,?)",
                    &[&key, &n.to_string(), &STANDARD.encode(chunk)],
                )?;
            }
            Ok(())
        })?;
        Ok(bytes)
    }

    fn unavailable(&self, e: &str) -> bool {
        e == "GitHub base unavailable: HTTP 409"
            || self.desktop
                && matches!(
                    e,
                    "GitHub base unavailable: HTTP 404" | "GitHub base unavailable: HTTP 422"
                )
    }

    pub(super) async fn tree(&self) -> Result<&[Node]> {
        if let Some(tree) = self.tree.get() {
            return Ok(tree);
        }
        let listing = self
            .object(&format!("git/trees/{}?recursive=1", self.revision))
            .await;
        let nodes = match listing {
            Ok(data) => {
                let tree: Tree = serde_json::from_slice(&data).map_err(err)?;
                if !tree.truncated {
                    tree.tree
                } else {
                    self.subtrees().await?
                }
            }
            Err(e) if self.unavailable(&e) => Vec::new(),
            Err(e) if e == "GitHub object exceeds isolate budget" => self.subtrees().await?,
            Err(e) => return Err(e),
        };
        Ok(self.tree.get_or_init(|| nodes))
    }

    async fn subtrees(&self) -> Result<Vec<Node>> {
        let mut pending = vec![(String::new(), self.revision.clone())];
        let mut nodes = Vec::new();
        let mut remaining = 12 * 1024 * 1024usize;
        while let Some((prefix, sha)) = pending.pop() {
            let data = self.object(&format!("git/trees/{sha}")).await?;
            let tree: Tree = serde_json::from_slice(&data).map_err(err)?;
            if tree.truncated {
                return Err("GitHub directory listing is incomplete".into());
            }
            for mut node in tree.tree {
                node.path.insert_str(0, &prefix);
                remaining = remaining
                    .checked_sub(node.path.len() + 200)
                    .ok_or("GitHub listing exceeds isolate budget")?;
                if node.kind == "tree" && valid_sha(&node.sha) {
                    pending.push((node.path + "/", node.sha));
                } else if node.size.is_some() {
                    nodes.push(node);
                }
            }
        }
        Ok(nodes)
    }

    pub(super) async fn modes(
        &self,
        files: &BTreeMap<String, crate::workspace::Stamp>,
    ) -> Result<BTreeMap<String, u32>> {
        Ok(self
            .tree()
            .await?
            .iter()
            .filter(|node| files.contains_key(&node.path) && node.mode == "100755")
            .map(|node| (node.path.clone(), 0o755))
            .collect())
    }

    pub(super) fn mode(&self, path: &str) -> Option<u32> {
        self.tree
            .get()?
            .iter()
            .find(|n| n.path == path)
            .map(|n| if n.mode == "100755" { 0o755 } else { 0o644 })
    }

    pub(super) async fn sizes(&self) -> Result<BTreeMap<String, usize>> {
        Ok(self
            .tree()
            .await?
            .iter()
            .filter_map(|n| Some((n.path.clone(), n.size?)))
            .collect())
    }

    pub(super) async fn read(&self, path: &str) -> Result<Option<Vec<u8>>> {
        let Some(node) = self
            .tree()
            .await?
            .iter()
            .find(|n| n.path == path && n.size.is_some())
        else {
            return Ok(None);
        };
        if node.size.unwrap_or_default() > 3 * 1024 * 1024 || !valid_sha(&node.sha) {
            return Err("Git blob exceeds isolate budget".into());
        }
        let data = self.object(&format!("git/blobs/{}", node.sha)).await?;
        let mut blob: Blob = serde_json::from_slice(&data).map_err(err)?;
        blob.content.retain(|c| !c.is_ascii_whitespace());
        STANDARD.decode(blob.content).map(Some).map_err(err)
    }
}
