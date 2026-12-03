#![cfg(feature = "openapi")]
// Cover `GotchaApp::security_schemes` alongside the builder until the trait is removed.
#![allow(deprecated)]
#![allow(dead_code)]

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use assert_json_diff::assert_json_eq;
use gotcha::axum::body::{to_bytes, Body};
use gotcha::axum::http::{Request, StatusCode};
use gotcha::oas::{OauthFlow, OauthFlows, ParameterIn, Referenceable, SecurityRequirement, SecurityType};
use gotcha::{
    api, ConfigWrapper, EmptyConfig, Gotcha, GotchaApp, GotchaContext, GotchaResult, GotchaRouter, Json, OpenApiEndpoints, OpenApiVersion, Schematic,
    SecuritySchemeBuilder,
};
use serde::Serialize;
use serde_json::{json, Value};
use tower::ServiceExt;

#[derive(Schematic, Serialize)]
struct Record {
    id: u64,
}

#[api(id = "public_health", group = "system")]
async fn public_health() -> String {
    "ok".into()
}

/// Backward-compatible single-scheme shorthand (`security = "bearerAuth"`).
#[api(id = "legacy_single_scheme", group = "records", security = "bearerAuth")]
async fn legacy_single_scheme() -> Json<Record> {
    Json(Record { id: 1 })
}

/// Multiple alternative schemes (OR): bearer JWT, header API key, or session cookie.
#[api(id = "multi_scheme_or", group = "records", security("bearerAuth", "apiKeyHeader", "sessionCookie"))]
async fn multi_scheme_or() -> Json<Record> {
    Json(Record { id: 2 })
}

/// Mix of scoped OAuth2 / token alternatives and unscoped API key.
#[api(
    id = "scoped_and_or",
    group = "records",
    security("oauth2" = ["read:records", "write:records"], "apiKeyQuery", "oidc" = ["openid", "profile"])
)]
async fn scoped_and_or() -> Json<Record> {
    Json(Record { id: 3 })
}

/// Distinct scope sets for the same scheme expressed as OR alternatives.
#[api(
    id = "tiered_scopes",
    group = "admin",
    security("oauth2" = ["admin"], "oauth2" = ["read:records", "write:records"], "basicAuth")
)]
async fn tiered_scopes() -> String {
    "ok".into()
}

/// Compound AND requirement (`all(...)`) combined with an OR alternative and optional anonymous access.
#[api(
    id = "compound_and_or_optional",
    group = "records",
    security(all("bearerAuth", "apiKeyHeader"), all("oauth2" = ["read:records"], "sessionCookie"), optional)
)]
async fn compound_and_or_optional() -> Json<Record> {
    Json(Record { id: 4 })
}

/// Explicit public override (`"security": []`) overriding any top-level `security`.
#[api(id = "explicit_public_login", group = "system", security(none))]
async fn explicit_public_login() -> String {
    "login".into()
}

/// Optional anonymous endpoint (`"security": [{}]`).
#[api(id = "optional_catalog", group = "records", security(optional))]
async fn optional_catalog() -> Json<Record> {
    Json(Record { id: 5 })
}

#[api(id = "missing_scheme_route", security("bearerAuth", "undeclaredScheme" = ["read"]))]
async fn missing_scheme_route() -> String {
    "missing".into()
}

#[api(id = "another_missing_route", security = "undeclaredScheme")]
async fn another_missing_route() -> String {
    "missing".into()
}

fn oauth2_flows() -> OauthFlows {
    OauthFlows {
        implicit: Some(OauthFlow {
            authorization_url: "https://auth.example.com/authorize".into(),
            token_url: None,
            refresh_url: None,
            scopes: BTreeMap::from([("read:records".into(), "Read records".into())]),
        }),
        password: None,
        client_credentials: None,
        authorization_code: Some(OauthFlow {
            authorization_url: "https://auth.example.com/authorize".into(),
            token_url: Some("https://auth.example.com/token".into()),
            refresh_url: None,
            scopes: BTreeMap::from([
                ("read:records".into(), "Read records".into()),
                ("write:records".into(), "Write records".into()),
                ("admin".into(), "Full administrative access".into()),
            ]),
        }),
    }
}

