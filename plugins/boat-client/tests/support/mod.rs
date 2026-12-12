use nacho_boat_client::host::HostError;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::Mutex;

#[derive(Default)]
pub struct Logs(Mutex<BTreeMap<String, Vec<Value>>>);

impl Logs {
    pub fn call(&self, method: &str, input: Value) -> Result<Value, HostError> {
        let mut logs = self.0.lock().unwrap();
        let entries = logs
            .entry(input["stream"].as_str().unwrap().to_owned())
            .or_default();
        if method == "log_append" {
            let seq = entries.len() + 1;
            entries.push(json!({"seq":seq,"data":input["data"]}));
            return Ok(json!({"seq":seq}));
        }
        let start = input["after_seq"].as_u64().unwrap() as usize;
        let limit = input["limit"].as_u64().unwrap() as usize;
        Ok(json!({"entries":&entries[start..(start+limit).min(entries.len())]}))
    }
}
