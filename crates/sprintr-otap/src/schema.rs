// SPDX-License-Identifier: Apache-2.0

//! The attributes actually visible to an OTLP consumer, independent of the
//! named bindings that the statement catalog uses for replay.

/// (Recorded key, Weaver attribute type, description).
pub type Field = (&'static str, &'static str, &'static str);

pub const LOG: [Field; 5] = [
    ("log.record", "int", "Sequence on the emitting thread."),
    ("log.statement", "int", "Recorded statement number."),
    (
        "log.stack",
        "int[]",
        "Caller program counters in capture order.",
    ),
    (
        sprintr_prototype::otap::DEFINITION_NAMESPACE,
        "template[any]",
        "One definition first published by this record; the suffix is its key.",
    ),
    (
        sprintr_prototype::otap::CONTEXT_NAMESPACE,
        "template[any]",
        "One entity reference in the active context; the suffix is the declared role.",
    ),
];
pub const RESOURCE: Field = (
    "log.guid",
    "string",
    "Execution GUID in lowercase hexadecimal.",
);
pub const SCOPE: Field = ("log.thread", "int", "Native thread identifier.");

pub(crate) const KEYS: [&str; 3] = {
    let [record, statement, stack, _, _] = LOG;
    [record.0, statement.0, stack.0]
};

/// The same physical key can be a string at one site and an integer at
/// another. Only give it a narrower Weaver type when the linked sites agree.
pub fn argument_fields(
    catalog: &sprintr_prototype::schema::Catalog,
) -> Vec<(String, &'static str)> {
    use sprintr_prototype::{RelationType, schema::SiteKind};
    let mut types = Vec::new();
    for site in &catalog.sites {
        if site.descriptor.kind != SiteKind::Statement {
            continue;
        }
        for (i, slot) in site.descriptor.arguments.iter().enumerate() {
            let ty = match slot.wire_type {
                Some(RelationType::String) => "string",
                Some(RelationType::U64 | RelationType::I64) => "int",
                Some(RelationType::F64) => "double",
                _ => "any",
            };
            if let Some(known) = types.get_mut(i) {
                if *known != ty {
                    *known = "any";
                }
            } else {
                types.push(ty);
            }
        }
    }
    types
        .into_iter()
        .enumerate()
        .map(|(i, ty)| (sprintr_prototype::otap::otap_arg_key(i), ty))
        .collect()
}
