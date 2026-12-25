// SPDX-License-Identifier: Apache-2.0

use crate::{EntityContext, Span, SpanOwner, exception::ErrorSource};
use pin_project_lite::pin_project;
use std::{
    future::Future,
    pin::Pin,
    task::{Context, Poll},
};

#[doc(hidden)]
pub trait Activate: private::Sealed {
    fn activate<R>(&self, f: impl FnOnce() -> R) -> R;
}
mod private {
    pub trait Sealed {}
}
impl private::Sealed for Span {}
impl Activate for Span {
    fn activate<R>(&self, f: impl FnOnce() -> R) -> R {
        self.in_scope(f)
    }
}
impl private::Sealed for &Span {}
impl Activate for &Span {
    fn activate<R>(&self, f: impl FnOnce() -> R) -> R {
        self.in_scope(f)
    }
}
impl private::Sealed for SpanOwner {}
impl Activate for SpanOwner {
    fn activate<R>(&self, f: impl FnOnce() -> R) -> R {
        self.in_scope(f)
    }
}

impl private::Sealed for EntityContext {}
impl Activate for EntityContext {
    fn activate<R>(&self, f: impl FnOnce() -> R) -> R {
        self.in_scope(f)
    }
}

impl private::Sealed for crate::Context {}
impl Activate for crate::Context {
    fn activate<R>(&self, f: impl FnOnce() -> R) -> R {
        self.in_scope(f)
    }
}

/// Scope every poll and cancellation to a span, context snapshot or role binding. Passing a
/// `Span` carries its captured context; `SpanOwner` uses the worker's baggage.
/// Borrow a `Span` or `Operation` to leave its lifetime with the caller.
pub trait Instrument: Future + Sized {
    fn instrument<O: Activate>(self, owner: O) -> Instrumented<Self, O> {
        Instrumented {
            future: Some(self),
            owner: Some(owner),
        }
    }

    /// Report a returned `Result` on the span's end. Cancelling the future
    /// still runs its cleanup in scope and closes without a result.
    fn instrument_result<T, E: ErrorSource<K>, K>(
        self,
        span: Span,
    ) -> impl Future<Output = Result<T, E>>
    where
        Self: Future<Output = Result<T, E>>,
    {
        // Own the scoped future even if cancelled before the first poll.
        let work = self.instrument(span);
        async move {
            let mut work = std::pin::pin!(work);
            let (span, result) = std::future::poll_fn(|cx| work.as_mut().poll_scoped(cx)).await;
            span.finish(result)
        }
    }
}
impl<F: Future> Instrument for F {}

pin_project! {
    /// Activate the supplied context only while polling and dropping the
    /// inner future. A snapshot borrows no close right from the span owner.
    #[must_use = "futures do nothing unless polled"]
    pub struct Instrumented<F, O: Activate> {
        #[pin]
        future: Option<F>,
        owner: Option<O>,
    }
    impl<F, O: Activate> PinnedDrop for Instrumented<F,O> {
        fn drop(this: Pin<&mut Self>) {
            let mut this = this.project();
            if let Some(owner) = this.owner.as_ref() {
                owner.activate(||this.future.set(None));
            }
        }
    }
}
impl<F: Future, O: Activate> Future for Instrumented<F, O> {
    type Output = F::Output;
    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<F::Output> {
        self.poll_scoped(cx).map(|(_, output)| output)
    }
}

impl<F: Future, O: Activate> Instrumented<F, O> {
    fn poll_scoped(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<(O, F::Output)> {
        let mut this = self.project();
        let result = this
            .owner
            .as_ref()
            .expect("polled after completion")
            .activate(|| {
                let result = this
                    .future
                    .as_mut()
                    .as_pin_mut()
                    .expect("active future")
                    .poll(cx);
                if result.is_ready() {
                    this.future.set(None);
                }
                result
            });
        result.map(|output| (this.owner.take().expect("active owner"), output))
    }
}
