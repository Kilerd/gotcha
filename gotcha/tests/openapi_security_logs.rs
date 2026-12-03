//! Verify warning logs emitted for OpenAPI security edge cases without blocking startup:
//! 1. Transform-declared OAuth2 `clientCredentials` schemes (0.5 compatibility) start cleanly and warn.
//! 2. Disabled documentation endpoints never invoke `.openapi(..)` transforms and warn instead when
//!    an operation references a scheme not declared via `.security_scheme(..)`.
//!
//! Uses a single test under a global subscriber because `tracing` caches callsite interest per
//! process (matching `tests/task_shutdown_logs.rs`).
#![cfg(feature = "openapi")]

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use gotcha::oas::{OauthFlow, OauthFlows, Referenceable};
use gotcha::{api, ConfigWrapper, EmptyConfig, Gotcha, GotchaContext, SecuritySchemeBuilder};

#[derive(Clone, Default)]
struct LogBuffer(Arc<Mutex<Vec<u8>>>);
impl std::io::Write for LogBuffer {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[api(id = "m2m_endpoint", security = "m2m")]
async fn m2m_endpoint() -> String {
    "ok".into()
}

#[api(id = "transform_only_endpoint", security = "fromTransform")]
async fn transform_only_endpoint() -> String {
    "ok".into()
}

fn client_credentials_scheme() -> gotcha::oas::SecurityScheme {
    SecuritySchemeBuilder::oauth2(OauthFlows {
        implicit: None,
        password: None,
        client_credentials: Some(OauthFlow {
            authorization_url: String::new(),
            token_url: Some("https://auth.example.com/token".into()),
            refresh_url: None,
            scopes: BTreeMap::from([("read:items".into(), "Read items".into())]),
        }),
        authorization_code: None,
    })
    .into()
}

#[tokio::test]
async fn transform_client_credentials_and_disabled_docs_warn_without_blocking_startup() {
    let logs = LogBuffer::default();
    let writer = logs.clone();
    tracing_subscriber::fmt()
        .without_time()
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .init();

    // 1. 0.5-style app declaring OAuth2 `clientCredentials` inside `.openapi(..)`:
    //    both `.with_openapi()` router startup and `try_into_openapi()` succeed and emit a warning.
    let build_m2m = || {
        Gotcha::from_state(()).with_openapi().get("/m2m", m2m_endpoint).openapi(|mut spec| {
            spec.components.get_or_insert_default().security_schemes = Some(BTreeMap::from([("m2m".into(), Referenceable::Data(client_credentials_scheme()))]));
            spec
        })
    };
    let _router = build_m2m()
        .into_router(GotchaContext::new((), ConfigWrapper::<EmptyConfig>::default()))
        .expect("app with transform-declared clientCredentials must start");
    let _spec = build_m2m()
        .try_into_openapi()
        .expect("app with transform-declared clientCredentials must export");

    // 2. Disabled docs with an `.openapi(..)` transform:
    //    must start cleanly without running the transform and emit a warning naming the scheme.
    let transform_calls = Arc::new(AtomicUsize::new(0));
    let calls_ref = transform_calls.clone();
    let _router = Gotcha::from_state(())
        .get("/legacy", transform_only_endpoint)
        .openapi(move |mut spec| {
            calls_ref.fetch_add(1, Ordering::SeqCst);
            spec.components.get_or_insert_default().security_schemes = Some(BTreeMap::from([(
                "fromTransform".into(),
                Referenceable::Data(SecuritySchemeBuilder::http_bearer().into()),
            )]));
            spec
        })
        .into_router(GotchaContext::new((), ConfigWrapper::<EmptyConfig>::default()))
        .expect("disabled docs with transform must start cleanly");
    assert_eq!(
        transform_calls.load(Ordering::SeqCst),
        0,
        "disabled docs must not execute `.openapi(..)` transforms"
    );

    let captured = String::from_utf8(logs.0.lock().unwrap().clone()).unwrap();
    assert!(captured.contains("WARN"), "expected WARN logs, got:\n{captured}");
    assert!(
        captured.contains("scheme=m2m") && captured.contains("clientCredentials"),
        "expected warning for transform-declared clientCredentials scheme:\n{captured}"
    );
    assert!(
        captured.contains("fromTransform") && captured.contains("OpenAPI documentation endpoints are disabled"),
        "expected warning for disabled docs with transform-provided scheme:\n{captured}"
    );
}
