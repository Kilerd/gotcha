use std::collections::{BTreeMap, BTreeSet, HashMap};

use axum::http::Method;
use oas::{OauthFlows, OpenAPIV3, ParameterIn, Referenceable, SecurityRequirement, SecurityType};

use crate::{GotchaError, GotchaResult, Operable};

/// One security scheme entry (and its required scopes) inside a [`SecurityAlternative`].
///
/// Construct values with [`Self::new`] or [`Self::scheme`]; this struct is `#[non_exhaustive]`
/// so future fields can be added without breaking manual descriptors.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct OperationSecurity {
    /// Name of the security scheme declared under `components.securitySchemes`.
    pub scheme: &'static str,
    /// Required scopes for this scheme (empty when no scopes are required).
    pub scopes: &'static [&'static str],
}

impl OperationSecurity {
    /// Build a scheme entry with `scopes`.
    pub const fn new(scheme: &'static str, scopes: &'static [&'static str]) -> Self {
        Self { scheme, scopes }
    }

    /// Build a scheme entry with no required scopes.
    pub const fn scheme(scheme: &'static str) -> Self {
        Self { scheme, scopes: &[] }
    }
}

/// One OpenAPI Security Requirement Object on an [`Operable`](crate::Operable).
///
/// Entries in [`Self::schemes`] must **all** be satisfied together (OpenAPI AND semantics).
/// Multiple `SecurityAlternative` items on [`Operable::security`](crate::Operable::security)
/// express OpenAPI OR alternatives: satisfying any single alternative authorizes the request.
///
/// An empty `schemes` slice ([`Self::OPTIONAL`]) serializes as `{}` in OpenAPI, allowing
/// anonymous access (optional authentication). Construct values with [`Self::all`] or
/// [`Self::OPTIONAL`]; this struct is `#[non_exhaustive]` so future fields can be added without
/// breaking manual descriptors.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct SecurityAlternative {
    /// Schemes that must all be satisfied together for this alternative (AND).
    /// Empty represents `{}` (optional / anonymous access).
    pub schemes: &'static [OperationSecurity],
}

impl SecurityAlternative {
    /// Anonymous / optional authentication (`{}` in OpenAPI).
    pub const OPTIONAL: Self = Self { schemes: &[] };

    /// Build one security requirement whose `schemes` must all be satisfied together (AND).
    pub const fn all(schemes: &'static [OperationSecurity]) -> Self {
        Self { schemes }
    }

    pub(crate) fn into_requirement(self) -> SecurityRequirement {
        let mut data = BTreeMap::new();
        for entry in self.schemes {
            data.insert(entry.scheme.to_owned(), entry.scopes.iter().map(|scope| (*scope).to_owned()).collect());
        }
        SecurityRequirement { data }
    }
}

/// Ergonomic builder for OpenAPI [`oas::SecurityScheme`] declarations.
///
/// Covers the common OpenAPI security scheme types — HTTP Bearer/Basic, API keys in headers,
/// cookies, or query parameters, OAuth2 (`authorizationCode` and `implicit` flows), and OpenID
/// Connect — and converts into [`oas::SecurityScheme`] via [`From`]. Pass either this type or a
/// raw [`oas::SecurityScheme`] to [`Gotcha::security_scheme`](crate::Gotcha::security_scheme) or
/// [`GotchaRouter::security_scheme`](crate::GotchaRouter::security_scheme).
///
/// Named `SecuritySchemeBuilder` so importing both `gotcha::prelude::*` and `gotcha::oas::*`
/// never causes a `SecurityScheme` name collision.
///
/// ```rust
/// # #[cfg(feature = "openapi")]
/// # {
/// use gotcha::SecuritySchemeBuilder;
///
/// let bearer = SecuritySchemeBuilder::http_bearer()
///     .bearer_format("JWT")
///     .description("Session bearer token");
/// let api_key = SecuritySchemeBuilder::api_key_header("X-API-Key");
/// let cookie = SecuritySchemeBuilder::api_key_cookie("session_id");
/// # let _ = (bearer, api_key, cookie);
/// # }
/// ```
#[derive(Clone, Debug)]
pub struct SecuritySchemeBuilder(oas::SecurityScheme);

impl SecuritySchemeBuilder {
    /// HTTP Bearer authentication (`type: "http"`, `scheme: "bearer"`).
    ///
    /// Chain [`Self::bearer_format`] to document a format hint such as `"JWT"`.
    pub fn http_bearer() -> Self {
        Self::http("bearer")
    }

