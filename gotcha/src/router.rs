use std::convert::Infallible;

use crate::routing::MethodRouter;
use axum::extract::Request;
use axum::handler::Handler;
pub use axum::response::IntoResponse as Responder;
use axum::routing::{MethodFilter, MethodRouter as AxumMethodRouter, Route};
use axum::Router;
use tower_layer::Layer;
use tower_service::Service;

#[cfg(feature = "openapi")]
use axum::http::Method;

#[cfg(feature = "openapi")]
use crate::{openapi::transforms::OpenApiTransforms, Operable};

// Retain the existing hidden lookup path for callers of the descriptor API.
#[doc(hidden)]
#[cfg(feature = "openapi")]
pub use crate::routing::extract_operable;

#[cfg(feature = "openapi")]
use std::collections::{BTreeMap, HashMap};

/// Canonicalize a nested documentation path using Axum's `path_for_nested_route` rules.
/// Only the join boundary is normalized: a prefix's trailing slash is significant for a
/// child root, and intentional empty path segments elsewhere must remain intact.
#[cfg(feature = "openapi")]
fn canonicalize_nested_path(prefix: &str, child_path: &str) -> String {
    if prefix.ends_with('/') {
        format!("{prefix}{}", child_path.trim_start_matches('/'))
    } else if child_path == "/" {
        prefix.to_owned()
    } else {
        format!("{prefix}{child_path}")
    }
}

/// Generates the per-HTTP-method shorthand (`get`, `post`, …) on the router.
macro_rules! implement_method {
    ($method:expr, $fn_name: tt ) => {
        #[doc = concat!("Route `", stringify!($fn_name), "` requests for `path` to `handler`.")]
        pub fn $fn_name<H: Handler<T, State>, T: 'static>(self, path: &str, handler: H) -> Self {
            self.method_route(path, $method, handler)
        }
    };
}

/// # GotchaRouter
///
/// A router for Gotcha web applications.
pub struct GotchaRouter<State = ()> {
    #[cfg(feature = "openapi")]
    /// The operations for the router, kept as their `Operable` descriptors: the `Operation` is
    /// only built when documentation is requested, so every route's schemas are generated inside a
    /// single collection scope and can share `components/schemas`.
    pub(crate) operations: std::collections::HashMap<(String, Method), &'static Operable>,
    /// Child transforms in composition order, followed by this router's own transforms.
    #[cfg(feature = "openapi")]
    openapi_transforms: OpenApiTransforms,
    /// Application-level `info` block for the generated document. `Info` describes the whole
    /// application, so `nest` and `merge` keep the parent's value rather than merging children.
    #[cfg(feature = "openapi")]
    openapi_info: oas::Info,
    /// Target OpenAPI Specification version for the generated document. Application-level, so
    /// `nest` and `merge` keep the parent's value.
    #[cfg(feature = "openapi")]
    openapi_version: crate::OpenApiVersion,
    /// Security schemes emitted under `components.securitySchemes`.
    #[cfg(feature = "openapi")]
    security_schemes: BTreeMap<String, oas::SecurityScheme>,
    /// Per-extractor rejection configurations, applied when the application is assembled.
    pub(crate) extractor_configs: crate::extract::ExtractorConfigs,
    /// Whether operations document Gotcha's extractor rejection responses.
    #[cfg(feature = "openapi")]
    pub(crate) document_extractor_errors: bool,
    pub(crate) router: Router<State>,
}
impl<State: Clone + Send + Sync + 'static> Default for GotchaRouter<State> {
    fn default() -> Self {
        Self {
            #[cfg(feature = "openapi")]
            operations: Default::default(),
            #[cfg(feature = "openapi")]
            openapi_transforms: Default::default(),
            #[cfg(feature = "openapi")]
            openapi_info: crate::openapi::default_info(),
            #[cfg(feature = "openapi")]
            openapi_version: crate::OpenApiVersion::default(),
            #[cfg(feature = "openapi")]
            security_schemes: BTreeMap::new(),
            extractor_configs: Default::default(),
            #[cfg(feature = "openapi")]
            document_extractor_errors: true,
            router: Router::new(),
        }
    }
}

