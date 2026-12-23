#[derive(Clone, Copy, Debug)]
pub(crate) enum Operation {
    Get,
    Put,
    Delete,
    List,
}

pub(crate) fn allowed(
    device_ui: bool,
    caller: Option<&str>,
    namespace: &str,
    operation: Operation,
) -> bool {
    use Operation::{Delete, Get, List, Put};
    device_ui
        && matches!(
            (caller, namespace, operation),
            (
                Some("nacho.ui.conversation"),
                "loop_pending_user",
                Get | Put | Delete
            ) | (Some("nacho.ui.conversation"), "loop_stream", Get)
                | (Some("nacho.ui.sidebar"), "loop_status", List)
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_device_ui_can_grant_the_required_operations() {
        use Operation::{Delete, Get, List, Put};
        let conversation = Some("nacho.ui.conversation");
        let sidebar = Some("nacho.ui.sidebar");
        for op in [Get, Put, Delete, List] {
            for ns in [
                "loop_pending_user",
                "loop_stream",
                "loop_status",
                "loop_other",
            ] {
                for plugin in [conversation, sidebar, None, Some("other")] {
                    assert!(!allowed(false, plugin, ns, op));
                    let grant = allowed(true, plugin, ns, op);
                    let expected = match (plugin, ns) {
                        (Some("nacho.ui.conversation"), "loop_pending_user") => !matches!(op, List),
                        (Some("nacho.ui.conversation"), "loop_stream") => matches!(op, Get),
                        (Some("nacho.ui.sidebar"), "loop_status") => matches!(op, List),
                        _ => false,
                    };
                    assert_eq!(grant, expected, "{plugin:?} {ns} {op:?}");
                }
            }
        }
    }
}
