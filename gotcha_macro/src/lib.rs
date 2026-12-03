//! # Gotcha Macro
//!
//! Procedural macros for the Gotcha web framework, providing automatic OpenAPI schema generation
//! and enhanced route handling capabilities.
//!
//! ## Macros
//!
//! - `#[api]` - Generates OpenAPI documentation for route handlers
//! - `#[derive(Schematic)]` - Generates OpenAPI schemas for request/response types
//!
//! ## Example Usage
//!
//! ```rust,ignore
//! use gotcha::{api, Json, Path, Schematic};
//! use serde::{Deserialize, Serialize};
//!
//! #[derive(Schematic, Serialize, Deserialize)]
//! struct User {
//!     id: u32,
//!     name: String,
//!     email: String,
//! }
//!
//! /// Get user by ID
//! #[api(id = "get_user", group = "users")]
//! async fn get_user(Path(id): Path<u32>) -> Json<User> {
//!     // Implementation here
//! }
//! ```

use darling::FromMeta;
use proc_macro::TokenStream;

mod route;
mod schematic;

pub(crate) mod utils;

/// Generates OpenAPI documentation for route handler functions.
///
/// This attribute macro automatically generates OpenAPI operation specifications
/// based on the function signature, parameters, and return types.
///
/// ## Attributes
///
/// - `id` - Unique operation ID for the endpoint
/// - `group` - Group/tag for organizing operations in documentation
/// - `summary` - Human-readable operation summary (defaults to the id in Title Case)
/// - `deprecated` - Marks the operation as deprecated, e.g. `#[api(deprecated)]`
/// - `security` - Security requirement(s) for this operation. Accepts the single-scheme shorthand
///   `#[api(security = "bearerAuth")]`, an explicit public override `#[api(security(none))]`
///   (emits `"security": []`), or a list of OR alternatives with optional scopes, compound AND
///   groups, and optional anonymous access:
///   `#[api(security("bearerAuth", "oauth2" = ["read:items"], all("bearerAuth", "apiKey"), optional))]`.
///   Every referenced scheme must be declared on the application (with `Gotcha::security_scheme`
///   or an `.openapi(..)` transform).
/// - `responses(response(status = 404, body = "ApiError", description = "Not found"))` -
///   Explicit response declarations, replacing inferred entries for those statuses. `body`
///   is an optional Rust type string; `content_type` defaults to `application/json` for bodies.
///   `item = "Event"` declares the OpenAPI 3.2 `itemSchema` for sequential media types such as
///   `text/event-stream`, requires an explicit `content_type`, and is independent of `body`. For
///   `text/event-stream` it must describe the parsed event envelope (`data` plus the optional
///   `event`, `id`, and `retry` fields), not only JSON carried inside `data`.
/// - `responses(200 = "Stored")` - the shorthand form changes only the description of the
///   response the success type already infers for that status. The body and content type stay as
///   inferred, and the status must be one the success type documents: `Responsible::STATUSES`
///   carries that list, so a custom implementation must declare it. With `errors(...)` present,
///   a status that list declares also qualifies, because errors are applied first. Overriding
///   any other status is a compile error. Shorthand and `response(...)` entries mix freely in
///   one list and apply in written order.
/// - `request_body(content_type = "multipart/form-data", body = "UploadForm", description = "Upload", required = true)` -
///   Declare the request body instead of inferring it from extractor parameters. `body` is a
///   required Rust type string; `content_type` defaults to `application/json` (matching
///   `response(...)`) and `required` defaults to `true`. The declaration replaces the body
///   contributed by `Json`, `Form`, `Multipart`, and their wrappers; path, query, header, and
///   cookie parameters are unaffected. Repeat the entry with distinct `content_type` values to
///   document several representations of one body; the entries must agree on `description` and
///   `required`. Body types must implement `Schematic` and are registered as components exactly
///   like response bodies. A custom body extractor that leaves
///   `ParameterProvider::is_request_body()` at its default still has its replaced body type
///   registered as a component; the declaration still wins. Use `gotcha::openapi::Binary` for a
///   file field in a multipart form.
/// - `errors(response(status = 404, body = "ErrorBody", description = "Not found"))` -
///   Fully describe the `Err` branch of `Result<T, E>` (including type aliases). Requires at
///   least one declaration and only infers `T: Responsible`; `E` does not need `Responsible`.
///   Uses the same fields as `responses`. Error alternatives merge with the inferred success
///   contract; `responses(...)` overrides matching statuses afterward.
/// - `errors(404 = "Not found")` - the shorthand form declares that status with the body and
///   content type `E` documents: its own entry for the status, or its `default` response when
///   the status is only known at runtime. The macro reads `Responsible::STATUSES` and
///   `Responsible::HAS_DEFAULT` in a `const` context; a status the error type documents neither
///   way is a compile error, as is a status that cannot carry content (`1xx`, `204`, `205`,
///   `304`). This form requires `E: Responsible`; the long `response(...)` form keeps working
///   for error types without one. Shorthand and long-form entries mix freely and apply in
///   written order.
/// - `drop_default` - Remove the inferred `default` response. At least one response must remain.
/// - `skip_response` - Do not infer responses from the return type. The nonempty `responses(...)`
///   list describes the return-type part of the contract, and the return type is never placed in
///   a trait path, so opaque types such as `Sse<impl Stream<...>>` are accepted. Rejection
///   responses of Gotcha extractor arguments are still added, and explicit statuses still win.
///   Cannot be combined with `errors(...)` (declare every status in `responses(...)`) or
///   `drop_default` (nothing is inferred to drop).
/// - On a handler parameter, `#[api(skip)]` excludes that extractor from the documented
///   parameters and rejection responses. Its `ParameterProvider::extractor_kinds` is not
///   queried, so argument types without a `ParameterProvider` implementation still compile.
///   Declare any rejection the extractor can send with `errors(...)` or `responses(...)`. It
///   accepts exactly that form; other parameter-level `#[api(...)]` contents are compile errors.
///
/// ## Extractor rejection responses
///
/// Every documented argument that uses one of Gotcha's extractor providers (`Json`, `Form`,
/// `Query`, `Path`, `Multipart`, `TypedHeader`, `Header`, `Cookie`, or `Valid`) contributes the
/// rejection responses that provider can produce. The statuses come from the provider and the
/// body comes from the application's `XxxConfig` handler (`ErrorBody` by default); the document
/// assembly adds them at generation time. A status declared in `errors(...)` or `responses(...)`
/// wins over the automatic one. Axum's own extractors and custom `ParameterProvider`
/// implementations contribute nothing. Applications can opt out with
/// `Gotcha::document_extractor_errors(false)` or `GotchaApp::document_extractor_errors`.
///
/// Response and request body declarations describe HTTP behavior; they do not change what the
/// handler sends or reads. `errors(...)` preserves any `default` from the success branch unless
/// `drop_default` is explicit.
/// The error type still needs `IntoResponse` when the handler is registered on a router, and
/// declared body and item types must implement `Schematic`. Without `errors(...)` or
/// `skip_response`, the whole return type must implement `Responsible`, even when `responses(...)`
/// is present.
///
/// ## Example
///
/// ```rust,ignore
/// use gotcha::{api, Json, Path, Schematic};
///
/// #[derive(Schematic)]
/// struct User { id: u32, name: String }
///
/// /// Get user by ID
/// #[api(id = "get_user", group = "users")]
/// async fn get_user(Path(id): Path<u32>) -> Json<User> {
///     // Implementation
/// }
/// ```
///
/// Streaming handlers can declare their return-type contract explicitly:
///
/// ```rust,ignore
/// // For `text/event-stream`, `item` describes the parsed event, not the JSON in `data`.
/// #[api(
///     skip_response,
///     responses(response(status = 200, content_type = "text/event-stream", item = "ChatSseEvent"))
/// )]
/// async fn events() -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
///     // Implementation
/// }
/// ```
///
/// A multipart form has no type for `Multipart` to infer, so declare the form it accepts:
///
/// ```rust,ignore
/// use gotcha::openapi::Binary;
/// use gotcha::{api, Multipart, Schematic};
///
/// #[derive(Schematic)]
/// struct UploadForm {
///     file: Binary,
///     title: String,
/// }
///
/// #[api(request_body(content_type = "multipart/form-data", body = "UploadForm"))]
/// async fn upload(_form: Multipart) -> String {
///     // Read the fields with `Multipart`; the declaration documents the wire format.
///     String::new()
/// }
/// ```
#[proc_macro_attribute]
pub fn api(args: TokenStream, input_stream: TokenStream) -> TokenStream {
    route::request_handler(args, input_stream)
}

