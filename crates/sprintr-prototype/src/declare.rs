// SPDX-License-Identifier: Apache-2.0

use crate::__private::{BorrowedArgument, Unsigned, unsigned};
use crate::{
    EntityHandle, IdScope, InstrumentKind, RelationDefinition, RelationKind, RelationType,
    Temporality,
};
use std::io;
use std::marker::PhantomData;

/// Metadata shared by attribute and entity relation declarations.
#[doc(hidden)]
#[derive(Debug)]
pub struct RelationMeta {
    pub(crate) name: &'static str,
    kind: RelationKind,
    value_type: DeclaredType,
    anonymous: bool,
    pub(crate) identity: Option<NamedIdentity>,
    pub(crate) description: &'static str,
}

#[derive(Debug)]
pub(crate) struct NamedIdentity {
    pub within: Option<&'static RelationMeta>,
    pub keys: &'static [&'static RelationMeta],
}

#[derive(Debug)]
enum DeclaredType {
    Literal(RelationType),
    Entity(&'static RelationMeta),
    Measurement(
        RelationType,
        InstrumentKind,
        &'static str,
        Option<Temporality>,
    ),
}

impl RelationMeta {
    pub const fn __metric(
        name: &'static str,
        description: &'static str,
        ty: RelationType,
        instrument: InstrumentKind,
        unit: &'static str,
        temporality: Option<Temporality>,
    ) -> Self {
        Self {
            name,
            kind: RelationKind::Metric,
            value_type: DeclaredType::Measurement(ty, instrument, unit, temporality),
            anonymous: false,
            identity: None,
            description,
        }
    }

    #[doc(hidden)]
    pub const fn __new(
        name: &'static str,
        kind: RelationKind,
        value_type: RelationType,
        anonymous: bool,
        description: &'static str,
    ) -> Self {
        Self {
            name,
            kind,
            value_type: DeclaredType::Literal(value_type),
            anonymous,
            identity: None,
            description,
        }
    }

    #[doc(hidden)]
    pub const fn __entity_attribute(
        name: &'static str,
        desc: &'static str,
        target: &'static RelationMeta,
    ) -> Self {
        Self {
            name,
            kind: RelationKind::Attribute,
            value_type: DeclaredType::Entity(target),
            anonymous: false,
            identity: None,
            description: desc,
        }
    }

    pub(crate) fn definition(
        &self,
        mut recorded_name: impl FnMut(&'static RelationMeta) -> Result<String, String>,
    ) -> Result<RelationDefinition, String> {
        let mut id_keys = Vec::new();
        if let Some(layout) = &self.identity {
            for key in layout.keys {
                let name = recorded_name(key)?;
                if id_keys.contains(&name) {
                    return Err(format!(
                        "duplicate ID attribute {name:?} on {:?}",
                        self.name
                    ));
                }
                id_keys.push(name);
            }
        }
        let (value_type, instrument, unit, temporality) = match &self.value_type {
            DeclaredType::Literal(ty) => (ty.clone(), None, None, None),
            DeclaredType::Entity(target) => (
                RelationType::Entity(recorded_name(target)?),
                None,
                None,
                None,
            ),
            DeclaredType::Measurement(ty, kind, unit, temporality) => {
                (ty.clone(), Some(*kind), Some((*unit).into()), *temporality)
            }
        };
        Ok(RelationDefinition {
            kind: self.kind,
            value_type,
            instrument,
            unit,
            temporality,
            desc: self.description.into(),
            anonymous: self.anonymous,
            id_scope: self.identity.as_ref().map(|i| {
                if i.within.is_some() {
                    IdScope::Local
                } else {
                    IdScope::Global
                }
            }),
            id_keys,
            scope_entity_type: self
                .identity
                .as_ref()
                .and_then(|i| i.within)
                .map(recorded_name)
                .transpose()?,
        })
    }

    #[doc(hidden)]
    pub const fn __named(
        name: &'static str,
        desc: &'static str,
        within: Option<&'static RelationMeta>,
        keys: &'static [&'static RelationMeta],
    ) -> Self {
        Self {
            name,
            kind: RelationKind::Entity,
            value_type: DeclaredType::Literal(RelationType::Object),
            anonymous: false,
            description: desc,
            identity: Some(NamedIdentity { within, keys }),
        }
    }

    pub(crate) fn kind_name(&self) -> &'static str {
        match self.kind {
            RelationKind::Attribute => "attribute",
            RelationKind::Entity => "entity",
            RelationKind::Metric => "metric",
        }
    }
}

/// A typed attribute declared with [`crate::attributes!`].
///
/// Positional arguments support `str`, `u64`, and `entity(relation)`; `[u64]` describes stack metadata.
pub struct Attribute<T: ?Sized> {
    meta: &'static RelationMeta,
    label: &'static [u8],
    reference: &'static [u8],
    // The static declaration accepts T; it never owns a thread-local value.
    value_type: PhantomData<fn(&T)>,
}

