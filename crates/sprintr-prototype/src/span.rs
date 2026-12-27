// SPDX-License-Identifier: Apache-2.0

use crate::exception::ErrorSource;
use crate::{
    Context, EntityHandle, RecordAddress, StructuredValue, TracePropagation, Value, ValueWriter,
    schema,
};
use sprintr_message::{SPAN_PARENT, SPAN_START, TRACE_START};
use std::io::{self, Write};
use std::num::{NonZeroU64, NonZeroU128};
use std::sync::Arc;

/// Allocate an observation identity in the given trace, or an independent
/// trace when there is no application context. This creates no entity.
pub fn observation_ids(trace: Option<NonZeroU128>) -> io::Result<crate::OtelSpanIds> {
    let rng_error = |e| io::Error::other(format!("cannot generate tracing ID: {e}"));
    let trace_id = match trace {
        Some(id) => id,
        None => loop {
            let mut bytes = [0; 16];
            getrandom::fill(&mut bytes).map_err(rng_error)?;
            if let Some(id) = NonZeroU128::new(u128::from_be_bytes(bytes)) {
                break id;
            }
        },
    };
    let span_id = loop {
        if let Some(id) = NonZeroU64::new(getrandom::u64().map_err(rng_error)?) {
            break id;
        }
    };
    Ok(crate::OtelSpanIds { trace_id, span_id })
}

/// A transferable reference to an accepted span start. Cloning this reference
/// never extends the span's lifetime.
#[derive(Clone, Debug)]
pub struct SpanRef(Arc<RecordedSpan>);

#[derive(Clone, Debug)]
struct RecordedSpan {
    anchors: Anchors,
    parent: Option<NonZeroU64>,
    propagation: TracePropagation,
    membership: Box<[u8]>,
}

#[derive(Clone, Copy, Debug)]
struct Anchors {
    span: NonZeroU64,
    trace: NonZeroU128,
    start: RecordAddress,
    root: RecordAddress,
}

impl Anchors {
    fn reference(self, parent: Option<NonZeroU64>, propagation: TracePropagation) -> SpanRef {
        let mut membership = Vec::new();
        self.write_membership(&mut membership)
            .expect("write to Vec");
        SpanRef(Arc::new(RecordedSpan {
            anchors: self,
            parent,
            propagation,
            membership: membership.into_boxed_slice(),
        }))
    }

    fn write_membership(self, out: &mut Vec<u8>) -> io::Result<()> {
        write!(
            out,
            "{{\"{SPAN_START}:{:016x}\":\"{}\"}},{{\"{TRACE_START}:{:032x}\":\"{}\"}}",
            self.span,
            self.start.span_start_ref(),
            self.trace,
            self.root.span_start_ref()
        )
    }
}

impl SpanRef {
    pub fn propagation(&self) -> &TracePropagation {
        &self.0.propagation
    }

    pub(crate) fn set_propagation(&mut self, state: TracePropagation) {
        Arc::make_mut(&mut self.0).propagation = state;
    }

    /// Logical parent at declaration time, independent of the current thread.
    pub fn parent_span_id(&self) -> Option<NonZeroU64> {
        self.0.parent
    }

    pub fn span_id(&self) -> NonZeroU64 {
        self.0.anchors.span
    }
    pub fn trace_id(&self) -> NonZeroU128 {
        self.0.anchors.trace
    }
    pub fn start(&self) -> RecordAddress {
        self.0.anchors.start
    }
    pub fn trace_root(&self) -> RecordAddress {
        self.0.anchors.root
    }

    pub(crate) fn write_membership(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.0.membership);
    }
}

pub(crate) struct Start {
    pub(crate) attribute_schema: Vec<usize>,
    span: NonZeroU64,
    trace: NonZeroU128,
    parent: Option<Anchors>,
    propagation: TracePropagation,
    #[cfg(feature = "otap")]
    pub(crate) creation_fields: serde_json::Value,
    pub(crate) entities: LocalEntities,
}

/// An eagerly recorded trace entity. Keeping it alive does not own any work.
#[derive(Clone)]
pub struct Trace {
    id: NonZeroU128,
    entity: EntityHandle,
}

