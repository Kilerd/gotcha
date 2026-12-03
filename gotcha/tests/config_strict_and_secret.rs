//! Integration tests for strict variable substitution, `Secret<T>`, and `ConfigWrapper` redaction.
//!
//! Tests that depend on environment variables re-run themselves in a clean child process so
//! parallel tests never race on process-wide environment state.

use std::process::Command;
use std::sync::{Arc, Mutex};

use gotcha::axum::body::to_bytes;
use gotcha::axum::http::Request;
use gotcha::config::{ConfigBuilder, ConfigErrorPolicy, ConfigWrapper, Secret, ServerConfig};
use gotcha::{config, Gotcha, GotchaContext, GotchaError, Responder, State};
use serde::Deserialize;
use serde_json::{json, Value};
use tower::ServiceExt;

/// Re-run `test_name` inside an isolated child process with controlled environment variables.
/// Returns `true` inside the child process and `false` in the parent after asserting success.
fn in_child(test_name: &str, set_vars: &[(&str, &str)], remove_vars: &[&str]) -> bool {
    const CHILD: &str = "GOTCHA_STRICT_CONFIG_TEST_CHILD";
    if std::env::var_os(CHILD).is_some() {
        return true;
    }

    let dir = tempfile::tempdir().unwrap();
    let mut command = Command::new(std::env::current_exe().unwrap());
    for (key, _) in std::env::vars_os().filter(|(key, _)| {
        let key = key.to_string_lossy();
        key.starts_with("APP_") || key.starts_with("GOTCHA_STRICT_TEST_")
    }) {
        command.env_remove(key);
    }
    command
        .args(["--exact", test_name, "--nocapture"])
        .current_dir(dir.path())
        .env(CHILD, "1")
        .env_remove("GOTCHA_ACTIVE_PROFILE");
    for key in remove_vars {
        command.env_remove(key);
    }
    for (key, value) in set_vars {
        command.env(key, value);
    }

    let output = command.output().unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && stdout.contains("test result: ok. 1 passed"),
        "child failed or did not run {test_name}:\n{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    false
}

#[test]
fn strict_mode_reports_missing_env_vars_with_name_and_path_without_leaking_values() {
    if !in_child(
        "strict_mode_reports_missing_env_vars_with_name_and_path_without_leaking_values",
        &[("GOTCHA_STRICT_TEST_PRESENT", "fake-present-value-must-not-leak")],
        &["GOTCHA_STRICT_TEST_MISSING", "GOTCHA_STRICT_TEST_WEBHOOK", "GOTCHA_STRICT_TEST_SVC"],
    ) {
        return;
    }

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("app.toml");
    std::fs::write(
        &path,
        r#"
present_only = "${GOTCHA_STRICT_TEST_PRESENT}"
combined = "${GOTCHA_STRICT_TEST_PRESENT}:${GOTCHA_STRICT_TEST_MISSING}"
literal_secret = "fake-literal-secret-must-not-leak"

[billing]
webhook_secret = "${GOTCHA_STRICT_TEST_WEBHOOK}"

[[services]]
token = "${GOTCHA_STRICT_TEST_SVC}"
"#,
    )
    .unwrap();

    let error = ConfigBuilder::new().file(&path).strict_vars().build::<Value>().unwrap_err().to_string();

    assert!(error.contains("GOTCHA_STRICT_TEST_MISSING"), "missing var name expected: {error}");
    assert!(error.contains("combined"), "config path expected: {error}");
    assert!(error.contains("GOTCHA_STRICT_TEST_WEBHOOK"), "nested missing var name expected: {error}");
    assert!(error.contains("billing.webhook_secret"), "nested config path expected: {error}");
    assert!(error.contains("GOTCHA_STRICT_TEST_SVC"), "array missing var name expected: {error}");
    assert!(error.contains("services[0].token"), "array element config path expected: {error}");

    assert!(
        !error.contains("fake-present-value-must-not-leak"),
        "resolved env value leaked into error: {error}"
    );
    assert!(
        !error.contains("fake-literal-secret-must-not-leak"),
        "unrelated config value leaked into error: {error}"
    );
}

