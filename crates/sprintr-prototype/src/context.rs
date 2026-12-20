// SPDX-License-Identifier: Apache-2.0

use crate::runtime::runtime;
use crate::{
    Attribute, EntityHandle, GlobalEntityRef, Named, RecordAddress, SpanRef, TracePropagation,
    json_error,
};
use std::io;
use std::sync::Arc;

/// A context association can refer to an application handle or a declared named entity.
pub enum ContextEntity<'a> {
    Handle(&'a EntityHandle),
    External(&'a GlobalEntityRef),
    Named(&'static Named),
}

impl<'a> From<&'a GlobalEntityRef> for ContextEntity<'a> {
    fn from(reference: &'a GlobalEntityRef) -> Self {
        Self::External(reference)
    }
}

impl<'a> From<&'a EntityHandle> for ContextEntity<'a> {
    fn from(handle: &'a EntityHandle) -> Self {
        Self::Handle(handle)
    }
}

impl<'a> From<&'static Named> for ContextEntity<'a> {
    fn from(value: &'static Named) -> Self {
        Self::Named(value)
    }
}

/// An owned, pre-encoded role binding. Clones share its immutable data.
#[derive(Clone)]
pub struct EntityContext(Arc<Binding>);

pub(crate) struct Binding {
    pub(crate) attribute: usize,
    pub(crate) relation: usize,
    pub(crate) definition: ContextDefinition,
    pub(crate) member: Box<[u8]>,
    #[cfg(feature = "otap")]
    pub(crate) otap: Option<(String, Vec<u8>)>,
}

pub(crate) enum ContextDefinition {
    Handle(EntityHandle),
    External(GlobalEntityRef),
    Named { index: usize, value: &'static Named },
}

impl Attribute<EntityHandle> {
    /// Bind this role to an entity of its declared relation. This emits no record.
    pub fn context<'a>(
        &'static self,
        value: impl Into<ContextEntity<'a>>,
    ) -> io::Result<EntityContext> {
        let rt = runtime();
        let attribute = rt.relation(self.__meta()).map_err(io::Error::other)?;
        let named_key;
        let (relation, key, definition) = match value.into() {
            ContextEntity::External(reference) => {
                let target = self.check_published(reference)?;
                named_key = reference.to_string();
                (
                    target,
                    named_key.as_str(),
                    ContextDefinition::External(reference.clone()),
                )
            }
            ContextEntity::Handle(handle) => (
                handle.relation,
                handle.payload.key.as_str(),
                ContextDefinition::Handle(handle.clone()),
            ),
            ContextEntity::Named(named) => {
                let relation = rt
                    .relation(named.relation().__meta())
                    .map_err(io::Error::other)?;
                let index = rt.named(named).map_err(io::Error::other)?;
                named_key = format!(
                    "{}:{}",
                    rt.definitions[relation].name, rt.definitions[index].name
                );
                (
                    relation,
                    named_key.as_str(),
                    ContextDefinition::Named {
                        index,
                        value: named,
                    },
                )
            }
        };
        self.check_relation(relation)?;
        let mut member = serde_json::to_vec(&rt.definitions[attribute].name).map_err(json_error)?;
        member.extend_from_slice(b":{\"$ref\":");
        serde_json::to_writer(&mut member, key).map_err(json_error)?;
        member.push(b'}');
        #[cfg(feature = "otap")]
        let otap = matches!(definition, ContextDefinition::External(_))
            .then(|| crate::otap::encode_role(&rt.definitions[attribute].name, key))
            .transpose()?;
        Ok(EntityContext(Arc::new(Binding {
            attribute,
            relation,
            definition,
            member: member.into(),
            #[cfg(feature = "otap")]
            otap,
        })))
    }
}

impl EntityContext {
    pub(crate) fn data(&self) -> &Binding {
        &self.0
    }

    fn value(&self) -> ContextEntity<'_> {
        match &self.0.definition {
            ContextDefinition::Handle(handle) => ContextEntity::Handle(handle),
            ContextDefinition::External(reference) => ContextEntity::External(reference),
            ContextDefinition::Named { value, .. } => ContextEntity::Named(value),
        }
    }

    /// Capture the current context with this association, without entering it.
    pub fn snapshot(&self) -> Context {
        let mut next = Context::current();
        next.insert(self.clone());
        next
    }

    /// Add this association for `f` on the calling thread. An inner binding of
    /// the same attribute shadows the outer one until return or unwind.
    pub fn in_scope<R>(&self, f: impl FnOnce() -> R) -> R {
        self.snapshot().in_scope(f)
    }
}

// A prepared single binding needs no additional allocation to enter a scope.
#[derive(Clone, Default)]
enum Bindings {
    #[default]
    Empty,
    One(EntityContext),
    Many(Arc<Vec<EntityContext>>),
}

/// An owned, transferable snapshot. Editing a clone changes only that snapshot.
/// Activation is scoped to the calling thread and does not transfer a logger.
#[derive(Clone, Default)]
pub struct Context {
    bindings: Bindings,
    origin: Option<RecordAddress>,
    span: Option<SpanRef>,
    unparented_propagation: Option<Arc<TracePropagation>>,
    pub(crate) trace_entity: Option<crate::Trace>,
}

