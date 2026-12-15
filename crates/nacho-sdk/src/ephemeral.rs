use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::{Payload, PluginCtx, PluginError};

const STORAGE: &str = "service.storage";

#[derive(Clone, Copy)]
pub struct Ephemeral(pub &'static str);

impl Ephemeral {
    fn request(self, key: &str) -> Value {
        json!({"namespace":self.0, "key":key, "ephemeral":true})
    }

    pub fn get<T: DeserializeOwned>(self, key: &str) -> Result<Option<T>, PluginError> {
        let mut response: Value = PluginCtx.call_json(STORAGE, "kv_get", &self.request(key))?;
        serde_json::from_value(response["value"].take()).map_err(invalid)
    }

    pub fn entries(self, prefix: &str) -> Result<Vec<(String, Value)>, PluginError> {
        let request = json!({"namespace":self.0, "prefix":prefix});
        let response: Value = PluginCtx.call_json(STORAGE, "kv_list", &request)?;
        Ok(response["entries"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|e| Some((e["key"].as_str()?.to_owned(), e["value"].clone())))
            .collect())
    }

    pub fn put(self, key: &str, value: impl Serialize) -> Result<(), PluginError> {
        let mut request = self.request(key);
        request["value"] = serde_json::to_value(value).map_err(invalid)?;
        PluginCtx.call_service(STORAGE, "kv_put", Payload::json(&request)?)?;
        Ok(())
    }

    pub fn remove(self, key: &str) -> Result<(), PluginError> {
        PluginCtx.call_service(STORAGE, "kv_delete", Payload::json(&self.request(key))?)?;
        Ok(())
    }

    pub fn claim(self, key: &str, value: impl Serialize) -> Result<Option<Lease>, PluginError> {
        let mut request = self.request(key);
        request["expected"] = Value::Null;
        request["value"] = serde_json::to_value(value).map_err(invalid)?;
        request["lease"] = json!({});
        let acquired: bool = PluginCtx.call_json(STORAGE, "kv_compare_put", &request)?;
        Ok(acquired.then(|| Lease(self, key.to_owned())))
    }

    pub fn update<T>(self, key: &str, edit: impl Fn(&mut T)) -> Result<T, PluginError>
    where
        T: Serialize + DeserializeOwned + Default,
    {
        for _ in 0..32 {
            let expected = self.get::<Value>(key)?;
            let mut next = expected
                .clone()
                .map(serde_json::from_value)
                .transpose()
                .map_err(invalid)?
                .unwrap_or_default();
            edit(&mut next);
            let mut request = self.request(key);
            request["expected"] = expected.unwrap_or_default();
            request["value"] = serde_json::to_value(&next).map_err(invalid)?;
            if PluginCtx.call_json(STORAGE, "kv_compare_put", &request)? {
                return Ok(next);
            }
        }
        Err(PluginError::new("conflict", "Concurrent storage writes"))
    }

    pub fn increment(self, key: &str, floor: u64) -> Result<u64, PluginError> {
        self.update(key, |n: &mut u64| *n = n.saturating_add(1).max(floor))
    }
}

fn invalid(error: serde_json::Error) -> PluginError {
    PluginError::new("serialization", error.to_string())
}

pub struct Lease(Ephemeral, String);

impl Lease {
    pub fn replace(&self, value: impl Serialize) -> Result<(), PluginError> {
        let mut request = self.0.request(&self.1);
        request["value"] = serde_json::to_value(value).map_err(invalid)?;
        request["lease"] = json!({});
        PluginCtx.call_service(STORAGE, "kv_put", Payload::json(&request)?)?;
        Ok(())
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        let _ = self.0.remove(&self.1);
    }
}
