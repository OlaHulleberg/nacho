use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::fault::Fault;

pub fn decode<T: DeserializeOwned>(body: &[u8]) -> Result<T, Fault> {
    let value = if body.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(body)?
    };
    Ok(serde_json::from_value(value)?)
}

pub fn encode<T: Serialize>(value: &T) -> Result<Value, Fault> {
    Ok(serde_json::to_value(value)?)
}