use std::sync::{Arc, Mutex};
use std::time::Duration;

use nacho_kernel::{BoxFuture, Context, Kernel, KernelError, Manifest, Payload, PluginInstance};
use tokio::sync::Notify;
use tokio::time::timeout;

#[derive(Default)]
struct Subscriber {
    entered: Notify,
    release: Notify,
    seen: Mutex<Vec<u32>>,
}

impl PluginInstance for Subscriber {
    fn describe(&self) -> Manifest {
        Manifest {
            id: "test.queue".into(),
            version: "1".into(),
            provides: vec![],
            requires: vec![],
        }
    }

    fn mount<'a>(&'a self, ctx: Context, _: Payload) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            ctx.subscribe("one")?;
            ctx.fork()?.subscribe("two")?;
            Ok(())
        })
    }

    fn on_event<'a>(&'a self, _: &'a str, data: Payload) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            let n = data.parse_json::<u32>()?;
            assert_ne!(n, u32::MAX, "subscriber failed");
            if n == 0 {
                self.entered.notify_one();
                self.release.notified().await;
            }
            self.seen.lock().unwrap_or_else(|e| e.into_inner()).push(n);
            Ok(())
        })
    }
}

type ResultOf<T = ()> = Result<T, Box<dyn std::error::Error>>;

async fn blocked() -> ResultOf<(Kernel, Arc<Subscriber>)> {
    let kernel = Kernel::new();
    let subscriber = Arc::new(Subscriber::default());
    kernel
        .register_plugin(subscriber.clone(), Payload::empty())
        .await?;
    timeout(
        Duration::from_secs(1),
        kernel.emit("one", Payload::json(&0)?),
    )
    .await??;
    timeout(Duration::from_secs(1), subscriber.entered.notified()).await?;
    Ok((kernel, subscriber))
}

#[tokio::test(start_paused = true)]
async fn stalled_subscriber_shares_one_bounded_fifo_across_topics() -> ResultOf {
    let (kernel, subscriber) = blocked().await?;
    for n in 1..=300 {
        kernel.emit("one", Payload::json(&n)?).await?;
        kernel.emit("one", Payload::json(&n)?).await?;
    }
    kernel.emit("two", Payload::json(&300)?).await?;
    kernel.emit("one", Payload::json(&300)?).await?;
    subscriber.release.notify_one();
    timeout(Duration::from_secs(1), kernel.drain_events()).await?;
    let expected: Vec<_> = [0].into_iter().chain(47..=300).chain([300, 300]).collect();
    assert_eq!(*subscriber.seen.lock().map_err(|_| "seen")?, expected);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn subscriber_timeout_advances_the_fifo() -> ResultOf {
    let (kernel, subscriber) = blocked().await?;
    kernel.emit("two", Payload::json(&1)?).await?;
    timeout(Duration::from_secs(31), kernel.drain_events()).await?;
    assert_eq!(*subscriber.seen.lock().map_err(|_| "seen")?, [1]);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn retirement_discards_pending_and_in_flight_events() -> ResultOf {
    for mode in ["disable", "unload", "reload", "batch"] {
        let (kernel, old) = blocked().await?;
        kernel.emit("two", Payload::json(&1)?).await?;
        let new = Arc::new(Subscriber::default());
        match mode {
            "disable" => kernel.disable("test.queue").await?,
            "unload" => kernel.unload("test.queue").await?,
            "reload" => {
                kernel
                    .reload_plugin("test.queue", new.clone(), None)
                    .await?
            }
            _ => {
                kernel
                    .replace_batch(vec![new.clone()], Arc::new(()), async { Ok(()) }, || Ok(()))
                    .await?
            }
        }
        old.release.notify_one();
        kernel.emit("one", Payload::json(&2)?).await?;
        timeout(Duration::from_secs(1), kernel.drain_events()).await?;
        assert!(old.seen.lock().map_err(|_| "old")?.is_empty());
        if matches!(mode, "reload" | "batch") {
            assert_eq!(*new.seen.lock().map_err(|_| "new")?, [2]);
        }
    }
    Ok(())
}

fn poll_ready<F: std::future::Future>(future: F) -> ResultOf<F::Output> {
    let waker = std::task::Waker::noop();
    let mut cx = std::task::Context::from_waker(waker);
    let mut future = std::pin::pin!(future);
    match future.as_mut().poll(&mut cx) {
        std::task::Poll::Ready(output) => Ok(output),
        std::task::Poll::Pending => Err("future did not resolve without a tokio runtime".into()),
    }
}

#[test]
fn emit_outside_tokio_runtime_delivers_inline() -> ResultOf {
    let kernel = Kernel::new();
    let subscriber = Arc::new(Subscriber::default());
    poll_ready(kernel.register_plugin(subscriber.clone(), Payload::empty()))??;
    poll_ready(kernel.emit("one", Payload::json(&7)?))??;
    assert_eq!(*subscriber.seen.lock().map_err(|_| "seen")?, [7]);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn panicked_subscriber_restarts_for_queued_and_future_events() -> ResultOf {
    let (kernel, subscriber) = blocked().await?;
    kernel.emit("one", Payload::json(&u32::MAX)?).await?;
    kernel.emit("two", Payload::json(&1)?).await?;
    subscriber.release.notify_one();
    timeout(Duration::from_secs(1), kernel.drain_events()).await?;
    kernel.emit("one", Payload::json(&2)?).await?;
    timeout(Duration::from_secs(1), kernel.drain_events()).await?;
    assert_eq!(*subscriber.seen.lock().map_err(|_| "seen")?, [0, 1, 2]);
    Ok(())
}
