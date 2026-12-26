// SPDX-License-Identifier: Apache-2.0

use super::*;
use crate::{Context, declare::RelationMeta};
use std::sync::{
    Arc, OnceLock,
    atomic::{AtomicBool, Ordering},
};

/// A transferable diagnostic. The first report publishes the occurrence in
/// its original context. Display, propagation and dropping it do no logging.
#[derive(Clone)]
pub struct Reason(Arc<Diagnostic>);

struct Diagnostic {
    site: &'static ErrorSite,
    occurred_at: SystemTime,
    fields: Box<[OwnedField]>,
    stack: io::Result<Box<[u64]>>,
    context: Context,
    cause: Option<Box<dyn Error + Send + Sync>>,
    target: OnceLock<Option<ExceptionTarget>>,
}

impl Reason {
    #[doc(hidden)]
    pub fn __new<const N: usize>(
        site: &'static ErrorSite,
        stack: io::Result<&[u64]>,
        fields: [OwnedField; N],
        cause: Option<Box<dyn Error + Send + Sync>>,
    ) -> Self {
        Self(Arc::new(Diagnostic {
            site,
            occurred_at: SystemTime::now(),
            fields: Box::new(fields),
            stack: stack.map(Into::into),
            context: Context::current(),
            cause,
            target: OnceLock::new(),
        }))
    }

    /// The accepted definition, if this diagnostic has already been reported.
    pub fn reference(&self) -> Option<ExceptionRef> {
        let target = (*self.0.target.get()?)?;
        target.origin.map(|_| ExceptionRef(target))
    }

    fn target(&self) -> Option<&ExceptionTarget> {
        self.0
            .target
            .get_or_init(|| {
                let cause = self.source().and_then(report_error);
                self.publish(cause)
            })
            .as_ref()
    }

    fn publish(&self, cause: Option<ExceptionTarget>) -> Option<ExceptionTarget> {
        let diagnostic = &self.0;
        Occurrence::publish(
            diagnostic.occurred_at,
            &diagnostic.fields,
            Ok(cause),
            |occurrence| {
                let stack = diagnostic
                    .stack
                    .as_deref()
                    .map_err(|e| io::Error::new(e.kind(), e.to_string()))?;
                let values: Vec<_> = diagnostic.fields.iter().map(OwnedField::borrow).collect();
                diagnostic.context.in_scope(|| {
                    dispatch(
                        diagnostic.site.statement,
                        Ok(stack),
                        EventArgs {
                            values: &values,
                            kind: EventKind::Exception(occurrence),
                        },
                    )
                })
            },
        )
    }
}

impl fmt::Display for Reason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        (self.0.site.display)(&self.0.fields, f)
    }
}

impl fmt::Debug for Reason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Reason")
            .field("message", &format_args!("{self}"))
            .field("location", self.0.site.location)
            .finish()
    }
}

impl Error for Reason {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        self.0.cause.as_deref().map(|e| e as &dyn Error)
    }
}

impl StructuredArgument for Reason {
    fn __sprintr_argument(&self) -> Value<'_> {
        Value::Exception(None, self.target())
    }
}

impl EntityArgument for Reason {
    fn with_role(&self, role: Role) -> Value<'_> {
        Value::Exception(Some(role), self.target())
    }
}

/// A `result` declaration has a scalar status and a companion exception role.
pub struct ResultAttribute {
    status: &'static Attribute<str>,
    error: Role,
    status_only: &'static AtomicBool,
}

/// Accept both ordinary errors and erased reports such as `anyhow::Error`.
#[doc(hidden)]
pub trait ErrorSource<Kind> {
    fn error(&self) -> &(dyn Error + 'static);
}
pub enum Direct {}
pub enum Erased {}

impl<E: Error + 'static> ErrorSource<Direct> for E {
    fn error(&self) -> &(dyn Error + 'static) {
        self
    }
}
impl<E: AsRef<dyn Error + Send + Sync>> ErrorSource<Erased> for E {
    fn error(&self) -> &(dyn Error + 'static) {
        self.as_ref()
    }
}

impl ResultAttribute {
    #[doc(hidden)]
    pub const fn __new(
        status: &'static Attribute<str>,
        error: Role,
        status_only: &'static AtomicBool,
    ) -> Self {
        Self {
            status,
            error,
            status_only,
        }
    }

    /// Suppress diagnostics for this attribute for the rest of the process.
    /// Call before starting a recording that must exclude application details.
    pub fn restrict_to_status(&self) {
        self.status_only.store(true, Ordering::Relaxed);
    }

    #[doc(hidden)]
    pub const fn __meta(&self) -> &'static RelationMeta {
        self.status.__meta()
    }

    pub(crate) const fn error_meta(&self) -> &'static RelationMeta {
        self.error.__meta()
    }

    #[doc(hidden)]
    pub const fn __label(&self) -> &'static [u8] {
        self.status.__label()
    }

    #[doc(hidden)]
    pub const fn __reference(&self) -> &'static [u8] {
        self.status.__reference()
    }

    #[doc(hidden)]
    pub fn __value<T, E: ErrorSource<K>, K>(&self, result: &Result<T, E>) -> Value<'static> {
        match result {
            Ok(_) => Value::String("ok"),
            Err(_) if self.status_only.load(Ordering::Relaxed) => Value::String("err"),
            Err(error) => match report_error(error.error()) {
                Some(target) if target.origin.is_some() => Value::Failed(self.error, target),
                _ => Value::String("err"),
            },
        }
    }
}

fn report_error(error: &(dyn Error + 'static)) -> Option<ExceptionTarget> {
    let mut layers: Vec<&(dyn Error + 'static)> = Vec::new();
    let mut current = Some(error);
    let mut cause = None;
    while let Some(e) = current {
        if let Some(reason) = e.downcast_ref::<Reason>() {
            cause = reason.target().copied();
            break;
        }
        if let Some(captured) = e.downcast_ref::<StructuredError>() {
            cause = captured.0.target;
            break;
        }
        if let Some(reference) = e.downcast_ref::<ExceptionRef>() {
            cause = Some(reference.0);
            break;
        }
        if layers.iter().any(|prior| std::ptr::eq(*prior, e)) {
            crate::process::context_error(io::Error::other("cycle in exception sources"));
            break;
        }
        if layers.len() == 32 {
            crate::process::context_error(io::Error::other(
                "exception source chain exceeds 32 layers",
            ));
            break;
        }
        layers.push(e);
        current = e.source();
    }
    for layer in layers.into_iter().rev() {
        cause = foreign(layer).publish(cause);
    }
    cause
}

// A foreign error exposes no message template. Never use its Display or
// Debug as a substitute, even when it wraps a structured occurrence.
#[allow(unsafe_code)] // linkme callsite registrations
fn foreign(error: &(dyn Error + 'static)) -> Reason {
    crate::attributes! {
        /// Standard library I/O classification
        io_kind: str = "exception.io.kind";
        /// Platform error number, in decimal
        os_code: str = "exception.io.os_code";
    }
    if let Some(error) = error.downcast_ref::<io::Error>() {
        let kind = format!("{:?}", error.kind());
        if let Some(code) = error.raw_os_error() {
            crate::reason!(
                "I/O error {} (OS code {})",
                io_kind = kind,
                os_code = code.to_string()
            )
        } else {
            crate::reason!("I/O error {}", io_kind = kind)
        }
    } else {
        crate::reason!("opaque Rust error")
    }
}
