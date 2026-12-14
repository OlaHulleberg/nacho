use db::Db;
use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Failure(u16, &'static str);
type Result<T> = std::result::Result<T, Failure>;

const INVALID: Failure = Failure(400, "invalid_request");
const DENIED: Failure = Failure(401, "unauthorized");
const STORAGE: Failure = Failure(500, "account_storage");
const MAX_INT: i64 = (1 << 53) - 1;

fn valid_key(value: &str) -> bool {
    !value.trim().is_empty() && value.len() <= 512 && !value.contains('\0')
}

fn flag(row: &mut Value, name: &str) {
    row[name] = Value::Bool(row[name] == 1);
}