#[test]
fn strict_mode_supports_explicit_defaults_and_nested_defaults() {
    if !in_child(
        "strict_mode_supports_explicit_defaults_and_nested_defaults",
        &[
            ("GOTCHA_STRICT_TEST_SET", "from-env"),
            ("GOTCHA_STRICT_TEST_EMPTY", ""),
            ("GOTCHA_STRICT_TEST_SECOND", "second-env"),
        ],
        &["GOTCHA_STRICT_TEST_UNSET", "GOTCHA_STRICT_TEST_FIRST", "GOTCHA_STRICT_TEST_UNREACHED"],
    ) {
        return;
    }

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("defaults.toml");
    std::fs::write(
        &path,
        r#"
unset_with_default = "${GOTCHA_STRICT_TEST_UNSET:-fallback}"
empty_with_default = "${GOTCHA_STRICT_TEST_EMPTY:-fallback-for-empty}"
empty_without_default = "${GOTCHA_STRICT_TEST_EMPTY}"
unset_with_empty_default = "${GOTCHA_STRICT_TEST_UNSET:-}"
set_ignores_default = "${GOTCHA_STRICT_TEST_SET:-${GOTCHA_STRICT_TEST_UNREACHED}}"
url_default = "${GOTCHA_STRICT_TEST_UNSET:-http://127.0.0.1:8080/health}"
json_default = '${GOTCHA_STRICT_TEST_UNSET:-{"ok":true}}'
utf8_default = "${GOTCHA_STRICT_TEST_UNSET:-默认-fallback}"
escaped_default = "${GOTCHA_STRICT_TEST_UNSET:-$${literal_id}}"
nested_fallback_hit = "${GOTCHA_STRICT_TEST_FIRST:-${GOTCHA_STRICT_TEST_SECOND:-last}}"
nested_fallback_default = "${GOTCHA_STRICT_TEST_FIRST:-${GOTCHA_STRICT_TEST_UNSET:-last}}"
"#,
    )
    .unwrap();

    let loaded: Value = ConfigBuilder::new().file(&path).strict_vars().build().expect("defaults load");
    assert_eq!(
        loaded,
        json!({
            "unset_with_default": "fallback",
            "empty_with_default": "fallback-for-empty",
            "empty_without_default": "",
            "unset_with_empty_default": "",
            "set_ignores_default": "from-env",
            "url_default": "http://127.0.0.1:8080/health",
            "json_default": "{\"ok\":true}",
            "utf8_default": "默认-fallback",
            "escaped_default": "${literal_id}",
            "nested_fallback_hit": "second-env",
            "nested_fallback_default": "last",
        })
    );

    // An unset inner placeholder inside a taken default branch still fails clearly.
    let failing = dir.path().join("failing_nested.toml");
    std::fs::write(&failing, "token = \"${GOTCHA_STRICT_TEST_FIRST:-${GOTCHA_STRICT_TEST_UNREACHED}}\"\n").unwrap();
    let error = ConfigBuilder::new().file(&failing).strict_vars().build::<Value>().unwrap_err().to_string();
    assert!(error.contains("GOTCHA_STRICT_TEST_UNREACHED"), "{error}");
    assert!(error.contains("token"), "{error}");
}

