use nacho_kernel::KernelError;

pub(crate) fn dispatch_error(error: KernelError, service: &str) -> KernelError {
    match error {
        KernelError::ServiceNotFound(ref name) if name == service => error,
        KernelError::Plugin { .. } => error,
        other => KernelError::plugin("sandbox_dispatch", other.to_string()),
    }
}

pub(crate) fn is_failover_err(err: &KernelError) -> bool {
    match err {
        KernelError::ServiceNotFound(_) => true,
        KernelError::Plugin { code, .. } => matches!(
            code.as_str(),
            "sandbox_quota_exhausted"
                | "sandbox_rate_limited"
                | "sandbox_unconfigured"
                | "service_not_found"
        ),
        _ => false,
    }
}

#[cfg(test)]
#[test]
fn failover_requires_provider_rejection_not_an_ambiguous_command_result() {
    for code in [
        "sandbox_unconfigured",
        "sandbox_rate_limited",
        "sandbox_quota_exhausted",
    ] {
        let error = dispatch_error(KernelError::plugin(code, "rejected"), "provider");
        assert!(is_failover_err(&error));
    }
    for code in ["workspace_conflict", "sandbox_unavailable", "http_timeout"] {
        let error = dispatch_error(KernelError::plugin(code, "failed"), "provider");
        assert!(!is_failover_err(&error));
        assert!(matches!(error, KernelError::Plugin { code: value, .. } if value == code));
    }
}
