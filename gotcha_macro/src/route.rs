use std::str::FromStr;

use proc_macro::TokenStream;
use proc_macro2::{Group, Span, TokenStream as TokenStream2, TokenTree};
use quote::quote;
use syn::spanned::Spanned;
use syn::{FnArg, ItemFn, ReturnType};

use darling::ast::NestedMeta;
use darling::util::Flag;

use crate::utils::{gotcha_crate_path, AttributesExt};
use crate::FromMeta;

/// Parse a Rust type from a string literal.
///
/// Every token is re-spanned to `lit.span().resolved_at(Span::call_site())`: diagnostics still
/// point at the string, while the generated tokens resolve at the macro call site, so user-crate
/// lints (for example `unused_qualifications`) do not fire on macro output.
fn parse_type(lit: &syn::LitStr) -> darling::Result<syn::Type> {
    let span = lit.span().resolved_at(Span::call_site());
    let tokens = TokenStream2::from_str(&lit.value()).map_err(|error| darling::Error::from(syn::Error::new(span, error)))?;
    syn::parse2::<syn::Type>(respan(tokens, span)).map_err(|error| darling::Error::from(syn::Error::new(span, error)))
}

/// Replace the span of every token in `stream`, including nested groups, with `span`.
fn respan(stream: TokenStream2, span: Span) -> TokenStream2 {
    stream
        .into_iter()
        .map(|mut token| {
            if let TokenTree::Group(group) = &mut token {
                let inner = respan(group.stream(), span);
                *group = Group::new(group.delimiter(), inner);
            }
            token.set_span(span);
            token
        })
        .collect()
}

#[derive(Debug, FromMeta)]
pub struct RouteMeta {
    group: Option<String>,
    id: Option<String>,
    /// Explicit operation summary; when absent it is derived from the id in Title Case.
    summary: Option<String>,
    /// Marks the operation deprecated (`#[api(deprecated)]`).
    deprecated: Flag,
    /// Security requirements for this operation: either `security = "scheme"` or
    /// `security("scheme", "oauth2" = ["scope"])` (multiple entries are OR alternatives).
    security: Option<SecurityDeclarations>,
    responses: Option<ResponseDeclarations>,
    errors: Option<ErrorDeclarations>,
    drop_default: Flag,
    /// Documents only the explicit `responses(...)` contract; the return type is never referenced.
    skip_response: Flag,
}

impl RouteMeta {
    /// Reject option combinations whose meaning would be ambiguous or empty.
    fn validate(&self) -> darling::Result<()> {
        if !self.skip_response.is_present() {
            return Ok(());
        }
        let span = self.skip_response.span();
        if self.errors.is_some() {
            return Err(darling::Error::custom("skip_response cannot be combined with errors(...); declare every status in responses(...)").with_span(&span));
        }
        if self.drop_default.is_present() {
            return Err(darling::Error::custom("drop_default has no effect with skip_response; remove it").with_span(&span));
        }
        let has_responses = self.responses.as_ref().is_some_and(|responses| !responses.0.is_empty());
        if !has_responses {
            return Err(darling::Error::custom("skip_response requires at least one responses(response(...)) declaration").with_span(&span));
        }
        if self.responses.as_ref().is_some_and(|responses| {
            responses
                .0
                .iter()
                .any(|declaration| matches!(declaration, ResponseItem::DescriptionOnly { .. }))
        }) {
            return Err(darling::Error::custom(
                "responses(STATUS = \"description\") rewords an inferred response and cannot be combined with skip_response; declare the status with response(status = ..., description = ...) instead",
            )
            .with_span(&span));
        }
        Ok(())
    }
}

/// `request_body(...)` may appear more than once, which `RouteMeta`'s single-value fields cannot
/// express, so the entries are split off before the rest is parsed.
fn split_request_bodies(args: Vec<NestedMeta>) -> darling::Result<(Vec<RequestBodyMeta>, Vec<NestedMeta>)> {
    let mut declarations = Vec::new();
    let mut remaining = Vec::new();
    for arg in args {
        match arg {
            // Match every form so a malformed `request_body` is reported as such rather than as
            // an unknown field of the route attribute.
            NestedMeta::Meta(meta) if meta.path().is_ident("request_body") => {
                declarations.push(RequestBodyMeta::from_meta(&meta)?);
            }
            other => remaining.push(other),
        }
    }
    Ok((declarations, remaining))
}

/// Entries describe one logical body, so they may only differ in media type and body type.
fn validate_request_bodies(declarations: &[RequestBodyMeta]) -> darling::Result<()> {
    let Some(first) = declarations.first() else {
        return Ok(());
    };
    let mut content_types = std::collections::BTreeSet::new();
    for declaration in declarations {
        if !content_types.insert(declaration.content_type.as_str()) {
            return Err(darling::Error::custom(format!(
                "duplicate request_body content_type {:?}; every entry must declare a distinct media type",
                declaration.content_type
            ))
            .with_span(&declaration.span));
        }
        if declaration.required != first.required {
            return Err(darling::Error::custom("all request_body(...) declarations must agree on required").with_span(&declaration.span));
        }
        if declaration.description != first.description {
            return Err(darling::Error::custom("all request_body(...) declarations must agree on description").with_span(&declaration.span));
        }
    }
    Ok(())
}

/// One media type of an explicitly declared request body.
#[derive(Debug)]
struct RequestBodyMeta {
    /// Span of the whole entry, used for errors that depend on the other entries.
    span: proc_macro2::Span,
    body: syn::Type,
    /// Defaults to `application/json`, matching a body declaration in `response(...)`.
    content_type: String,
    description: Option<String>,
    /// Defaults to `true`: a declared body is required unless stated otherwise.
    required: bool,
}

#[derive(Debug, FromMeta)]
struct RequestBodyFields {
    /// Kept as the literal so a malformed type is reported at the string, not the attribute.
    body: syn::LitStr,
    content_type: Option<String>,
    description: Option<String>,
    required: Option<bool>,
}

impl FromMeta for RequestBodyMeta {
    fn from_meta(item: &syn::Meta) -> darling::Result<Self> {
        let syn::Meta::List(meta) = item else {
            return Err(darling::Error::custom("expected request_body(body = \"Type\")").with_span(item));
        };
        let fields = NestedMeta::parse_meta_list(meta.tokens.clone())
            .map_err(darling::Error::from)
            .and_then(|items| RequestBodyFields::from_list(&items))
            .map_err(|error| error.with_span(meta))?;
        Ok(Self {
            span: meta.span(),
            body: parse_type(&fields.body)?,
            content_type: fields.content_type.unwrap_or_else(|| "application/json".to_owned()),
            description: fields.description,
            required: fields.required.unwrap_or(true),
        })
    }
}