    /// HTTP Basic authentication (`type: "http"`, `scheme: "basic"`).
    pub fn http_basic() -> Self {
        Self::http("basic")
    }

    /// HTTP authentication using an arbitrary RFC 9110 scheme name (`type: "http"`).
    pub fn http(scheme: impl Into<String>) -> Self {
        Self(oas::SecurityScheme {
            _type: SecurityType::Http {
                scheme: scheme.into(),
                bearer_format: None,
            },
            description: None,
        })
    }

    /// API key sent in an HTTP header (`type: "apiKey"`, `in: "header"`).
    pub fn api_key_header(name: impl Into<String>) -> Self {
        Self(oas::SecurityScheme {
            _type: SecurityType::ApiKey {
                name: name.into(),
                _in: ParameterIn::Header,
            },
            description: None,
        })
    }

    /// API key sent in a cookie (`type: "apiKey"`, `in: "cookie"`).
    pub fn api_key_cookie(name: impl Into<String>) -> Self {
        Self(oas::SecurityScheme {
            _type: SecurityType::ApiKey {
                name: name.into(),
                _in: ParameterIn::Cookie,
            },
            description: None,
        })
    }

    /// API key sent in a query parameter (`type: "apiKey"`, `in: "query"`).
    pub fn api_key_query(name: impl Into<String>) -> Self {
        Self(oas::SecurityScheme {
            _type: SecurityType::ApiKey {
                name: name.into(),
                _in: ParameterIn::Query,
            },
            description: None,
        })
    }

    /// OAuth 2.0 security scheme (`type: "oauth2"`).
    ///
    /// Note: `oas 0.3`'s [`oas::OauthFlow`] always serializes `authorizationUrl`, which is valid
    /// for `authorizationCode` and `implicit` flows but forbidden by OpenAPI 3.1/3.2 for
    /// `clientCredentials` and `password` flows. Assembly validation rejects `clientCredentials`
    /// and `password` flows (as well as `authorizationCode` missing `tokenUrl` or `implicit` with
    /// `tokenUrl`) rather than emitting an invalid document.
    pub fn oauth2(flows: OauthFlows) -> Self {
        Self(oas::SecurityScheme {
            _type: SecurityType::Oauth2 { flows },
            description: None,
        })
    }

    /// OpenID Connect Discovery security scheme (`type: "openIdConnect"`).
    pub fn open_id_connect(url: impl Into<String>) -> Self {
        Self(oas::SecurityScheme {
            _type: SecurityType::OpenIdConnect {
                open_id_connect_url: url.into(),
            },
            description: None,
        })
    }

    /// Set the `bearerFormat` hint on an HTTP Bearer security scheme (for example `"JWT"`).
    ///
    /// # Panics
    ///
    /// Panics if called on a non-HTTP-Bearer security scheme (OpenAPI only permits `bearerFormat`
    /// when `type` is `"http"` and `scheme` is `"bearer"`).
    pub fn bearer_format(mut self, format: impl Into<String>) -> Self {
        match &mut self.0._type {
            SecurityType::Http { scheme, bearer_format } if scheme.eq_ignore_ascii_case("bearer") => {
                *bearer_format = Some(format.into());
                self
            }
            _ => panic!("bearer_format is only valid for HTTP Bearer security schemes"),
        }
    }

    /// Attach a human-readable description to this security scheme.
    pub fn description(mut self, description: impl Into<String>) -> Self {
        self.0.description = Some(description.into());
        self
    }

    /// Unwrap the underlying [`oas::SecurityScheme`].
    pub fn into_inner(self) -> oas::SecurityScheme {
        self.0
    }
}

impl From<SecuritySchemeBuilder> for oas::SecurityScheme {
    fn from(scheme: SecuritySchemeBuilder) -> Self {
        scheme.0
    }
}

impl From<oas::SecurityScheme> for SecuritySchemeBuilder {
    fn from(scheme: oas::SecurityScheme) -> Self {
        Self(scheme)
    }
}

/// Whether `name` is a valid OpenAPI Components Object key (`^[a-zA-Z0-9.\-_]+$`).
pub(crate) fn is_valid_scheme_name(name: &str) -> bool {
    !name.is_empty() && name.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
}