// Copies must still resolve to the original declaration in the catalog.
impl<T: ?Sized> Copy for Attribute<T> {}
impl<T: ?Sized> Clone for Attribute<T> {
    fn clone(&self) -> Self {
        *self
    }
}

/// Measurement slots can be used in statements, but never as context or ID keys.
pub struct Measurement<T>(PhantomData<T>);

/// A single reading paired with its statically declared instrument.
/// Use `..readings` after `;` to import a set of readings on an event.
#[derive(Clone, Copy)]
pub struct Reading {
    pub(crate) instrument: &'static RelationMeta,
    pub(crate) value: BorrowedArgument<'static>,
}

macro_rules! reading {
    ($ty:ty) => {
        impl Attribute<Measurement<$ty>> {
            pub fn read(&self, value: $ty) -> Reading {
                Reading {
                    instrument: self.meta,
                    value: self.__value(&value),
                }
            }
        }
    };
}

reading!(u64);
reading!(i64);
reading!(f64);

impl Attribute<Measurement<u64>> {
    #[doc(hidden)]
    pub fn __value(&self, value: &u64) -> BorrowedArgument<'static> {
        BorrowedArgument::Unsigned(*value)
    }

    #[doc(hidden)]
    pub fn __hex_value(&self, value: &u64) -> BorrowedArgument<'static> {
        self.__value(value)
    }
}

impl Attribute<Measurement<i64>> {
    #[doc(hidden)]
    pub fn __value(&self, value: &i64) -> BorrowedArgument<'static> {
        BorrowedArgument::Signed(*value)
    }
}

impl Attribute<Measurement<f64>> {
    #[doc(hidden)]
    pub fn __value(&self, value: &f64) -> BorrowedArgument<'static> {
        if !value.is_finite() {
            return BorrowedArgument::InvalidMeasurement("non-finite measurement");
        }
        if *value < 0.0
            && matches!(
                self.meta.value_type,
                DeclaredType::Measurement(_, InstrumentKind::Counter, ..)
            )
        {
            return BorrowedArgument::InvalidMeasurement("negative counter measurement");
        }
        BorrowedArgument::Double(*value)
    }
}

/// One typed binding owned by a span start, distinct from a positional argument.
pub struct SpanAttribute(
    pub(crate) &'static RelationMeta,
    pub(crate) serde_json::Value,
);

impl Attribute<[String]> {
    pub fn bind(&'static self, value: &[String]) -> SpanAttribute {
        SpanAttribute(self.meta, serde_json::json!(value))
    }
}

impl<T: ?Sized> Attribute<T> {
    #[doc(hidden)]
    pub const fn __new(
        meta: &'static RelationMeta,
        label: &'static [u8],
        reference: &'static [u8],
    ) -> Self {
        Self {
            meta,
            label,
            reference,
            value_type: PhantomData,
        }
    }

    /// The declared name; a collision may record it under another name.
    pub const fn name(&self) -> &'static str {
        self.meta.name
    }

    pub const fn description(&self) -> &'static str {
        self.meta.description
    }

    #[doc(hidden)]
    pub const fn __meta(&self) -> &'static RelationMeta {
        self.meta
    }

    #[doc(hidden)]
    pub const fn __label(&self) -> &'static [u8] {
        self.label
    }

    #[doc(hidden)]
    pub const fn __reference(&self) -> &'static [u8] {
        self.reference
    }
}

impl Attribute<str> {
    pub fn bind(&'static self, value: impl Into<String>) -> SpanAttribute {
        SpanAttribute(self.meta, serde_json::Value::String(value.into()))
    }

    #[doc(hidden)]
    pub const fn __id_key(&'static self) -> &'static RelationMeta {
        self.__meta()
    }

    #[doc(hidden)]
    pub fn __value<'a, V: AsRef<str> + ?Sized>(&self, value: &'a V) -> BorrowedArgument<'a> {
        BorrowedArgument::String(value.as_ref())
    }

    #[doc(hidden)]
    pub fn __string_value<'a, V: AsRef<str> + ?Sized>(&self, value: &'a V) -> BorrowedArgument<'a> {
        self.__value(value)
    }
}

impl Attribute<u64> {
    pub fn bind(&'static self, value: u64) -> SpanAttribute {
        SpanAttribute(self.meta, value.into())
    }

    #[doc(hidden)]
    pub const fn __id_key(&'static self) -> &'static RelationMeta {
        self.__meta()
    }

    #[doc(hidden)]
    pub fn __value<V: Unsigned + ?Sized>(&self, value: &V) -> BorrowedArgument<'static> {
        BorrowedArgument::Unsigned(unsigned(value))
    }

