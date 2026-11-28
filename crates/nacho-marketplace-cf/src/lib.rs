mod codec;
mod store;

use std::cell::Cell;

use nacho_contracts::marketplace::{PluginPackage, RegistryIndex};
use serde_json::json;
use store::Store;
use worker::{Context, DurableObject, Env, Request, Response, State, durable_object, event};

const BINDING: &str = "NACHO_MARKETPLACE";
const OBJECT_NAME: &str = "global";
const SERVICE: &str = "nacho-marketplace-cf";
const VERSION: &str = "0.1.0";
const WASM_TYPE: &str = "application/wasm";
const WASM_CACHE: &str = "public, max-age=31536000, immutable";

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut diff = 0_u8;
    for (a, b) in left.iter().zip(right.iter()) {
        diff |= a ^ b;
    }
    diff == 0
}

#[derive(Debug)]
pub struct Failure {
    status: u16,
    message: String,
}

impl Failure {
    pub fn new(status: u16, message: impl Into<String>) -> Self {
        Self {
            status,
            message: message.into(),
        }
    }

    pub fn bad_request(message: impl Into<String>) -> Self {
        Self::new(400, message)
    }

    pub fn unauthorized() -> Self {
        Self::new(401, "unauthorized")
    }

    pub fn not_found() -> Self {
        Self::new(404, "not_found")
    }

    pub fn status(&self) -> u16 {
        self.status
    }

    pub fn message(&self) -> &str {
        &self.message
    }
}

impl From<worker::Error> for Failure {
    fn from(error: worker::Error) -> Self {
        Self::new(500, error.to_string())
    }
}

#[event(fetch)]
async fn fetch(req: Request, env: Env, _ctx: Context) -> worker::Result<Response> {
    if req.method().as_ref() == "OPTIONS" {
        return codec::preflight_response();
    }
    let namespace = env.durable_object(BINDING)?;
    let stub = namespace.id_from_name(OBJECT_NAME)?.get_stub()?;
    stub.fetch_with_request(req).await
}

#[durable_object]
pub struct MarketplaceDo {
    state: State,
    env: Env,
    ready: Cell<bool>,
}

impl MarketplaceDo {
    fn store(&self) -> Result<Store, Failure> {
        let store = Store::new(self.state.storage().sql());
        if !self.ready.get() {
            store.init()?;
            self.ready.set(true);
        }
        Ok(store)
    }

    fn authorize(&self, req: &Request) -> Result<(), Failure> {
        let Some(expected) = codec::publish_token(&self.env) else {
            return Err(Failure::unauthorized());
        };
        let Some(value) = req.headers().get("authorization")? else {
            return Err(Failure::unauthorized());
        };
        let Some(actual) = codec::bearer_token(&value) else {
            return Err(Failure::unauthorized());
        };
        if constant_time_eq(actual.as_bytes(), expected.as_bytes()) {
            Ok(())
        } else {
            Err(Failure::unauthorized())
        }
    }

    fn health(&self) -> Result<Response, Failure> {
        let count = self.store()?.count()?;
        let payload = json!({
            "ok": true,
            "service": SERVICE,
            "version": VERSION,
            "package_count": count,
        });
        codec::json_response(&payload, 200)
    }

    fn index(&self) -> Result<Response, Failure> {
        let packages = self.store()?.list()?;
        codec::json_response(&RegistryIndex { packages }, 200)
    }

    fn download(&self, path: &str) -> Result<Response, Failure> {
        let Some((id, version)) = codec::wasm_path(path) else {
            return Err(Failure::not_found());
        };
        let key = format!("{id}@{version}");
        let Some(encoded) = self.store()?.blob(&key)? else {
            return Err(Failure::not_found());
        };
        let bytes = codec::decode_base64(&encoded)?;
        let mut response = Response::from_bytes(bytes)?.with_status(200);
        let headers = response.headers_mut();
        headers.set("content-type", WASM_TYPE)?;
        headers.set("cache-control", WASM_CACHE)?;
        Ok(response)
    }

    async fn publish(&self, req: &mut Request) -> Result<Response, Failure> {
        self.authorize(req)?;
        let body = req.text().await?;
        let (mut package, wasm_base64) = codec::parse_publish(&body)?;
        codec::validate_package(&package)?;
        let store = self.store()?;
        if let Some(encoded) = wasm_base64 {
            Self::store_wasm(req, &store, &mut package, &encoded)?;
        }
        store.upsert(&package)?;
        let payload = json!({ "ok": true, "package": package });
        codec::json_response(&payload, 200)
    }

    fn store_wasm(
        req: &Request,
        store: &Store,
        package: &mut PluginPackage,
        encoded: &str,
    ) -> Result<(), Failure> {
        let bytes = codec::decode_base64(encoded)?;
        if codec::sha256_hex(&bytes) != package.sha256.to_ascii_lowercase() {
            return Err(Failure::bad_request("sha256_mismatch"));
        }
        let key = format!("{}@{}", package.id, package.version);
        store.put_blob(&key, encoded)?;
        if package.download_url.is_empty() || package.download_url.starts_with('/') {
            let origin = req.url()?.origin().ascii_serialization();
            package.download_url =
                format!("{origin}/packages/{}/{}.wasm", package.id, package.version);
        }
        Ok(())
    }

    fn delete_package(&self, req: &Request, id: &str) -> Result<Response, Failure> {
        self.authorize(req)?;
        self.store()?.delete(id)?;
        codec::json_response(&json!({ "ok": true, "deleted": id }), 200)
    }

    async fn dispatch(&self, mut req: Request) -> Result<Response, Failure> {
        let method = req.method().as_ref().to_owned();
        let path = req.path();
        match (method.as_str(), path.as_str()) {
            ("GET", "/") | ("GET", "/health") => self.health(),
            ("GET", "/index.json") | ("GET", "/packages") => self.index(),
            ("POST", "/publish") => self.publish(&mut req).await,
            ("GET", route) if route.starts_with("/packages/") => self.download(route),
            ("DELETE", route) if route.starts_with("/packages/") => {
                let Some(id) = codec::package_id(route) else {
                    return Err(Failure::not_found());
                };
                self.delete_package(&req, id)
            }
            _ => Err(Failure::not_found()),
        }
    }
}

impl DurableObject for MarketplaceDo {
    fn new(state: State, env: Env) -> Self {
        Self {
            state,
            env,
            ready: Cell::new(false),
        }
    }

    async fn fetch(&self, req: Request) -> worker::Result<Response> {
        match self.dispatch(req).await {
            Ok(response) => Ok(codec::with_cors(response)),
            Err(failure) => codec::failure_response(&failure),
        }
    }
}
