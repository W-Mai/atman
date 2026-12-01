//! Poll host work away from the UI while retaining its original Tokio services.

use futures::{FutureExt, task::SpawnExt};
use std::{
    future::Future,
    pin::Pin,
    sync::OnceLock,
    task::{Context, Poll},
};

/// Stack budget for host workers polling the evaluator and provider transport.
pub const VM_STACK_BYTES: usize = 16 * 1024 * 1024;

struct InRuntime<F> {
    future: Pin<Box<F>>,
    runtime: tokio::runtime::Handle,
}

impl<F: Future> Future for InRuntime<F> {
    type Output = F::Output;

    fn poll(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        let _entered = this.runtime.enter();
        this.future.as_mut().poll(context)
    }
}

pub async fn background<T: Send + 'static>(future: impl Future<Output = T> + Send + 'static) -> T {
    static WORKERS: OnceLock<futures::executor::ThreadPool> = OnceLock::new();
    let pool = WORKERS.get_or_init(|| {
        futures::executor::ThreadPool::builder()
            .pool_size(2)
            .stack_size(VM_STACK_BYTES)
            .name_prefix("atman-control-")
            .create()
            .expect("create host control workers")
    });
    run(pool, future).await
}

pub async fn run<T: Send + 'static>(
    pool: &futures::executor::ThreadPool,
    future: impl Future<Output = T> + Send + 'static,
) -> T {
    let future = InRuntime {
        future: Box::pin(future),
        runtime: tokio::runtime::Handle::current(),
    };
    let result = pool
        .spawn_with_handle(std::panic::AssertUnwindSafe(future).catch_unwind())
        .expect("host worker pool remains open")
        .await;
    match result {
        Ok(result) => result,
        Err(panic) => std::panic::resume_unwind(panic),
    }
}
