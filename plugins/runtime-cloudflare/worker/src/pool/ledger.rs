use nacho_kernel::KernelError;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use worker::SqlStorage;

use crate::storage_do::{read_kv, write_rows};

pub(super) const POLICY: (&str, &str) = ("sandbox_registry", "pool_config");
pub(super) const ACP: (&str, &str) = ("acp_remote", "config");
const META: &str = "runtime_pool_v1";
const REVISION: (&str, &str) = (META, "revision");

#[derive(Serialize, Deserialize)]
pub(super) struct Receipt {
    pub digest: String,
    pub result: Value,
}

pub(super) fn read<T: DeserializeOwned>(
    sql: &SqlStorage,
    (namespace, key): (&str, &str),
) -> Result<Option<T>, KernelError> {
    read_kv(sql, namespace, key)
}

pub(super) fn revision(sql: &SqlStorage) -> Result<u64, KernelError> {
    Ok(read(sql, REVISION)?.unwrap_or_default())
}

pub(super) fn receipt(sql: &SqlStorage, id: &str) -> Result<Option<Receipt>, KernelError> {
    read(sql, (META, &format!("op:{id}")))
}

pub(super) fn commit(
    sql: &SqlStorage,
    id: &str,
    receipt: Receipt,
    rows: Vec<(&str, &str, Value)>,
) -> Result<Value, KernelError> {
    let key = format!("op:{id}");
    let mut changes = rows;
    changes.push((META, key.as_str(), json!(receipt)));
    write_rows(sql, &changes)?;
    Ok(receipt.result)
}

pub(super) fn revision_row(next: u64) -> (&'static str, &'static str, Value) {
    (META, REVISION.1, json!(next))
}

pub(crate) fn legacy_change(
    sql: &SqlStorage,
    ns: &str,
    key: &str,
    value: Option<&Value>,
) -> Result<bool, KernelError> {
    if ns == META {
        return Err(KernelError::plugin("pool", "Read-only operation ledger"));
    }
    if !matches!((ns, key), POLICY | ACP) {
        return Ok(false);
    }
    if read_kv::<Value>(sql, ns, key)?.as_ref() == value {
        return Ok(true);
    }
    let next = revision_row(revision(sql)? + 1);
    if let Some(value) = value {
        write_rows(sql, &[next, (ns, key, value.clone())])?;
        return Ok(true);
    }
    write_rows(sql, &[next])?;
    Ok(false)
}
