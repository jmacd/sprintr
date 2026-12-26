// SPDX-License-Identifier: Apache-2.0

use super::{
    Argument, Definition, FormatError, GlobalRecordRef, IdScope, Message, RECORD, RELATION,
    RecordAddress, RelationDefinition, RelationType, Renderer, SOURCE, STATEMENT,
    StatementTemplate, THREAD,
    reference::{self, Target},
};
use serde::Serialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    num::NonZeroU128,
};

/// An execution identity from the recording, or a recording-local namespace
/// when no process identifier was supplied. Only the former matches RPC or
/// other externally propagated addresses.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum RecordingScope {
    Execution(NonZeroU128),
    File(u128),
}

impl From<NonZeroU128> for RecordingScope {
    fn from(guid: NonZeroU128) -> Self {
        Self::Execution(guid)
    }
}

impl RecordingScope {
    pub fn namespace(self) -> String {
        match self {
            Self::Execution(id) => format!("{id:032x}"),
            Self::File(hash) => format!("file:{hash:032x}"),
        }
    }

    pub fn address(self, record: RecordAddress) -> String {
        match self {
            Self::Execution(guid) => GlobalRecordRef { guid, record }.to_string(),
            Self::File(hash) => format!(
                "#/recording/{hash:032x}/log.thread/{}/log.record/{}",
                record.thread(),
                record.sequence()
            ),
        }
    }
}

/// One entity's membership in one event. An event can both define and
/// reference an entity, or mention it in several roles. It is still one member.
#[derive(Debug, Serialize)]
pub struct EntityMembership {
    /// Execution namespace for process-local identities; absent for globally qualified keys.
    pub scope: Option<String>,
    pub key: String,
    pub defined: bool,
    /// Direct argument, bound context, or subject of this record. Schema,
    /// definition dependencies and inherited identity scopes remain indexed.
    pub direct: bool,
    /// The enclosing identity, if this entity is scoped by another entity.
    pub enclosing_key: Option<String>,
    pub roles: BTreeSet<String>,
    /// Exact definition records named by references, not all known definitions of the entity.
    pub definition_origins: BTreeSet<String>,
}

struct Uses<'a> {
    reader: &'a Renderer,
    scope: RecordingScope,
    record: Option<RecordAddress>,
    uses: BTreeMap<(Option<String>, String), EntityMembership>,
}

fn span_key(trace: std::num::NonZeroU128, span: std::num::NonZeroU64) -> String {
    crate::OtelSpanIds {
        trace_id: trace,
        span_id: span,
    }
    .span_key()
}

impl RelationDefinition {
    /// Whether an entity of this relation has an execution-independent key.
    /// Index readers may have the declarations without a stream of Messages.
    pub fn global_identity<'a>(
        mut name: &'a str,
        relations: &'a BTreeMap<String, Self>,
    ) -> Result<bool, FormatError> {
        // A record key already includes its execution, thread and sequence.
        if name == RECORD {
            return Ok(true);
        }
        // These canonical identities can also be reconstructed from older span annotations.
        if matches!(name, "span" | "trace") && !relations.contains_key(name) {
            return Ok(true);
        }
        for _ in 0..=relations.len() {
            let Some(def) = relations.get(name) else {
                return Ok(false);
            };
            match (def.id_scope, def.scope_entity_type.as_deref()) {
                (Some(IdScope::Global), _) => return Ok(true),
                (Some(IdScope::Local), Some(parent)) => name = parent,
                _ => return Ok(false),
            }
        }
        Err(FormatError(format!("cycle in entity scope at {name:?}")))
    }
}