#[test]
fn strict_mode_supports_escaping_and_rejects_malformed_placeholders_without_leaking() {
    if !in_child(
        "strict_mode_supports_escaping_and_rejects_malformed_placeholders_without_leaking",
        &[
            ("GOTCHA_STRICT_TEST_REAL", "resolved-val"),
            ("ESCAPP_PW", "p$${XYZ}q"),
            ("APP_MALFORMED_PW", "p${SecretWord-1}q"),
        ],
        &["GOTCHA_STRICT_TEST_UNSET"],
    ) {
        return;
    }

    let dir = tempfile::tempdir().unwrap();

    // Escaped `$${...}` produces literal `${...}` in files and env overrides.
    let escaped = dir.path().join("escaped.toml");
    std::fs::write(
        &escaped,
        r#"
log_format = "$${remote_addr} $${status}"
url_template = "/users/$${id}"
mixed = "$${KEEP}_${GOTCHA_STRICT_TEST_REAL}"
ref_tpl = "https://example.test${url_template}"
"#,
    )
    .unwrap();
    let loaded: Value = ConfigBuilder::new().file(&escaped).env("ESCAPP").strict_vars().build().expect("loads");
    assert_eq!(loaded["log_format"], "${remote_addr} ${status}");
    assert_eq!(loaded["url_template"], "/users/${id}");
    assert_eq!(loaded["mixed"], "${KEEP}_resolved-val");
    assert_eq!(loaded["ref_tpl"], "https://example.test/users/${id}");
    assert_eq!(loaded["pw"], "p${XYZ}q");

    // `APP_MALFORMED_PW` triggers a malformed error with path and byte offset, without leaking `SecretWord`.
    let env_only = dir.path().join("env_only.toml");
    std::fs::write(&env_only, "ok = \"yes\"\n").unwrap();
    let env_err = ConfigBuilder::new()
        .file(&env_only)
        .env("APP")
        .strict_vars()
        .build::<Value>()
        .unwrap_err()
        .to_string();
    assert!(env_err.contains("malformed_pw"), "{env_err}");
    assert!(env_err.contains("byte offset 1"), "{env_err}");
    assert!(!env_err.contains("SecretWord"), "env value fragment leaked: {env_err}");

    // Malformed and unclosed `${` sequences in files fail without echoing any value fragment.
    for (name, toml_body, expected_offset, forbidden) in [
        ("missing_colon", "field = \"pre-${SecretNoColon-x}\"\n", "byte offset 4", "SecretNoColon"),
        ("bad_op", "field = \"${SecretBadOp:x}\"\n", "byte offset 0", "SecretBadOp"),
        ("mixed_case", "field = \"pw-${MixedSecret}\"\n", "byte offset 3", "MixedSecret"),
        ("empty_braces", "field = \"${}\"\n", "byte offset 0", "{}"),
        ("unclosed", "field = \"pw-${UnclosedSecret\"\n", "byte offset 3", "UnclosedSecret"),
        (
            "nested_malformed",
            "field = \"${GOTCHA_STRICT_TEST_UNSET:-xx${NestedBad-1}}\"\n",
            "byte offset 30",
            "NestedBad",
        ),
    ] {
        let file = dir.path().join(format!("{name}.toml"));
        std::fs::write(&file, toml_body).unwrap();
        let error = ConfigBuilder::new().file(&file).strict_vars().build::<Value>().unwrap_err().to_string();
        assert!(error.contains("field"), "{name}: expected config path: {error}");
        assert!(error.contains(expected_offset), "{name}: expected {expected_offset}: {error}");
        assert!(!error.contains(forbidden), "{name}: leaked fragment '{forbidden}': {error}");
    }
}

#[test]
fn strict_mode_allows_digits_in_names_and_does_not_reexpand_env_values() {
    if !in_child(
        "strict_mode_allows_digits_in_names_and_does_not_reexpand_env_values",
        &[
            ("GOTCHA_STRICT_TEST_S3_BUCKET", "assets-bucket-01"),
            ("GOTCHA_STRICT_TEST_OAUTH2_SECRET", "fake-pw-${GOTCHA_STRICT_TEST_NEVER_SET}-end"),
        ],
        &["GOTCHA_STRICT_TEST_NEVER_SET"],
    ) {
        return;
    }

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("digits.toml");
    std::fs::write(
        &path,
        r#"
bucket = "${GOTCHA_STRICT_TEST_S3_BUCKET}"
oauth_secret = "${GOTCHA_STRICT_TEST_OAUTH2_SECRET}"
copied_secret = "${oauth_secret}"

[s3_v2]
endpoint = "https://${bucket}.example.test"

[app]
target = "${s3_v2.endpoint}/files"
"#,
    )
    .unwrap();

    let loaded: Value = ConfigBuilder::new().file(&path).strict_vars().build().expect("loads cleanly");
    assert_eq!(loaded["bucket"], "assets-bucket-01");
    assert_eq!(loaded["oauth_secret"], "fake-pw-${GOTCHA_STRICT_TEST_NEVER_SET}-end");
    assert_eq!(loaded["copied_secret"], "fake-pw-${GOTCHA_STRICT_TEST_NEVER_SET}-end");
    assert_eq!(loaded["app"]["target"], "https://assets-bucket-01.example.test/files");
}

