// SPDX-License-Identifier: Apache-2.0

//! Optional OTLP encoding metadata. These IDs do not define graph entities.

use crate::{GlobalEntityRef, GlobalRecordRef, format::FormatError};
use serde::{Deserialize, Deserializer, Serialize, Serializer, de};
use std::{
    collections::BTreeMap,
    num::{NonZeroU64, NonZeroU128},
};

macro_rules! hex_id {
    ($module:ident,$ty:ty,$int:ty,$width:literal) => {
        mod $module {
            use super::*;
            pub fn serialize<S: Serializer>(id: &$ty, s: S) -> Result<S::Ok, S::Error> {
                s.collect_str(&format_args!(concat!("{:0", stringify!($width), "x}"), id))
            }
            pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<$ty, D::Error> {
                let hex = String::deserialize(d)?;
                if hex.len() != $width
                    || !hex
                        .bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                {
                    return Err(de::Error::custom("expected a canonical lowercase OTel ID"));
                }
                <$ty>::new(<$int>::from_str_radix(&hex, 16).map_err(de::Error::custom)?)
                    .ok_or_else(|| de::Error::custom("zero OTel ID"))
            }
        }
    };
}
hex_id!(trace, NonZeroU128, u128, 32);
hex_id!(span, NonZeroU64, u64, 16);

/// W3C propagation values, independent of both entity identity and recording policy.
#[derive(Clone, Default, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TracePropagation {
    pub flags: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tracestate: Option<TraceState>,
}

/// One tracestate header. Preserve member ordering and vendor values verbatim.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(try_from = "String")]
pub struct TraceState(std::sync::Arc<str>);

impl Serialize for TraceState {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl TraceState {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for TraceState {
    type Error = FormatError;

    fn try_from(raw: String) -> Result<Self, Self::Error> {
        let invalid = || FormatError("invalid W3C tracestate".into());
        let mut keys = std::collections::BTreeSet::new();
        let key_part = |s: &str, max, tenant| {
            !s.is_empty()
                && s.len() <= max
                && (s.as_bytes()[0].is_ascii_lowercase()
                    || (tenant && s.as_bytes()[0].is_ascii_digit()))
                && s.bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"_-*/".contains(&b))
        };
        for member in raw.split(',') {
            let member = member.trim_matches([' ', '\t']);
            if member.is_empty() {
                continue;
            }
            let (k, v) = member.split_once('=').ok_or_else(invalid)?;
            let valid_key = match k.split_once('@') {
                Some((tenant, system)) => {
                    key_part(tenant, 241, true) && key_part(system, 14, false)
                }
                None => key_part(k, 256, false),
            };
            if !valid_key
                || !keys.insert(k)
                || keys.len() > 32
                || v.is_empty()
                || v.len() > 256
                || !v.bytes().all(|b| (0x20..=0x7e).contains(&b) && b != b'=')
            {
                return Err(invalid());
            }
        }
        if keys.is_empty() {
            return Err(invalid());
        }
        Ok(Self(raw.into()))
    }
}

impl std::str::FromStr for TraceState {
    type Err = FormatError;
    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        Self::try_from(raw.to_owned())
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OtelSpanIds {
    #[serde(with = "trace")]
    pub trace_id: NonZeroU128,
    #[serde(with = "span")]
    pub span_id: NonZeroU64,
}

impl OtelSpanIds {
    /// The logical entity key when this pair identifies an application span.
    pub fn span_key(self) -> String {
        format!(
            "span:[[\"{:032x}\"],[\"{:016x}\"]]",
            self.trace_id, self.span_id
        )
    }

    pub fn from_span(reference: &GlobalEntityRef) -> Result<Self, FormatError> {
        let invalid =
            || FormatError("expected a span entity identified by trace.id and span.id".into());
        let suffix = reference.key.strip_prefix("span:").ok_or_else(invalid)?;
        let [[trace], [span]]: [[String; 1]; 2] =
            serde_json::from_str(suffix).map_err(|_| invalid())?;
        let ids = Self {
            trace_id: u128::from_str_radix(&trace, 16)
                .ok()
                .and_then(NonZeroU128::new)
                .ok_or_else(invalid)?,
            span_id: u64::from_str_radix(&span, 16)
                .ok()
                .and_then(NonZeroU64::new)
                .ok_or_else(invalid)?,
        };
        if reference.key != ids.span_key() {
            return Err(invalid());
        }
        Ok(ids)
    }
}

#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OtelEncoding {
    pub observation: OtelSpanIds,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub propagation: Option<TracePropagation>,
    /// Actual carrier IDs exchanged for qualified record arguments. Never
    /// derive a peer's native IDs from its address or this record's context.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub links: BTreeMap<GlobalRecordRef, OtelSpanIds>,
}

impl OtelEncoding {
    pub fn new(observation: OtelSpanIds) -> Self {
        Self {
            observation,
            propagation: None,
            links: BTreeMap::new(),
        }
    }
}
