// SPDX-License-Identifier: Apache-2.0

use proc_macro::TokenStream;
use proc_macro2::{Span, TokenStream as Tokens};
use quote::{ToTokens, format_ident, quote, quote_spanned};
use sprintr_message::format::{Part, Spec, parse_capture};
use sprintr_message::validate_relation_name;
use syn::parse::{Parse, ParseStream};
use syn::punctuated::Punctuated;
use syn::{
    Expr, ExprLit, Ident, Lit, LitByteStr, LitStr, Meta, Path, Token, Type, Visibility,
    parse_macro_input,
};

struct Input {
    root: Path,
    values: Vec<Path>,
    format: LitStr,
    arguments: Vec<Expr>,
    fields: Vec<Expr>,
}

impl Parse for Input {
    fn parse(input: ParseStream<'_>) -> syn::Result<Self> {
        let root = input.parse()?;
        input.parse::<Token![;]>()?;
        let content;
        syn::bracketed!(content in input);
        let values = Punctuated::<Path, Token![,]>::parse_terminated(&content)?
            .into_iter()
            .collect();
        input.parse::<Token![;]>()?;
        let format = input.parse()?;
        let mut arguments = Vec::new();
        while input.peek(Token![,]) {
            input.parse::<Token![,]>()?;
            if input.is_empty() {
                break;
            }
            arguments.push(input.parse()?);
        }
        let fields = if input.is_empty() {
            Vec::new()
        } else {
            input.parse::<Token![;]>()?;
            let fields = Punctuated::<Expr, Token![,]>::parse_terminated(input)?;
            if fields.is_empty() {
                return Err(input.error("expected a declared field after `;`"));
            }
            fields.into_iter().collect()
        };
        Ok(Self {
            root,
            values,
            format,
            arguments,
            fields,
        })
    }
}

fn bytes(text: &str, span: Span) -> LitByteStr {
    LitByteStr::new(text.as_bytes(), span)
}

fn json(text: &str) -> String {
    serde_json::to_string(text).expect("string JSON encoding")
}

fn json_content(text: &str, span: Span) -> LitByteStr {
    let encoded = json(text);
    bytes(&encoded[1..encoded.len() - 1], span)
}

/// Doc comments, `#[anonymous]`, and the description derived from the docs.
struct Documented {
    docs: Vec<syn::Attribute>,
    description: String,
    anonymous: bool,
}

fn documented(attrs: Vec<syn::Attribute>, ident: &Ident) -> syn::Result<Documented> {
    let mut docs = Vec::new();
    let mut lines = Vec::new();
    let mut anonymous = false;
    for attr in attrs {
        if attr.path().is_ident("anonymous") {
            attr.meta.require_path_only()?;
            if anonymous {
                return Err(syn::Error::new_spanned(attr, "duplicate #[anonymous]"));
            }
            anonymous = true;
        } else if attr.path().is_ident("doc") {
            if let Meta::NameValue(meta) = &attr.meta
                && let Expr::Lit(ExprLit {
                    lit: Lit::Str(text),
                    ..
                }) = &meta.value
            {
                lines.push(text.value().trim().to_string());
            }
            docs.push(attr);
        } else {
            return Err(syn::Error::new_spanned(
                attr,
                "only doc comments and #[anonymous] are supported here",
            ));
        }
    }
    let description = lines.join("\n").trim().to_string();
    if description.is_empty() {
        return Err(syn::Error::new(
            ident.span(),
            "add a doc comment; it becomes the recorded description",
        ));
    }
    Ok(Documented {
        docs,
        description,
        anonymous,
    })
}

fn relation_name(name: &LitStr) -> syn::Result<String> {
    let value = name.value();
    validate_relation_name(&value).map_err(|error| syn::Error::new(name.span(), error))?;
    Ok(value)
}

fn register(root: &Path, declaration: Tokens, at: Span) -> Tokens {
    let location = quote_spanned!(at=> ::core::panic::Location::caller());
    quote! {
        const _: () = {
            #[#root::__private::linkme::distributed_slice(#root::__private::DECLARATIONS)]
            #[linkme(crate = #root::__private::linkme)]
            static DECLARATION: #root::__private::LocatedDeclaration = #root::__private::LocatedDeclaration {
                declaration: #declaration, module: ::core::module_path!(), location: #location
            };
        };
    }
}

struct AttributeItem {
    attrs: Vec<syn::Attribute>,
    vis: Visibility,
    ident: Ident,
    ty: AttributeType,
    name: LitStr,
}

enum AttributeType {
    Value(Type),
    Entity(Path),
}

struct Declarations<T> {
    root: Path,
    items: Vec<T>,
}

impl<T: Parse> Parse for Declarations<T> {
    fn parse(input: ParseStream<'_>) -> syn::Result<Self> {
        let root = input.parse()?;
        input.parse::<Token![;]>()?;
        let mut items = Vec::new();
        while !input.is_empty() {
            items.push(input.parse()?);
        }
        Ok(Self { root, items })
    }
}