impl<State: Clone + Send + Sync + 'static> GotchaRouter<State> {
    /// Register a method router together with its annotated handlers' OpenAPI metadata.
    /// # Examples
    ///
    /// ```rust,no_run
    /// use gotcha::{GotchaRouter, Responder};
    ///
    /// async fn hello_world() -> impl Responder {
    ///     "Hello World!"
    /// }
    ///
    /// let router: GotchaRouter<()> = GotchaRouter::default()
    ///     .route("/", gotcha::routing::get(hello_world));
    /// ```
    /// Native Axum method routers must use [`route_raw`](Self::route_raw):
    ///
    /// ```compile_fail
    /// use gotcha::GotchaRouter;
    /// let router: GotchaRouter<()> = GotchaRouter::default()
    ///     .route("/", gotcha::axum::routing::get(|| async { "hello" }));
    /// ```
    pub fn route(mut self, path: &str, method_router: MethodRouter<State>) -> Self {
        self.router = self.router.route(path, method_router.router);
        #[cfg(feature = "openapi")]
        self.operations.extend(
            method_router
                .operations
                .into_iter()
                .map(|(method, operable)| ((path.to_owned(), method), operable)),
        );
        self
    }

    /// Register a native Axum method router without generating OpenAPI operations.
    ///
    /// Even `#[api]` handlers are undocumented here: their identities have already been erased
    /// by Axum. Use [`route`](Self::route) with [`crate::routing`] to retain metadata.
    ///
    /// ```rust,no_run
    /// use gotcha::GotchaRouter;
    /// let router: GotchaRouter<()> = GotchaRouter::default()
    ///     .route_raw("/", gotcha::axum::routing::get(|| async { "hello" }));
    /// ```
    pub fn route_raw(mut self, path: &str, method_router: AxumMethodRouter<State>) -> Self {
        self.router = self.router.route(path, method_router);
        self
    }

    /// add a method route to the router
    /// # Examples
    ///
    /// ```rust,no_run
    /// use gotcha::GotchaRouter;
    /// use gotcha::axum::routing::MethodFilter;
    /// # use gotcha::Responder;
    ///
    /// async fn hello_world() -> impl Responder {
    ///     "Hello World!"
    /// }
    ///
    /// let router: GotchaRouter<()> = GotchaRouter::default()
    ///     .method_route("/", MethodFilter::GET, hello_world);
    /// ```
    pub fn method_route<H, T>(self, path: &str, method: MethodFilter, handler: H) -> Self
    where
        H: Handler<T, State>,
        T: 'static,
    {
        self.route(path, crate::routing::on(method, handler))
    }

    implement_method!(MethodFilter::GET, get);
    implement_method!(MethodFilter::POST, post);
    implement_method!(MethodFilter::PUT, put);
    implement_method!(MethodFilter::PATCH, patch);
    implement_method!(MethodFilter::HEAD, head);
    implement_method!(MethodFilter::DELETE, delete);
    implement_method!(MethodFilter::OPTIONS, options);
    implement_method!(MethodFilter::TRACE, trace);

    /// Nest a router inside another router, using Axum's path-joining rules for documentation.
    /// A child root `/` becomes `/api` under `/api`, but `/api/` under `/api/`.
    /// With `openapi`, the child's transforms are retained and run before this router's
    /// own transforms, on the final complete document.
    /// # Examples
    ///
    /// ```rust,no_run
    /// use gotcha::{GotchaRouter, Responder};
    ///
    /// let router: GotchaRouter<()> = GotchaRouter::default()
    ///     .nest("/users", GotchaRouter::default());
    /// ```
    pub fn nest(self, path: &str, router: Self) -> Self {
        #[cfg(feature = "openapi")]
        let operations = router
            .operations
            .into_iter()
            .map(|((child_path, method), operable)| ((canonicalize_nested_path(path, &child_path), method), operable))
            .collect::<HashMap<(String, Method), &'static Operable>>();
        #[cfg(feature = "openapi")]
        let security_schemes = merge_child_security_schemes(self.security_schemes, router.security_schemes);
        Self {
            #[cfg(feature = "openapi")]
            operations: self.operations.into_iter().chain(operations).collect(),
            #[cfg(feature = "openapi")]
            openapi_transforms: self.openapi_transforms.with_child(router.openapi_transforms),
            #[cfg(feature = "openapi")]
            openapi_info: self.openapi_info,
            #[cfg(feature = "openapi")]
            openapi_version: self.openapi_version,
            #[cfg(feature = "openapi")]
            security_schemes,
            extractor_configs: self.extractor_configs,
            #[cfg(feature = "openapi")]
            document_extractor_errors: self.document_extractor_errors,
            router: self.router.nest(path, router.router),
        }
    }

    /// Merge two routers.
    /// With `openapi`, `other` is a child for transform ordering: its transforms run
    /// before this router's own transforms, on the final complete document.
    /// # Examples
    ///
    /// ```rust,no_run
    /// use gotcha::{GotchaRouter};
    ///
    /// let router: GotchaRouter<()> = GotchaRouter::default()
    ///     .merge(GotchaRouter::default());
    /// ```
    pub fn merge(self, other: Self) -> Self {
        #[cfg(feature = "openapi")]
        let security_schemes = merge_child_security_schemes(self.security_schemes, other.security_schemes);
        Self {
            #[cfg(feature = "openapi")]
            operations: self.operations.into_iter().chain(other.operations).collect(),
            #[cfg(feature = "openapi")]
            openapi_transforms: self.openapi_transforms.with_child(other.openapi_transforms),
            #[cfg(feature = "openapi")]
            openapi_info: self.openapi_info,
            #[cfg(feature = "openapi")]
            openapi_version: self.openapi_version,
            #[cfg(feature = "openapi")]
            security_schemes,
            extractor_configs: self.extractor_configs,
            #[cfg(feature = "openapi")]
            document_extractor_errors: self.document_extractor_errors,
            router: self.router.merge(other.router),
        }
    }

    /// Apply a layer to business routes already registered on this router.
    ///
    /// As in Axum, routes added afterwards are not covered. Documentation endpoints
    /// belong to the application and are not covered by this layer. Use
    /// [`Gotcha::app_layer`](crate::Gotcha::app_layer) or
    /// [`GotchaApp::finish_router`](crate::GotchaApp::finish_router) for application-wide middleware.
    /// # Examples
    ///
    /// ```rust,no_run
    /// use gotcha::GotchaRouter;
    ///
    /// let router: GotchaRouter<()> = GotchaRouter::default()
    ///     .layer(gotcha::axum::Extension(0u32));
    /// ```
    pub fn layer<L>(mut self, layer: L) -> Self
    where
        L: Layer<Route> + Clone + Send + Sync + 'static,
        L::Service: Service<Request> + Clone + Send + Sync + 'static,
        <L::Service as Service<Request>>::Response: Responder + 'static,
        <L::Service as Service<Request>>::Error: Into<Infallible> + 'static,
        <L::Service as Service<Request>>::Future: Send + 'static,
    {
        self.router = self.router.layer(layer);
        self
    }

    /// Apply a layer only to business routes already registered on this router.
    ///
    /// As in Axum, requests that match no route bypass the layer entirely, including the
    /// fallback, and routes added afterwards are not covered. Documentation endpoints are not
    /// covered either. Like [`axum::Router::route_layer`], this panics if the router has no routes.
    ///
    /// To scope middleware to a documented prefix, nest a child router and apply the layer to the
    /// child: `nest` prefixes the child's documented paths, so `.nest("/api", api.layer(guard))`
    /// guards exactly `/api/*` without rewriting the documented paths by hand.
    /// # Examples
    ///
    /// ```rust,no_run
    /// use gotcha::GotchaRouter;
    ///
    /// let router: GotchaRouter<()> = GotchaRouter::default()
    ///     .route_raw("/health", gotcha::axum::routing::get(|| async { "ok" }))
    ///     .route_layer(gotcha::axum::Extension(0u32));
    /// ```
    pub fn route_layer<L>(mut self, layer: L) -> Self
    where
        L: Layer<Route> + Clone + Send + Sync + 'static,
        L::Service: Service<Request> + Clone + Send + Sync + 'static,
        <L::Service as Service<Request>>::Response: Responder + 'static,
        <L::Service as Service<Request>>::Error: Into<Infallible> + 'static,
        <L::Service as Service<Request>>::Future: Send + 'static,
    {
        self.router = self.router.route_layer(layer);
        self
    }

    /// Handle requests that match no route.
    pub fn fallback<H, T>(mut self, handler: H) -> Self
    where
        H: Handler<T, State>,
        T: 'static,
    {
        self.router = self.router.fallback(handler);
        self
    }

    /// Handle unmatched requests with a `Service` rather than a handler.
    ///
    /// Useful for delegating to something that is already a tower service — serving a
    /// single-page application's `index.html` with `ServeFile`, say, or forwarding to a
    /// proxy — where [`fallback`](Self::fallback) would need a wrapper handler.
    ///
    /// ```rust,ignore
    /// use gotcha::GotchaRouter;
    /// use gotcha::axum::{body::Body, extract::Request, response::Response};
    ///
    /// let router: GotchaRouter<()> = GotchaRouter::default()
    ///     .fallback_service(tower::service_fn(|_: Request| async {
    ///         Ok::<_, std::convert::Infallible>(Response::new(Body::from("not found")))
    ///     }));
    /// ```
    pub fn fallback_service<Svc, ResBody>(mut self, service: Svc) -> Self
    where
        Svc: Service<Request, Response = axum::http::Response<ResBody>, Error = Infallible> + Clone + Send + Sync + 'static,
        Svc::Future: Send + 'static,
        ResBody: axum::body::HttpBody<Data = axum::body::Bytes> + Send + 'static,
        ResBody::Error: Into<Box<dyn std::error::Error + Send + Sync>>,
    {
        self.router = self.router.fallback_service(service);
        self
    }

    /// Mount a tower `Service` at `path`, handling every request below that prefix.
    ///
    /// The service receives requests with the nested prefix stripped; use
    /// [`OriginalUri`](axum::extract::OriginalUri) to read the original path. As with
    /// [`fallback_service`](Self::fallback_service), this is the way to serve something that is
    /// already a tower service, such as a reverse proxy or a static file server.
    ///
    /// Nested services are opaque to OpenAPI: neither the prefix nor the service's responses are
    /// added to the generated document. The service does not receive the application's state at
    /// construction time either; build it from the context in
    /// [`GotchaApp::finish_router`](crate::GotchaApp::finish_router) (or the builder's
    /// `finish_router`) when it needs state.
    ///
    /// Like [`axum::Router::nest_service`], nesting at `/` panics; use
    /// [`fallback_service`](Self::fallback_service) for the whole application.
    ///
    /// ```rust,ignore
    /// use gotcha::GotchaRouter;
    /// use gotcha::axum::{body::Body, extract::Request, response::Response};
    ///
    /// let router: GotchaRouter<()> = GotchaRouter::default()
    ///     .nest_service("/assets", tower::service_fn(|_: Request| async {
    ///         Ok::<_, std::convert::Infallible>(Response::new(Body::from("asset")))
    ///     }));
    /// ```
    pub fn nest_service<T>(mut self, path: &str, service: T) -> Self
    where
        T: Service<Request, Error = Infallible> + Clone + Send + Sync + 'static,
        T::Response: Responder,
        T::Future: Send + 'static,
    {
        self.router = self.router.nest_service(path, service);
        self
    }

    /// Customize the generated OpenAPI document when it is exported or served.
    ///
    /// The transform receives the fully-generated [`oas::OpenAPIV3`] (with every route's
    /// operation already filled in and its `info` block set) and returns the spec to serve, so
    /// you can add servers, security schemes, components, and so on — or override any `info`
    /// field set by [`Gotcha::openapi_info`](crate::Gotcha::openapi_info).
    ///
    /// Repeated calls append transforms in registration order. At assembly, child subtrees
    /// run in `nest`/`merge` insertion order, then this router's own transforms run, even if
    /// registered before its children. Each callback runs once per generated document, never
    /// per request. Registering a transform does not enable documentation endpoints; if no
    /// document is served or exported, callbacks are not executed.
    /// `merge` treats its argument as a child, so grouping routers can change precedence.
    ///
    /// Every callback receives the complete document, including prefixed paths and collected
    /// components. `info`, `components`, and top-level `security` are global, including when
    /// set by a child. For route-local security, edit the relevant operation's `security`
    /// using its final path. Later writes win; maps and lists are not implicitly merged.
    /// Edit their entries to preserve unrelated values instead of replacing the whole field.
    ///
    /// ```rust,no_run
    /// use gotcha::GotchaRouter;
    ///
    /// let router: GotchaRouter<()> = GotchaRouter::default().openapi(|mut spec| {
    ///     spec.info.title = "My API".to_string();
    ///     spec.info.version = "2.0.0".to_string();
    ///     spec
    /// });
    /// ```
    #[cfg(feature = "openapi")]
    pub fn openapi<F>(mut self, transform: F) -> Self
    where
        F: FnOnce(oas::OpenAPIV3) -> oas::OpenAPIV3 + Send + 'static,
    {
        self.openapi_transforms.push(Box::new(transform));
        self
    }

    /// Consume the router and return its complete OpenAPI document, without HTTP.
    ///
    /// Generates schemas and applies every transform once, using the same pipeline
    /// as documentation endpoints. Consuming the router allows transforms to retain
    /// their `FnOnce` captures. No application state or runtime is required.
    ///
    /// The document's `info` block is the neutral default unless it was set with
    /// [`Self::openapi_info`]. The application builder's
    /// [`openapi_info`](crate::Gotcha::openapi_info) forwards its value here.
    ///
    /// # Panics
    ///
    /// Panics if any declared security scheme is invalid or if an operation (or top-level
    /// `security`) references a scheme not declared under `components.securitySchemes`. Use
    /// [`Self::try_into_openapi`] to handle those errors without panicking.
    #[cfg(feature = "openapi")]
    pub fn into_openapi(self) -> oas::OpenAPIV3 {
        self.try_into_openapi().unwrap_or_else(|error| panic!("{error}"))
    }

    /// Fallible version of [`Self::into_openapi`].
    ///
    /// Returns an error if a declared security scheme is invalid or if any operation (or
    /// top-level `security`) references a scheme missing from `components.securitySchemes`.
    #[cfg(feature = "openapi")]
    pub fn try_into_openapi(self) -> crate::GotchaResult<oas::OpenAPIV3> {
        Ok(self.into_openapi_parts()?.1)
    }

    /// Declare an OpenAPI security scheme emitted under `components.securitySchemes`.
    ///
    /// Accepts [`SecuritySchemeBuilder`](crate::SecuritySchemeBuilder) or a raw [`oas::SecurityScheme`].
    /// Repeated calls for the same `name` overwrite the earlier definition. `nest` and `merge`
    /// inherit child declarations with the parent winning on key collisions (logging a warning if
    /// the child defined a different scheme under the same name). On the deprecated `GotchaApp`
    /// trait path, `GotchaApp::security_schemes()` is the application-level parent and overrides
    /// schemes declared inside `routes()`.
    ///
    /// Declared schemes are strictly validated against OpenAPI 3.1/3.2 constraints and inserted
    /// before [`Self::openapi`] transforms run. When documentation endpoints are enabled (or
    /// during [`Self::try_into_openapi`] / [`Self::into_openapi`]), every scheme referenced by
    /// `#[api(security ...)]` or top-level `security` must exist in the final
    /// `components.securitySchemes` (schemes added in a transform count as declared and emit a
    /// `tracing::warn!` if their shape has validation issues). When documentation endpoints are
    /// disabled, `.openapi(..)` transforms are never run: declared schemes and operation
    /// references are checked against `.security_scheme(..)`, failing startup when no transforms
    /// are registered and logging a `tracing::warn!` if transforms are present.
    #[cfg(feature = "openapi")]
    pub fn security_scheme(mut self, name: impl Into<String>, scheme: impl Into<oas::SecurityScheme>) -> Self {
        self.security_schemes.insert(name.into(), scheme.into());
        self
    }

    #[cfg(feature = "openapi")]
    pub(crate) fn with_security_schemes(mut self, schemes: BTreeMap<String, oas::SecurityScheme>) -> Self {
        // Application-level `GotchaApp::security_schemes()` wins over router-level `.security_scheme(..)`
        // declared inside `routes()`, matching `nest`/`merge` parent precedence.
        self.security_schemes = merge_child_security_schemes(schemes, self.security_schemes);
        self
    }

    /// Set the application-level `info` block used by [`Self::into_openapi`] and documentation
    /// endpoints.
    ///
    /// The application builder's [`openapi_info`](crate::Gotcha::openapi_info) forwards its value
    /// here. Trait applications get the same block in their served document and in
    /// [`GotchaApp::openapi_document`](crate::GotchaApp::openapi_document); when exporting from
    /// their router directly, pass the hook value through:
    /// `app.routes(GotchaRouter::default()).openapi_info(app.openapi_info()).into_openapi()`.
    ///
    /// `info` describes the whole application, so `nest` and `merge` keep the parent's value.
    /// It is applied before [`Self::openapi`] transforms, which can still override it.
    #[cfg(feature = "openapi")]
    pub fn openapi_info(mut self, info: oas::Info) -> Self {
        self.openapi_info = info;
        self
    }

    /// Select the OpenAPI Specification version used by [`Self::into_openapi`] and documentation
    /// endpoints.
    ///
    /// Defaults to [`OpenApiVersion::V3_2`](crate::OpenApiVersion::V3_2). Pass
    /// [`OpenApiVersion::V3_1`](crate::OpenApiVersion::V3_1) to emit `"3.1.0"` and omit OpenAPI
    /// 3.2-only fields such as `MediaType::itemSchema`. The application builder's
    /// [`openapi_version`](crate::Gotcha::openapi_version) forwards its value here.
    ///
    /// The setting is application-level: `nest` and `merge` keep the parent's value, and the last
    /// call wins. `spec.openapi` is set before [`Self::openapi`] transforms run so transforms see
    /// the target version; when targeting 3.1, 3.2-only fields are stripped after transforms and
    /// before final schema pruning so transform-added 3.2 fields cannot leak into 3.1 output.
    #[cfg(feature = "openapi")]
    pub fn openapi_version(mut self, version: crate::OpenApiVersion) -> Self {
        self.openapi_version = version;
        self
    }

    /// Include or omit the rejection responses of the Gotcha extractor providers.
    ///
    /// Documentation adds them by default: every operation documents the statuses its `Json`,
    /// `Form`, `Query`, `Path`, `Multipart`, `TypedHeader`, `Header`, `Cookie`, and `Valid`
    /// arguments can reject with, using the application's extractor configurations. Pass `false`
    /// to document only the responses inferred from the return type and declared in `#[api]`.
    ///
    /// The setting is application-level: `nest` and `merge` keep the parent's value, like
    /// extractor configurations. It applies to documents served by the application and to
    /// [`Self::into_openapi`].
    #[cfg(feature = "openapi")]
    pub fn document_extractor_errors(mut self, document: bool) -> Self {
        self.document_extractor_errors = document;
        self
    }

    #[cfg(feature = "openapi")]
    pub(crate) fn into_openapi_parts(mut self) -> crate::GotchaResult<(Router<State>, oas::OpenAPIV3, crate::extract::ExtractorConfigs)> {
        crate::openapi::validate_declared_schemes(&self.security_schemes)?;
        // Set `spec.openapi` before transforms so callbacks observe the target version, then
        // strip 3.2-only fields (including any added by transforms) for 3.1 before pruning
        // removed-response and item-only components, and finally validate the finished document's
        // security references.
        let (spec, dropped_responses, registered_outside_item) = crate::openapi::generate_document(
            self.operations,
            &self.extractor_configs,
            self.document_extractor_errors,
            self.openapi_info,
            self.openapi_version,
            self.security_schemes,
        );
        let mut spec = self.openapi_transforms.apply(spec);
        let mut dropped_items = std::collections::BTreeSet::new();
        crate::openapi::apply_version(&mut spec, self.openapi_version, &mut dropped_items);
        crate::openapi::drop_removed_response_schemas(&mut spec, &dropped_responses, &dropped_items, &registered_outside_item);
        crate::openapi::validate_document_security(&spec)?;
        let configs = std::mem::take(&mut self.extractor_configs);
        Ok((self.router, spec, configs))
    }

    /// Validate builder-declared security schemes and operation references when OpenAPI endpoints
    /// are disabled, without ever generating the document or running `.openapi(..)` transforms.
    ///
    /// Builder `.security_scheme(..)` entries are always strictly validated. If an operation
    /// references a scheme not declared via `.security_scheme(..)`:
    /// - when no `.openapi(..)` transforms are registered, startup fails immediately with an error;
    /// - when `.openapi(..)` transforms are registered, a `tracing::warn!` is emitted instead of
    ///   invoking transforms, preserving Gotcha's unconditional guarantee that disabled docs do
    ///   not run transforms.
    #[cfg(feature = "openapi")]
    pub(crate) fn validate_security_without_endpoints(mut self) -> crate::GotchaResult<(Router<State>, crate::extract::ExtractorConfigs)> {
        crate::openapi::validate_declared_schemes(&self.security_schemes)?;
        if let Err(error) = crate::openapi::validate_operation_security(&self.operations, &self.security_schemes) {
            if self.openapi_transforms.is_empty() {
                return Err(error);
            }
            tracing::warn!(
                %error,
                "OpenAPI documentation endpoints are disabled, so `.openapi(..)` transforms are not run to verify referenced security schemes; declare schemes with `.security_scheme(..)` to validate them at startup"
            );
        }
        let configs = std::mem::take(&mut self.extractor_configs);
        Ok((self.router, configs))
    }

    /// Replace a provider's rejection configuration. Used by the builder's
    /// [`extractor_config`](crate::Gotcha::extractor_config) and `GotchaApp::extractor_configs`.
    pub(crate) fn extractor_config<C: crate::extract::ExtractorConfig>(mut self, config: C) -> Self {
        config.apply(&mut self.extractor_configs);
        self
    }

    /// Replace all rejection configurations, then consume them during assembly.
    pub(crate) fn with_extractor_configs(mut self, configs: crate::extract::ExtractorConfigs) -> Self {
        self.extractor_configs = configs;
        self
    }

    /// Inject state without generating or mounting documentation.
    #[cfg(any(not(feature = "openapi"), test))]
    pub(crate) fn into_axum_router(self, state: State) -> Router {
        self.router.with_state(state)
    }
}