fn sample_app() -> Gotcha {
    Gotcha::new()
        .security_scheme(
            "bearerAuth",
            SecuritySchemeBuilder::http_bearer()
                .bearer_format("JWT")
                .description("Session JWT bearer token"),
        )
        .security_scheme("basicAuth", SecuritySchemeBuilder::http_basic().description("HTTP Basic credentials"))
        .security_scheme("apiKeyHeader", SecuritySchemeBuilder::api_key_header("X-API-Key").description("API key header"))
        .security_scheme(
            "sessionCookie",
            SecuritySchemeBuilder::api_key_cookie("session_id").description("HTTP-only session cookie"),
        )
        .security_scheme("apiKeyQuery", SecuritySchemeBuilder::api_key_query("api_key"))
        .security_scheme("oauth2", SecuritySchemeBuilder::oauth2(oauth2_flows()))
        .security_scheme(
            "oidc",
            SecuritySchemeBuilder::open_id_connect("https://auth.example.com/.well-known/openid-configuration"),
        )
        .get("/health", public_health)
        .post("/login", explicit_public_login)
        .get("/catalog", optional_catalog)
        .get("/records/legacy", legacy_single_scheme)
        .get("/records/multi", multi_scheme_or)
        .post("/records/scoped", scoped_and_or)
        .post("/records/compound", compound_and_or_optional)
        .post("/admin/tiered", tiered_scopes)
}

fn openapi_3_1_validator() -> jsonschema::Validator {
    // Official OpenAPI 3.1.0 JSON Schema (https://spec.openapis.org/oas/3.1/schema/2022-10-07).
    let schema: Value = serde_json::from_str(include_str!("fixtures/openapi_3_1_schema.json")).unwrap();
    jsonschema::validator_for(&schema).expect("official OpenAPI 3.1.0 schema compiles")
}

fn openapi_3_2_validator() -> jsonschema::Validator {
    // Official OpenAPI 3.2.0 JSON Schema (https://spec.openapis.org/oas/3.2/schema/2025-09-17).
    let schema: Value = serde_json::from_str(include_str!("fixtures/openapi_3_2_schema.json")).unwrap();
    jsonschema::validator_for(&schema).expect("official OpenAPI 3.2.0 schema compiles")
}

#[test]
fn security_document_matches_snapshot_and_validates_against_official_schema() {
    let spec = serde_json::to_value(sample_app().into_openapi()).unwrap();
    let expected: Value = serde_json::from_str(include_str!("fixtures/openapi_security.json")).unwrap();
    assert_json_eq!(spec, expected);

    let validator = openapi_3_2_validator();
    let errors: Vec<String> = validator.iter_errors(&spec).map(|e| e.to_string()).collect();
    assert!(errors.is_empty(), "OpenAPI 3.2.0 schema validation failed:\n{}", errors.join("\n"));

    // Negative control: raw `oas 0.3` `clientCredentials` serializes `authorizationUrl` and
    // fails the official OpenAPI 3.2.0 schema.
    let mut invalid_oauth = spec.clone();
    invalid_oauth["components"]["securitySchemes"]["m2m"] = serde_json::to_value(oas_client_credentials_scheme()).unwrap();
    assert!(
        !validator.is_valid(&invalid_oauth),
        "raw oas 0.3 clientCredentials must fail official OpenAPI 3.2.0 schema"
    );
}

#[test]
fn v3_1_security_document_preserves_schemes_and_validates_against_official_3_1_schema() {
    let spec = serde_json::to_value(
        sample_app()
            .openapi_version(OpenApiVersion::V3_1)
            .openapi(|mut doc| {
                // Confirm `apply_version` strips 3.2-only root `$self` added by transforms while
                // keeping `components.securitySchemes` and operation `security` intact for validation.
                doc.extras
                    .get_or_insert_default()
                    .insert("$self".into(), Value::String("https://api.example.com/openapi.json".into()));
                doc
            })
            .try_into_openapi()
            .expect("OpenAPI 3.1 document with security schemes builds cleanly"),
    )
    .unwrap();

    assert_eq!(spec["openapi"], "3.1.0");
    assert!(spec.get("$self").is_none(), "3.2-only root $self must be stripped in 3.1 mode");
    assert_eq!(spec["paths"]["/login"]["post"]["security"], json!([]));
    assert_eq!(spec["paths"]["/catalog"]["get"]["security"], json!([{}]));
    assert_eq!(
        spec["paths"]["/records/compound"]["post"]["security"],
        json!([
            {"apiKeyHeader": [], "bearerAuth": []},
            {"oauth2": ["read:records"], "sessionCookie": []},
            {}
        ])
    );

    let validator = openapi_3_1_validator();
    let errors: Vec<String> = validator.iter_errors(&spec).map(|e| e.to_string()).collect();
    assert!(errors.is_empty(), "OpenAPI 3.1.0 schema validation failed:\n{}", errors.join("\n"));
}

