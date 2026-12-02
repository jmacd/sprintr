// SPDX-License-Identifier: Apache-2.0

use super::{
    Argument, Definition, FormatError, GlobalRecordRef, IdScope, Message, RECORD, RELATION,
    RelationType, Renderer, SOURCE, STATEMENT, StatementTemplate, THREAD,
    reference::{self, Target},
};
use serde::Serialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    num::NonZeroU128,
};

/// One entity's membership in one event. An event can both define and
/// reference an entity, or mention it in several roles. It is still one member.
#[derive(Debug, Serialize)]
pub struct EntityMembership {
    /// Execution namespace for process-local identities; absent for globally qualified keys.
    pub scope: Option<String>,
    pub key: String,
    pub defined: bool,
    pub roles: BTreeSet<String>,
}

struct Uses<'a> {
    reader: &'a Renderer,
    guid: NonZeroU128,
    uses: BTreeMap<String, EntityMembership>,
}

fn span_key(trace: std::num::NonZeroU128, span: std::num::NonZeroU64) -> String {
    format!("span:[[\"{trace:032x}\"],[\"{span:016x}\"]]")
}

impl Uses<'_> {
    fn global(&self, key: &str) -> bool {
        let Some((mut name, _)) = key.split_once(':') else {
            return false;
        };
        // A record key already includes its execution, thread and sequence.
        if name == RECORD {
            return true;
        }
        // These canonical identities can also be reconstructed from older span annotations.
        if matches!(name, "span" | "trace") && self.reader.relation(name).is_none() {
            return true;
        }
        while let Some(def) = self.reader.relation(name) {
            match def.id_scope {
                Some(IdScope::Global) => return true,
                Some(IdScope::Local) => {
                    if let Some(parent) = &def.scope_entity_type {
                        name = parent;
                    } else {
                        return false;
                    }
                }
                None => return false,
            }
        }
        false
    }

    fn add(&mut self, key: String, role: Option<&str>) {
        if !self.uses.contains_key(&key) {
            let scope = (!self.global(&key)).then(|| format!("{:032x}", self.guid));
            self.uses.insert(
                key.clone(),
                EntityMembership {
                    key: key.clone(),
                    scope,
                    defined: false,
                    roles: BTreeSet::new(),
                },
            );
        }
        let m = self.uses.get_mut(&key).expect("inserted membership");
        if let Some(role) = role {
            m.roles.insert(role.to_owned());
        } else {
            m.defined = true;
        }
    }

    fn relation(&mut self, name: &str) {
        if name != RELATION {
            self.add(format!("{RELATION}:{name}"), Some("schema"));
        }
    }

    fn target(&mut self, target: Target, role: &str) {
        match target {
            Target::Definition { key, .. } => self.add(key, Some(role)),
            Target::Exception(e) => self.add(format!("exception:{}", e.id), Some(role)),
            Target::GlobalRecord(r) => self.add(format!("{RECORD}:{r}"), Some(role)),
            Target::SpanStart(record) => {
                self.add(
                    format!(
                        "{RECORD}:{}",
                        GlobalRecordRef {
                            guid: self.guid,
                            record
                        }
                    ),
                    Some(role),
                );
                if let Some(s) = self.reader.span_start(record) {
                    self.add(span_key(s.root.id, s.current.id), Some(role));
                }
            }
            Target::Argument(_) => (), // Local back-edge: any identity labeling its target is in refs.
        }
    }

    fn argument(&mut self, arg: &Argument, role: &str) -> Result<(), FormatError> {
        match arg {
            Argument::Reference { target } => self.target(reference::parse(target)?, role),
            Argument::Array(v) => {
                for child in v {
                    self.argument(child, role)?;
                }
            }
            Argument::Object(v) => {
                for child in v.values() {
                    self.argument(child, role)?;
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
            self.target(t, "definition value");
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
        guid: NonZeroU128,
        event: &Message,
    ) -> Result<Vec<EntityMembership>, FormatError> {
        let id = event
            .attrs
            .get(STATEMENT)
            .ok_or_else(|| FormatError("missing statement".into()))?;
        let t = self
            .statement(*id)
            .ok_or_else(|| FormatError(format!("unknown statement {id}")))?;
        let mut u = Uses {
            reader: self,
            guid,
            uses: BTreeMap::new(),
        };
        for r in event.attrs.keys() {
            u.relation(r);
        }
        u.relation(super::STACK);
        u.add(format!("{STATEMENT}:{id}"), Some("statement"));
        u.template(t);
        if let Some(record) = event.address()? {
            u.add(format!("{THREAD}:{}", record.thread()), Some("thread"));
            u.add(
                format!("{RECORD}:{}", GlobalRecordRef { guid, record }),
                None,
            );
        }
        for pc in &event.stack {
            u.add(format!("{SOURCE}:{pc}"), Some("log.stack"));
        }
        for (role, r) in &event.context {
            u.relation(role);
            u.add(r.entity.clone(), Some(role));
        }
        for (key, def) in &event.defs {
            u.add(key.clone(), None);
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
                u.target(reference::parse(target)?, role);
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
                u.target(Target::GlobalRecord(GlobalRecordRef { guid, record }), name);
                continue;
            }
            if suffix.is_none()
                && let Target::Argument(tokens) = reference::parse(path)?
                && let Some(Argument::Reference { target }) = Argument::at(&event.args, &tokens)
            {
                u.target(reference::parse(target)?, name);
            }
            if suffix.is_some() {
                if self.relation(name).is_some_and(|r| r.anonymous)
                    && let Target::Argument(tokens) = reference::parse(path)?
                    && matches!(
                        Argument::at(&event.args, &tokens),
                        Some(Argument::Object(_))
                    )
                {
                    u.add(k.clone(), None);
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
            u.add(span, Some(super::SPAN_START));
            u.add(trace, Some(super::TRACE_START));
            if let Some(p) = s.parent {
                u.add(span_key(s.root.id, p.id), Some(super::SPAN_PARENT));
            }
        }
        Ok(u.uses.into_values().collect())
    }
}
