//! `#[api(security ...)]` supports single-scheme shorthand, OR alternatives, compound AND
//! requirements (`all(...)`), per-scheme scopes, explicit public overrides (`none` -> `[]`), and
//! optional anonymous access (`optional` -> `{}`).

use gotcha::{api, oas::*, prelude::*, Operable};
use serde_json::json;

#[api(id = "legacy_single", security = "bearerAuth")]
async fn legacy_single() -> String {
    String::new()
}

#[api(id = "multi_or", security("bearerAuth", "apiKey"))]
async fn multi_or() -> String {
    String::new()
}

#[api(id = "single_scoped", security("oauth2" = ["read:items", "write:items"]))]
async fn single_scoped() -> String {
    String::new()
}

#[api(id = "mixed_or", security("oauth2" = ["read:items"], "apiKey", "cookieAuth" = []))]
async fn mixed_or() -> String {
    String::new()
}

#[api(id = "same_scheme_distinct_scopes", security("oauth2" = ["admin"], "oauth2" = ["read:self", "write:self"]))]
async fn same_scheme_distinct_scopes() -> String {
    String::new()
}

#[api(id = "punctuated_names", security("bearer-auth", "v1.api_key" = ["scope:read"],))]
async fn punctuated_names() -> String {
    String::new()
}

#[api(id = "compound_and", security(all("bearerAuth", "apiKey"), all("oauth2" = ["read:items"], "apiKey")))]
async fn compound_and() -> String {
    String::new()
}

#[api(id = "explicit_none", security(none))]
async fn explicit_none() -> String {
    String::new()
}

#[api(id = "only_optional", security(optional))]
async fn only_optional() -> String {
    String::new()
}

#[api(id = "or_with_optional", security("bearerAuth", all("apiKey", "cookieAuth"), optional))]
async fn or_with_optional() -> String {
    String::new()
}

#[api(id = "unset_inherits")]
async fn unset_inherits() -> String {
    String::new()
}

macro_rules! secured_routes {
    ($single:literal, $scheme:literal, $scope:literal, $other:literal) => {
        #[api(id = "fragment_single", security = $single)]
        async fn fragment_single() -> String {
            String::new()
        }

        #[api(id = "fragment_scoped", security($scheme = [$scope], all($single, $other), optional))]
        async fn fragment_scoped() -> String {
            String::new()
        }
    };
}

secured_routes!("bearerAuth", "oauth2", "read:all", "apiKey");

fn extract<H, T>(_: H) -> &'static Operable
where
    H: gotcha::axum::handler::Handler<T, ()>,
    T: 'static,
{
    gotcha::router::extract_operable::<H, T, ()>().expect("handler registered")
}

fn security_json(operable: &'static Operable) -> serde_json::Value {
    let op = operable.generate("/test".to_owned());
    serde_json::to_value(op.security).unwrap()
}

fn main() {
    // Importing both `gotcha::prelude::*` and `gotcha::oas::*` must not collide on `SecurityScheme`.
    let _raw: SecurityScheme = SecuritySchemeBuilder::http_bearer().into();

    // `OperationSecurity` and `SecurityAlternative` are `#[non_exhaustive]` and built via `const fn`.
    static MANUAL_DESCRIPTOR: Operable = Operable {
        type_name: "security_schemes::manual",
        id: "manual",
        group: None,
        summary: None,
        description: None,
        deprecated: false,
        security: Some(&[
            gotcha::SecurityAlternative::all(&[
                gotcha::OperationSecurity::scheme("bearerAuth"),
                gotcha::OperationSecurity::new("oauth2", &["read:items"]),
            ]),
            gotcha::SecurityAlternative::OPTIONAL,
        ]),
        parameters: &[],
        extractors: &[],
        responses: <String as Responsible>::response,
    };
    assert_eq!(security_json(&MANUAL_DESCRIPTOR), json!([{"bearerAuth": [], "oauth2": ["read:items"]}, {}]));

    assert_eq!(security_json(extract(legacy_single)), json!([{"bearerAuth": []}]));
    assert_eq!(security_json(extract(multi_or)), json!([{"bearerAuth": []}, {"apiKey": []}]));
    assert_eq!(
        security_json(extract(single_scoped)),
        json!([{"oauth2": ["read:items", "write:items"]}])
    );
    assert_eq!(
        security_json(extract(mixed_or)),
        json!([{"oauth2": ["read:items"]}, {"apiKey": []}, {"cookieAuth": []}])
    );
    assert_eq!(
        security_json(extract(same_scheme_distinct_scopes)),
        json!([{"oauth2": ["admin"]}, {"oauth2": ["read:self", "write:self"]}])
    );
    assert_eq!(
        security_json(extract(punctuated_names)),
        json!([{"bearer-auth": []}, {"v1.api_key": ["scope:read"]}])
    );
    assert_eq!(
        security_json(extract(compound_and)),
        json!([{"apiKey": [], "bearerAuth": []}, {"apiKey": [], "oauth2": ["read:items"]}])
    );
    assert_eq!(security_json(extract(explicit_none)), json!([]));
    assert_eq!(security_json(extract(only_optional)), json!([{}]));
    assert_eq!(
        security_json(extract(or_with_optional)),
        json!([{"bearerAuth": []}, {"apiKey": [], "cookieAuth": []}, {}])
    );
    assert_eq!(security_json(extract(unset_inherits)), json!(null));
    assert_eq!(security_json(extract(fragment_single)), json!([{"bearerAuth": []}]));
    assert_eq!(
        security_json(extract(fragment_scoped)),
        json!([{"oauth2": ["read:all"]}, {"apiKey": [], "bearerAuth": []}, {}])
    );
}