    #[doc(hidden)]
    pub fn __hex_value<V: Unsigned + ?Sized>(&self, value: &V) -> BorrowedArgument<'static> {
        self.__value(value)
    }
}

impl Attribute<EntityHandle> {
    #[doc(hidden)]
    pub fn __value<'a>(&'static self, handle: &'a impl EntityArgument) -> BorrowedArgument<'a> {
        handle.with_role(self)
    }

    pub(crate) fn check<'a>(&self, handle: &'a EntityHandle) -> io::Result<&'a EntityHandle> {
        self.check_relation(handle.relation)?;
        Ok(handle)
    }

    pub(crate) fn target_relation(&self) -> io::Result<usize> {
        let DeclaredType::Entity(target) = self.meta.value_type else {
            return Err(io::Error::other("expected an entity-valued attribute"));
        };
        crate::runtime::runtime()
            .relation(target)
            .map_err(io::Error::other)
    }

    pub(crate) fn check_relation(&self, actual: usize) -> io::Result<()> {
        let runtime = crate::runtime::runtime();
        let expected = self.target_relation()?;
        if expected != actual {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "attribute {:?} expects an entity of {:?}, got {:?}",
                    self.name(),
                    runtime.definitions[expected].name,
                    runtime.definitions[actual].name
                ),
            ));
        }
        Ok(())
    }

    pub(crate) fn check_published(&self, reference: &crate::GlobalEntityRef) -> io::Result<usize> {
        let relation = self.target_relation()?;
        let expected = &crate::runtime::runtime().definitions[relation].name;
        if expected == crate::RECORD {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "log.record requires a record address, not a definition",
            ));
        }
        if reference
            .key
            .split_once(':')
            .is_none_or(|(name, id)| name != expected || id.is_empty())
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "attribute {:?} expects a published definition of {expected:?}",
                    self.name()
                ),
            ));
        }
        Ok(relation)
    }
}

#[doc(hidden)]
pub trait EntityArgument {
    fn with_role(&self, role: &'static Attribute<EntityHandle>) -> BorrowedArgument<'_>;
}
impl EntityArgument for EntityHandle {
    fn with_role(&self, role: &'static Attribute<EntityHandle>) -> BorrowedArgument<'_> {
        BorrowedArgument::EntityArgument(role, self)
    }
}
impl EntityArgument for crate::GlobalEntityRef {
    fn with_role(&self, role: &'static Attribute<EntityHandle>) -> BorrowedArgument<'_> {
        BorrowedArgument::GlobalEntity(role, self)
    }
}
impl<T: EntityArgument + ?Sized> EntityArgument for &T {
    fn with_role(&self, role: &'static Attribute<EntityHandle>) -> BorrowedArgument<'_> {
        (**self).with_role(role)
    }
}

/// An entity relation declared with [`crate::entities!`].
pub struct Entity<const ANONYMOUS: bool = false, const LOCAL: bool = false> {
    meta: RelationMeta,
}

impl<const ANONYMOUS: bool, const LOCAL: bool> Entity<ANONYMOUS, LOCAL> {
    #[doc(hidden)]
    pub const fn __new(meta: RelationMeta) -> Self {
        Self { meta }
    }

    /// The declared name; a collision may record it under another name.
    pub const fn name(&self) -> &'static str {
        self.meta.name
    }

    pub const fn description(&self) -> &'static str {
        self.meta.description
    }

    #[doc(hidden)]
    pub const fn __meta(&'static self) -> &'static RelationMeta {
        &self.meta
    }

    #[doc(hidden)]
    pub const fn __scope_type(&'static self) -> &'static RelationMeta {
        self.__meta()
    }
}

/// A statically named entity, such as `log.level:INFO`.
pub struct Named {
    relation: &'static Entity,
    name: &'static str,
    description: &'static str,
    fragment: &'static [u8],
}

impl Named {
    #[doc(hidden)]
    pub const fn __new(
        relation: &'static Entity,
        name: &'static str,
        description: &'static str,
        fragment: &'static [u8],
    ) -> Self {
        Self {
            relation,
            name,
            description,
            fragment,
        }
    }

    pub const fn relation(&self) -> &'static Entity {
        self.relation
    }

    pub const fn name(&self) -> &'static str {
        self.name
    }

    pub const fn description(&self) -> &'static str {
        self.description
    }

    /// The template `attrs` member, such as `"log.level":"INFO"`.
    #[doc(hidden)]
    pub const fn __fragment(&self) -> &'static [u8] {
        self.fragment
    }
}

/// One link-time registration emitted by the declarators.
#[doc(hidden)]
pub enum Declaration {
    Relation(&'static RelationMeta),
    Named(&'static Named),
}