/// Derives OpenAPI schema generation for structs and enums.
///
/// This derive macro automatically implements the `Schematic` trait,
/// which generates OpenAPI JSON schemas for request and response types.
///
/// ## Dependencies
///
/// `Schematic` is defined in `gotcha_core`. Libraries can depend on that crate alone
/// and use `#[derive(gotcha_core::Schematic)]`; applications can use
/// `#[derive(gotcha::Schematic)]` without adding a separate core dependency. Neither form
/// requires importing the trait into scope, and neither requires gotcha's `openapi`
/// feature: `Schematic` is available in every build.
///
/// Generated paths prefer a direct `gotcha_core` dependency, then the core re-export
/// in `gotcha`. Cargo dependency renames are recognized for both. For a custom facade,
/// use `#[schematic(crate = "path::to::gotcha_core")]` to select its core re-export.
/// This overrides every generated support path, including field metadata.
///
/// ## Serde attributes
///
/// A named field's presence and nullability follow the serde attributes already on it, so the
/// schema matches what deserialization requires and serialization writes:
///
/// - `deserialize_with` or `with` without a `default` makes the field required, including
///   `Option<T>`. Combined with a recognized `Option::is_none` skip it is asymmetric (input
///   requires the key, output may omit it), so that case stays optional and nullable.
/// - `skip_serializing_if = "Option::is_none"` (also the `std::option::` and `core::option::`
///   paths) makes an `Option<T>` field optional and removes its null branch.
/// - `default` on the field or on a struct container (direct fields only; `flatten` fields keep
///   the inner type's requiredness), and any other `skip_serializing_if` predicate, make the
///   field optional.
///
/// `Option<Option<T>>` always produces a single null branch. The README section
/// "Optional and nullable fields" maps each pattern to its schema and zod equivalent.
///
/// A type has one schema, so it cannot describe both directions where serde writes and reads
/// different names (`rename(serialize = .., deserialize = ..)` and the `rename_all` forms). The
/// identifier, under a `rename_all = ".."`, stays when it is right in a direction, so a one-sided
/// form leaves the name as it is; otherwise the schema uses the name serde writes. `Valid` errors
/// and query and path parameters use the name serde reads.
///
/// A `#[serde(skip)]` variant is left out. One skipped in a single direction stays, because the
/// other direction uses it. An enum with an `#[serde(untagged)]` variant documents that variant
/// without the tag, and its branches with `anyOf` and no `discriminator`, because serde takes the
/// first match and the untagged branch has no tag.
///
/// With `from` or `try_from` and `into` naming the same type `P`, the type is documented as the
/// proxy `P`, which must implement `Schematic`: its component holds `P`'s schema. Any other
/// conversion leaves the type's own fields and adds no bound, because one schema cannot describe
/// both directions there.
///
/// `deny_unknown_fields` adds `additionalProperties: false` to a struct and to the bodies of struct
/// variants, and in an adjacently tagged enum to the object holding the tag and the content. A
/// struct or variant with a `#[serde(flatten)]` field stays open, because serde documents the
/// combination as unsupported, and so does one with a field skipped in one direction or with a
/// different name in each, because the schema leaves out a key serde reads or writes. A struct with
/// `tag` stays open and without the tag, because serde writes it and rejects a request carrying it.
/// A conversion leaves the type open too, because serde writes or reads another type.
///
/// ## Field attributes
///
/// Individual fields can be annotated with `#[schematic(...)]` to enrich the
/// generated schema with *documentation* metadata. All keys are optional:
/// `title`, `description`, `example`, `default`, `format`, and `as`.
///
/// An explicit `description` overrides the field's doc comment, and `example` /
/// `default` preserve their JSON type (`example = 42` stays a number, not `"42"`).
/// The `example` attribute emits an OpenAPI 3.2 schema `examples` array.
///
/// `#[schematic(as = "Type")]` describes the field as `Type` without changing its Rust type.
/// `Type` supplies the schema and the requiredness/nullability, and it is also the source of
/// nested validation wire names, so the original field type need not implement `Schematic`.
/// The serde presence rules below still apply on top: an optional field keeps its nullable
/// schema by describing it as an optional type, for example a custom URL type that serializes
/// to a string:
///
/// ```rust,ignore
/// struct MyUrl(String); // no `Schematic` implementation
///
/// #[derive(Schematic)]
/// struct Link {
///     #[schematic(as = "String")]
///     url: MyUrl,
///     #[schematic(as = "Option<String>")]
///     title: Option<MyUrl>,
/// }
/// ```
///
/// Validation constraints belong in `#[validate(...)]` (the validator crate), not `#[schematic]`,
/// so a rule is written once. Where they map cleanly they are also reflected in the schema:
/// `range` → minimum/maximum, `length` → minItems/maxItems for arrays, minProperties/maxProperties
/// for objects, and minLength/maxLength for strings; `email`/`url` → format.
///
/// ```rust,ignore
/// #[derive(Schematic, Serialize, Deserialize)]
/// struct CreateUserRequest {
///     #[schematic(description = "User's full name", example = "Ada Lovelace")]
///     name: String,
///     #[schematic(format = "email")]
///     email: String,
///     #[schematic(default = 18)]
///     age: u8,
/// }
/// ```
///
/// ## Variant attributes
///
/// An enum variant accepts `#[schematic(title = "...", description = "...")]`. They are added
/// to that variant's schema branch; a doc comment on the variant is the description fallback,
/// and an explicit `description` wins over it. When the branch also receives a field
/// description (an internally tagged newtype variant), the variant's description wins over the
/// field's.
///
/// Only these two keys are accepted: `example`/`default`/`format` are field metadata and a
/// literal cannot be valid on an object-shaped branch. Unknown keys are compile errors.
///
/// Branches that are not objects (an untagged newtype/tuple variant, or a unit variant of an
/// `untagged` enum) and all-unit *externally tagged* enums (a plain string enum) have nowhere
/// to put the annotations and drop them.
///
/// Doc comments on tuple/newtype *fields* are not descriptions; only an explicit
/// `#[schematic(description = "...")]` documents them.
///
/// ## Example
///
/// ```rust,ignore
/// use gotcha::Schematic;
/// use serde::{Deserialize, Serialize};
///
/// #[derive(Schematic, Serialize, Deserialize)]
/// struct CreateUserRequest {
///     /// User's full name
///     name: String,
///     /// User's email address
///     email: String,
/// }
///
/// #[derive(Schematic, Serialize, Deserialize)]
/// enum UserType {
///     Admin,
///     Regular,
///     Guest,
/// }
/// ```
#[proc_macro_derive(Schematic, attributes(schematic))]
pub fn derive_parameter(input: TokenStream) -> TokenStream {
    schematic::handler(input.into()).unwrap_or_else(syn::Error::into_compile_error).into()
}

