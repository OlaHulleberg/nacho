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
                | "sandbox_start_failed"
                | "sandbox_unconfigured"
                | "service_not_found"
        ),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_pre_exec_container_rejections_allow_failover() {
        for code in [
            "sandbox_start_failed",
            "sandbox_quota_exhausted",
            "sandbox_rate_limited",
        ] {
            let error = dispatch_error(
                KernelError::plugin(code, "rejected"),
                "service.sandbox.cloudflare",
            );
            assert!(is_failover_err(&error));
        }
        for code in ["cf_container", "sandbox_unavailable"] {
            assert!(!is_failover_err(&KernelError::plugin(code, "unknown outcome")));
        }
    }
}