#[test]
fn strict_mode_validates_path_variables_scalars_tables_and_cycles() {
    if !in_child(
        "strict_mode_validates_path_variables_scalars_tables_and_cycles",
        &[("GOTCHA_STRICT_TEST_HOST", "db.internal")],
        &[],
    ) {
        return;
    }

    let dir = tempfile::tempdir().unwrap();

    // Forward reference, path defaults, and scalar (integer/float/bool/datetime) interpolation.
    let ok_path = dir.path().join("paths_ok.toml");
    std::fs::write(
        &ok_path,
        r#"
a_url = "postgres://${z_host}:${database.port}/app?ssl=${database.ssl}&ratio=${database.ratio}&at=${database.created}"
server_url = "http://${server.host}:${server.port}"
fallback_missing = "${no_such.section:-default-path}"
empty_base = ""
fallback_empty = "${empty_base:-default-empty-path}"
z_host = "${GOTCHA_STRICT_TEST_HOST}"

[database]
port = 5432
ssl = true
ratio = 1.5
created = 2026-01-01T00:00:00Z
"#,
    )
    .unwrap();
    let loaded: Value = ConfigBuilder::framework_defaults().file(&ok_path).strict_vars().build().expect("loads");
    assert_eq!(loaded["a_url"], "postgres://db.internal:5432/app?ssl=true&ratio=1.5&at=2026-01-01T00:00:00Z");
    assert_eq!(loaded["server_url"], "http://127.0.0.1:3000");
    assert_eq!(loaded["fallback_missing"], "default-path");
    assert_eq!(loaded["fallback_empty"], "default-empty-path");

    // Missing path fails with path name and config path.
    let missing_path = dir.path().join("missing_path.toml");
    std::fs::write(&missing_path, "[database]\nurl = \"postgres://${database.host}/app\"\n").unwrap();
    let error = ConfigBuilder::new().file(&missing_path).strict_vars().build::<Value>().unwrap_err().to_string();
    assert!(error.contains("database.host"), "{error}");
    assert!(error.contains("database.url"), "{error}");

    // Non-scalar paths (table and array) fail without leaking their contents.
    let non_scalar = dir.path().join("non_scalar.toml");
    std::fs::write(
        &non_scalar,
        r#"
tags = ["fake-array-secret"]
bad_table = "${database}"
bad_array = "${tags}"

[database]
secret = "fake-table-secret"
"#,
    )
    .unwrap();
    let error = ConfigBuilder::new().file(&non_scalar).strict_vars().build::<Value>().unwrap_err().to_string();
    assert!(error.contains("database"), "{error}");
    assert!(error.contains("bad_table"), "{error}");
    assert!(error.contains("table"), "{error}");
    assert!(error.contains("tags"), "{error}");
    assert!(error.contains("bad_array"), "{error}");
    assert!(error.contains("array"), "{error}");
    assert!(!error.contains("fake-table-secret"), "table value leaked: {error}");
    assert!(!error.contains("fake-array-secret"), "array value leaked: {error}");

    // Mutual and self-referencing circular path references fail cleanly instead of hanging.
    let cycle = dir.path().join("cycle.toml");
    std::fs::write(&cycle, "a = \"${b}\"\nb = \"${a}\"\n").unwrap();
    let error = ConfigBuilder::new().file(&cycle).strict_vars().build::<Value>().unwrap_err().to_string();
    assert!(error.contains("circular"), "{error}");
    assert!(error.contains("a -> b -> a"), "{error}");

    let self_cycle = dir.path().join("self_cycle.toml");
    std::fs::write(&self_cycle, "looped = \"${looped}\"\n").unwrap();
    let error = ConfigBuilder::new().file(&self_cycle).strict_vars().build::<Value>().unwrap_err().to_string();
    assert!(error.contains("circular"), "{error}");
    assert!(error.contains("looped -> looped"), "{error}");
}