#[cfg(feature = "openapi")]
fn merge_child_security_schemes(
    mut parent: BTreeMap<String, oas::SecurityScheme>, child: BTreeMap<String, oas::SecurityScheme>,
) -> BTreeMap<String, oas::SecurityScheme> {
    for (name, scheme) in child {
        if let Some(existing) = parent.get(&name) {
            if serde_json::to_value(existing).ok() != serde_json::to_value(&scheme).ok() {
                tracing::warn!(
                    scheme = %name,
                    "child router declared a different OpenAPI security scheme under an existing name; keeping parent definition"
                );
            }
        } else {
            parent.insert(name, scheme);
        }
    }
    parent
}

#[cfg(all(test, feature = "openapi"))]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;

    #[test]
    fn canonicalize_nested_path_handles_join_boundaries() {
        for (prefix, child, expected) in [
            ("/api", "/hello", "/api/hello"),
            ("/api/", "/hello", "/api/hello"),
            ("/api", "/", "/api"),
            ("/api/", "/", "/api/"),
            ("/api", "/hello/", "/api/hello/"),
            ("/api/", "/hello/", "/api/hello/"),
        ] {
            assert_eq!(canonicalize_nested_path(prefix, child), expected, "{prefix} + {child}");
        }
    }

    #[test]
    fn canonicalize_nested_path_preserves_significant_empty_segments() {
        for (prefix, child, expected) in [
            ("/api", "/v1//hello", "/api/v1//hello"),
            ("/api//", "/hello", "/api//hello"),
            ("/api", "//hello", "/api//hello"),
            ("/api/", "//hello", "/api/hello"),
        ] {
            assert_eq!(canonicalize_nested_path(prefix, child), expected, "{prefix} + {child}");
        }
    }

    #[test]
    fn canonicalize_nested_path_composes_across_nesting_levels() {
        let items = canonicalize_nested_path("/v1/", "/items/{id}");
        assert_eq!(canonicalize_nested_path("/tenants/{tenant}", &items), "/tenants/{tenant}/v1/items/{id}");

        let root = canonicalize_nested_path("/v1", "/");
        assert_eq!(canonicalize_nested_path("/api/", &root), "/api/v1");

        let root_with_slash = canonicalize_nested_path("/v1/", "/");
        assert_eq!(canonicalize_nested_path("/api", &root_with_slash), "/api/v1/");
    }

    #[test]
    fn openapi_transform_survives_chained_builder_calls() {
        // `.openapi(..)` set before other builder methods must survive reconstruction.
        let ran: Arc<Mutex<bool>> = Arc::new(Mutex::new(false));
        let flag = ran.clone();

        let router: GotchaRouter<()> = GotchaRouter::default()
            .openapi(move |spec| {
                *flag.lock().unwrap() = true;
                spec
            })
            .route_raw("/health", axum::routing::get(|| async { "ok" }))
            .fallback(|| async { "not found" });
        let _ = router.into_openapi();

        assert!(*ran.lock().unwrap(), "transform set before route_raw()/fallback() must still apply");
    }
}