fn oas_client_credentials_scheme() -> gotcha::oas::SecurityScheme {
    SecuritySchemeBuilder::oauth2(OauthFlows {
        implicit: None,
        password: None,
        client_credentials: Some(OauthFlow {
            authorization_url: String::new(),
            token_url: Some("https://auth.example.com/token".into()),
            refresh_url: None,
            scopes: BTreeMap::from([("read:records".into(), "Read records".into())]),
        }),
        authorization_code: None,
    })
    .into()
}

#[test]
fn single_scheme_shorthand_stays_backward_compatible() {
    let spec = serde_json::to_value(
        Gotcha::new()
            .security_scheme("bearerAuth", SecuritySchemeBuilder::http_bearer())
            .get("/legacy", legacy_single_scheme)
            .into_openapi(),
    )
    .unwrap();
    assert_eq!(spec["paths"]["/legacy"]["get"]["security"], json!([{"bearerAuth": []}]));
    assert_eq!(spec["components"]["securitySchemes"]["bearerAuth"], json!({"type": "http", "scheme": "bearer"}));
}

#[tokio::test]
async fn schemes_declared_in_openapi_transform_pass_validation_and_disabled_docs_never_run_transforms() {
    let calls = Arc::new(AtomicUsize::new(0));
    let build = |with_docs: bool| {
        let calls = calls.clone();
        let app = Gotcha::from_state(()).get("/legacy", legacy_single_scheme).openapi(move |mut spec| {
            calls.fetch_add(1, Ordering::SeqCst);
            spec.components.get_or_insert_default().security_schemes = Some(BTreeMap::from([(
                "bearerAuth".into(),
                Referenceable::Data(SecuritySchemeBuilder::http_bearer().into()),
            )]));
            spec
        });
        if with_docs {
            app.with_openapi()
        } else {
            app
        }
    };

    // With docs disabled, transforms must NOT run even when an operation references a scheme not
    // declared via `.security_scheme(..)`.
    let _router = build(false)
        .into_router(GotchaContext::new((), ConfigWrapper::<EmptyConfig>::default()))
        .expect("disabled docs with transform must start without running transforms");
    assert_eq!(calls.load(Ordering::SeqCst), 0, "disabled docs must never invoke `.openapi(..)` transforms");

    // With docs enabled, the transform runs once and supplies `bearerAuth`.
    let _router = build(true)
        .into_router(GotchaContext::new((), ConfigWrapper::<EmptyConfig>::default()))
        .expect("enabled docs must run transform and accept transform-declared scheme");
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    // Offline export also runs the transform once and produces the expected document.
    let spec = build(false)
        .try_into_openapi()
        .expect("schemes added by `.openapi(..)` transform satisfy validation");
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    let value = serde_json::to_value(&spec).unwrap();
    assert_eq!(value["paths"]["/legacy"]["get"]["security"], json!([{"bearerAuth": []}]));
    assert!(value["components"]["securitySchemes"].get("bearerAuth").is_some());
}

#[test]
fn explicit_none_and_optional_auth_override_global_security() {
    let spec = Gotcha::new()
        .security_scheme("bearerAuth", SecuritySchemeBuilder::http_bearer())
        .post("/login", explicit_public_login)
        .get("/catalog", optional_catalog)
        .get("/inherits", public_health)
        .openapi(|mut spec| {
            spec.security = Some(vec![SecurityRequirement {
                data: BTreeMap::from([("bearerAuth".into(), vec![])]),
            }]);
            spec
        })
        .try_into_openapi()
        .expect("explicit none (`[]`) and optional (`[{}]`) are valid");
    let value = serde_json::to_value(&spec).unwrap();
    assert_eq!(value["security"], json!([{"bearerAuth": []}]));
    // `security(none)` emits `[]` (explicit public override of top-level security).
    assert_eq!(value["paths"]["/login"]["post"]["security"], json!([]));
    // `security(optional)` emits `[{}]` (anonymous access allowed).
    assert_eq!(value["paths"]["/catalog"]["get"]["security"], json!([{}]));
    // Unset `security` omits the field so the operation inherits top-level `security`.
    assert!(value["paths"]["/inherits"]["get"].get("security").is_none());
    assert!(openapi_3_2_validator().is_valid(&value));
}