#[test]
fn lenient_mode_remains_default_and_preserves_mofa_behavior() {
    if !in_child(
        "lenient_mode_remains_default_and_preserves_mofa_behavior",
        &[("GOTCHA_STRICT_TEST_S3_BUCKET", "should-not-match-mofa-regex")],
        &["GOTCHA_STRICT_TEST_MISSING"],
    ) {
        return;
    }

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("lenient.toml");
    std::fs::write(
        &path,
        r#"
missing_env = "prefix-${GOTCHA_STRICT_TEST_MISSING}-suffix"
missing_path = "prefix-${missing.path}-suffix"
digit_env = "${GOTCHA_STRICT_TEST_S3_BUCKET}"
malformed = "${A-x} ${MixedCase} ${UNCLOSED"
"#,
    )
    .unwrap();

    // Default lenient mode resolves missing vars to empty strings and preserves mofa's exact
    // letter-only regex and literal handling for unmatched `${...}` sequences.
    let lenient_builder = ConfigBuilder::new().file(&path).enable_vars();
    assert!(!lenient_builder.is_strict_vars());
    let loaded: Value = lenient_builder.build().expect("lenient loads");
    assert_eq!(loaded["missing_env"], "prefix--suffix");
    assert_eq!(loaded["missing_path"], "prefix--suffix");
    assert_eq!(loaded["digit_env"], "${GOTCHA_STRICT_TEST_S3_BUCKET}");
    assert_eq!(loaded["malformed"], "${A-x} ${MixedCase} ${UNCLOSED");

    // `is_strict_vars()` lets callers preserve strict mode across `state()` / `from_state()`.
    let strict_builder = ConfigBuilder::new().file(&path).strict_vars();
    assert!(strict_builder.is_strict_vars());
    let was_strict = strict_builder.is_strict_vars();
    let state = strict_builder.state();

    let restored = ConfigBuilder::from_state(state.clone());
    assert!(!restored.is_strict_vars());
    assert!(restored.build::<Value>().is_ok());

    let mut restored_strict = ConfigBuilder::from_state(state);
    if was_strict {
        restored_strict = restored_strict.strict_vars();
    }
    assert!(restored_strict.is_strict_vars());
    assert!(restored_strict.build::<Value>().is_err());
}

