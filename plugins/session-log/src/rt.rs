#[allow(clippy::expect_used)]
pub fn block_on<F: Future>(future: F) -> F::Output {
    nacho_sdk::poll_once(future).expect("test future should be ready")
}
