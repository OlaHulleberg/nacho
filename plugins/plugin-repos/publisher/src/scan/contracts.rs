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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_aliases_and_inline_vectors_from_real_manifests() {
        for (manifest, provided, required) in [
            (
                include_str!("../../../../providers/src/manifest.rs"),
                "service.providers",
                "service.storage",
            ),
            (
                include_str!("../../../src/manifest.rs"),
                "service.plugin_repos",
                "service.kernel_control",
            ),
            (
                include_str!("../../../../llm/src/lib.rs"),
                "service.llm",
                "service.http",
            ),
            (
                include_str!("../../../../session-log/src/lib.rs"),
                "service.session",
                "service.storage",
            ),
        ] {
            assert_eq!(declarations(manifest, "provides"), [provided]);
            assert!(
                declarations(manifest, "requires")
                    .iter()
                    .any(|s| s == required)
            );
        }
    }

    #[test]
    fn retains_literal_services_and_prioritizes_provided_families() {
        let source = include_str!("../../../../ui-workbench/src/manifest.rs");
        let provides = declarations(source, "provides");
        let requires = declarations(source, "requires");
        assert_eq!(provides, ["service.ui.workbench"]);
        assert!(requires.contains(&"service.ui.shell".to_owned()));
        assert_eq!(infer_category(&provides, &requires), "ui");
    }

    #[test]
    fn falls_back_to_required_services_then_core() {
        for (contract, category) in [
            ("providers", "providers"),
            ("llm", "providers"),
            ("acp_remote", "agents"),
            ("runtimes", "runtimes"),
            ("sandboxes", "runtimes"),
            ("tools", "tools"),
            ("workspace", "tools"),
            ("ui", "ui"),
            ("other", "core"),
        ] {
            let service = [format!("service.{contract}")];
            assert_eq!(infer_category(&[], &service), category);
            assert_eq!(infer_category(&service, &[]), category);
        }
        assert_eq!(infer_category(&[], &[]), "core");
    }
}