/// Marks a struct as the application configuration so it can be extracted directly with
/// axum's `State<T>` in handlers.
///
/// It generates `impl FromRef<GotchaContext<S, Self>> for Self`, pulling the application's own
/// settings out of the loaded configuration. Without this, handlers would have to extract
/// `State<ConfigWrapper<Config>>` and reach through the wrapper.
///
/// The struct must be `Clone` and non-generic. Extraction itself does not require
/// `Serialize`, `Deserialize`, or `Default`.
///
/// ```ignore
/// use gotcha::prelude::*;
/// use serde::{Deserialize, Serialize};
///
/// #[config]
/// #[derive(Clone, Default, Serialize, Deserialize)]
/// struct Config {
///     name: String,
/// }
///
/// async fn handler(State(config): State<Config>) -> impl Responder {
///     config.name.clone()
/// }
/// ```
#[proc_macro_attribute]
pub fn config(_attr: TokenStream, item: TokenStream) -> TokenStream {
    let input = syn::parse_macro_input!(item as syn::DeriveInput);
    let ident = input.ident.clone();
    let gotcha = crate::utils::gotcha_crate_path();

    let generated = if input.generics.params.is_empty() {
        quote::quote! {
            impl<__GotchaState>
                #gotcha::axum::extract::FromRef<#gotcha::GotchaContext<__GotchaState, #ident>> for #ident
            {
                fn from_ref(context: &#gotcha::GotchaContext<__GotchaState, #ident>) -> Self {
                    ::core::clone::Clone::clone(&context.config.app)
                }
            }
        }
    } else {
        syn::Error::new_spanned(
            &input.generics,
            "#[config] does not support generic structs; implement `FromRef<GotchaContext<S, Self>>` manually",
        )
        .to_compile_error()
    };

    quote::quote! {
        #input
        #generated
    }
    .into()
}