/// Validate a single security scheme definition against OpenAPI 3.1/3.2 constraints.
fn validate_security_scheme(name: &str, scheme: &oas::SecurityScheme) -> GotchaResult<()> {
    if !is_valid_scheme_name(name) {
        return Err(GotchaError::message(format!(
            "invalid OpenAPI security scheme name {name:?}: name must be nonempty and contain only ASCII letters, digits, '.', '-' or '_'"
        )));
    }
    match &scheme._type {
        SecurityType::ApiKey { name: param_name, _in } => {
            if param_name.trim().is_empty() {
                return Err(GotchaError::message(format!(
                    "invalid OpenAPI security scheme {name:?}: apiKey parameter name must not be empty"
                )));
            }
            if matches!(_in, ParameterIn::Path) {
                return Err(GotchaError::message(format!(
                    "invalid OpenAPI security scheme {name:?}: apiKey location must be header, cookie, or query (not path)"
                )));
            }
        }
        SecurityType::Http {
            scheme: http_scheme,
            bearer_format,
        } => {
            if http_scheme.trim().is_empty() {
                return Err(GotchaError::message(format!(
                    "invalid OpenAPI security scheme {name:?}: HTTP scheme must not be empty"
                )));
            }
            if bearer_format.is_some() && !http_scheme.eq_ignore_ascii_case("bearer") {
                return Err(GotchaError::message(format!(
                    "invalid OpenAPI security scheme {name:?}: bearerFormat is only valid when HTTP scheme is \"bearer\" (got {http_scheme:?})"
                )));
            }
        }
        SecurityType::OpenIdConnect { open_id_connect_url } => {
            if open_id_connect_url.trim().is_empty() {
                return Err(GotchaError::message(format!(
                    "invalid OpenAPI security scheme {name:?}: openIdConnectUrl must not be empty"
                )));
            }
        }
        SecurityType::Oauth2 { flows } => {
            if flows.client_credentials.is_some() {
                return Err(GotchaError::message(format!(
                    "invalid OpenAPI security scheme {name:?}: OAuth2 clientCredentials flow cannot be represented validly with oas 0.3 because OauthFlow always serializes `authorizationUrl` (forbidden for clientCredentials in OpenAPI 3.1/3.2)"
                )));
            }
            if flows.password.is_some() {
                return Err(GotchaError::message(format!(
                    "invalid OpenAPI security scheme {name:?}: OAuth2 password flow cannot be represented validly with oas 0.3 because OauthFlow always serializes `authorizationUrl` (forbidden for password in OpenAPI 3.1/3.2)"
                )));
            }
            if flows.implicit.is_none() && flows.authorization_code.is_none() {
                return Err(GotchaError::message(format!(
                    "invalid OpenAPI security scheme {name:?}: OAuth2 security scheme must configure at least one supported flow (implicit or authorizationCode)"
                )));
            }
            if let Some(implicit) = &flows.implicit {
                if implicit.authorization_url.trim().is_empty() {
                    return Err(GotchaError::message(format!(
                        "invalid OpenAPI security scheme {name:?}: OAuth2 implicit flow requires a nonempty authorizationUrl"
                    )));
                }
                if implicit.token_url.is_some() {
                    return Err(GotchaError::message(format!(
                        "invalid OpenAPI security scheme {name:?}: OAuth2 implicit flow must not set tokenUrl"
                    )));
                }
            }
            if let Some(auth_code) = &flows.authorization_code {
                if auth_code.authorization_url.trim().is_empty() {
                    return Err(GotchaError::message(format!(
                        "invalid OpenAPI security scheme {name:?}: OAuth2 authorizationCode flow requires a nonempty authorizationUrl"
                    )));
                }
                if auth_code.token_url.as_deref().is_none_or(|url| url.trim().is_empty()) {
                    return Err(GotchaError::message(format!(
                        "invalid OpenAPI security scheme {name:?}: OAuth2 authorizationCode flow requires a nonempty tokenUrl"
                    )));
                }
            }
        }
    }
    Ok(())
}

/// Validate security schemes registered through the builder before assembling the document.
pub(crate) fn validate_declared_schemes(schemes: &BTreeMap<String, oas::SecurityScheme>) -> GotchaResult<()> {
    for (name, scheme) in schemes {
        validate_security_scheme(name, scheme)?;
    }
    Ok(())
}