#[tokio::test]
async fn gotcha_strict_config_vars_controls_startup_and_respects_policy_and_overrides() {
    if !in_child(
        "gotcha_strict_config_vars_controls_startup_and_respects_policy_and_overrides",
        &[("APP_OVERRIDDEN", "from-app-env"), ("GOTCHA_STRICT_TEST_S3_BUCKET", "ignored-by-lenient")],
        &["GOTCHA_STRICT_TEST_REQUIRED", "GOTCHA_STRICT_TEST_OVERRIDDEN"],
    ) {
        return;
    }

    let dir = tempfile::tempdir().unwrap();
    let missing_file = dir.path().join("missing_var.toml");
    std::fs::write(&missing_file, "token = \"${GOTCHA_STRICT_TEST_REQUIRED}\"\n").unwrap();

    let overridden_file = dir.path().join("overridden.toml");
    std::fs::write(&overridden_file, "overridden = \"${GOTCHA_STRICT_TEST_OVERRIDDEN}\"\n").unwrap();

    let digit_file = dir.path().join("digit_var.toml");
    std::fs::write(&digit_file, "bucket = \"${GOTCHA_STRICT_TEST_S3_BUCKET}\"\n").unwrap();

    // Occupy a local port so passing config loading stops immediately at Bind instead of serving.
    let occupied = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = occupied.local_addr().unwrap();

    // Default (lenient) succeeds at config loading and reaches Bind.
    let err = Gotcha::new().with_file_config(&missing_file).listen_on(addr).await.unwrap_err();
    assert!(matches!(err, GotchaError::Bind { .. }), "lenient default should reach bind: {err}");

    // Default `Gotcha` path preserves mofa's lenient letter-only rule (digits stay literal).
    #[derive(Clone, Default, Deserialize)]
    struct DigitCfg {
        bucket: String,
    }
    let observed = Arc::new(Mutex::new(String::new()));
    let seen = observed.clone();
    let server = Gotcha::from_state_fn(move |cfg: Arc<ConfigWrapper<DigitCfg>>| {
        let seen = seen.clone();
        async move {
            *seen.lock().unwrap() = cfg.bucket.clone();
            Ok(())
        }
    })
    .with_file_config(&digit_file)
    .port(0)
    .bind()
    .await
    .expect("default lenient binds cleanly");
    drop(server);
    assert_eq!(*observed.lock().unwrap(), "${GOTCHA_STRICT_TEST_S3_BUCKET}");

    // Enabling strict mode (before or after `with_file_config`) fails at config loading.
    for app in [
        Gotcha::new().strict_config_vars(true).with_file_config(&missing_file),
        Gotcha::new().with_file_config(&missing_file).strict_config_vars(true),
    ] {
        let err = app.listen_on(addr).await.unwrap_err();
        assert!(matches!(err, GotchaError::Config(_)), "strict mode must fail config loading: {err}");
        let msg = err.to_string();
        assert!(msg.contains("GOTCHA_STRICT_TEST_REQUIRED"), "{msg}");
        assert!(msg.contains("token"), "{msg}");
    }

    // Last call wins: turning strict mode back off restores lenient behavior.
    let err = Gotcha::new()
        .strict_config_vars(true)
        .with_file_config(&missing_file)
        .strict_config_vars(false)
        .listen_on(addr)
        .await
        .unwrap_err();
    assert!(
        matches!(err, GotchaError::Bind { .. }),
        "strict_config_vars(false) should restore lenient: {err}"
    );

    // Strict missing-var errors go through `ConfigErrorPolicy`.
    let err = Gotcha::new()
        .strict_config_vars(true)
        .with_file_config(&missing_file)
        .config_error_policy(ConfigErrorPolicy::fallback_to_default())
        .listen_on(addr)
        .await
        .unwrap_err();
    assert!(
        matches!(err, GotchaError::Bind { .. }),
        "fallback policy should catch strict config error: {err}"
    );

    // An `APP_*` override replaces the placeholder before substitution runs, so strict mode passes.
    let err = Gotcha::new()
        .strict_config_vars(true)
        .with_file_config(&overridden_file)
        .listen_on(addr)
        .await
        .unwrap_err();
    assert!(matches!(err, GotchaError::Bind { .. }), "overridden key should pass strict loading: {err}");
}

#[cfg(unix)]
#[test]
fn strict_mode_rejects_non_utf8_env_var_without_panicking() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    const CHILD: &str = "GOTCHA_STRICT_NON_UTF8_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let invalid = OsStr::from_bytes(b"fake-bytes-\xff-invalid");
        let output = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "strict_mode_rejects_non_utf8_env_var_without_panicking", "--nocapture"])
            .env(CHILD, "1")
            .env("GOTCHA_STRICT_TEST_BAD_UTF8", invalid)
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("test result: ok. 1 passed"),
            "child failed:\n{stdout}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("bad_utf8.toml");
    std::fs::write(&path, "raw_key = \"${GOTCHA_STRICT_TEST_BAD_UTF8}\"\n").unwrap();

    let error = ConfigBuilder::new().file(&path).strict_vars().build::<Value>().unwrap_err().to_string();
    assert!(error.contains("GOTCHA_STRICT_TEST_BAD_UTF8"), "{error}");
    assert!(error.contains("raw_key"), "{error}");
    assert!(error.contains("UTF-8"), "{error}");
    assert!(!error.contains("fake-bytes"), "env bytes must not leak into error: {error}");
}