impl Uses<'_> {
    fn add(&mut self, key: String, role: Option<&str>) -> &mut EntityMembership {
        self.add_from(self.scope, key, role)
    }

    fn add_from(
        &mut self,
        namespace: RecordingScope,
        key: String,
        role: Option<&str>,
    ) -> &mut EntityMembership {
        let global = key.split_once(':').is_some_and(|(name, _)| {
            RelationDefinition::global_identity(name, &self.reader.relations)
                .expect("validated entity scopes")
        });
        let scope = (!global).then(|| namespace.namespace());
        let m = self
            .uses
            .entry((scope.clone(), key.clone()))
            .or_insert_with(|| EntityMembership {
                scope,
                key,
                defined: false,
                direct: false,
                enclosing_key: None,
                roles: BTreeSet::new(),
                definition_origins: BTreeSet::new(),
            });
        if let Some(role) = role {
            m.roles.insert(role.to_owned());
        } else {
            m.defined = true;
        }
        m
    }

    fn reference(
        &mut self,
        key: String,
        role: &str,
        origin: Option<(RecordingScope, RecordAddress)>,
    ) -> &mut EntityMembership {
        let m = self.add_from(origin.map_or(self.scope, |r| r.0), key, Some(role));
        if let Some((scope, record)) = origin {
            m.definition_origins.insert(scope.address(record));
        }
        m
    }

    fn local(&self, record: RecordAddress) -> (RecordingScope, RecordAddress) {
        (self.scope, record)
    }

    fn relation(&mut self, name: &str) {
        if name != RELATION {
            self.add(format!("{RELATION}:{name}"), Some("schema"));
        }
    }

    fn target(&mut self, target: Target, role: &str, direct: bool) {
        let m = match target {
            Target::Definition { key, sequence } => {
                let origin = self.record.map(|r| {
                    self.local(
                        RecordAddress::new(r.thread(), sequence.unwrap_or(r.sequence()))
                            .expect("record thread is nonzero"),
                    )
                });
                self.reference(key, role, origin)
            }
            Target::Exception(e) => self.reference(
                format!("exception:{}", e.id),
                role,
                e.origin.map(|r| self.local(r)),
            ),
            Target::GlobalRecord(r) => self.reference(
                format!("{RECORD}:{r}"),
                role,
                Some((r.guid.into(), r.record)),
            ),
            Target::GlobalEntity(e) => {
                self.reference(e.key, role, Some((e.origin.guid.into(), e.origin.record)))
            }
            Target::SpanStart(record) => {
                let address = self.local(record);
                let record_key = format!("{RECORD}:{}", self.scope.address(record));
                if let Some(s) = self.reader.span_start(record) {
                    self.add(record_key, Some(role));
                    self.reference(span_key(s.root.id, s.current.id), role, Some(address))
                } else {
                    self.add(record_key, Some(role))
                }
            }
            Target::Argument(_) => return, // A local back-edge's identity is in refs.
        };
        m.direct |= direct;
    }

    fn argument(&mut self, arg: &Argument, role: &str) -> Result<(), FormatError> {
        match arg {
            Argument::Reference { target } => self.target(reference::parse(target)?, role, true),
            Argument::Array(v) => {
                for (i, child) in v.iter().enumerate() {
                    self.argument(child, &format!("{role}/{i}"))?;
                }
            }
            Argument::Object(v) => {
                for (k, child) in v {
                    let mut path = format!("{role}/");
                    reference::push_pointer_token(&mut path, k);
                    self.argument(child, &path)?;
                }
            }
            _ => (),
        }
        Ok(())
    }

    fn entity_object(&mut self, obj: &serde_json::Map<String, serde_json::Value>) {
        // Arbitrary user payloads may also contain non-sprintr JSON references.
        if obj.len() == 1
            && let Some(s) = obj.get("$ref").and_then(|v| v.as_str())
            && let Ok(t) = reference::parse(s)
        {
            self.target(t, "definition value", false);
        } else {
            for child in obj.values() {
                self.entity_value(child);
            }
        }
    }

    fn entity_value(&mut self, v: &serde_json::Value) {
        match v {
            serde_json::Value::Object(obj) => self.entity_object(obj),
            serde_json::Value::Array(a) => {
                for child in a {
                    self.entity_value(child);
                }
            }
            _ => (),
        }
    }

    fn template(&mut self, t: &StatementTemplate) {
        for (name, value) in &t.attrs {
            self.relation(name);
            self.add(format!("{name}:{value}"), Some(name));
        }
        for (name, _) in t.refs.iter().flatten() {
            self.relation(name);
        }
    }
}