impl RequestBodyMeta {
    fn tokens(&self, gotcha: &proc_macro2::TokenStream) -> proc_macro2::TokenStream {
        let body = &self.body;
        let content_type = &self.content_type;
        let required = self.required;
        let description = match &self.description {
            Some(description) => quote!(Some(#description)),
            None => quote!(None),
        };
        quote!(#gotcha::request::request_body::<#body>(#content_type, #description, #required))
    }

    /// A constructor that builds the whole declared body, or `None` when nothing is declared.
    ///
    /// It is appended after the extractor constructors, so it replaces any body they infer.
    fn constructor(declarations: &[RequestBodyMeta], gotcha: &proc_macro2::TokenStream) -> Option<proc_macro2::TokenStream> {
        let mut entries = declarations.iter().map(|declaration| declaration.tokens(gotcha));
        let first = entries.next()?;
        let rest = entries;
        Some(quote! {
            |_url: ::std::string::String| {
                let mut body = #first;
                #(#gotcha::request::merge_request_bodies(&mut body, #rest);)*
                #gotcha::Either::Right(body)
            }
        })
    }
}

#[derive(Debug)]
enum SecurityDeclarations {
    /// Explicit public override (`#[api(security(none))]` → `"security": []`).
    None,
    /// One or more OR alternatives (`#[api(security = "a")]`, `#[api(security("a", all("b", "c"), optional))]`).
    Alternatives(Vec<SecurityAlternativeDecl>),
}

#[derive(Debug)]
struct SecurityAlternativeDecl {
    span: Span,
    /// Schemes combined with AND; empty represents `optional` (`{}`).
    schemes: Vec<SecurityEntry>,
}

#[derive(Debug)]
struct SecurityEntry {
    span: Span,
    scheme: String,
    scopes: Vec<String>,
}

enum SecurityListItem {
    None(Span),
    Alternative(SecurityAlternativeDecl),
}

fn is_valid_security_scheme_name(name: &str) -> bool {
    !name.is_empty() && name.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
}

fn validate_security_scheme_name(lit: &syn::LitStr) -> darling::Result<String> {
    let name = lit.value();
    if name.is_empty() {
        return Err(spanned_error(lit, "security scheme name must not be empty"));
    }
    if !is_valid_security_scheme_name(&name) {
        return Err(spanned_error(
            lit,
            "security scheme name must contain only ASCII letters, digits, '.', '-' or '_'",
        ));
    }
    Ok(name)
}

impl SecurityEntry {
    fn parse(tokens: TokenStream2) -> darling::Result<Self> {
        let tokens = unwrap_invisible_groups(tokens);
        syn::parse2::<ParsedSecurityEntry>(tokens)
            .map_err(darling::Error::from)
            .and_then(ParsedSecurityEntry::validate)
    }
}

struct ParsedSecurityEntry {
    span: Span,
    scheme: syn::LitStr,
    scopes: Vec<syn::LitStr>,
}

impl syn::parse::Parse for ParsedSecurityEntry {
    fn parse(input: syn::parse::ParseStream) -> syn::Result<Self> {
        if !input.peek(syn::LitStr) {
            return Err(input.error("expected \"scheme\" or \"scheme\" = [\"scope\", ...]"));
        }
        let scheme: syn::LitStr = input.parse()?;
        let span = scheme.span();
        let scopes = if input.peek(syn::Token![=]) {
            input.parse::<syn::Token![=]>()?;
            if !input.peek(syn::token::Bracket) {
                return Err(input.error("expected [\"scope\", ...] after '='"));
            }
            let content;
            syn::bracketed!(content in input);
            let inner = unwrap_invisible_groups(content.parse::<TokenStream2>()?);
            syn::parse::Parser::parse2(
                |scope_input: syn::parse::ParseStream| {
                    let mut scopes = Vec::new();
                    while !scope_input.is_empty() {
                        if !scope_input.peek(syn::LitStr) {
                            return Err(scope_input.error("expected string literal scope name"));
                        }
                        scopes.push(scope_input.parse::<syn::LitStr>()?);
                        if scope_input.peek(syn::Token![,]) {
                            scope_input.parse::<syn::Token![,]>()?;
                        } else if !scope_input.is_empty() {
                            return Err(scope_input.error("expected ',' between security scopes"));
                        }
                    }
                    Ok(scopes)
                },
                inner,
            )?
        } else {
            Vec::new()
        };
        if !input.is_empty() {
            return Err(input.error("expected \"scheme\" or \"scheme\" = [\"scope\", ...]"));
        }
        Ok(Self { span, scheme, scopes })
    }
}

impl ParsedSecurityEntry {
    fn validate(self) -> darling::Result<SecurityEntry> {
        let scheme = validate_security_scheme_name(&self.scheme)?;
        let mut scopes = Vec::with_capacity(self.scopes.len());
        let mut seen = std::collections::BTreeSet::new();
        let mut errors = None;
        for lit in self.scopes {
            let value = lit.value();
            if value.is_empty() {
                push_darling_error(&mut errors, spanned_error(&lit, "security scope must not be empty"));
            } else if !seen.insert(value.clone()) {
                push_darling_error(&mut errors, spanned_error(&lit, "duplicate security scope"));
            } else {
                scopes.push(value);
            }
        }
        if let Some(errors) = errors {
            return Err(errors);
        }
        Ok(SecurityEntry {
            span: self.span,
            scheme,
            scopes,
        })
    }
}

impl SecurityListItem {
    fn parse(tokens: TokenStream2) -> darling::Result<Self> {
        let tokens = unwrap_invisible_groups(tokens);
        enum RawItem {
            None(Span),
            Optional(Span),
            All(Span, TokenStream2),
            Scheme(TokenStream2),
        }
        let raw = syn::parse::Parser::parse2(
            |input: syn::parse::ParseStream| {
                if input.peek(syn::Ident) {
                    let ident: syn::Ident = input.parse()?;
                    let name = ident.to_string();
                    match name.as_str() {
                        "none" => {
                            if !input.is_empty() {
                                return Err(input.error("unexpected tokens after `none`"));
                            }
                            Ok(RawItem::None(ident.span()))
                        }
                        "optional" => {
                            if !input.is_empty() {
                                return Err(input.error("unexpected tokens after `optional`"));
                            }
                            Ok(RawItem::Optional(ident.span()))
                        }
                        "all" => {
                            if !input.peek(syn::token::Paren) {
                                return Err(input.error("expected `all(\"scheme\", ...)`"));
                            }
                            let content;
                            syn::parenthesized!(content in input);
                            let inner: TokenStream2 = content.parse()?;
                            if !input.is_empty() {
                                return Err(input.error("unexpected tokens after `all(...)`"));
                            }
                            Ok(RawItem::All(ident.span(), inner))
                        }
                        _ => Err(syn::Error::new(
                            ident.span(),
                            "expected \"scheme\", \"scheme\" = [\"scope\", ...], all(...), optional, or none",
                        )),
                    }
                } else if input.peek(syn::LitStr) {
                    Ok(RawItem::Scheme(input.parse::<TokenStream2>()?))
                } else {
                    Err(input.error("expected \"scheme\", \"scheme\" = [\"scope\", ...], all(...), optional, or none"))
                }
            },
            tokens,
        )
        .map_err(darling::Error::from)?;

        match raw {
            RawItem::None(span) => Ok(Self::None(span)),
            RawItem::Optional(span) => Ok(Self::Alternative(SecurityAlternativeDecl { span, schemes: Vec::new() })),
            RawItem::Scheme(tokens) => {
                let entry = SecurityEntry::parse(tokens)?;
                Ok(Self::Alternative(SecurityAlternativeDecl {
                    span: entry.span,
                    schemes: vec![entry],
                }))
            }
            RawItem::All(span, inner) => {
                let entries = split_entries(unwrap_invisible_groups(inner));
                if entries.is_empty() {
                    return Err(darling::Error::custom("all(...) must declare at least one security scheme (use optional for {})").with_span(&span));
                }
                let mut parsed = Vec::with_capacity(entries.len());
                let mut errors = None;
                for tokens in entries {
                    match SecurityEntry::parse(tokens) {
                        Ok(entry) => parsed.push(entry),
                        Err(error) => push_darling_error(&mut errors, error),
                    }
                }
                if let Some(errors) = errors {
                    return Err(errors);
                }
                let mut seen_schemes = std::collections::BTreeSet::new();
                let mut dup_schemes = None;
                for entry in &parsed {
                    if !seen_schemes.insert(entry.scheme.as_str()) {
                        push_darling_error(
                            &mut dup_schemes,
                            darling::Error::custom("duplicate security scheme in all(...)").with_span(&entry.span),
                        );
                    }
                }
                if let Some(dup_schemes) = dup_schemes {
                    return Err(dup_schemes);
                }
                Ok(Self::Alternative(SecurityAlternativeDecl { span, schemes: parsed }))
            }
        }
    }
}

impl FromMeta for SecurityDeclarations {
    fn from_meta(item: &syn::Meta) -> darling::Result<Self> {
        match item {
            syn::Meta::NameValue(nv) => {
                let value = &nv.value;
                let expr_tokens = unwrap_invisible_groups(quote!(#value));
                let lit =
                    syn::parse2::<syn::LitStr>(expr_tokens).map_err(|_| spanned_error(value, "expected security = \"scheme\" or security(\"scheme\", ...)"))?;
                let scheme = validate_security_scheme_name(&lit)?;
                Ok(Self::Alternatives(vec![SecurityAlternativeDecl {
                    span: lit.span(),
                    schemes: vec![SecurityEntry {
                        span: lit.span(),
                        scheme,
                        scopes: Vec::new(),
                    }],
                }]))
            }
            syn::Meta::List(meta) => {
                let entries = split_entries(meta.tokens.clone());
                if entries.is_empty() {
                    return Err(darling::Error::custom("security(...) must declare at least one security scheme (use security(none) for [])").with_span(meta));
                }
                let mut items = Vec::with_capacity(entries.len());
                let mut errors = None;
                for tokens in entries {
                    match SecurityListItem::parse(tokens) {
                        Ok(entry) => items.push(entry),
                        Err(error) => push_darling_error(&mut errors, error),
                    }
                }
                if let Some(errors) = errors {
                    return Err(errors);
                }

                let mut none_spans = Vec::new();
                let mut alternatives = Vec::with_capacity(items.len());
                for item in items {
                    match item {
                        SecurityListItem::None(span) => none_spans.push(span),
                        SecurityListItem::Alternative(alt) => alternatives.push(alt),
                    }
                }
                if !none_spans.is_empty() {
                    if none_spans.len() == 1 && alternatives.is_empty() {
                        return Ok(Self::None);
                    }
                    let span = if none_spans.len() > 1 { none_spans[1] } else { none_spans[0] };
                    return Err(darling::Error::custom(
                        "none cannot be combined with other security requirements (use optional to allow anonymous access alongside a scheme)",
                    )
                    .with_span(&span));
                }

                // Order-independent duplicate detection: schemes inside `all(...)` and scopes
                // inside each scheme are compared as sets, matching OpenAPI JSON object semantics.
                let mut seen: std::collections::BTreeSet<std::collections::BTreeMap<&str, std::collections::BTreeSet<&str>>> =
                    std::collections::BTreeSet::new();
                let mut duplicates = None;
                for alt in &alternatives {
                    let canonical: std::collections::BTreeMap<&str, std::collections::BTreeSet<&str>> = alt
                        .schemes
                        .iter()
                        .map(|entry| (entry.scheme.as_str(), entry.scopes.iter().map(String::as_str).collect()))
                        .collect();
                    if !seen.insert(canonical) {
                        push_darling_error(&mut duplicates, darling::Error::custom("duplicate security requirement").with_span(&alt.span));
                    }
                }
                if let Some(duplicates) = duplicates {
                    return Err(duplicates);
                }
                Ok(Self::Alternatives(alternatives))
            }
            syn::Meta::Path(_) => Err(darling::Error::custom("expected security = \"scheme\" or security(\"scheme\", ...)").with_span(item)),
        }
    }
}

#[derive(Debug, Default)]
struct ResponseDeclarations(Vec<ResponseItem>);

#[derive(Debug)]
struct ErrorDeclarations(Vec<ResponseItem>);

/// Add `error` to the errors one expansion reports.
fn push_darling_error(errors: &mut Option<darling::Error>, error: darling::Error) {
    match errors.take() {
        Some(existing) => *errors = Some(darling::Error::multiple(vec![existing, error])),
        None => *errors = Some(error),
    }
}

/// A darling error pointing at `tokens`, matching `syn::Error::new_spanned`.
fn spanned_error(tokens: impl quote::ToTokens, message: &str) -> darling::Error {
    darling::Error::from(syn::Error::new_spanned(tokens, message))
}

impl ResponseDeclarations {
    /// Parse a `responses(...)` or `errors(...)` list, reporting every malformed entry.
    ///
    /// `attribute` names the list in the error for a bare `#[api(errors)]`.
    fn parse(item: &syn::Meta, attribute: &str) -> darling::Result<Self> {
        let syn::Meta::List(meta) = item else {
            return Err(darling::Error::custom(format!("expected {attribute}(...)")).with_span(item));
        };
        let mut items = Vec::new();
        let mut errors = None;
        for tokens in split_entries(meta.tokens.clone()) {
            match ResponseItem::parse(tokens) {
                Ok(entry) => items.push(entry),
                Err(error) => push_darling_error(&mut errors, error),
            }
        }
        if let Some(errors) = errors {
            return Err(errors);
        }
        let mut statuses = std::collections::BTreeSet::new();
        let mut duplicates = None;
        for entry in &items {
            if !statuses.insert(entry.status()) {
                push_darling_error(&mut duplicates, darling::Error::custom("duplicate response status").with_span(&entry.span()));
            }
        }
        if let Some(duplicates) = duplicates {
            return Err(duplicates);
        }
        Ok(Self(items))
    }
}

impl FromMeta for ResponseDeclarations {
    fn from_meta(item: &syn::Meta) -> darling::Result<Self> {
        Self::parse(item, "responses")
    }
}

impl FromMeta for ErrorDeclarations {
    fn from_meta(item: &syn::Meta) -> darling::Result<Self> {
        let ResponseDeclarations(responses) = ResponseDeclarations::parse(item, "errors")?;
        if responses.is_empty() {
            return Err(darling::Error::custom("errors(...) must declare at least one response").with_span(item));
        }
        // The shorthand takes the body the error type documents, and the long form rejects
        // content on these statuses. Reject the shorthand there too: it has no way to declare
        // which body it takes, so it cannot be shown to be bodyless.
        let mut errors = None;
        for entry in &responses {
            let ResponseItem::DescriptionOnly { status, source, .. } = entry else {
                continue;
            };
            if *status < 200 || matches!(*status, 204 | 205 | 304) {
                push_darling_error(&mut errors, spanned_error(source, "this status cannot declare response content"));
            }
        }
        if let Some(errors) = errors {
            return Err(errors);
        }
        Ok(Self(responses))
    }
}

/// The arguments of one `response(...)` entry as written.
#[derive(Debug, FromMeta)]
struct ResponseFields {
    status: u16,
    /// Kept as the literal so a malformed type is reported at the string, not the attribute.
    body: Option<syn::LitStr>,
    /// OpenAPI 3.2 `itemSchema` for sequential media types such as `text/event-stream`.
    item: Option<syn::LitStr>,
    content_type: Option<String>,
    description: Option<String>,
}

/// One validated `response(...)` declaration, with its types parsed.
#[derive(Debug)]
struct ResponseMeta {
    /// The original `response(...)` item, kept for diagnostics.
    source: syn::Meta,
    status: u16,
    body: Option<syn::Type>,
    item: Option<syn::Type>,
    content_type: Option<String>,
    description: Option<String>,
}

/// One entry of `responses(...)` or `errors(...)`.
#[derive(Debug)]
enum ResponseItem {
    /// `response(status = ..., body = ...)`: a complete declaration.
    Explicit(Box<ResponseMeta>),
    /// `STATUS = "description"`: keeps the inferred body and changes only the description.
    DescriptionOnly { status: u16, description: String, source: syn::LitInt },
}

/// `STATUS = "description"` as written, before validation.
struct DescriptionOnlyEntry {
    status: syn::LitInt,
    description: syn::LitStr,
}

impl syn::parse::Parse for DescriptionOnlyEntry {
    fn parse(input: syn::parse::ParseStream) -> syn::Result<Self> {
        let status = input.parse()?;
        input.parse::<syn::Token![=]>()?;
        let description = input.parse()?;
        if !input.is_empty() {
            return Err(input.error("expected STATUS = \"description\""));
        }
        Ok(Self { status, description })
    }
}

/// Flatten the invisible groups a `macro_rules!` fragment substitution arrives in.
///
/// A `$status:expr`, `$status:literal` or `$description:expr` argument is wrapped in a
/// `None`-delimited group; the parser must see the literal inside it to recognize the shorthand.
/// Parenthesized and bracketed groups are left alone: they carry grammar.
fn unwrap_invisible_groups(tokens: TokenStream2) -> TokenStream2 {
    tokens
        .into_iter()
        .flat_map(|token| match token {
            TokenTree::Group(group) if group.delimiter() == proc_macro2::Delimiter::None => unwrap_invisible_groups(group.stream()),
            token => token.into(),
        })
        .collect()
}

/// Split `responses(...)` arguments at top-level commas.
///
/// Grouped entries (`response(...)`) arrive as one token, so their commas stay inside them.
/// Parsing each entry on its own means one malformed entry does not hide the errors in the rest.
fn split_entries(tokens: TokenStream2) -> Vec<TokenStream2> {
    let mut entries = Vec::new();
    let mut current = TokenStream2::new();
    for token in tokens {
        match &token {
            TokenTree::Punct(punct) if punct.as_char() == ',' => entries.push(std::mem::take(&mut current)),
            _ => current.extend([token]),
        }
    }
    if !current.is_empty() {
        entries.push(current);
    }
    entries
}

impl ResponseItem {
    fn status(&self) -> u16 {
        match self {
            Self::Explicit(response) => response.status,
            Self::DescriptionOnly { status, .. } => *status,
        }
    }

    fn span(&self) -> Span {
        match self {
            Self::Explicit(response) => response.source.span(),
            Self::DescriptionOnly { source, .. } => source.span(),
        }
    }

    /// Parse one list entry.
    fn parse(tokens: TokenStream2) -> darling::Result<Self> {
        let tokens = unwrap_invisible_groups(tokens);
        let shorthand = matches!(
            tokens.clone().into_iter().next(),
            Some(TokenTree::Literal(literal)) if syn::parse_str::<syn::LitInt>(&literal.to_string()).is_ok()
        );
        if shorthand {
            let entry: DescriptionOnlyEntry = syn::parse2(tokens).map_err(darling::Error::from)?;
            let value = entry
                .status
                .base10_parse::<u16>()
                .map_err(|error| darling::Error::from(syn::Error::new(entry.status.span(), error)))?;
            if !(100..=599).contains(&value) {
                return Err(spanned_error(entry.status, "response status must be in 100..=599"));
            }
            return Ok(Self::DescriptionOnly {
                status: value,
                description: entry.description.value(),
                source: entry.status,
            });
        }
        let meta: syn::Meta = syn::parse2(tokens).map_err(darling::Error::from)?;
        let syn::Meta::List(list) = &meta else {
            return Err(spanned_error(meta, "expected response(status = ..., body = ...) or STATUS = \"description\""));
        };
        if !list.path.is_ident("response") {
            return Err(spanned_error(list, "expected response(...)"));
        }
        let response = ResponseFields::from_list(&NestedMeta::parse_meta_list(list.tokens.clone())?).map_err(|error| error.with_span(list))?;
        if !(100..=599).contains(&response.status) {
            return Err(spanned_error(list, "response status must be in 100..=599"));
        }
        let body = response.body.as_ref().map(parse_type).transpose()?;
        let item = response.item.as_ref().map(parse_type).transpose()?;
        if item.is_some() && response.content_type.is_none() {
            return Err(spanned_error(list, "item requires an explicit content_type"));
        }
        let has_content = body.is_some() || item.is_some();
        if has_content && (response.status < 200 || matches!(response.status, 204 | 205 | 304)) {
            return Err(spanned_error(list, "this status cannot declare response content"));
        }
        if !has_content && response.content_type.is_some() {
            return Err(spanned_error(list, "content_type requires a body or item type"));
        }
        Ok(Self::Explicit(Box::new(ResponseMeta {
            source: meta,
            status: response.status,
            body,
            item,
            content_type: response.content_type,
            description: response.description,
        })))
    }
}

impl ResponseMeta {
    fn tokens(&self, gotcha: &proc_macro2::TokenStream) -> proc_macro2::TokenStream {
        let status = self.status;
        let description = self.description.clone().unwrap_or_else(|| format!("HTTP {status}"));
        // Validation requires an explicit `content_type` for an item, so the default only
        // applies to a body.
        let media_type = self.content_type.as_deref().unwrap_or("application/json");
        match (&self.body, &self.item) {
            (Some(body), Some(item)) => quote!(#gotcha::response::response_with_item::<#body, #item>(#status, #media_type, #description)),
            (Some(body), None) => quote!(#gotcha::response::response::<#body>(#status, #media_type, #description)),
            (None, Some(item)) => quote!(#gotcha::response::item_response::<#item>(#status, #media_type, #description)),
            (None, None) => quote!(#gotcha::response::empty_response(#status, #description)),
        }
    }
}

/// Validate a parameter-level `#[api(...)]` attribute. `#[api(skip)]` is the only supported
/// form, and it is parsed rather than matched by substring.
fn validate_parameter_skip(attr: &syn::Attribute) -> syn::Result<()> {
    match &attr.meta {
        syn::Meta::List(meta) if meta.path.is_ident("api") && matches!(meta.delimiter, syn::MacroDelimiter::Paren(_)) => {
            let nested = meta
                .parse_args_with(syn::punctuated::Punctuated::<syn::Meta, syn::Token![,]>::parse_terminated)
                .map_err(|_| unknown_parameter_attribute(meta))?;
            let mut nested = nested.iter();
            match (nested.next(), nested.next()) {
                (Some(syn::Meta::Path(path)), None) if path.is_ident("skip") => Ok(()),
                _ => Err(unknown_parameter_attribute(meta)),
            }
        }
        meta => Err(unknown_parameter_attribute(meta)),
    }
}

fn unknown_parameter_attribute(tokens: &impl quote::ToTokens) -> syn::Error {
    syn::Error::new_spanned(tokens, "unknown parameter-level #[api(...)]; only #[api(skip)] is supported")
}

/// Parse and validate the arguments of `#[api(...)]`.
fn parse_route_args(args: Vec<NestedMeta>) -> darling::Result<(RouteMeta, Vec<RequestBodyMeta>)> {
    let (request_bodies, args) = split_request_bodies(args)?;
    let meta = RouteMeta::from_list(&args)?;
    meta.validate()?;
    validate_request_bodies(&request_bodies)?;
    Ok((meta, request_bodies))
}

/// Add `error` to the errors one expansion reports.
fn push_error(errors: &mut Option<syn::Error>, error: syn::Error) {
    match errors {
        Some(errors) => errors.combine(error),
        None => *errors = Some(error),
    }
}

pub(crate) fn request_handler(args: TokenStream, input_stream: TokenStream) -> TokenStream {
    expand_request_handler(args.into(), input_stream.into())
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

fn expand_request_handler(args: TokenStream2, input_stream: TokenStream2) -> syn::Result<TokenStream2> {
    let gotcha = gotcha_crate_path();
    let (meta, request_bodies) = parse_route_args(NestedMeta::parse_meta_list(args)?)?;
    let skip_response = meta.skip_response.is_present();
    let declared_request_body = RequestBodyMeta::constructor(&request_bodies, &gotcha);
    let response_declarations = meta.responses.unwrap_or_default().0;
    let error_declarations = meta.errors.map(|errors| errors.0);
    let explicit_errors = error_declarations.is_some();
    // The statuses `errors(...)` will add, in either spelling. A `responses(STATUS = ...)`
    // entry applied after them may reword any of these.
    let error_statuses: Vec<u16> = error_declarations.iter().flatten().map(ResponseItem::status).collect();
    let drop_default = meta.drop_default.is_present();
    let group = if let Some(group_name) = meta.group {
        quote! { Some(#group_name) }
    } else {
        quote! { None }
    };
    let summary = if let Some(summary) = meta.summary {
        quote! { Some(#summary) }
    } else {
        quote! { None }
    };
    let deprecated = meta.deprecated.is_present();
    let security = match meta.security {
        None => quote! { None },
        Some(SecurityDeclarations::None) => quote! { Some(&[]) },
        Some(SecurityDeclarations::Alternatives(alternatives)) => {
            let rendered: Vec<_> = alternatives
                .into_iter()
                .map(|alt| {
                    if alt.schemes.is_empty() {
                        quote! { #gotcha::openapi::SecurityAlternative::OPTIONAL }
                    } else {
                        let entries: Vec<_> = alt
                            .schemes
                            .into_iter()
                            .map(|entry| {
                                let scheme = entry.scheme;
                                let scopes = entry.scopes;
                                quote! {
                                    #gotcha::openapi::OperationSecurity::new(#scheme, &[#(#scopes),*])
                                }
                            })
                            .collect();
                        quote! {
                            #gotcha::openapi::SecurityAlternative::all(&[#(#entries),*])
                        }
                    }
                })
                .collect();
            quote! { Some(&[#(#rendered),*]) }
        }
    };
    let mut input = syn::parse2::<ItemFn>(input_stream)?;

    let fn_ident = input.sig.ident.clone();
    let fn_ident_string = fn_ident.to_string();

    let operation_id = meta.id.unwrap_or(fn_ident_string.clone());

    let docs = match input.attrs.get_doc() {
        None => {
            quote!(None)
        }
        Some(t) => {
            quote! { Some(#t) }
        }
    };

    let mut params_token: Vec<proc_macro2::TokenStream> = Vec::new();
    let mut extractor_tokens: Vec<proc_macro2::TokenStream> = Vec::new();
    // Every parameter is checked before reporting, so all misspelled attributes show at once.
    let mut parameter_errors = None;
    for param in &input.sig.inputs {
        let FnArg::Typed(typed) = param else {
            continue;
        };
        let mut skip = false;
        for attr in typed.attrs.iter().filter(|attr| attr.path().is_ident("api")) {
            if let Err(error) = validate_parameter_skip(attr) {
                push_error(&mut parameter_errors, error);
            }
            skip = true;
        }
        if skip {
            continue;
        }
        let ty = &typed.ty;
        if declared_request_body.is_some() {
            // The declared body replaces whatever a body extractor would infer, without
            // registering the replaced type's schema. The extractor still runs, so its rejection
            // responses are still documented.
            params_token.push(quote! { #gotcha::openapi::parameters_only::<#ty> });
        } else {
            params_token.push(quote! { <#ty as #gotcha::ParameterProvider>::generate });
        }
        extractor_tokens.push(quote! { <#ty as #gotcha::ParameterProvider>::extractor_kinds });
    }
    if let Some(error) = parameter_errors {
        return Err(error);
    }
    let ret_type = match &input.sig.output {
        // A handler without an explicit return type returns `()`.
        ReturnType::Default => quote!(()),
        ReturnType::Type(_, ty) => quote!(#ty),
    };
    let ret_responses = if skip_response {
        // The return type is deliberately never mentioned: opaque types such as
        // `Sse<impl Stream<...>>` cannot be used in a trait path.
        quote!(#gotcha::oas::Responses {
            default: None,
            data: ::std::collections::BTreeMap::new()
        })
    } else if explicit_errors {
        quote!(<#ret_type as #gotcha::response::ResultResponse>::success_responses())
    } else {
        quote!(<#ret_type as #gotcha::Responsible>::response())
    };

    // Statements run in declaration order, so a shorthand and a long form for the same status
    // behave like two entries of one list. Errors join the inferred success contract first.
    let response_statements: Vec<_> = response_declarations
        .iter()
        .map(|item| match item {
            ResponseItem::Explicit(response) => {
                let tokens = response.tokens(&gotcha);
                quote!(responses.data.extend((#tokens).data);)
            }
            ResponseItem::DescriptionOnly { status, description, .. } => {
                quote!(#gotcha::response::describe_response(&mut responses, #status, #description);)
            }
        })
        .collect();
    let error_statements: Vec<_> = error_declarations
        .iter()
        .flatten()
        .map(|item| match item {
            ResponseItem::Explicit(response) => {
                let tokens = response.tokens(&gotcha);
                quote!(#gotcha::response::merge_responses(&mut responses, #tokens);)
            }
            ResponseItem::DescriptionOnly { status, description, .. } => quote!({
                #gotcha::response::describe_error_response(
                    &mut responses,
                    || <#ret_type as #gotcha::response::ErrorResponse>::error_responses(),
                    #status,
                    #description,
                );
            }),
        })
        .collect();

    input.sig.inputs.iter_mut().for_each(|param| {
        if let FnArg::Typed(typed) = param {
            // Remove only the #[api(...)] attributes, keep others
            typed.attrs.retain(|attr| !attr.path().is_ident("api"));
        }
    });

    // A description-only override names a status the return type must already infer, or one the
    // handler's `errors(...)` list adds first. The sets are trait constants, so a wrong status
    // fails to compile instead of producing a broken document.
    let inferred_statuses = if explicit_errors && !error_statuses.is_empty() {
        quote!(#gotcha::response::Statuses::union(
            <#ret_type as #gotcha::response::ResultResponse>::SUCCESS_STATUSES,
            #gotcha::response::Statuses::of(&[#(#error_statuses),*]),
        ))
    } else if explicit_errors {
        quote!(<#ret_type as #gotcha::response::ResultResponse>::SUCCESS_STATUSES)
    } else {
        quote!(<#ret_type as #gotcha::Responsible>::STATUSES)
    };
    let status_checks: Vec<_> = response_declarations
        .iter()
        .filter_map(|item| {
            let ResponseItem::DescriptionOnly { status, .. } = item else { return None };
            let message = if explicit_errors {
                format!(
                    "responses({status} = \"...\"): neither the success type's Responsible::STATUSES nor this handler's \
                     errors(...) declares a {status} response; declare it with responses(response(status = {status}, body = \"...\", \
                     description = ...)) or errors(response(status = {status}, body = \"...\", description = ...)) instead, or declare \
                     STATUSES on the type that produces the response (for WithStatus<T, N>, on T)"
                )
            } else {
                format!(
                    "responses({status} = \"...\"): the success type's Responsible::STATUSES does not declare a {status} \
                     response; declare it with responses(response(status = {status}, body = \"...\", description = ...)) instead, or declare \
                     STATUSES on the type that produces the response (for WithStatus<T, N>, on T)"
                )
            };
            Some(quote! {
                const _: () = {
                    if !#gotcha::response::Statuses::contains(#inferred_statuses, #status) {
                        panic!(#message);
                    }
                };
            })
        })
        .collect();

    // An error shorthand documents the error type's entry for the status, or its `default`
    // response moved to it. Without either, `into_openapi` would panic at startup.
    let error_status_checks: Vec<_> = error_declarations
        .iter()
        .flatten()
        .filter_map(|item| {
            let ResponseItem::DescriptionOnly { status, .. } = item else { return None };
            let message = format!(
                "errors({status} = \"...\"): the error type's Responsible::STATUSES does not declare a {status} response and its \
                 Responsible::HAS_DEFAULT is false; declare the status with errors(response(status = {status}, body = \"...\", description = ...)) \
                 instead, or, if the type that produces the response already documents that status or a default response, declare that in \
                 STATUSES or HAS_DEFAULT (for (StatusCode, T) and WithStatus<T, N>, on T)"
            );
            Some(quote! {
                const _: () = {
                    if !(#gotcha::response::Statuses::contains(<#ret_type as #gotcha::response::ErrorResponse>::STATUSES, #status)
                        || <#ret_type as #gotcha::response::ErrorResponse>::HAS_DEFAULT)
                    {
                        panic!(#message);
                    }
                };
            })
        })
        .collect();
    let ret = quote! {

        #input

        #(#status_checks)*
        #(#error_status_checks)*

        #gotcha::inventory::submit! {
            #gotcha::Operable {
                type_name: concat!(module_path!(), "::", #fn_ident_string),
                id: #operation_id,
                group: #group,
                summary: #summary,
                description: #docs,
                deprecated: #deprecated,
                security: #security,
                parameters: &[#(#params_token,)* #declared_request_body],
                extractors: &[#(#extractor_tokens,)*],
                responses: || {
                    let mut responses = #ret_responses;
                    // Declared Err alternatives join the inferred Ok contract, including shared statuses.
                    #(#error_statements)*
                    // Explicit declarations and description-only overrides apply in order.
                    #(#response_statements)*
                    if #drop_default {
                        if let Some(dropped) = responses.default.take() {
                            #gotcha::gotcha_core::registry::mark_dropped_response(&dropped);
                        }
                    }
                    assert!(!responses.data.is_empty() || responses.default.is_some(), "OpenAPI operation must declare at least one response");
                    responses
                },
            }
        }
    };
    Ok(ret)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(meta: syn::Meta) -> darling::Result<RouteMeta> {
        let syn::Meta::List(meta) = meta else { unreachable!() };
        RouteMeta::from_list(&NestedMeta::parse_meta_list(meta.tokens)?)
    }

    fn parse_validated(meta: syn::Meta) -> darling::Result<RouteMeta> {
        let meta = parse(meta)?;
        meta.validate()?;
        Ok(meta)
    }

    /// Parse `#[api(...)]` as the macro does: request bodies are split off, the rest is
    /// parsed as `RouteMeta`, and both halves are validated.
    fn parse_api(meta: syn::Meta) -> darling::Result<(RouteMeta, Vec<RequestBodyMeta>)> {
        let syn::Meta::List(meta) = meta else { unreachable!() };
        let (request_bodies, args) = split_request_bodies(NestedMeta::parse_meta_list(meta.tokens)?)?;
        Ok((RouteMeta::from_list(&args)?, request_bodies))
    }

    fn parse_api_validated(meta: syn::Meta) -> darling::Result<(RouteMeta, Vec<RequestBodyMeta>)> {
        let (route, request_bodies) = parse_api(meta)?;
        route.validate()?;
        validate_request_bodies(&request_bodies)?;
        Ok((route, request_bodies))
    }

    #[test]
    fn response_declarations_validate_statuses_and_body_types() {
        let meta = parse(syn::parse_quote!(api(
            responses(
                response(status = 201, body = "Vec<crate::User>", description = "Created"),
                response(status = 204)
            ),
            drop_default
        )))
        .unwrap();
        assert_eq!(meta.responses.unwrap().0.len(), 2);
        assert!(meta.drop_default.is_present());
        for invalid in [
            syn::parse_quote!(api(responses(response(status = 99)))),
            syn::parse_quote!(api(responses(response(status = 600)))),
            syn::parse_quote!(api(responses(response(status = 204, body = "String")))),
            syn::parse_quote!(api(responses(response(status = 200, body = "Vec<")))),
            syn::parse_quote!(api(responses(response(status = 200, content_type = "text/plain")))),
            syn::parse_quote!(api(responses(response(status = 404), response(status = 404)))),
        ] {
            assert!(parse(invalid).is_err());
        }
    }

    #[test]
    fn explicit_errors_require_nonempty_valid_response_declarations() {
        let meta = parse(syn::parse_quote!(api(errors(
            response(status = 404, body = "Problem", description = "Missing"),
            response(status = 409, body = "Problem")
        ))))
        .unwrap();
        assert_eq!(meta.errors.unwrap().0.len(), 2);
        assert!(parse(syn::parse_quote!(api(errors()))).is_err());
        // Both attributes use the same response validation; one invalid case checks the wiring.
        assert!(parse(syn::parse_quote!(api(errors(response(status = 600))))).is_err());
    }

    #[test]
    fn skip_response_requires_a_nonempty_standalone_contract() {
        let meta = parse_validated(syn::parse_quote!(api(skip_response, responses(response(status = 201, body = "User"))))).unwrap();
        assert!(meta.skip_response.is_present());

        for invalid in [
            syn::parse_quote!(api(skip_response)),
            syn::parse_quote!(api(skip_response, responses())),
            syn::parse_quote!(api(skip_response, responses(response(status = 200)), drop_default)),
            syn::parse_quote!(api(skip_response, errors(response(status = 404)), responses(response(status = 200)))),
        ] {
            assert!(parse_validated(invalid).is_err());
        }
    }

    #[test]
    fn parameter_attributes_are_parsed_structurally() {
        let skip: syn::Attribute = syn::parse_quote!(#[api(skip)]);
        assert!(validate_parameter_skip(&skip).is_ok());

        for invalid in [
            syn::parse_quote!(#[api(skipper)]),
            syn::parse_quote!(#[api(skip = true)]),
            syn::parse_quote!(#[api()]),
            syn::parse_quote!(#[api(skip, skip)]),
            syn::parse_quote!(#[api(id = "not_a_parameter")]),
        ] {
            let error = validate_parameter_skip(&invalid).unwrap_err();
            assert!(error.to_string().contains("only #[api(skip)] is supported"));
        }
    }

    #[test]
    fn request_body_declarations_default_content_type_and_requiredness() {
        let (_, bodies) = parse_api(syn::parse_quote!(api(request_body(body = "UploadForm")))).unwrap();
        let declaration = &bodies[0];
        assert_eq!(declaration.content_type, "application/json");
        assert!(declaration.required);
        assert_eq!(declaration.description, None);

        let (_, bodies) = parse_api(syn::parse_quote!(api(request_body(
            content_type = "multipart/form-data",
            body = "UploadForm",
            description = "File upload",
            required = false
        ))))
        .unwrap();
        let declaration = &bodies[0];
        assert_eq!(declaration.content_type, "multipart/form-data");
        assert_eq!(declaration.description.as_deref(), Some("File upload"));
        assert!(!declaration.required);
    }

    #[test]
    fn request_body_declarations_validate_body_types_and_media_types() {
        for invalid in [
            // `body` is mandatory and must name a type.
            syn::parse_quote!(api(request_body(content_type = "text/plain"))),
            syn::parse_quote!(api(request_body(body = "Vec<"))),
            syn::parse_quote!(api(request_body(body = "Upload", unknown = "x"))),
            syn::parse_quote!(api(request_body)),
            syn::parse_quote!(api(request_body = "Upload")),
        ] {
            assert!(parse_api(invalid).is_err());
        }

        for invalid in [
            // Entries describe one body, so media types must be distinct and the shared
            // description and requiredness must agree.
            syn::parse_quote!(api(
                request_body(body = "Upload", content_type = "application/json"),
                request_body(body = "Upload", content_type = "application/json")
            )),
            syn::parse_quote!(api(
                request_body(body = "A", required = true),
                request_body(body = "B", content_type = "text/plain", required = false)
            )),
            syn::parse_quote!(api(
                request_body(body = "A", description = "one"),
                request_body(body = "B", content_type = "text/plain", description = "two")
            )),
        ] {
            assert!(parse_api_validated(invalid).is_err());
        }

        let (_, bodies) = parse_api_validated(syn::parse_quote!(api(
            request_body(body = "A", content_type = "application/json", description = "payload", required = true),
            request_body(body = "B", content_type = "text/plain", description = "payload", required = true)
        )))
        .unwrap();
        assert_eq!(bodies.len(), 2);
    }

    #[test]
    fn status_shorthand_parses_alongside_the_long_form() {
        let meta = parse(syn::parse_quote!(api(
            responses(200 = "Stored", response(status = 201, body = "User", description = "Created")),
            errors(404 = "Missing", 409 = "Duplicate", response(status = 500, body = "Problem"))
        )))
        .unwrap();
        let responses = meta.responses.unwrap().0;
        assert_eq!(responses.len(), 2);
        assert!(matches!(&responses[0], ResponseItem::DescriptionOnly { status: 200, description, .. } if description == "Stored"));
        assert!(matches!(&responses[1], ResponseItem::Explicit(response) if response.status == 201));
        let errors = meta.errors.unwrap().0;
        assert_eq!(errors.len(), 3);
        assert!(matches!(&errors[0], ResponseItem::DescriptionOnly { status: 404, .. }));
        assert!(matches!(&errors[1], ResponseItem::DescriptionOnly { status: 409, .. }));
        assert!(matches!(&errors[2], ResponseItem::Explicit(response) if response.status == 500));

        // A status may be written only once per list, whatever the form.
        for invalid in [
            syn::parse_quote!(api(responses(200 = "one", 200 = "two"))),
            syn::parse_quote!(api(responses(200 = "one", response(status = 200, body = "User")))),
            syn::parse_quote!(api(errors(404 = "one", response(status = 404, body = "Problem")))),
            syn::parse_quote!(api(responses(99 = "too small"))),
            syn::parse_quote!(api(responses(600 = "too large"))),
            syn::parse_quote!(api(responses(200 = 42))),
            syn::parse_quote!(api(responses(status = 200))),
        ] {
            assert!(parse(invalid).is_err());
        }
    }

    #[test]
    fn status_shorthand_cannot_stand_in_for_skip_response() {
        // The shorthand rewords an inferred response, and `skip_response` infers none.
        assert!(parse_validated(syn::parse_quote!(api(skip_response, responses(200 = "hello")))).is_err());
        assert!(parse_validated(syn::parse_quote!(api(responses(200 = "hello")))).is_ok());
    }

    #[test]
    fn status_shorthand_keeps_the_content_rules_of_its_attribute() {
        // A `responses` shorthand rewords an inferred response and adds no body, so a bodyless
        // status is fine; whether that response is bodyless is the success type's contract.
        assert!(parse(syn::parse_quote!(api(responses(204 = "No content")))).is_ok());
        // An `errors` shorthand takes the error type's body, which a bodyless status cannot
        // carry; the long form rejects content there, so the shorthand rejects the status.
        for invalid in [
            syn::parse_quote!(api(errors(199 = "No content"))),
            syn::parse_quote!(api(errors(204 = "No content"))),
            syn::parse_quote!(api(errors(205 = "No content"))),
            syn::parse_quote!(api(errors(304 = "No content"))),
        ] {
            let error = parse(invalid).unwrap_err().to_string();
            assert!(error.contains("this status cannot declare response content"), "{error}");
        }
        // The status itself still has to be in range and written once.
        assert!(parse(syn::parse_quote!(api(responses(0 = "bad")))).is_err());
        assert!(parse(syn::parse_quote!(api(responses(700 = "bad")))).is_err());
    }

    #[test]
    fn status_shorthand_parses_the_status_and_description() {
        let meta = parse(syn::parse_quote!(api(responses(200 = "Stored")))).unwrap();
        let ResponseItem::DescriptionOnly { status, description, .. } = &meta.responses.unwrap().0[0] else {
            unreachable!()
        };
        assert_eq!(*status, 200);
        assert_eq!(description, "Stored");
    }

    #[test]
    fn response_declaration_errors_accumulate() {
        // Two unknown fields in one entry: darling collects them before the span is applied.
        let error = parse(syn::parse_quote!(api(responses(response(status = 200, bdy = "User", descripton = "Found")))))
            .unwrap_err()
            .to_string();
        assert!(error.contains("bdy"), "{error}");
        assert!(error.contains("descripton"), "{error}");

        // Two entries: each is parsed even when an earlier one is malformed.
        let error = parse(syn::parse_quote!(api(responses(
            response(status = 200, bdy = "User"),
            response(status = 201, descripton = "Created")
        ))))
        .unwrap_err()
        .to_string();
        assert!(error.contains("bdy"), "{error}");
        assert!(error.contains("descripton"), "{error}");
    }

    #[test]
    fn declaration_errors_name_their_own_attribute() {
        assert!(parse(syn::parse_quote!(api(errors))).unwrap_err().to_string().contains("expected errors(...)"));
        assert!(parse(syn::parse_quote!(api(responses)))
            .unwrap_err()
            .to_string()
            .contains("expected responses(...)"));
    }

    #[test]
    fn item_declarations_require_a_content_type_and_a_content_status() {
        let meta = parse(syn::parse_quote!(api(responses(response(
            status = 200,
            content_type = "text/event-stream",
            item = "Event"
        )))))
        .unwrap();
        let ResponseItem::Explicit(response) = &meta.responses.unwrap().0[0] else {
            unreachable!()
        };
        let item = response.item.as_ref().map(|item| quote!(#item).to_string());
        assert_eq!(item.as_deref(), Some("Event"));

        for invalid in [
            syn::parse_quote!(api(responses(response(status = 200, item = "Event")))),
            syn::parse_quote!(api(responses(response(status = 200, item = "Vec<")))),
            syn::parse_quote!(api(responses(response(status = 204, content_type = "text/event-stream", item = "Event")))),
            syn::parse_quote!(api(responses(response(status = 101, content_type = "text/event-stream", item = "Event")))),
        ] {
            assert!(parse_validated(invalid).is_err());
        }
    }

    #[test]
    fn security_accepts_single_multiple_and_optional_none_and_scoped_forms() {
        let single = parse(syn::parse_quote!(api(security = "bearerAuth"))).unwrap();
        let SecurityDeclarations::Alternatives(alts) = single.security.unwrap() else {
            panic!("expected alternatives");
        };
        assert_eq!(alts.len(), 1);
        assert_eq!(alts[0].schemes.len(), 1);
        assert_eq!(alts[0].schemes[0].scheme, "bearerAuth");
        assert!(alts[0].schemes[0].scopes.is_empty());

        let none = parse(syn::parse_quote!(api(security(none)))).unwrap();
        assert!(matches!(none.security, Some(SecurityDeclarations::None)));

        let multi = parse(syn::parse_quote!(api(security(
            "bearer-auth",
            "oauth2" = ["read:items", "write:items",],
            "api.key" = [],
            "oauth2" = ["admin"],
            all("bearer-auth", "api.key"),
            all("oauth2" = ["read:items"], "api.key"),
            optional,
        ))))
        .unwrap();
        let SecurityDeclarations::Alternatives(alts) = multi.security.unwrap() else {
            panic!("expected alternatives");
        };
        assert_eq!(alts.len(), 7);
        assert_eq!(alts[0].schemes[0].scheme, "bearer-auth");
        assert_eq!(alts[1].schemes[0].scheme, "oauth2");
        assert_eq!(alts[1].schemes[0].scopes, ["read:items", "write:items"]);
        assert_eq!(alts[4].schemes.len(), 2);
        assert_eq!(alts[4].schemes[0].scheme, "bearer-auth");
        assert_eq!(alts[4].schemes[1].scheme, "api.key");
        assert_eq!(alts[5].schemes[0].scopes, ["read:items"]);
        assert!(alts[6].schemes.is_empty(), "optional emits empty requirement object");
    }

    #[test]
    fn security_rejects_malformed_empty_or_duplicate_entries() {
        for invalid in [
            syn::parse_quote!(api(security)),
            syn::parse_quote!(api(security())),
            syn::parse_quote!(api(security = "")),
            syn::parse_quote!(api(security = "bearer auth")),
            syn::parse_quote!(api(security = 123)),
            syn::parse_quote!(api(security(""))),
            syn::parse_quote!(api(security("bad/scheme"))),
            syn::parse_quote!(api(security("oauth2" = "read"))),
            syn::parse_quote!(api(security("oauth2" = [""]))),
            syn::parse_quote!(api(security("oauth2" = [123]))),
            syn::parse_quote!(api(security("oauth2" = ["read", "read"]))),
            syn::parse_quote!(api(security("bearerAuth", "bearerAuth"))),
            syn::parse_quote!(api(security("oauth2" = ["read", "write"], "oauth2" = ["write", "read"]))),
            syn::parse_quote!(api(security(all()))),
            syn::parse_quote!(api(security(all("a", "a")))),
            syn::parse_quote!(api(security(all("a", "b"), all("b", "a")))),
            syn::parse_quote!(api(security(all("a"), "a"))),
            syn::parse_quote!(api(security(none, "bearerAuth"))),
            syn::parse_quote!(api(security(none, optional))),
            syn::parse_quote!(api(security(none, none))),
            syn::parse_quote!(api(security(optional, optional))),
            syn::parse_quote!(api(security(unknown_keyword))),
            syn::parse_quote!(api(security = "a", security = "b")),
        ] {
            assert!(parse(invalid).is_err());
        }
    }
}