impl Trace {
    pub fn trace_id(&self) -> NonZeroU128 {
        self.id
    }
    pub fn entity(&self) -> &EntityHandle {
        &self.entity
    }
}

impl StructuredValue for Trace {
    fn encode(&self, out: &mut dyn ValueWriter) -> io::Result<()> {
        out.entity(&self.entity)
    }
    fn __borrow(&self) -> Value<'_> {
        Value::Entity(&self.entity)
    }
}

pub(crate) struct LocalEntities {
    pub trace: Trace,
    pub span: EntityHandle,
    id: NonZeroU64,
    parent: Option<NonZeroU64>,
}

impl Start {
    pub(crate) fn ids(&self) -> crate::OtelSpanIds {
        crate::OtelSpanIds {
            trace_id: self.trace,
            span_id: self.span,
        }
    }

    #[cfg(feature = "otap")]
    pub(crate) fn flags(&self) -> u8 {
        self.propagation.flags
    }

    pub(crate) fn new<const N: usize>(
        base: &Context,
        attributes: [crate::SpanAttribute; N],
    ) -> io::Result<Self> {
        let parent = base.span();
        let (trace, span) = loop {
            let ids = observation_ids(parent.map(SpanRef::trace_id))?;
            if parent.is_none_or(|p| p.span_id() != ids.span_id) {
                break (ids.trace_id, ids.span_id);
            }
        };
        let trace_entity = match &base.trace_entity {
            Some(existing) if existing.id == trace => existing.clone(),
            _ => Trace {
                id: trace,
                entity: schema::trace.named(format!("{trace:032x}"), serde_json::json!({}))?,
            },
        };
        let propagation = base.propagation().clone();
        let mut fields = serde_json::json!({"trace.flags": format!("{:02x}", propagation.flags)});
        let mut attribute_schema = Vec::with_capacity(N);
        if N != 0 {
            let rt = crate::runtime::runtime();
            let mut values = serde_json::Map::new();
            for crate::SpanAttribute(meta, value) in attributes {
                let i = rt.relation(meta).map_err(io::Error::other)?;
                let name = &rt.definitions[i].name;
                if values.insert(name.clone(), value).is_some() {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        format!("duplicate span attribute: {name}"),
                    ));
                }
                attribute_schema.push(i);
            }
            fields["attributes"] = values.into();
        }
        if let Some(state) = &propagation.tracestate {
            fields["tracestate"] = state.as_str().into();
        }
        if let Some(p) = parent {
            fields["parent.span_id"] = format!("{:016x}", p.span_id()).into();
        }
        let span_entity = schema::span
            .within(trace_entity.entity())
            .named(format!("{span:016x}"), &fields)?;
        Ok(Self {
            attribute_schema,
            span,
            trace,
            parent: parent.map(|p| p.0.anchors),
            propagation,
            #[cfg(feature = "otap")]
            creation_fields: fields,
            entities: LocalEntities {
                trace: trace_entity,
                span: span_entity,
                id: span,
                parent: parent.map(SpanRef::span_id),
            },
        })
    }

    fn anchors(&self, address: RecordAddress) -> Anchors {
        Anchors {
            span: self.span,
            trace: self.trace,
            start: address,
            root: self.parent.map_or(address, |p| p.root),
        }
    }

    pub(crate) fn write_refs(&self, address: RecordAddress, out: &mut Vec<u8>) -> io::Result<()> {
        self.anchors(address).write_membership(out)?;
        if let Some(parent) = self.parent {
            write!(
                out,
                ",{{\"{SPAN_PARENT}:{:016x}\":\"{}\"}}",
                parent.span,
                parent.start.span_start_ref()
            )?;
        }
        Ok(())
    }

    pub(crate) fn has_parent(&self) -> bool {
        self.parent.is_some()
    }

    pub(crate) fn accepted(&self, address: RecordAddress) -> SpanRef {
        self.anchors(address)
            .reference(self.entities.parent, self.propagation.clone())
    }
}