#[test]
fn components_is_emitted_when_only_security_schemes_are_present() {
    let spec = Gotcha::new()
        .security_scheme("bearerAuth", SecuritySchemeBuilder::http_bearer())
        .get("/health", public_health)
        .into_openapi();
    let value = serde_json::to_value(&spec).unwrap();
    assert!(value["components"].get("schemas").is_none());
    assert_eq!(
        value["components"]["securitySchemes"]["bearerAuth"],
        json!({"type": "http", "scheme": "bearer"})
    );
}

#[tokio::test]
async fn undeclared_security_schemes_fail_startup_and_export_even_without_openapi_endpoints() {
    let build_with_docs = || {
        Gotcha::from_state(())
            .with_openapi()
            .security_scheme("bearerAuth", SecuritySchemeBuilder::http_bearer())
            .get("/missing", missing_scheme_route)
            .post("/also-missing", another_missing_route)
    };
    let build_without_docs = || {
        Gotcha::from_state(())
            .security_scheme("bearerAuth", SecuritySchemeBuilder::http_bearer())
            .get("/missing", missing_scheme_route)
            .post("/also-missing", another_missing_route)
    };

    // Export via `try_into_openapi` returns a clear `Err`.
    let export_err = build_with_docs().try_into_openapi().unwrap_err().to_string();
    assert!(export_err.contains("undeclared OpenAPI security scheme(s)"), "{export_err}");
    assert!(
        export_err.contains("\"undeclaredScheme\" referenced by GET /missing, POST /also-missing"),
        "{export_err}"
    );
    assert!(export_err.contains("declared schemes: \"bearerAuth\""), "{export_err}");

    // Router assembly (`into_router`) fails with the exact same error BOTH with and without `.with_openapi()`.
    let router_with_docs_err = build_with_docs()
        .into_router(GotchaContext::new((), ConfigWrapper::<EmptyConfig>::default()))
        .unwrap_err()
        .to_string();
    assert_eq!(router_with_docs_err, export_err);

    let router_without_docs_err = build_without_docs()
        .into_router(GotchaContext::new((), ConfigWrapper::<EmptyConfig>::default()))
        .unwrap_err()
        .to_string();
    assert_eq!(router_without_docs_err, export_err);

    // Server startup (`bind`) stops cleanly with the same error BOTH with and without `.with_openapi()`.
    let bind_with_docs_err = build_with_docs()
        .port(0)
        .bind()
        .await
        .err()
        .expect("bind must fail with docs enabled")
        .to_string();
    assert_eq!(bind_with_docs_err, export_err);

    let bind_without_docs_err = build_without_docs()
        .port(0)
        .bind()
        .await
        .err()
        .expect("bind must fail even when OpenAPI endpoints are disabled")
        .to_string();
    assert_eq!(bind_without_docs_err, export_err);

    // `GotchaApp::build_router` also fails when documentation endpoints are disabled (`None`).
    struct MissingSchemeApp;
    impl GotchaApp for MissingSchemeApp {
        type State = ();
        type Config = EmptyConfig;

        async fn state(&self, _: &ConfigWrapper<EmptyConfig>) -> GotchaResult<()> {
            Ok(())
        }

        fn security_schemes(&self) -> BTreeMap<String, gotcha::oas::SecurityScheme> {
            BTreeMap::from([("bearerAuth".into(), SecuritySchemeBuilder::http_bearer().into())])
        }

        fn routes(&self, router: GotchaRouter<GotchaContext<(), EmptyConfig>>) -> GotchaRouter<GotchaContext<(), EmptyConfig>> {
            router.get("/missing", missing_scheme_route).post("/also-missing", another_missing_route)
        }
    }
    let trait_err = MissingSchemeApp
        .build_router(GotchaContext::new((), ConfigWrapper::<EmptyConfig>::default()))
        .await
        .unwrap_err()
        .to_string();
    assert_eq!(trait_err, export_err);

    // Infallible `into_openapi` panics with the same message.
    let panic_result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _ = build_with_docs().into_openapi();
    }));
    let panic_payload = panic_result.unwrap_err();
    let panic_msg = panic_payload
        .downcast_ref::<String>()
        .map(String::as_str)
        .or_else(|| panic_payload.downcast_ref::<&str>().copied())
        .unwrap_or("");
    assert!(panic_msg.contains("undeclaredScheme"), "{panic_msg}");

    // Top-level `spec.security` added via transform is validated during export and whenever
    // OpenAPI endpoints are enabled (disabled docs do not run `.openapi(..)` transforms unless an
    // operation references a scheme missing from `.security_scheme(..)`).
    let build_root_missing = || {
        Gotcha::from_state(()).with_openapi().get("/health", public_health).openapi(|mut spec| {
            spec.security = Some(vec![SecurityRequirement {
                data: BTreeMap::from([("globalMissing".into(), vec![])]),
            }]);
            spec
        })
    };
    let root_err = build_root_missing().try_into_openapi().unwrap_err().to_string();
    assert!(root_err.contains("\"globalMissing\" referenced by document root `security`"), "{root_err}");
    let root_router_err = build_root_missing()
        .into_router(GotchaContext::new((), ConfigWrapper::<EmptyConfig>::default()))
        .unwrap_err()
        .to_string();
    assert_eq!(root_router_err, root_err);
}