impl Parse for AttributeItem {
    fn parse(input: ParseStream<'_>) -> syn::Result<Self> {
        let attrs = input.call(syn::Attribute::parse_outer)?;
        let vis = input.parse()?;
        let ident = input.parse()?;
        input.parse::<Token![:]>()?;
        let fork = input.fork();
        let ty = if fork.parse::<Ident>().is_ok_and(|ident| ident == "entity")
            && fork.peek(syn::token::Paren)
        {
            input.parse::<Ident>()?;
            let target;
            syn::parenthesized!(target in input);
            let path = target.parse()?;
            if !target.is_empty() {
                return Err(target.error("expected a single entity relation path"));
            }
            AttributeType::Entity(path)
        } else {
            AttributeType::Value(input.parse()?)
        };
        input.parse::<Token![=]>()?;
        let name = input.parse()?;
        input.parse::<Token![;]>()?;
        Ok(Self {
            attrs,
            vis,
            ident,
            ty,
            name,
        })
    }
}

/// Declare attributes whose doc comments become their recorded descriptions.
#[proc_macro]
pub fn attributes(input: TokenStream) -> TokenStream {
    let Declarations { root, items } = parse_macro_input!(input as Declarations<AttributeItem>);
    items
        .into_iter()
        .map(|item| attribute(&root, item))
        .collect::<syn::Result<Tokens>>()
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

fn attribute(root: &Path, item: AttributeItem) -> syn::Result<Tokens> {
    let AttributeItem {
        attrs,
        vis,
        ident,
        ty,
        name,
    } = item;
    let Documented {
        docs,
        description,
        anonymous,
    } = documented(attrs, &ident)?;
    if anonymous {
        return Err(syn::Error::new(
            ident.span(),
            "attributes cannot be anonymous",
        ));
    }
    let value = relation_name(&name)?;
    if matches!(&ty, AttributeType::Value(Type::Path(t)) if t.path.is_ident("result")) {
        let error_name = LitStr::new(&format!("{value}.error"), name.span());
        let declaration = |field: Ident, ty: AttributeType, name: LitStr| {
            attribute(
                root,
                AttributeItem {
                    attrs: docs.clone(),
                    vis: Visibility::Inherited,
                    ident: field,
                    ty,
                    name,
                },
            )
        };
        let status = declaration(
            format_ident!("__status"),
            AttributeType::Value(syn::parse_quote!(str)),
            name,
        )?;
        let error = declaration(
            format_ident!("__failure"),
            AttributeType::Entity(syn::parse_quote!(#root::schema::exception)),
            error_name,
        )?;
        return Ok(quote! {
            #(#docs)*
            #[allow(non_upper_case_globals)]
            #vis static #ident: #root::ResultAttribute = {
                #status
                #error
                static STATUS_ONLY: ::core::sync::atomic::AtomicBool = ::core::sync::atomic::AtomicBool::new(false);
                #root::ResultAttribute::__new(&__status, &__failure, &STATUS_ONLY)
            };
        });
    }
    let (ty, meta) = match ty {
        AttributeType::Entity(target) => (
            quote!(#root::EntityHandle),
            quote!(#root::__private::RelationMeta::__entity_attribute(#name, #description, (#target).__scope_type())),
        ),
        AttributeType::Value(ty) => {
            let value_type = match ty.to_token_stream().to_string().as_str() {
                "str" => quote!(#root::RelationType::String),
                "[String]" => quote!(#root::RelationType::StringArray),
                "u64" => quote!(#root::RelationType::U64),
                "[u64]" => quote!(#root::RelationType::U64Array),
                _ => {
                    return Err(syn::Error::new_spanned(
                        ty,
                        "attribute types are `str`, `[String]`, `u64`, `[u64]`, `result`, or `entity(relation)`",
                    ));
                }
            };
            (
                quote!(#ty),
                quote!(#root::__private::RelationMeta::__new(
                    #name, #root::RelationKind::Attribute, #value_type, false, #description,
                )),
            )
        }
    };
    Ok(declared_slot(root, &docs, &vis, &ident, &value, ty, meta))
}

fn declared_slot(
    root: &Path,
    docs: &[syn::Attribute],
    vis: &Visibility,
    ident: &Ident,
    value: &str,
    ty: Tokens,
    meta: Tokens,
) -> Tokens {
    let label = json_content(&format!("@{value}"), ident.span());
    let reference = bytes(&format!("{{{}:{{\"$arg\":", json(value)), ident.span());
    let registration = register(
        root,
        quote!(#root::__private::Declaration::Relation(#ident.__meta())),
        ident.span(),
    );
    quote! {
        #(#docs)*
        #[allow(non_upper_case_globals)]
        #vis static #ident: #root::Attribute<#ty> = {
            static META: #root::__private::RelationMeta = #meta;
            #root::Attribute::__new(&META, #label, #reference)
        };
        #registration
    }
}

struct InstrumentItem {
    docs: Documented,
    vis: Visibility,
    ident: Ident,
    instrument: Ident,
    number: Ident,
    name: LitStr,
    unit: LitStr,
    temporality: Option<Ident>,
}

impl Parse for InstrumentItem {
    fn parse(input: ParseStream<'_>) -> syn::Result<Self> {
        let attrs = input.call(syn::Attribute::parse_outer)?;
        let vis = input.parse()?;
        let ident = input.parse()?;
        let docs = documented(attrs, &ident)?;
        if docs.anonymous {
            return Err(syn::Error::new(
                ident.span(),
                "instruments cannot be anonymous",
            ));
        }
        input.parse::<Token![:]>()?;
        let instrument = input.parse()?;
        input.parse::<Token![<]>()?;
        let number = input.parse()?;
        input.parse::<Token![>]>()?;
        input.parse::<Token![=]>()?;
        let name = input.parse()?;
        input.parse::<Token![,]>()?;
        let option = |key: &str| -> syn::Result<()> {
            let label: Ident = input.parse()?;
            if label != key {
                return Err(syn::Error::new(label.span(), format!("expected `{key}`")));
            }
            input.parse::<Token![=]>()?;
            Ok(())
        };
        option("unit")?;
        let unit = input.parse()?;
        let temporality = if input.peek(Token![,]) {
            input.parse::<Token![,]>()?;
            option("temporality")?;
            Some(input.parse()?)
        } else {
            None
        };
        input.parse::<Token![;]>()?;
        Ok(Self {
            docs,
            vis,
            ident,
            instrument,
            number,
            name,
            unit,
            temporality,
        })
    }
}

#[proc_macro]
pub fn instruments(input: TokenStream) -> TokenStream {
    let Declarations { root, items } = parse_macro_input!(input as Declarations<InstrumentItem>);
    items
        .into_iter()
        .map(|item| instrument(&root, item))
        .collect::<syn::Result<Tokens>>()
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

fn instrument(root: &Path, item: InstrumentItem) -> syn::Result<Tokens> {
    let InstrumentItem {
        docs,
        vis,
        ident,
        instrument,
        number,
        name,
        unit,
        temporality,
    } = item;
    let value = relation_name(&name)?;
    let description = docs.description;
    let kind = match instrument.to_string().as_str() {
        "counter" => quote!(#root::InstrumentKind::Counter),
        "up_down_counter" => quote!(#root::InstrumentKind::UpDownCounter),
        "gauge" => quote!(#root::InstrumentKind::Gauge),
        _ => {
            return Err(syn::Error::new(
                instrument.span(),
                "expected counter, up_down_counter, or gauge",
            ));
        }
    };
    let ty = match number.to_string().as_str() {
        "u64" if instrument != "up_down_counter" => quote!(#root::RelationType::U64),
        "i64" if instrument != "counter" => quote!(#root::RelationType::I64),
        "f64" => quote!(#root::RelationType::F64),
        _ => {
            return Err(syn::Error::new(
                number.span(),
                "use u64 or f64 for counters, i64 or f64 for up/down counters, and u64, i64 or f64 for gauges",
            ));
        }
    };
    if unit.value().is_empty() || !unit.value().is_ascii() || unit.value().len() > 63 {
        return Err(syn::Error::new(
            unit.span(),
            "expected a unit of 1 to 63 ASCII characters",
        ));
    }
    let temporality = match temporality {
        Some(t) if instrument == "gauge" => {
            return Err(syn::Error::new(t.span(), "gauges have no temporality"));
        }
        None if instrument == "gauge" => quote!(None),
        Some(t) if t == "cumulative" => quote!(Some(#root::Temporality::Cumulative)),
        Some(t) if t != "delta" => {
            return Err(syn::Error::new(t.span(), "expected delta or cumulative"));
        }
        _ => quote!(Some(#root::Temporality::Delta)),
    };
    let meta = quote!(#root::__private::RelationMeta::__metric(#name, #description, #ty, #kind, #unit, #temporality));
    Ok(declared_slot(
        root,
        &docs.docs,
        &vis,
        &ident,
        &value,
        quote!(#root::Measurement<#number>),
        meta,
    ))
}

struct EntityItem {
    attrs: Vec<syn::Attribute>,
    vis: Visibility,
    ident: Ident,
    key_type: Option<Type>,
    name: LitStr,
    values: Option<Vec<(Vec<syn::Attribute>, Ident)>>,
}

impl Parse for EntityItem {
    fn parse(input: ParseStream<'_>) -> syn::Result<Self> {
        let attrs = input.call(syn::Attribute::parse_outer)?;
        let vis = input.parse()?;
        let ident = input.parse()?;
        let key_type = if input.peek(Token![:]) {
            input.parse::<Token![:]>()?;
            Some(input.parse()?)
        } else {
            None
        };
        input.parse::<Token![=]>()?;
        let name = input.parse()?;
        let values = if input.peek(syn::token::Brace) {
            let content;
            syn::braced!(content in input);
            let mut values = Vec::new();
            while !content.is_empty() {
                let attrs = content.call(syn::Attribute::parse_outer)?;
                values.push((attrs, content.parse()?));
                if content.is_empty() {
                    break;
                }
                content.parse::<Token![,]>()?;
            }
            if input.peek(Token![;]) {
                input.parse::<Token![;]>()?;
            }
            Some(values)
        } else {
            input.parse::<Token![;]>()?;
            None
        };
        Ok(Self {
            attrs,
            vis,
            ident,
            key_type,
            name,
            values,
        })
    }
}

/// Declare entity relations and any statically named entities.
#[proc_macro]
pub fn entities(input: TokenStream) -> TokenStream {
    let Declarations { root, items } = parse_macro_input!(input as Declarations<EntityItem>);
    items
        .into_iter()
        .map(|item| entity(&root, item))
        .collect::<syn::Result<Tokens>>()
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

fn entity(root: &Path, item: EntityItem) -> syn::Result<Tokens> {
    let EntityItem {
        attrs,
        vis,
        ident,
        key_type,
        name,
        values,
    } = item;
    let (named_attrs, attrs): (Vec<_>, _) =
        attrs.into_iter().partition(|a| a.path().is_ident("named"));
    let Documented {
        docs,
        description,
        anonymous,
    } = documented(attrs, &ident)?;
    if named_attrs.len() + usize::from(anonymous) != 1 {
        return Err(syn::Error::new(
            ident.span(),
            "declare exactly one of #[anonymous], #[named(global)], or #[named(within = relation, id = key)]",
        ));
    }
    let mut within: Option<Path> = None;
    let mut global = false;
    let mut keys: Option<Vec<Path>> = None;
    if let Some(attr) = named_attrs.first() {
        attr.parse_nested_meta(|meta| {
            if meta.path.is_ident("global") && !global {
                global = true;
            } else if meta.path.is_ident("within") && within.is_none() {
                within = Some(meta.value()?.parse()?);
            } else if meta.path.is_ident("id") && keys.is_none() {
                let value = meta.value()?;
                let list = if value.peek(syn::token::Paren) {
                    let contents;
                    syn::parenthesized!(contents in value);
                    Punctuated::<Path, Token![,]>::parse_terminated(&contents)?
                        .into_iter()
                        .collect()
                } else {
                    vec![value.parse()?]
                };
                if list.is_empty() {
                    return Err(meta.error("expected identifying attribute(s)"));
                }
                keys = Some(list);
            } else {
                return Err(meta.error("unknown or repeated named entity option"));
            }
            Ok(())
        })?;
        if global == within.is_some() {
            return Err(syn::Error::new_spanned(
                attr,
                "specify global or within = relation",
            ));
        }
        if within.is_some() && keys.is_none() && key_type.is_none() {
            return Err(syn::Error::new_spanned(
                attr,
                "a scoped runtime entity needs id = attribute",
            ));
        }
        if values.is_some() && (within.is_some() || keys.is_some()) {
            return Err(syn::Error::new_spanned(
                attr,
                "enumerated constants use #[named(global)]; supply scoped runtime keys at construction",
            ));
        }
    }
    let local = within.is_some();
    let parent = within
        .as_ref()
        .map_or_else(|| quote!(None), |r| quote!(Some((#r).__scope_type())));
    let relation = relation_name(&name)?;
    let registration = register(
        root,
        quote!(#root::__private::Declaration::Relation(#ident.__meta())),
        ident.span(),
    );
    if let Some(key) = key_type {
        if anonymous || values.is_some() || keys.is_some() {
            return Err(syn::Error::new_spanned(
                key,
                "a typed key requires #[named(global)] or #[named(within = relation)] without id or constants",
            ));
        }
        let scope = within.map_or_else(|| quote!(()), |r| quote!(#root::NamedHandle<#r>));
        let id = format!("{relation}.id");
        let key_description = format!("Identifier of {relation}");
        let key_registration = register(
            root,
            quote!(#root::__private::Declaration::Relation(&KEY)),
            ident.span(),
        );
        return Ok(quote! {
            #[allow(non_camel_case_types)]
            #vis enum #ident {}
            impl #root::__private::NamedSpec for #ident {
                type Key = #key;
                type Parent = #scope;
            }
            #(#docs)*
            #[allow(non_upper_case_globals)]
            #vis static #ident: #root::__private::NamedDeclaration<#ident> = {
                static KEY: #root::__private::RelationMeta = #root::__private::RelationMeta::__new(
                    #id, #root::RelationKind::Attribute, <#key as #root::EntityKey>::TYPE,
                    false, #key_description,
                );
                #key_registration
                #root::__private::NamedDeclaration::__new(
                    #root::__private::RelationMeta::__named(#name, #description, #parent, &[&KEY])
                )
            };
            #registration
        });
    }
    let keys = keys.unwrap_or_default();
    let metadata = if anonymous {
        quote!(#root::__private::RelationMeta::__new(#name, #root::RelationKind::Entity,
            #root::RelationType::Object, true, #description))
    } else {
        quote!(#root::__private::RelationMeta::__named(#name, #description, #parent, &[#((#keys).__id_key()),*]))
    };
    let relation_static = |vis: Tokens, ident: &Ident| {
        quote! {
            #[allow(non_upper_case_globals)]
            #vis static #ident: #root::Entity<#anonymous, #local> = #root::Entity::__new(#metadata);
        }
    };
    let Some(values) = values else {
        let relation = relation_static(quote!(#vis), &ident);
        return Ok(quote! {
            #(#docs)*
            #relation
            #registration
        });
    };
    {
        if anonymous {
            return Err(syn::Error::new(
                ident.span(),
                "anonymous entities cannot have named values",
            ));
        }
        let mut named = Vec::new();
        for (attrs, value) in values {
            let Documented {
                docs,
                description,
                anonymous,
            } = documented(attrs, &value)?;
            if anonymous {
                return Err(syn::Error::new(
                    value.span(),
                    "named values cannot be anonymous",
                ));
            }
            let value_name = value.to_string();
            let fragment = bytes(
                &format!("{}:{}", json(&relation), json(&value_name)),
                value.span(),
            );
            let registration = register(
                root,
                quote!(#root::__private::Declaration::Named(&#value)),
                value.span(),
            );
            named.push(quote! {
                #(#docs)*
                #[allow(non_upper_case_globals)]
                pub static #value: #root::Named = #root::Named::__new(
                    &__RELATION,
                    #value_name,
                    #description,
                    #fragment,
                );
                #registration
            });
        }
        // The relation lives in the module of its values, so that they need no
        // `super::` path, and is re-exported under the same name: modules and
        // statics are in different namespaces. This works inside functions.
        let relation = relation_static(quote!(pub), &format_ident!("__RELATION"));
        Ok(quote! {
            #(#docs)*
            #[allow(non_snake_case)]
            #vis mod #ident {
                #[doc(hidden)]
                #relation
                #(#named)*
            }
            #(#docs)*
            #vis use #ident::__RELATION as #ident;
            #registration
        })
    }
}

struct Compiled {
    declaration: Tokens,
    stack: Tokens,
    arguments: Vec<Tokens>,
    display: Tokens,
}

#[derive(Clone, Copy, PartialEq)]
enum Capture {
    Statement,
    Bridge,
    Nested,
    Exception(bool),
}

fn compile(input: &Input, capture: Capture) -> syn::Result<Compiled> {
    let nested = capture == Capture::Nested;
    let root = &input.root;
    let span = input.format.span();
    let error = |message: &str| syn::Error::new(span, message);
    let parts = parse_capture(&input.format.value()).map_err(|err| error(&err.to_string()))?;
    let mut positional = input.arguments.iter();
    let mut arguments = Vec::new();
    let mut attributes = Vec::new();
    let mut message = Vec::new();
    let mut references = Vec::new();
    let mut display = String::new();
    let mut bind = |attribute: &Tokens, position: usize| {
        if nested {
            attributes.push(quote!((#position, (#attribute).__meta())));
        } else {
            if !attributes.is_empty() {
                references.push(quote!(b","));
            }
            let index = bytes(&format!("{position}}}}}"), span);
            references.push(quote!((#attribute).__reference()));
            references.push(quote!(#index));
            attributes.push(quote!((#attribute).__meta()));
        }
    };
    for part in parts {
        match part {
            Part::Literal(text) => {
                let escaped = text.replace('{', "{{").replace('}', "}}");
                display.push_str(&escaped);
                let literal = json_content(&escaped, span);
                message.push(quote!(#literal));
            }
            Part::Field(field) => {
                display.push('{');
                if matches!(field.spec, Spec::Hex { .. }) {
                    display.push(':');
                    display.push_str(&field.format);
                }
                display.push('}');
                let (label, expression, attribute) = if field.name.is_empty() {
                    let expression = positional
                        .next()
                        .ok_or_else(|| error("missing positional argument"))?;
                    if let Expr::Assign(assignment) = expression {
                        let Expr::Path(attribute) = assignment.left.as_ref() else {
                            return Err(syn::Error::new_spanned(
                                &assignment.left,
                                "expected a declared attribute path",
                            ));
                        };
                        let value = &assignment.right;
                        (String::new(), quote!(#value), Some(quote!(#attribute)))
                    } else {
                        let label = expression.to_token_stream().to_string();
                        if label.contains(['{', '}', ':']) {
                            return Err(syn::Error::new_spanned(
                                expression,
                                "bind this expression to a local variable before logging it",
                            ));
                        }
                        (label, quote!(#expression), None)
                    }
                } else {
                    let mut ident = syn::parse_str::<Ident>(&field.name)
                        .map_err(|_| error("captured placeholders must name a local variable"))?;
                    ident.set_span(span);
                    (field.name, quote!(#ident), None)
                };
                let suffix = if field.spec == Spec::String {
                    String::new()
                } else {
                    format!(":{}", field.format)
                };
                if let Some(attribute) = attribute {
                    if field.format == "?" {
                        return Err(error("use :s or :x for a typed attribute, not Debug text"));
                    }
                    bind(&attribute, arguments.len());
                    let suffix = bytes(&format!("{suffix}}}"), span);
                    message.push(quote!(b"{"));
                    message.push(quote!((#attribute).__label()));
                    message.push(quote!(#suffix));
                    // The method's existence enforces the attribute's declared type.
                    arguments.push(match (field.spec, field.format.is_empty()) {
                        (Spec::String, true) => quote!((#attribute).__value(&(#expression))),
                        (Spec::String, false) => {
                            quote!((#attribute).__string_value(&(#expression)))
                        }
                        (Spec::Hex { .. }, _) => quote!((#attribute).__hex_value(&(#expression))),
                    });
                } else {
                    let label = json_content(&format!("{{{label}{suffix}}}"), span);
                    message.push(quote!(#label));
                    arguments.push(match (field.spec, field.format.is_empty()) {
                        (Spec::String, true) if matches!(capture, Capture::Exception(_)) => {
                            quote!({
                                use #root::__private::RetainedArgument as _;
                                (#expression).__sprintr_retained_argument()
                            })
                        }
                        (Spec::String, true) => {
                            let scalars =
                                nested.then(|| quote!(use #root::__private::ScalarArgument as _;));
                            quote!({
                                use #root::__private::StructuredArgument as _;
                                #scalars
                                (#expression).__sprintr_argument()
                            })
                        }
                        (Spec::String, false) if field.format == "?" => quote!(
                            #root::__private::BorrowedArgument::Debug(&(#expression))
                        ),
                        (Spec::String, false) => quote!(#root::__private::BorrowedArgument::String(
                            ::core::convert::AsRef::<str>::as_ref(&(#expression))
                        )),
                        (Spec::Hex { .. }, _) => {
                            quote!(#root::__private::BorrowedArgument::Unsigned(
                                #root::__private::unsigned(&(#expression))
                            ))
                        }
                    });
                }
            }
        }
    }
    if let Some(extra) = positional.next() {
        return Err(syn::Error::new_spanned(extra, "unused positional argument"));
    }
    let printed = arguments.len();
    for field in &input.fields {
        if nested {
            return Err(syn::Error::new_spanned(
                field,
                "unprinted fields belong on the event, not a nested formatter",
            ));
        }
        let Expr::Assign(assignment) = field else {
            return Err(syn::Error::new_spanned(
                field,
                "expected `field = value` after `;`",
            ));
        };
        let Expr::Path(attribute) = assignment.left.as_ref() else {
            return Err(syn::Error::new_spanned(
                &assignment.left,
                "expected a declared field path",
            ));
        };
        let value = &assignment.right;
        bind(&quote!(#attribute), arguments.len());
        arguments.push(quote!((#attribute).__value(&(#value))));
    }
    let mut fragments = Vec::new();
    for (index, value) in input.values.iter().enumerate() {
        if index > 0 {
            fragments.push(quote!(b","));
        }
        fragments.push(quote!((#value).__fragment()));
    }
    let values = &input.values;
    let declaration = if nested {
        quote! {
            const __PARTS: &[&[u8]] = &[b"\"", #(#message,)* b"\""];
            static __ENCODED: [u8; #root::__private::encoded_len(__PARTS)] =
                #root::__private::concatenate(__PARTS);
            static __FORMAT: #root::__private::NestedTemplate = #root::__private::NestedTemplate::new(
                &__ENCODED, &[#(#attributes),*], ::core::file!(), ::core::line!(),
            );
        }
    } else {
        let arg_keys = (0..arguments.len()).map(sprintr_message::otap_arg_key);
        quote! {
            const __MODULE: &str = ::core::module_path!();
            const __FILE: &str = ::core::file!();
            const __PARTS: &[&[u8]] = &[
                b"{\"attrs\":{", #(#fragments,)* b"},\"refs\":[", #(#references,)*
                b"],\"msg\":\"", #(#message,)* b"\",\"source\":{\"mod\":",
                &#root::__private::json_string::<{#root::__private::json_string_len(__MODULE)}>(__MODULE),
                b",\"file\":",
                &#root::__private::json_string::<{#root::__private::json_string_len(__FILE)}>(__FILE),
                ::core::concat!(",\"line\":", ::core::line!(), ",\"column\":", ::core::column!(), "}}").as_bytes(),
            ];
            static __ENCODED: [u8; #root::__private::encoded_len(__PARTS)] =
                #root::__private::concatenate(__PARTS);
            static __STATEMENT: #root::__private::Statement = #root::__private::Statement::new(
                &__ENCODED,
                &[#(#attributes),*],
                &[#(&#values),*],
                &[#(::std::borrow::Cow::Borrowed(#arg_keys)),*],
            );
        }
    };
    let template = if nested {
        quote!(#root::__private::CatalogTemplate::Structure(&__FORMAT))
    } else {
        quote!(#root::__private::CatalogTemplate::Statement(&__STATEMENT))
    };
    let source_format = &input.format;
    let cause = matches!(capture, Capture::Exception(true));
    let bridge = capture == Capture::Bridge;
    let declaration = quote! {
        #declaration
        #[#root::__private::linkme::distributed_slice(#root::__private::CATALOG_SITES)]
        #[linkme(crate = #root::__private::linkme)]
        static __CATALOG_SITE: #root::__private::CatalogSite = #root::__private::CatalogSite {
            template: #template, source_format: #source_format, cause: #cause, bridge: #bridge,
            module: ::core::module_path!(), location: ::core::panic::Location::caller()
        };
    };
    // Capture each invocation before entering the logger.
    let stack = quote! {
        #root::__private::capture_stack(&mut [0u64; #root::MAX_STACK_DEPTH])
    };
    let positions = (0..printed).map(syn::Index::from);
    let display = quote!(|__fields, __f| ::core::write!(__f, #display #(, __fields[#positions])*));
    Ok(Compiled {
        declaration,
        stack,
        arguments,
        display,
    })
}

struct Associations {
    snapshot: Tokens,
    fallible: bool,
}

impl Parse for Associations {
    fn parse(input: ParseStream<'_>) -> syn::Result<Self> {
        let entries = Punctuated::<Expr, Token![,]>::parse_terminated(input)?;
        let mut bindings = Vec::new();
        let mut fallible = false;
        for entry in entries {
            if let Expr::Assign(assignment) = entry {
                let Expr::Path(attribute) = *assignment.left else {
                    return Err(syn::Error::new_spanned(
                        assignment.left,
                        "expected an attribute path",
                    ));
                };
                let value = assignment.right;
                bindings.push(quote!((#attribute).context(#value)?));
                fallible = true;
            } else {
                bindings.push(quote!(#entry));
            }
        }
        let Some((first, rest)) = bindings.split_first() else {
            return Err(input.error("expected a prepared association or attribute = value"));
        };
        // Resolve through the binding itself so renamed SDK dependencies work too.
        let cx = Ident::new("__sprintr_context", Span::mixed_site());
        let snapshot = if rest.is_empty() {
            quote!((#first).snapshot())
        } else {
            quote!({
                let mut #cx = (#first).snapshot();
                #(#cx.insert((#rest).clone());)*
                #cx
            })
        };
        Ok(Self { snapshot, fallible })
    }
}

/// Capture the current context plus one or more entity associations.
/// `with!(binding)` accepts a prepared `EntityContext`. With any
/// `attribute = value` entries the result is `std::io::Result<Context>`.
/// This does not enter the snapshot or emit an event.
#[proc_macro]
pub fn with(input: TokenStream) -> TokenStream {
    let Associations { snapshot, fallible } = parse_macro_input!(input as Associations);
    if fallible {
        quote!((|| -> ::std::io::Result<_> { ::std::result::Result::Ok(#snapshot) })()).into()
    } else {
        snapshot.into()
    }
}

/// Run a function or method inside the supplied entity associations.
/// Async functions capture the context on first poll and restore it on
/// every yield. `attribute = value` bindings propagate setup errors with `?`.
#[proc_macro_attribute]
pub fn with_context(args: TokenStream, item: TokenStream) -> TokenStream {
    let Associations { snapshot, .. } = parse_macro_input!(args as Associations);
    let mut function = parse_macro_input!(item as syn::ItemFn);
    if let Some(token) = function.sig.constness {
        return syn::Error::new_spanned(token, "a context scope requires a non-const function")
            .into_compile_error()
            .into();
    }
    let body = &function.block;
    let scoped = if function.sig.asyncness.is_some() {
        quote!((#snapshot).scope(async move #body).await)
    } else {
        quote!((#snapshot).in_scope(|| #body))
    };
    *function.block = syn::parse_quote!({ #scoped });
    quote!(#function).into()
}

/// Use the ordinary `span!` grammar for a function returning `Result`.
/// The generated scope observes early returns, including `?`, before closing.
#[proc_macro_attribute]
pub fn span_result(args: TokenStream, item: TokenStream) -> TokenStream {
    let args = Tokens::from(args);
    let mut function = parse_macro_input!(item as syn::ItemFn);
    if let Some(token) = function.sig.constness {
        return syn::Error::new_spanned(token, "a span requires a non-const function")
            .into_compile_error()
            .into();
    }
    let body = &function.block;
    let owner = Ident::new("__sprintr_span", Span::mixed_site());
    let scoped = if function.sig.asyncness.is_some() {
        quote! {
            let #owner = ::sprintr_prototype::span!(#args);
            ::sprintr_prototype::Instrument::instrument_result(async move #body, #owner).await
        }
    } else {
        quote! {
            let #owner = ::sprintr_prototype::span!(#args).enter();
            #[allow(clippy::redundant_closure_call)]
            #owner.finish((move || #body)())
        }
    };
    *function.block = syn::parse_quote!({ #scoped });
    quote!(#function).into()
}

struct EventInput(Option<Expr>, Input);
impl Parse for EventInput {
    fn parse(input: ParseStream<'_>) -> syn::Result<Self> {
        let extra = if input.peek(syn::token::Bracket) {
            let value;
            syn::bracketed!(value in input);
            let e = value.parse()?;
            if !value.is_empty() {
                return Err(value.error("expected a single expression"));
            }
            Some(e)
        } else {
            None
        };
        Ok(Self(extra, input.parse()?))
    }
}

/// Write a statement whose template carries the given static named values.
#[proc_macro]
pub fn record(input: TokenStream) -> TokenStream {
    let EventInput(encoding, mut input) = parse_macro_input!(input as EventInput);
    let encoding = encoding.map_or_else(|| quote!(None), |e| quote!(Some(#e)));
    if let Some(Expr::Range(syn::ExprRange {
        start: None,
        limits: syn::RangeLimits::HalfOpen(_),
        end: Some(readings),
        ..
    })) = input.fields.last()
    {
        let readings = readings.clone();
        input.fields.pop();
        let root = &input.root;
        let result = compile(&input, Capture::Bridge).map(
            |Compiled {
                 declaration,
                 stack,
                 arguments,
                 ..
             }| {
                quote! {{
                    #declaration
                    static __BRIDGE: ::std::sync::LazyLock<#root::__private::MeasurementBridge> =
                        ::std::sync::LazyLock::new(::core::default::Default::default);
                    __BRIDGE.write(&__STATEMENT, #stack, &[#(#arguments),*], #encoding, #readings)
                }}
            },
        );
        return result.unwrap_or_else(syn::Error::into_compile_error).into();
    }
    event(input, format_ident!("write_event"), quote!(, #encoding))
}

/// Record a start and return the single lifecycle owner.
#[proc_macro]
pub fn span(input: TokenStream) -> TokenStream {
    let EventInput(attributes, input) = parse_macro_input!(input as EventInput);
    let attributes = attributes.map_or_else(|| quote!([]), |e| quote!(#e));
    event(input, format_ident!("start_span"), quote!(, #attributes))
}

fn event(input: Input, method: Ident, extra: Tokens) -> TokenStream {
    let result = compile(&input, Capture::Statement).map(|compiled| {
        let declaration = compiled.declaration;
        let stack = compiled.stack;
        let arguments = compiled.arguments;
        let root = input.root;
        quote! {{ #declaration #root::__private::#method(&__STATEMENT, #stack, &[#(#arguments),*] #extra) }}
    });
    result.unwrap_or_else(syn::Error::into_compile_error).into()
}

struct ExceptionInput(Path, Input);
impl Parse for ExceptionInput {
    fn parse(input: ParseStream<'_>) -> syn::Result<Self> {
        let variant = input.parse()?;
        input.parse::<Token![;]>()?;
        Ok(Self(variant, input.parse()?))
    }
}

#[proc_macro]
pub fn exception(input: TokenStream) -> TokenStream {
    let ExceptionInput(variant, input) = parse_macro_input!(input as ExceptionInput);
    diagnostic(Some(variant), input)
}

#[proc_macro]
pub fn reason(input: TokenStream) -> TokenStream {
    let EventInput(cause, mut input) = parse_macro_input!(input as EventInput);
    if let Some(cause) = cause {
        input.arguments.push(syn::parse_quote!(cause = #cause));
    }
    diagnostic(None, input)
}

fn diagnostic(variant: Option<Path>, mut input: Input) -> TokenStream {
    let root = &input.root;
    let mut cause = None;
    for values in [&mut input.arguments, &mut input.fields] {
        if let Some(Expr::Assign(a)) = values.last()
            && matches!(a.left.as_ref(), Expr::Path(p) if p.path.is_ident("cause"))
        {
            if cause.is_some() {
                return syn::Error::new_spanned(a, "duplicate diagnostic cause")
                    .into_compile_error()
                    .into();
            }
            let value = &a.right;
            cause = Some(quote!(Some(::core::convert::Into::into(#value))));
            values.pop();
        }
    }
    let class = match &variant {
        Some(variant) => variant
            .segments
            .iter()
            .map(|s| s.ident.to_string())
            .collect::<Vec<_>>()
            .join("::"),
        None => "Reason".into(),
    };
    let fragment = bytes(
        &format!("\"exception.class\":{}", json(&class)),
        input.format.span(),
    );
    input.values.push(syn::parse_quote!(__CLASS));
    let registration = register(
        root,
        quote!(#root::__private::Declaration::Named(&__CLASS)),
        input.format.span(),
    );
    let mode = Capture::Exception(cause.is_some());
    let cause = cause.unwrap_or_else(|| quote!(None));
    let result = compile(&input, mode).map(|Compiled { declaration, stack, arguments, display }| {
        let fields = quote!([#(#root::__private::OwnedField::capture(#arguments)),*]);
        let construct = match variant {
            Some(variant) => quote!(#variant(#root::__private::capture_exception(&__SITE, #stack, #fields, #cause))),
            None => quote!(#root::Reason::__new(&__SITE, #stack, #fields, #cause)),
        };
        quote! {{
            static __CLASS: #root::Named = #root::Named::__new(&#root::schema::exception_class, #class, #class, #fragment);
            #registration
            #declaration
            static __SITE: #root::__private::ErrorSite = #root::__private::ErrorSite::new(
                &__STATEMENT, #class, ::core::panic::Location::caller(), #display);
            #construct
        }}
    });
    result.unwrap_or_else(syn::Error::into_compile_error).into()
}

/// A borrowed formatter; invoked only when writing its containing event.
#[proc_macro]
pub fn structured(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as Input);
    let result = compile(&input, Capture::Nested).map(|compiled| {
        let root = &input.root;
        let declaration = compiled.declaration;
        let arguments = compiled.arguments;
        quote! {{
            #declaration
            #root::__private::formatted_value(|__out| {
                __out.__formatted(&__FORMAT, &[#(#arguments),*])
            })
        }}
    });
    result.unwrap_or_else(syn::Error::into_compile_error).into()
}
