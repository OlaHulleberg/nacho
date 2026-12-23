pub(super) fn declarations(src: &str, field: &str) -> Vec<String> {
    let constant = const_value(src, &field.to_ascii_uppercase());
    let array = constant.or_else(|| {
        let (_, value) = src.split_once(&format!("{field}:"))?;
        value.trim_start().strip_prefix("vec!")
    });
    if let Some((_, values)) = array.and_then(|value| value.split_once('['))
        && let Some((items, _)) = values.split_once(']')
    {
        return items
            .split(',')
            .filter_map(|item| resolve(src, item))
            .collect();
    }
    if field == "provides" {
        return resolve(src, "SERVICE").into_iter().collect();
    }
    Vec::new()
}

fn const_value<'a>(src: &'a str, name: &str) -> Option<&'a str> {
    let (_, declaration) = src.split_once(&format!("const {name}:"))?;
    let (_, value) = declaration.split_once('=')?;
    Some(value.split_once(';')?.0.trim())
}

fn resolve(src: &str, token: &str) -> Option<String> {
    let token = token.trim();
    let token = token
        .strip_suffix(".to_owned()")
        .or_else(|| token.strip_suffix(".to_string()"))
        .unwrap_or(token);
    let value = const_value(src, token).unwrap_or(token);
    if let Some(literal) = value.strip_prefix('"') {
        return Some(literal.split_once('"')?.0.to_owned());
    }
    let name = value
        .strip_prefix("nacho_contracts::")
        .unwrap_or(value)
        .strip_prefix("services::")?;
    Some(format!("service.{}", name.to_ascii_lowercase()))
}

pub(super) fn infer_category(provides: &[String], requires: &[String]) -> &'static str {
    provides
        .iter()
        .chain(requires)
        .find_map(
            |service| match service.strip_prefix("service.")?.split('.').next()? {
                "providers" | "provider" | "llm" => Some("providers"),
                "acp_remote" => Some("agents"),
                "runtimes" | "runtime" | "sandboxes" | "sandbox" => Some("runtimes"),
                "tools" | "workspace" => Some("tools"),
                "ui" => Some("ui"),
                _ => None,
            },
        )
        .unwrap_or("core")
}