/// Lightweight startup check used when OpenAPI documentation endpoints are disabled and no
/// `.openapi(..)` transforms are registered.
///
/// Produces the exact same error message as [`validate_document_security`] without building the
/// full OpenAPI document.
pub(crate) fn validate_operation_security(
    operations: &HashMap<(String, Method), &'static Operable>, declared_schemes: &BTreeMap<String, oas::SecurityScheme>,
) -> GotchaResult<()> {
    let declared: BTreeSet<&str> = declared_schemes.keys().map(String::as_str).collect();
    let mut missing: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for ((path, method), operable) in operations {
        let Some(alternatives) = operable.security else {
            continue;
        };
        for alternative in alternatives {
            for entry in alternative.schemes {
                if !declared.contains(entry.scheme) {
                    missing
                        .entry(entry.scheme.to_owned())
                        .or_default()
                        .insert(format!("{} {path}", method.as_str()));
                }
            }
        }
    }
    format_undeclared_error(&missing, &declared)
}

/// Verify that every scheme referenced by the final document's `paths` operations or top-level
/// `security` is declared under `components.securitySchemes`.
///
/// Runs after `.openapi(..)` transforms, so schemes added either via `.security_scheme(..)` or
/// directly inside a transform satisfy reference checks. Builder-declared schemes are strictly
/// validated earlier by [`validate_declared_schemes`]; any scheme added or modified by a
/// transform that violates OpenAPI 3.1/3.2 shape constraints (for example OAuth2
/// `clientCredentials` / `password` under `oas 0.3`) logs a `tracing::warn!` instead of blocking
/// startup so 0.5 applications migrating from transform-declared schemes keep working.
///
/// Note: transform-injected `callbacks` and `webhooks` are not traversed by this check.
pub(crate) fn validate_document_security(spec: &OpenAPIV3) -> GotchaResult<()> {
    if let Some(schemes) = spec.components.as_ref().and_then(|components| components.security_schemes.as_ref()) {
        for (name, scheme) in schemes {
            let check = match scheme {
                Referenceable::Data(scheme) => validate_security_scheme(name, scheme),
                Referenceable::Reference(_) if !is_valid_scheme_name(name) => Err(GotchaError::message(format!(
                    "invalid OpenAPI security scheme name {name:?}: name must be nonempty and contain only ASCII letters, digits, '.', '-' or '_'"
                ))),
                Referenceable::Reference(_) => Ok(()),
            };
            if let Err(error) = check {
                tracing::warn!(
                    scheme = %name,
                    %error,
                    "OpenAPI security scheme declared or modified in an `.openapi(..)` transform has a validation issue; keeping it for backward compatibility"
                );
            }
        }
    }

    let declared: BTreeSet<&str> = spec
        .components
        .as_ref()
        .and_then(|components| components.security_schemes.as_ref())
        .map(|schemes| schemes.keys().map(String::as_str).collect())
        .unwrap_or_default();

    // Group undeclared references by scheme name so every missing scheme is reported at once in
    // deterministic order.
    let mut missing: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();

    if let Some(requirements) = &spec.security {
        for requirement in requirements {
            for scheme in requirement.data.keys() {
                if !declared.contains(scheme.as_str()) {
                    missing.entry(scheme.clone()).or_default().insert("document root `security`".to_owned());
                }
            }
        }
    }

    for (path, path_item) in &spec.paths {
        for (method, operation) in [
            ("GET", &path_item.get),
            ("PUT", &path_item.put),
            ("POST", &path_item.post),
            ("DELETE", &path_item.delete),
            ("OPTIONS", &path_item.options),
            ("HEAD", &path_item.head),
            ("PATCH", &path_item.patch),
            ("TRACE", &path_item.trace),
        ] {
            let Some(operation) = operation else {
                continue;
            };
            let Some(requirements) = &operation.security else {
                continue;
            };
            for requirement in requirements {
                for scheme in requirement.data.keys() {
                    if !declared.contains(scheme.as_str()) {
                        missing.entry(scheme.clone()).or_default().insert(format!("{method} {path}"));
                    }
                }
            }
        }
    }

    format_undeclared_error(&missing, &declared)
}

