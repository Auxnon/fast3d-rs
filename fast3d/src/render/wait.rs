//! Waiting for the GPU to hand over a buffer.

use std::future::{poll_fn, Future};
use std::pin::pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll, Waker};

/// What a mapping came to, and who waits to hear.
#[derive(Default)]
struct Mapping {
    result: Option<Result<(), wgpu::BufferAsyncError>>,
    waker: Option<Waker>,
}

/// Maps all of `buffer` to be read, once the GPU is done with it. Returns whether it could.
///
/// Natively this blocks, and the future is ready the first time it is polled. On the web it is
/// ready later, once control has returned to the browser.
pub async fn map_to_read(device: &wgpu::Device, buffer: &wgpu::Buffer) -> bool {
    let mapping = Arc::new(Mutex::new(Mapping::default()));
    let done = mapping.clone();
    buffer.map_async(wgpu::MapMode::Read, .., move |result| {
        let waker = {
            let mut mapping = done.lock().unwrap_or_else(PoisonError::into_inner);
            mapping.result = Some(result);
            mapping.waker.take()
        };
        if let Some(waker) = waker {
            waker.wake();
        }
    });
    #[cfg(not(target_arch = "wasm32"))]
    if device.poll(wgpu::PollType::wait_indefinitely()).is_err() {
        return false;
    }
    #[cfg(target_arch = "wasm32")]
    let _ = device;
    poll_fn(|context| {
        let mut mapping = mapping.lock().unwrap_or_else(PoisonError::into_inner);
        match mapping.result.take() {
            Some(result) => Poll::Ready(result.is_ok()),
            None => {
                mapping.waker = Some(context.waker().clone());
                Poll::Pending
            }
        }
    })
    .await
}

/// The result of a future that never has to wait.
pub(crate) fn ready<T>(future: impl Future<Output = T>) -> T {
    match pin!(future).poll(&mut Context::from_waker(Waker::noop())) {
        Poll::Ready(result) => result,
        Poll::Pending => unreachable!("nothing here waits"),
    }
}