/// Marks a struct as a Gotcha application state so it can be extracted directly
/// with axum's `State<T>` in handlers.
///
/// It generates `impl<C> FromRef<GotchaContext<T, C>> for T`, which
/// pulls the state out of the `GotchaContext` that the framework injects as the
/// axum state. Without this, handlers would have to extract the whole
/// `State<GotchaContext<T, C>>` and reach into `.state`.
///
/// The struct must be `Clone` and non-generic. (For a generic state, write the
/// `FromRef` impl by hand.)
///
/// ```ignore
/// use gotcha::prelude::*;
///
/// #[state]
/// #[derive(Clone, Default)]
/// struct AppState {
///     started_at: std::time::SystemTime,
/// }
///
/// async fn handler(State(state): State<AppState>) -> impl Responder {
///     format!("{:?}", state.started_at)
/// }
/// ```
#[proc_macro_attribute]
pub fn state(_attr: TokenStream, item: TokenStream) -> TokenStream {
    let input = syn::parse_macro_input!(item as syn::DeriveInput);
    let ident = input.ident.clone();
    let gotcha = crate::utils::gotcha_crate_path();

    let generated = if input.generics.params.is_empty() {
        quote::quote! {
            impl<__GotchaConfig> #gotcha::axum::extract::FromRef<#gotcha::GotchaContext<#ident, __GotchaConfig>> for #ident {
                fn from_ref(context: &#gotcha::GotchaContext<#ident, __GotchaConfig>) -> Self {
                    ::core::clone::Clone::clone(&context.state)
                }
            }
        }
    } else {
        syn::Error::new_spanned(
            &input.generics,
            "#[state] does not support generic structs; implement `FromRef<GotchaContext<Self, C>>` manually",
        )
        .to_compile_error()
    };

    quote::quote! {
        #input
        #generated
    }
    .into()
}