impl Context {
    /// Continue a root span from the **same recording** on this base context.
    /// `start` must be the accepted local record for `ids`. A W3C trace ID
    /// alone cannot identify that record. This does not transfer a close right.
    pub fn with_recorded_root(
        self,
        ids: crate::OtelSpanIds,
        start: RecordAddress,
        propagation: TracePropagation,
    ) -> Self {
        let anchors = Anchors {
            trace: ids.trace_id,
            span: ids.span_id,
            start,
            root: start,
        };
        self.for_span(Some(anchors.reference(None, propagation)))
    }
}

/// The single local lifecycle owner returned by `span!`.
#[must_use = "dropping the span closes it"]
pub struct Span {
    context: Context,
    original_roles: Option<crate::context::Bindings>,
    entities: Option<LocalEntities>,
}

/// A synchronous span. Restore the caller before closing the owned span.
/// Do not carry this guard across `.await`; instrument the future instead.
#[must_use = "bind the guard to a local variable to keep the span active"]
pub struct EnteredSpan {
    scope: crate::Entered,
    span: Span,
}

impl EnteredSpan {
    #[doc(hidden)]
    pub fn __end_with(self, emit: impl FnOnce()) {
        drop(self.scope);
        self.span.__end_with(emit);
    }

    /// Leave the scope, record the result on `SPAN_END` and return it unchanged.
    /// Pass the whole result: `guard.finish(work())`, not `guard.finish(work()?)`.
    pub fn finish<T, E: ErrorSource<K>, K>(self, result: Result<T, E>) -> Result<T, E> {
        drop(self.scope);
        self.span.finish(result)
    }
}

impl Span {
    /// Add a role to work inside this span. Both endpoints retain the roles
    /// present at creation. Invalid associations are diagnosed and skipped.
    pub fn with<'a>(
        self,
        role: crate::Attribute<EntityHandle>,
        entity: impl Into<crate::ContextEntity<'a>>,
    ) -> Self {
        match role.context(entity) {
            Ok(binding) => self.with_binding(binding),
            Err(error) => {
                crate::process::context_error(error);
                self
            }
        }
    }

    /// Like [`Span::with`], but reuse an already validated and encoded role.
    pub fn with_binding(mut self, binding: crate::EntityContext) -> Self {
        self.original_roles
            .get_or_insert_with(|| self.context.bindings.clone());
        self.context.insert(binding);
        self
    }

    /// Enter until the guard drops, then end this span exactly once.
    pub fn enter(self) -> EnteredSpan {
        EnteredSpan {
            scope: self.context.clone().enter(),
            span: self,
        }
    }

    /// Export the already accepted definition without transferring lifecycle
    /// ownership. `guid` identifies this process execution, not the peer.
    pub fn export(&self, guid: NonZeroU128) -> Option<crate::GlobalEntityRef> {
        Some(crate::GlobalEntityRef::new(
            crate::GlobalRecordRef {
                guid,
                record: self.context.span()?.start(),
            },
            self.entity()?.payload.key.clone(),
        ))
    }

    pub(crate) fn new(
        base: Context,
        reference: Option<SpanRef>,
        entities: Option<LocalEntities>,
    ) -> Self {
        let mut context = base.for_span(reference);
        if context.span().is_some() {
            context.trace_entity = entities.as_ref().map(|e| e.trace.clone());
        }
        Self {
            context,
            original_roles: None,
            entities,
        }
    }

    pub fn trace(&self) -> Option<&Trace> {
        Some(&self.entities.as_ref()?.trace)
    }
    pub fn span_id(&self) -> Option<NonZeroU64> {
        Some(self.entities.as_ref()?.id)
    }
    pub fn parent_span_id(&self) -> Option<NonZeroU64> {
        self.entities.as_ref()?.parent
    }
    pub fn entity(&self) -> Option<&EntityHandle> {
        Some(&self.entities.as_ref()?.span)
    }

    pub fn context(&self) -> &Context {
        &self.context
    }

    /// Change the owner's effective values for subsequent children and transfers.
    /// Previously detached contexts and the span's creation record remain unchanged.
    #[allow(unsafe_code)] // linkme callsite registration
    pub fn set_propagation(&mut self, state: TracePropagation) {
        self.context.set_propagation(state);
        if self.context.span().is_some() {
            self.in_scope(|| {
                let state = self.context.propagation();
                let flags = format!("{:02x}", state.flags);
                let header = state.tracestate.as_ref().map_or("", crate::TraceState::as_str);
                crate::__private::report(crate::__record!(crate; [crate::schema::log_kind::SPAN_AMEND];
                    "set trace flags to {} and tracestate to '{}'", crate::schema::trace_flags = flags.as_str(), crate::schema::trace_state = header));
            });
        }
    }

    /// Keep a reference for an event on this or another thread.
    pub fn reference(&self) -> Option<SpanRef> {
        self.context.span().cloned()
    }

    pub fn in_scope<R>(&self, f: impl FnOnce() -> R) -> R {
        self.context.in_scope(f)
    }

    /// Close now rather than at the end of the Rust scope.
    pub fn end(self) {
        drop(self);
    }

    #[doc(hidden)]
    pub fn __end_with(mut self, emit: impl FnOnce()) {
        self.close(emit);
    }

    /// Close with the returned result, without inspecting or formatting the success value.
    pub fn finish<T, E: ErrorSource<K>, K>(mut self, result: Result<T, E>) -> Result<T, E> {
        self.close(|| result_event(&result));
        result
    }

    fn close(&mut self, emit: impl FnOnce()) {
        if self.context.span().is_some() {
            let mut context = std::mem::take(&mut self.context);
            if let Some(original) = self.original_roles.take() {
                context.bindings = original;
            }
            context.in_scope(emit);
        }
    }

    /// Transfer the single close right and span anchors, without exporting
    /// thread-local application entities. Dropping `self` no longer closes it.
    pub fn into_owner(mut self) -> SpanOwner {
        SpanOwner(self.context.take_span())
    }
}