#[tokio::test]
async fn invalid_builder_schemes_fail_while_transform_schemes_warn_without_blocking() {
    // Invalid scheme name.
    let bad_name = Gotcha::new()
        .security_scheme("bad name", SecuritySchemeBuilder::http_bearer())
        .try_into_openapi()
        .unwrap_err()
        .to_string();
    assert!(bad_name.contains("invalid OpenAPI security scheme name"), "{bad_name}");

    // OAuth2 `clientCredentials` is rejected because `oas 0.3` cannot serialize it validly.
    let m2m_err = Gotcha::from_state(())
        .security_scheme("m2m", oas_client_credentials_scheme())
        .into_router(GotchaContext::new((), ConfigWrapper::<EmptyConfig>::default()))
        .unwrap_err()
        .to_string();
    assert!(m2m_err.contains("clientCredentials"), "{m2m_err}");

    // OAuth2 `password` is rejected for the same reason.
    let password_scheme = SecuritySchemeBuilder::oauth2(OauthFlows {
        implicit: None,
        password: Some(OauthFlow {
            authorization_url: String::new(),
            token_url: Some("https://auth.example.com/token".into()),
            refresh_url: None,
            scopes: BTreeMap::new(),
        }),
        client_credentials: None,
        authorization_code: None,
    });
    let password_err = Gotcha::new()
        .security_scheme("pwd", password_scheme)
        .try_into_openapi()
        .unwrap_err()
        .to_string();
    assert!(password_err.contains("password"), "{password_err}");

    // Transform-declared schemes with shape issues (such as 0.5 apps declaring OAuth2
    // `clientCredentials` or `apiKey` in `path` inside `.openapi(..)`) warn instead of blocking
    // startup so existing applications keep working.
    let m2m_spec = Gotcha::from_state(())
        .with_openapi()
        .get("/m2m", legacy_single_scheme)
        .openapi(|mut spec| {
            spec.components.get_or_insert_default().security_schemes =
                Some(BTreeMap::from([("bearerAuth".into(), Referenceable::Data(oas_client_credentials_scheme()))]));
            spec
        })
        .try_into_openapi()
        .expect("transform-declared clientCredentials must not block export or startup");
    assert!(m2m_spec.components.unwrap().security_schemes.unwrap().contains_key("bearerAuth"));

    let transform_path_key = Gotcha::new()
        .get("/health", public_health)
        .openapi(|mut spec| {
            spec.components.get_or_insert_default().security_schemes = Some(BTreeMap::from([(
                "legacyPathKey".into(),
                Referenceable::Data(gotcha::oas::SecurityScheme {
                    _type: SecurityType::ApiKey {
                        name: "id".into(),
                        _in: ParameterIn::Path,
                    },
                    description: None,
                }),
            )]));
            spec
        })
        .try_into_openapi()
        .expect("transform-declared scheme shape issues warn without blocking startup");
    assert!(transform_path_key.components.unwrap().security_schemes.unwrap().contains_key("legacyPathKey"));
}

