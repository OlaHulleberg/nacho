use serde_json::Value;

pub fn apply(value: &Value, patch: &Value) -> Option<Value> {
    let mut copy = value.clone();
    for operation in patch.as_array()? {
        let path = operation["path"].as_str()?;
        let next = &operation["value"];
        match operation["op"].as_str()? {
            "test" => {
                if copy.pointer(path)? != next {
                    return None;
                }
            }
            "append" => {
                let Value::String(s) = copy.pointer_mut(path)? else {
                    return None;
                };
                s.push_str(next.as_str()?);
            }
            "replace" => *copy.pointer_mut(path)? = next.clone(),
            "add" if path.is_empty() => copy = next.clone(),
            op @ ("add" | "remove") => {
                let (parent, key) = path.rsplit_once('/')?;
                change(
                    copy.pointer_mut(parent)?,
                    key,
                    (op == "add").then_some(next),
                )?;
            }
            _ => return None,
        }
    }
    Some(copy)
}

fn change(parent: &mut Value, key: &str, next: Option<&Value>) -> Option<()> {
    match parent {
        Value::Object(map) => {
            let key = key.replace("~1", "/").replace("~0", "~");
            if let Some(value) = next {
                map.insert(key, value.clone());
            } else {
                map.remove(&key)?;
            }
        }
        Value::Array(items) => {
            let index = if key == "-" {
                items.len()
            } else {
                key.parse::<usize>().ok()?
            };
            match next {
                Some(value) if index <= items.len() => items.insert(index, value.clone()),
                None if index < items.len() => {
                    items.remove(index);
                }
                _ => return None,
            }
        }
        _ => return None,
    }
    Some(())
}
