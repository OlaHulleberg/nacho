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