#[tokio::test]
async fn secret_and_config_wrapper_redact_sensitive_values_and_deserialization_errors() {
    const FAKE_TOKEN: &str = "fake-secret-value-for-redaction-test";
    const FAKE_OVERRIDE: &str = "fake-env-override-secret-value";

    if !in_child(
        "secret_and_config_wrapper_redact_sensitive_values_and_deserialization_errors",
        &[("GOTCHA_STRICT_TEST_API_KEY", FAKE_TOKEN), ("APP_OVERRIDE_KEY", FAKE_OVERRIDE)],
        &[],
    ) {
        return;
    }

    #[config]
    #[derive(Clone, Debug, Default, Deserialize)]
    struct AppConfig {
        app_name: String,
        api_key: Secret<String>,
        override_key: Secret<String>,
        optional_key: Option<Secret<String>>,
    }

    let secret = Secret::new(FAKE_TOKEN.to_string());
    assert_eq!(format!("{secret:?}"), "***");
    assert_eq!(format!("{secret:#?}"), "***");
    assert_eq!(secret.expose(), FAKE_TOKEN);
    assert_eq!(secret.clone().into_inner(), FAKE_TOKEN);
    assert_eq!(Secret::from(FAKE_TOKEN.to_string()).expose(), FAKE_TOKEN);
    assert_eq!(Secret::<String>::default().expose(), "");

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("secret.toml");
    std::fs::write(
        &path,
        "app_name = \"demo-service\"\napi_key = \"${GOTCHA_STRICT_TEST_API_KEY}\"\noptional_key = \"${GOTCHA_STRICT_TEST_API_KEY}\"\n",
    )
    .unwrap();

    let wrapper: ConfigWrapper<AppConfig> = ConfigBuilder::framework_defaults()
        .file(&path)
        .env("APP")
        .strict_vars()
        .build()
        .expect("secret deserializes");
    assert_eq!(wrapper.app_name, "demo-service");
    assert_eq!(wrapper.api_key.expose(), FAKE_TOKEN);
    assert_eq!(wrapper.override_key.expose(), FAKE_OVERRIDE);
    assert_eq!(wrapper.optional_key.as_ref().map(Secret::expose).map(String::as_str), Some(FAKE_TOKEN));

    // Type-mismatch deserialization errors on `Secret<T>` must not echo the offending raw value.
    #[derive(Deserialize)]
    struct PinConfig {
        #[allow(dead_code)]
        pin: Secret<String>,
    }
    let bad_pin_file = dir.path().join("bad_pin.toml");
    std::fs::write(&bad_pin_file, "pin = 987654321\n").unwrap();
    let err = ConfigBuilder::new()
        .file(&bad_pin_file)
        .build::<ConfigWrapper<PinConfig>>()
        .unwrap_err()
        .to_string();
    assert!(err.contains("redacted"), "expected redacted error message: {err}");
    assert!(!err.contains("987654321"), "numeric secret value leaked into error: {err}");

    #[derive(Debug, Deserialize)]
    struct NumericSecretConfig {
        #[allow(dead_code)]
        code: Secret<u64>,
    }
    let bad_code_file = dir.path().join("bad_code.toml");
    std::fs::write(&bad_code_file, "code = \"fake-non-numeric-secret-xyz\"\n").unwrap();
    let err = ConfigBuilder::new()
        .file(&bad_code_file)
        .build::<ConfigWrapper<NumericSecretConfig>>()
        .unwrap_err()
        .to_string();
    assert!(err.contains("redacted"), "expected redacted error: {err}");
    assert!(!err.contains("fake-non-numeric-secret-xyz"), "string secret value leaked into error: {err}");

    let json_err = serde_json::from_str::<NumericSecretConfig>(r#"{"code":"fake-json-secret-xyz"}"#)
        .unwrap_err()
        .to_string();
    assert!(json_err.contains("redacted"), "expected redacted json error: {json_err}");
    assert!(!json_err.contains("fake-json-secret-xyz"), "json secret value leaked: {json_err}");

    // Note: `toml::from_str`'s `Display` echoes the raw input line from source text, while
    // `err.message()` holds the redacted serde message (and `ConfigBuilder::build` deserializes
    // from `toml::Value`, so it never prints raw TOML source lines).
    let toml_err = gotcha::config::toml::from_str::<NumericSecretConfig>("code = \"fake-toml-secret-xyz\"\n")
        .unwrap_err();
    assert!(toml_err.message().contains("redacted"), "{}", toml_err.message());
    assert!(!toml_err.message().contains("fake-toml-secret-xyz"), "{}", toml_err.message());

    // Formatting the inner config redacts `Secret` fields while keeping non-secret fields visible.
    let app_debug = format!("{:?}", wrapper.app);
    let app_pretty = format!("{:#?}", wrapper.app);
    assert!(!app_debug.contains(FAKE_TOKEN), "AppConfig Debug leaked secret: {app_debug}");
    assert!(!app_debug.contains(FAKE_OVERRIDE), "AppConfig Debug leaked env secret: {app_debug}");
    assert!(!app_pretty.contains(FAKE_TOKEN), "AppConfig pretty Debug leaked secret: {app_pretty}");
    assert!(app_debug.contains("demo-service"), "{app_debug}");
    assert!(app_debug.contains("***"), "{app_debug}");

    // Formatting `ConfigWrapper` redacts `app` completely while keeping `[server]` visible.
    let wrapper_debug = format!("{wrapper:?}");
    let wrapper_pretty = format!("{wrapper:#?}");
    assert!(!wrapper_debug.contains(FAKE_TOKEN), "ConfigWrapper Debug leaked secret: {wrapper_debug}");
    assert!(!wrapper_debug.contains(FAKE_OVERRIDE), "ConfigWrapper Debug leaked env secret: {wrapper_debug}");
    assert!(
        !wrapper_pretty.contains(FAKE_TOKEN),
        "ConfigWrapper pretty Debug leaked secret: {wrapper_pretty}"
    );
    assert!(wrapper_debug.contains("127.0.0.1"), "{wrapper_debug}");
    assert!(wrapper_debug.contains("3000"), "{wrapper_debug}");
    assert!(wrapper_debug.contains("app: ***"), "{wrapper_debug}");

    // Even when a config struct stores a plain `String` (or does not implement `Debug`),
    // `ConfigWrapper`'s `Debug` still redacts `app` and does not leak it.
    struct PlainNonDebugConfig {
        raw_token: String,
    }
    let plain_wrapper = ConfigWrapper {
        server: ServerConfig::default(),
        app: PlainNonDebugConfig {
            raw_token: FAKE_TOKEN.to_string(),
        },
    };
    let plain_debug = format!("{plain_wrapper:?}");
    assert!(!plain_debug.contains(FAKE_TOKEN), "ConfigWrapper leaked plain field: {plain_debug}");
    assert!(plain_debug.contains("app: ***"), "{plain_debug}");
    assert_eq!(plain_wrapper.raw_token, FAKE_TOKEN);

    // `#[config]` extraction works with `Secret<String>` without requiring `Serialize`.
    async fn handler(State(cfg): State<AppConfig>) -> impl Responder {
        format!("{}:{:?}", cfg.app_name, cfg.api_key)
    }
    let router = Gotcha::from_context(GotchaContext::new((), wrapper.clone()))
        .get("/check", handler)
        .into_router(GotchaContext::new((), wrapper))
        .expect("router assembles");
    let response = router
        .oneshot(Request::get("/check").body(gotcha::axum::body::Body::empty()).unwrap())
        .await
        .unwrap();
    let body = to_bytes(response.into_body(), 1024).await.unwrap();
    assert_eq!(body.as_ref(), b"demo-service:***");
}