scoped_tls_hkt::scoped_thread_local!(static CURRENT: Context);

impl Context {
    /// An empty detached bag. No record is emitted.
    pub const fn root() -> Self {
        Self {
            bindings: Bindings::Empty,
            origin: None,
            span: None,
            unparented_propagation: None,
            trace_entity: None,
        }
    }

    /// Origin of this context: an accepted context creation or span start.
    pub fn origin(&self) -> Option<RecordAddress> {
        self.origin
    }

    pub(crate) fn with_origin(mut self, origin: Option<RecordAddress>) -> Self {
        self.origin = origin;
        self
    }

    /// The active span's non-owning reference, if its start was recorded.
    pub fn span(&self) -> Option<&SpanRef> {
        self.span.as_ref()
    }

    /// Effective values used by the next child, without looking up a record.
    pub fn propagation(&self) -> &TracePropagation {
        const EMPTY: TracePropagation = TracePropagation {
            flags: 0,
            tracestate: None,
        };
        self.span()
            .map(SpanRef::propagation)
            .or(self.unparented_propagation.as_deref())
            .unwrap_or(&EMPTY)
    }

    /// Change this detached snapshot only. Use `Span::set_propagation` to record
    /// a change to an owning span.
    pub fn set_propagation(&mut self, state: TracePropagation) {
        if let Some(span) = &mut self.span {
            span.set_propagation(state);
        } else {
            self.unparented_propagation = Some(Arc::new(state));
        }
    }

    pub(crate) fn take_span(&mut self) -> Option<SpanRef> {
        self.span.take()
    }

    pub(crate) fn for_span(mut self, span: Option<SpanRef>) -> Self {
        if self.trace_entity.as_ref().map(crate::Trace::trace_id)
            != span.as_ref().map(SpanRef::trace_id)
        {
            self.trace_entity = None;
        }
        self.origin = span.as_ref().map(SpanRef::start);
        self.unparented_propagation = None;
        self.span = span;
        self
    }

    /// Detach a snapshot of the active bindings, or an empty root outside any scope.
    pub fn current() -> Self {
        if CURRENT.is_set() {
            CURRENT.with(Clone::clone)
        } else {
            Self::root()
        }
    }

    /// Install this entire bag on the current thread until `f` returns or unwinds.
    pub fn in_scope<R>(&self, f: impl FnOnce() -> R) -> R {
        CURRENT.set(self, f)
    }

    /// Install this snapshot for each poll and for cleanup of `work`.
    /// Equivalent to `work.instrument(self)`, including on cancellation.
    pub fn scope<F: Future>(self, work: F) -> crate::Instrumented<F, Self> {
        crate::Instrument::instrument(work, self)
    }

    /// Insert a validated role binding, replacing any binding of the same role.
    pub fn insert(&mut self, binding: EntityContext) {
        let role = binding.0.attribute;
        match &mut self.bindings {
            Bindings::Empty => self.bindings = Bindings::One(binding),
            Bindings::One(old) if old.0.attribute == role => *old = binding,
            Bindings::One(old) => {
                self.bindings = Bindings::Many(Arc::new(vec![old.clone(), binding]))
            }
            Bindings::Many(bindings) => {
                let entries = Arc::make_mut(bindings);
                if let Some(old) = entries.iter_mut().find(|e| e.0.attribute == role) {
                    *old = binding;
                } else {
                    entries.push(binding);
                }
            }
        }
    }

    /// Look up the entity bound to the declared role, resolving declaration aliases.
    pub fn get(
        &self,
        role: &'static Attribute<EntityHandle>,
    ) -> io::Result<Option<ContextEntity<'_>>> {
        Ok(self.position(role)?.map(|i| self.entries()[i].value()))
    }

    /// Remove a role from this snapshot. Returns whether the role was present.
    pub fn remove(&mut self, role: &'static Attribute<EntityHandle>) -> io::Result<bool> {
        let Some(i) = self.position(role)? else {
            return Ok(false);
        };
        match &mut self.bindings {
            Bindings::Many(entries) if entries.len() == 2 => {
                self.bindings = Bindings::One(entries[1 - i].clone());
            }
            Bindings::Many(entries) => {
                Arc::make_mut(entries).remove(i);
            }
            Bindings::One(_) => self.bindings = Bindings::Empty,
            Bindings::Empty => unreachable!("found role"),
        }
        Ok(true)
    }

    fn position(&self, role: &'static Attribute<EntityHandle>) -> io::Result<Option<usize>> {
        let index = runtime()
            .relation(role.__meta())
            .map_err(io::Error::other)?;
        Ok(self
            .entries()
            .iter()
            .position(|binding| binding.0.attribute == index))
    }

    pub(crate) fn entries(&self) -> &[EntityContext] {
        match &self.bindings {
            Bindings::Empty => &[],
            Bindings::One(binding) => std::slice::from_ref(binding),
            Bindings::Many(entries) => entries,
        }
    }
}

pub(crate) fn with_current<R>(f: impl FnOnce(&Context) -> R) -> R {
    if CURRENT.is_set() {
        CURRENT.with(f)
    } else {
        f(&Context::root())
    }
}