impl Renderer {
    /// List direct definitions and references, including effective statement
    /// attributes and active context, in a record already accepted by this
    /// reader. A span mention uses the same qualified entity key as its definition.
    pub fn entity_memberships(
        &self,
        scope: impl Into<RecordingScope>,
        event: &Message,
    ) -> Result<Vec<EntityMembership>, FormatError> {
        let id = event
            .attrs
            .get(STATEMENT)
            .ok_or_else(|| FormatError("missing statement".into()))?;
        let t = self
            .statement(*id)
            .ok_or_else(|| FormatError(format!("unknown statement {id}")))?;
        let scope = scope.into();
        let mut u = Uses {
            reader: self,
            scope,
            record: event.address()?,
            uses: BTreeMap::new(),
        };
        for r in event.attrs.keys() {
            u.relation(r);
        }
        u.relation(super::STACK);
        u.add(format!("{STATEMENT}:{id}"), Some("statement"));
        u.template(t);
        if let Some(record) = u.record {
            u.add(format!("{THREAD}:{}", record.thread()), Some("thread"));
            u.add(format!("{RECORD}:{}", scope.address(record)), None);
        }
        for pc in &event.stack {
            u.add(format!("{SOURCE}:{pc}"), Some("log.stack"));
        }
        for (role, r) in &event.context {
            u.relation(role);
            if let Some(external) = r.external()? {
                u.target(Target::GlobalEntity(external), role, true);
            } else if r.entity.starts_with("log.thread:") && r.entity.contains("#/defs/exception:")
            {
                u.target(reference::parse(&r.entity)?, role, true);
            } else {
                u.add(r.entity.clone(), Some(role)).direct = true;
            }
        }
        for (key, def) in &event.defs {
            let m = u.add(key.clone(), None);
            if key.starts_with("exception:")
                && t.attrs.get("log.kind").is_some_and(|k| k == "EXCEPTION")
            {
                m.direct = true;
            }
            if let Some((name, _)) = key.split_once(':') {
                u.relation(name);
            }
            match def {
                Definition::Relation(d) => {
                    if let RelationType::Entity(target) = &d.value_type {
                        u.relation(target);
                    }
                    for attr in &d.id_keys {
                        u.relation(attr);
                    }
                    if let Some(parent) = &d.scope_entity_type {
                        u.relation(parent);
                    }
                }
                Definition::Statement(t) => u.template(t),
                Definition::Entity(v) => u.entity_object(v),
                Definition::Encoder(_) => (),
            }
        }
        for (i, arg) in event.args.iter().enumerate() {
            u.argument(arg, &format!("args/{i}"))?;
        }
        for (role, binding) in t.refs.iter().flatten() {
            if let Some(Argument::Reference { target }) = event.args.get(binding.argument) {
                u.target(reference::parse(target)?, role, true);
            }
        }
        for (k, path) in event.refs.iter().flatten() {
            let (name, suffix) = k
                .split_once(':')
                .map_or((k.as_str(), None), |(n, id)| (n, Some(id)));
            u.relation(name);
            if matches!(
                name,
                super::SPAN_START | super::TRACE_START | super::SPAN_PARENT
            ) {
                let record = super::RecordAddress::parse_span_start_ref(path)?;
                u.add(format!("{RECORD}:{}", scope.address(record)), Some(name));
                continue;
            }
            if suffix.is_none()
                && let Target::Argument(tokens) = reference::parse(path)?
                && let Some(Argument::Reference { target }) = Argument::at(&event.args, &tokens)
            {
                u.target(reference::parse(target)?, name, true);
            }
            if suffix.is_some() {
                if self.relation(name).is_some_and(|r| r.anonymous)
                    && let Target::Argument(tokens) = reference::parse(path)?
                    && matches!(
                        Argument::at(&event.args, &tokens),
                        Some(Argument::Object(_))
                    )
                {
                    u.add(k.clone(), None).direct = true;
                } else {
                    u.add(k.clone(), Some("annotation"));
                }
            }
        }
        if let Some(s) = event.span_links()? {
            let span = span_key(s.root.id, s.current.id);
            let trace = format!("trace:[[\"{:032x}\"]]", s.root.id);
            if t.attrs.get("log.kind").is_some_and(|k| k == "SPAN_START") {
                u.add(span.clone(), None);
                if s.root.address == s.current.address {
                    u.add(trace.clone(), None);
                }
            }
            u.reference(span, super::SPAN_START, Some(u.local(s.current.address)))
                .direct = true;
            u.reference(trace, super::TRACE_START, Some(u.local(s.root.address)));
            if let Some(p) = s.parent {
                u.reference(
                    span_key(s.root.id, p.id),
                    super::SPAN_PARENT,
                    Some(u.local(p.address)),
                );
            }
        }
        u.uses
            .into_values()
            .map(|mut m| {
                if m.direct {
                    m.enclosing_key = self.enclosing_key(&m.key)?;
                }
                Ok(m)
            })
            .collect()
    }
}
