use std::task::{Context, Poll, Waker};

use crate::PluginError;

pub fn poll_once<F: Future>(future: F) -> Result<F::Output, PluginError> {
    let mut cx = Context::from_waker(Waker::noop());
    match std::pin::pin!(future).poll(&mut cx) {
        Poll::Ready(output) => Ok(output),
        Poll::Pending => Err(PluginError::new(
            "unexpected_pending",
            "synchronous guest future returned Pending",
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn returns_ready_value() {
        assert!(matches!(poll_once(async { 42 }), Ok(42)));
    }

    #[test]
    fn pending_is_an_error_after_one_poll() {
        let mut polls = 0;
        let result = poll_once(std::future::poll_fn(|_| {
            polls += 1;
            if polls == 1 {
                Poll::Pending
            } else {
                Poll::Ready(())
            }
        }));
        assert!(matches!(result, Err(e) if e.code == "unexpected_pending"));
        assert_eq!(polls, 1);
    }
}
