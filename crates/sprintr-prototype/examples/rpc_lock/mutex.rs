// SPDX-License-Identifier: Apache-2.0

use super::{held, lock, waiting_for};
use sprintr_prototype::{Entered, NamedHandle, info, prelude::*};
use std::{
    ops::{Deref, DerefMut},
    sync::{Barrier, LockResult, Mutex, MutexGuard, PoisonError, TryLockError, TryLockResult},
};

pub(super) struct InstrumentedMutex<T> {
    inner: Mutex<T>,
    identity: NamedHandle<lock>,
    rendezvous: Option<Barrier>,
}

impl<T> InstrumentedMutex<T> {
    pub(super) fn new(identity: NamedHandle<lock>, value: T) -> Self {
        Self {
            inner: Mutex::new(value),
            identity,
            rendezvous: None,
        }
    }

    // Only the two-client demo coordinates the first two attempts.
    pub(super) fn with_rendezvous(mut self, barrier: Barrier) -> Self {
        self.rendezvous = Some(barrier);
        self
    }

    fn acquired<'a>(&self, inner: MutexGuard<'a, T>) -> Guard<'a, T> {
        info!("acquired {}", held = &self.identity);
        Guard {
            inner,
            _held: with!(held = &self.identity).enter(),
        }
    }

    pub(super) fn try_lock(&self) -> TryLockResult<Guard<'_, T>> {
        match self.inner.try_lock() {
            Ok(inner) => Ok(self.acquired(inner)),
            Err(TryLockError::WouldBlock) => Err(TryLockError::WouldBlock),
            Err(TryLockError::Poisoned(error)) => {
                Err(PoisonError::new(self.acquired(error.into_inner())).into())
            }
        }
    }

    pub(super) fn lock(&self) -> LockResult<Guard<'_, T>> {
        let attempt = self.try_lock();
        if matches!(attempt, Err(TryLockError::WouldBlock)) {
            info!("waiting for {}", waiting_for = &self.identity);
        }
        if let Some(barrier) = &self.rendezvous {
            barrier.wait();
        }
        match attempt {
            Ok(guard) => Ok(guard),
            Err(TryLockError::Poisoned(error)) => Err(error),
            Err(TryLockError::WouldBlock) => self
                .inner
                .lock()
                .map(|inner| self.acquired(inner))
                .map_err(|error| PoisonError::new(self.acquired(error.into_inner()))),
        }
    }
}

impl<T> Deref for InstrumentedMutex<T> {
    type Target = Mutex<T>;
    fn deref(&self) -> &Mutex<T> {
        &self.inner
    }
}

pub(super) struct Guard<'a, T> {
    inner: MutexGuard<'a, T>,
    _held: Entered,
}

impl<T> Deref for Guard<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.inner
    }
}

impl<T> DerefMut for Guard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        &mut self.inner
    }
}