fn format_undeclared_error(missing: &BTreeMap<String, BTreeSet<String>>, declared: &BTreeSet<&str>) -> GotchaResult<()> {
    if missing.is_empty() {
        return Ok(());
    }

    let mut lines = vec!["undeclared OpenAPI security scheme(s):".to_owned()];
    for (scheme, locations) in missing {
        let sites: Vec<&str> = locations.iter().map(String::as_str).collect();
        lines.push(format!("  - {scheme:?} referenced by {}", sites.join(", ")));
    }
    if declared.is_empty() {
        lines.push("no security schemes are declared (register them with `.security_scheme(name, scheme)`)".to_owned());
    } else {
        let names: Vec<String> = declared.iter().map(|name| format!("{name:?}")).collect();
        lines.push(format!(
            "declared schemes: {} (register missing schemes with `.security_scheme(name, scheme)`)",
            names.join(", ")
        ));
    }
    Err(GotchaError::message(lines.join("\n")))
}

#[cfg(test)]
mod tests {
    use oas::{Components, OauthFlow, Operation, PathItem, Responses};
    use serde_json::json;

    use super::*;

    fn valid_auth_code_flow() -> OauthFlow {
        OauthFlow {
            authorization_url: "https://auth.example.com/authorize".into(),
            token_url: Some("https://auth.example.com/token".into()),
            refresh_url: None,
            scopes: BTreeMap::from([("read:items".into(), "Read items".into())]),
        }
    }

    fn valid_implicit_flow() -> OauthFlow {
        OauthFlow {
            authorization_url: "https://auth.example.com/authorize".into(),
            token_url: None,
            refresh_url: None,
            scopes: BTreeMap::from([("read:items".into(), "Read items".into())]),
        }
    }

    #[test]
    fn security_scheme_builders_serialize_to_openapi_shapes() {
        let bearer: oas::SecurityScheme = SecuritySchemeBuilder::http_bearer().bearer_format("JWT").description("Bearer JWT").into();
        assert_eq!(
            serde_json::to_value(&bearer).unwrap(),
            json!({
                "type": "http",
                "scheme": "bearer",
                "bearerFormat": "JWT",
                "description": "Bearer JWT"
            })
        );

        let basic: oas::SecurityScheme = SecuritySchemeBuilder::http_basic().into();
        assert_eq!(serde_json::to_value(&basic).unwrap(), json!({"type": "http", "scheme": "basic"}));

        let header: oas::SecurityScheme = SecuritySchemeBuilder::api_key_header("X-API-Key").into();
        assert_eq!(
            serde_json::to_value(&header).unwrap(),
            json!({"type": "apiKey", "name": "X-API-Key", "in": "header"})
        );

        let cookie: oas::SecurityScheme = SecuritySchemeBuilder::api_key_cookie("session_id").into();
        assert_eq!(
            serde_json::to_value(&cookie).unwrap(),
            json!({"type": "apiKey", "name": "session_id", "in": "cookie"})
        );

        let query: oas::SecurityScheme = SecuritySchemeBuilder::api_key_query("api_key").into();
        assert_eq!(
            serde_json::to_value(&query).unwrap(),
            json!({"type": "apiKey", "name": "api_key", "in": "query"})
        );

        let oauth2: oas::SecurityScheme = SecuritySchemeBuilder::oauth2(OauthFlows {
            implicit: Some(valid_implicit_flow()),
            password: None,
            client_credentials: None,
            authorization_code: Some(valid_auth_code_flow()),
        })
        .into();
        assert_eq!(serde_json::to_value(&oauth2).unwrap()["type"], "oauth2");

        let oidc: oas::SecurityScheme = SecuritySchemeBuilder::open_id_connect("https://auth.example.com/.well-known/openid-configuration").into();
        assert_eq!(
            serde_json::to_value(&oidc).unwrap(),
            json!({
                "type": "openIdConnect",
                "openIdConnectUrl": "https://auth.example.com/.well-known/openid-configuration"
            })
        );
    }

    #[test]
    #[should_panic(expected = "bearer_format is only valid for HTTP Bearer security schemes")]
    fn bearer_format_rejects_non_http_bearer_schemes() {
        let _ = SecuritySchemeBuilder::http_basic().bearer_format("JWT");
    }

    #[test]
    fn security_alternative_encodes_single_and_and_optional() {
        let optional = SecurityAlternative::OPTIONAL.into_requirement();
        assert_eq!(serde_json::to_value(optional).unwrap(), json!({}));

        let and_req = SecurityAlternative::all(
            const {
                &[
                    OperationSecurity::scheme("apiKey"),
                    OperationSecurity::new("oauth2", &["read:items", "write:items"]),
                ]
            },
        )
        .into_requirement();
        assert_eq!(
            serde_json::to_value(and_req).unwrap(),
            json!({"apiKey": [], "oauth2": ["read:items", "write:items"]})
        );
    }

