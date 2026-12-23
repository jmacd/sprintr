// SPDX-License-Identifier: Apache-2.0

use serde::Serialize;
use sprintr_prototype::{Entered, EntityContext, EntityHandle, attributes, entities, info};
use std::{
    io::{self, Write},
    ops::{Deref, DerefMut},
    sync::{Barrier, LockResult, Mutex, MutexGuard, PoisonError, TryLockError, TryLockResult},
};

entities! {
    /// One mutex in the server
    #[anonymous]
    lock = "server.lock";
}
attributes! {
    /// Lock this handler is waiting for
    waiting_for: entity(lock) = "server.waiting_for";
    /// Lock this handler holds
    pub(super) held: entity(lock) = "server.held";
}

#[derive(Serialize)]
struct LockDescription<'a> {
    name: &'a str,
}

struct Observation {
    entity: EntityHandle,
    holding: EntityContext,
}

impl Observation {
    fn new(name: &str) -> io::Result<Self> {
        let entity = lock.new(LockDescription { name })?;
        Ok(Self {
            holding: held.context(&entity)?,
            entity,
        })
    }
}

pub(super) struct InstrumentedMutex<T> {
    inner: Mutex<T>,
    observation: Option<Observation>,
    rendezvous: Option<Barrier>,
}

impl<T> InstrumentedMutex<T> {
    pub(super) fn new(name: &str, value: T) -> Self {
        let observation = match Observation::new(name) {
            Ok(observation) => Some(observation),
            Err(error) => {
                let _ = writeln!(io::stderr().lock(), "cannot record lock {name}: {error}");
                None
            }
        };
        Self {
            inner: Mutex::new(value),
            observation,
            rendezvous: None,
        }
    }

    // Only the two-client demo coordinates the first two attempts.
    pub(super) fn with_rendezvous(mut self, barrier: Barrier) -> Self {
        self.rendezvous = Some(barrier);
        self
    }

    fn acquired<'a>(&self, inner: MutexGuard<'a, T>) -> Guard<'a, T> {
        let scope = self.observation.as_ref().map(|observation| {
            info!("acquired {}", held = &observation.entity);
            observation.holding.enter()
        });
        Guard {
            inner,
            _held: scope,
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
        if matches!(attempt, Err(TryLockError::WouldBlock))
            && let Some(observation) = &self.observation
        {
            info!("waiting for {}", waiting_for = &observation.entity);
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
    _held: Option<Entered>,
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