#[test]
fn nested_and_merged_routers_inherit_schemes_and_parent_wins() {
    let nested = GotchaRouter::<GotchaContext<gotcha::EmptyState, EmptyConfig>>::default()
        .security_scheme("bearerAuth", SecuritySchemeBuilder::http_bearer().description("from nested"))
        .security_scheme("apiKeyHeader", SecuritySchemeBuilder::api_key_header("X-Nested-Key"))
        .get("/items", multi_scheme_or);

    let merged = GotchaRouter::<GotchaContext<gotcha::EmptyState, EmptyConfig>>::default()
        .security_scheme("sessionCookie", SecuritySchemeBuilder::api_key_cookie("sid"))
        .get("/health", public_health);

    let spec = serde_json::to_value(
        Gotcha::new()
            .security_scheme("bearerAuth", SecuritySchemeBuilder::http_bearer().description("first"))
            .security_scheme("bearerAuth", SecuritySchemeBuilder::http_bearer().description("parent wins"))
            .nest("/v1", nested)
            .merge(merged)
            .try_into_openapi()
            .expect("inherited child schemes satisfy multi_scheme_or"),
    )
    .unwrap();

    let schemes = &spec["components"]["securitySchemes"];
    assert_eq!(schemes["bearerAuth"]["description"], "parent wins");
    assert_eq!(schemes["apiKeyHeader"]["name"], "X-Nested-Key");
    assert_eq!(schemes["sessionCookie"]["name"], "sid");
    assert_eq!(
        spec["paths"]["/v1/items"]["get"]["security"],
        json!([{"bearerAuth": []}, {"apiKeyHeader": []}, {"sessionCookie": []}])
    );
}

#[tokio::test]
async fn builder_and_trait_and_served_openapi_json_match() {
    struct SecuredApp;

    impl GotchaApp for SecuredApp {
        type State = ();
        type Config = EmptyConfig;

        async fn state(&self, _: &ConfigWrapper<EmptyConfig>) -> GotchaResult<()> {
            Ok(())
        }

        fn openapi_endpoints(&self) -> Option<OpenApiEndpoints> {
            Some(OpenApiEndpoints::default())
        }

        fn security_schemes(&self) -> BTreeMap<String, gotcha::oas::SecurityScheme> {
            BTreeMap::from([
                ("bearerAuth".into(), SecuritySchemeBuilder::http_bearer().bearer_format("JWT").into()),
                ("apiKeyHeader".into(), SecuritySchemeBuilder::api_key_header("X-API-Key").into()),
                ("sessionCookie".into(), SecuritySchemeBuilder::api_key_cookie("session_id").into()),
            ])
        }

        fn routes(&self, router: GotchaRouter<GotchaContext<(), EmptyConfig>>) -> GotchaRouter<GotchaContext<(), EmptyConfig>> {
            router
                // Route-level scheme under the same name is overridden by app-level `security_schemes()`.
                .security_scheme("bearerAuth", SecuritySchemeBuilder::http_bearer().description("overridden"))
                .get("/records", multi_scheme_or)
        }
    }

    let builder_app = || {
        Gotcha::from_state(())
            .with_openapi()
            .security_scheme("bearerAuth", SecuritySchemeBuilder::http_bearer().bearer_format("JWT"))
            .security_scheme("apiKeyHeader", SecuritySchemeBuilder::api_key_header("X-API-Key"))
            .security_scheme("sessionCookie", SecuritySchemeBuilder::api_key_cookie("session_id"))
            .get("/records", multi_scheme_or)
    };

    let exported = serde_json::to_vec(&builder_app().into_openapi()).unwrap();
    assert_eq!(serde_json::to_vec(&SecuredApp.openapi_document()).unwrap(), exported);
    assert_eq!(serde_json::to_vec(&SecuredApp.try_openapi_document().unwrap()).unwrap(), exported);

    for router in [
        builder_app()
            .into_router(GotchaContext::new((), ConfigWrapper::<EmptyConfig>::default()))
            .unwrap(),
        SecuredApp
            .build_router(GotchaContext::new((), ConfigWrapper::<EmptyConfig>::default()))
            .await
            .unwrap(),
    ] {
        let response = router
            .oneshot(Request::builder().uri("/openapi.json").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = to_bytes(response.into_body(), 4 * 1024 * 1024).await.unwrap();
        assert_eq!(body.as_ref(), exported.as_slice());
    }
}

#[test]
fn malformed_security_attributes_do_not_compile() {
    trybuild::TestCases::new().compile_fail("tests/fail/security/*.rs");
}
