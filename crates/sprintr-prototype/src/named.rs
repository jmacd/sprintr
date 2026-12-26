// SPDX-License-Identifier: Apache-2.0

//! Typed names retain just the key path until a writer or context needs it.

use crate::{
    Attribute, ContextEntity, EntityHandle, IdentityValue, RelationType, StructuredValue, Value,
    ValueWriter,
    declare::{EntityArgument, RelationMeta},
    entity::named_handle,
};
use std::{io, marker::PhantomData, sync::OnceLock};

/// A Rust identity key and its representation in a recording.
pub trait EntityKey: Clone + Into<IdentityValue> {
    const TYPE: RelationType;
}

impl EntityKey for &str {
    const TYPE: RelationType = RelationType::String;
}
impl EntityKey for String {
    const TYPE: RelationType = RelationType::String;
}
impl EntityKey for u64 {
    const TYPE: RelationType = RelationType::U64;
}

#[doc(hidden)]
pub trait NamedSpec {
    type Key: EntityKey;
    type Parent: Parent;
}

#[doc(hidden)]
pub trait Parent: Clone {
    fn parent(&self) -> io::Result<Option<&EntityHandle>>;
}

impl Parent for () {
    fn parent(&self) -> io::Result<Option<&EntityHandle>> {
        Ok(None)
    }
}

impl<D: NamedSpec> Parent for NamedHandle<D> {
    fn parent(&self) -> io::Result<Option<&EntityHandle>> {
        self.handle().map(Some)
    }
}

/// Declaration emitted by `entities!` for a typed name.
pub struct NamedDeclaration<D> {
    meta: RelationMeta,
    marker: PhantomData<fn() -> D>,
}

impl<D> NamedDeclaration<D> {
    #[doc(hidden)]
    pub const fn __new(meta: RelationMeta) -> Self {
        Self {
            meta,
            marker: PhantomData,
        }
    }

    #[doc(hidden)]
    pub const fn __meta(&'static self) -> &'static RelationMeta {
        &self.meta
    }

    #[doc(hidden)]
    pub const fn __scope_type(&'static self) -> &'static RelationMeta {
        &self.meta
    }
}

impl<D: NamedSpec<Parent = ()>> NamedDeclaration<D> {
    pub fn named(&'static self, key: D::Key) -> NamedHandle<D> {
        NamedHandle::new(&self.meta, (), key)
    }
}

impl<D: NamedSpec> NamedDeclaration<D> {
    pub fn within<'a, P: NamedSpec>(&'static self, parent: &'a NamedHandle<P>) -> Scoped<'a, D>
    where
        D: NamedSpec<Parent = NamedHandle<P>>,
    {
        Scoped {
            meta: &self.meta,
            parent,
        }
    }
}

/// A specific parent supplies the scope for any number of local names.
pub struct Scoped<'a, D: NamedSpec> {
    meta: &'static RelationMeta,
    parent: &'a D::Parent,
}

impl<D: NamedSpec> Scoped<'_, D> {
    pub fn named(&self, key: D::Key) -> NamedHandle<D> {
        NamedHandle::new(self.meta, self.parent.clone(), key)
    }
}

/// An infallibly constructed name. The first observation prepares the
/// existing wire handle; later uses share it without encoding the key again.
pub struct NamedHandle<D: NamedSpec> {
    meta: &'static RelationMeta,
    parent: D::Parent,
    key: D::Key,
    prepared: OnceLock<io::Result<EntityHandle>>,
}

impl<D: NamedSpec> Clone for NamedHandle<D> {
    fn clone(&self) -> Self {
        Self::new(self.meta, self.parent.clone(), self.key.clone())
    }
}

impl<D: NamedSpec> NamedHandle<D> {
    fn new(meta: &'static RelationMeta, parent: D::Parent, key: D::Key) -> Self {
        Self {
            meta,
            parent,
            key,
            prepared: OnceLock::new(),
        }
    }

    fn prepare(&self) -> Result<&EntityHandle, &io::Error> {
        self.prepared
            .get_or_init(|| {
                let parent = self.parent.parent()?.map(Into::into);
                let key: IdentityValue = self.key.clone().into();
                named_handle(
                    self.meta,
                    parent,
                    key.clone(),
                    serde_json::json!({"name":key}),
                )
            })
            .as_ref()
    }

    /// Prepare an ordinary handle explicitly, for use with checked SDK APIs.
    pub fn handle(&self) -> io::Result<&EntityHandle> {
        self.prepare()
            .map_err(|e| io::Error::new(e.kind(), e.to_string()))
    }
}

impl<D: NamedSpec> StructuredValue for NamedHandle<D> {
    fn encode(&self, out: &mut dyn ValueWriter) -> io::Result<()> {
        out.entity(self.handle()?)
    }
    fn __borrow(&self) -> Value<'_> {
        self.prepare()
            .map_or(Value::Structured(self), Value::Entity)
    }
}

impl<D: NamedSpec> crate::exception::RetainedArgument for NamedHandle<D> {}

impl<D: NamedSpec> EntityArgument for NamedHandle<D> {
    fn with_role(&self, role: &'static Attribute<EntityHandle>) -> Value<'_> {
        match self.prepare() {
            Ok(handle) => handle.with_role(role),
            Err(_) => Value::Structured(self),
        }
    }
}

impl<'a, D: NamedSpec> From<&'a NamedHandle<D>> for ContextEntity<'a> {
    fn from(handle: &'a NamedHandle<D>) -> Self {
        match handle.prepare() {
            Ok(handle) => Self::Handle(handle),
            Err(error) => Self::Invalid(error),
        }
    }
}