impl StructuredValue for Span {
    fn encode(&self, out: &mut dyn ValueWriter) -> io::Result<()> {
        out.entity(
            self.entity()
                .ok_or_else(|| io::Error::other("span identity unavailable"))?,
        )
    }
    fn __borrow(&self) -> Value<'_> {
        self.entity().map_or(Value::Structured(self), Value::Entity)
    }
}

impl Drop for Span {
    fn drop(&mut self) {
        self.close(end_event);
    }
}

/// A movable, non-cloneable lifecycle owner. On activation the destination
/// thread supplies the baggage; the span and trace anchors remain unchanged.
#[must_use = "dropping the owner closes the span"]
pub struct SpanOwner(Option<SpanRef>);

impl SpanOwner {
    #[doc(hidden)]
    pub fn __end_with(mut self, emit: impl FnOnce()) {
        self.close(emit);
    }

    pub fn reference(&self) -> Option<SpanRef> {
        self.0.clone()
    }
    pub fn in_scope<R>(&self, f: impl FnOnce() -> R) -> R {
        Context::current().for_span(self.reference()).in_scope(f)
    }
    pub fn end(self) {
        drop(self);
    }
    /// Finish on the destination thread with its current baggage.
    pub fn finish<T, E: ErrorSource<K>, K>(mut self, result: Result<T, E>) -> Result<T, E> {
        self.close(|| result_event(&result));
        result
    }

    fn close(&mut self, emit: impl FnOnce()) {
        if let Some(span) = self.0.take() {
            Context::current().for_span(Some(span)).in_scope(emit);
        }
    }
}

impl Drop for SpanOwner {
    fn drop(&mut self) {
        self.close(end_event);
    }
}

#[allow(unsafe_code)] // linkme callsite registration
fn end_event() {
    crate::__private::report(
        crate::__record!(crate; [crate::schema::log_kind::SPAN_END]; "span ended"),
    );
}

#[allow(unsafe_code)] // linkme callsite registration
fn result_event<T, E: ErrorSource<K>, K>(result: &Result<T, E>) {
    crate::__private::report(crate::__record!(crate; [crate::schema::log_kind::SPAN_END];
        "span ended: {}", crate::schema::span_outcome = result));
}