    #[test]
    fn declared_scheme_validation_rejects_invalid_names_locations_and_oauth_flows() {
        for bad in ["", "has space", "bad/slash"] {
            let schemes = BTreeMap::from([(bad.into(), SecuritySchemeBuilder::http_bearer().into())]);
            assert!(validate_declared_schemes(&schemes).is_err(), "{bad:?}");
        }
        let path_key = BTreeMap::from([(
            "badKey".into(),
            oas::SecurityScheme {
                _type: SecurityType::ApiKey {
                    name: "id".into(),
                    _in: ParameterIn::Path,
                },
                description: None,
            },
        )]);
        assert!(validate_declared_schemes(&path_key).is_err());

        let empty_header = BTreeMap::from([("apiKey".into(), SecuritySchemeBuilder::api_key_header("").into())]);
        assert!(validate_declared_schemes(&empty_header).is_err());

        let basic_with_bearer_format = BTreeMap::from([(
            "badHttp".into(),
            oas::SecurityScheme {
                _type: SecurityType::Http {
                    scheme: "basic".into(),
                    bearer_format: Some("JWT".into()),
                },
                description: None,
            },
        )]);
        assert!(validate_declared_schemes(&basic_with_bearer_format).is_err());

        // Unsupported / invalid OAuth2 flows on oas 0.3 are rejected rather than producing invalid specs.
        for bad_flows in [
            OauthFlows {
                implicit: None,
                password: None,
                client_credentials: None,
                authorization_code: None,
            },
            OauthFlows {
                implicit: None,
                password: None,
                client_credentials: Some(valid_auth_code_flow()),
                authorization_code: None,
            },
            OauthFlows {
                implicit: None,
                password: Some(valid_auth_code_flow()),
                client_credentials: None,
                authorization_code: None,
            },
            OauthFlows {
                implicit: Some(valid_auth_code_flow()), // implicit must not set tokenUrl
                password: None,
                client_credentials: None,
                authorization_code: None,
            },
            OauthFlows {
                implicit: None,
                password: None,
                client_credentials: None,
                authorization_code: Some(valid_implicit_flow()), // authorizationCode requires tokenUrl
            },
        ] {
            let schemes = BTreeMap::from([("oauth2".into(), SecuritySchemeBuilder::oauth2(bad_flows).into())]);
            assert!(validate_declared_schemes(&schemes).is_err());
        }

        let valid_oauth = BTreeMap::from([(
            "oauth2".into(),
            SecuritySchemeBuilder::oauth2(OauthFlows {
                implicit: Some(valid_implicit_flow()),
                password: None,
                client_credentials: None,
                authorization_code: Some(valid_auth_code_flow()),
            })
            .into(),
        )]);
        assert!(validate_declared_schemes(&valid_oauth).is_ok());
    }

    #[test]
    fn document_security_validation_reports_missing_schemes_and_locations() {
        let mut op = Operation::new(Responses::new());
        op.security = Some(vec![
            SecurityAlternative::all(const { &[OperationSecurity::scheme("bearerAuth")] }).into_requirement(),
            SecurityAlternative::all(const { &[OperationSecurity::new("missingScheme", &["read"])] }).into_requirement(),
        ]);
        let spec = OpenAPIV3 {
            openapi: "3.2.0".into(),
            info: crate::openapi::default_info(),
            servers: None,
            paths: BTreeMap::from([(
                "/items".into(),
                PathItem {
                    get: Some(op),
                    ..PathItem::new()
                },
            )]),
            components: Some(Components {
                security_schemes: Some(BTreeMap::from([(
                    "bearerAuth".into(),
                    Referenceable::Data(SecuritySchemeBuilder::http_bearer().into()),
                )])),
                ..Components::default()
            }),
            security: Some(vec![
                SecurityAlternative::all(const { &[OperationSecurity::scheme("globalMissing")] }).into_requirement()
            ]),
            tags: None,
            external_docs: None,
            extras: None,
        };

        let err = validate_document_security(&spec).unwrap_err().to_string();
        assert!(err.contains("\"missingScheme\" referenced by GET /items"), "{err}");
        assert!(err.contains("\"globalMissing\" referenced by document root `security`"), "{err}");
        assert!(err.contains("declared schemes: \"bearerAuth\""), "{err}");
    }
}
