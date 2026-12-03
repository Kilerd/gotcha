//! Strict variable substitution processor for `mofa::ConfigLoader`.
//!
//! Unlike `mofa`'s built-in processors, this processor fails configuration loading whenever a
//! referenced environment variable or configuration path variable is missing, unless an explicit
//! default is provided (`${VAR:-default}` or `${VAR:-}`), and rejects malformed or unclosed `${`
//! sequences. Use `$${` to emit a literal `${`. Strict substitution error messages report the
//! variable name, configuration path, or byte offset and never include resolved or raw values.

use std::collections::HashMap;
use std::env::VarError;
use std::error::Error;
use std::fmt;

use mofa::toml::Value;
use mofa::Processor;

/// Guard against pathological nesting such as deeply nested defaults (`${A:-${B:-...}}`).
const MAX_NESTING_DEPTH: usize = 32;

/// `mofa::Processor` that resolves `${VAR}` / `${VAR:-default}` and `${path}` / `${path:-default}`
/// placeholders strictly, supports `$${` escaping for literal `${`, and returns an error on
/// missing variables, non-scalar paths, circular paths, or malformed/unclosed `${` syntax.
pub(crate) struct StrictVariableProcessor;

impl Processor for StrictVariableProcessor {
    fn process(&self, value: &mut Value) -> Result<bool, Box<dyn Error>> {
        let snapshot = value.clone();
        let mut resolver = Resolver::new(&snapshot);
        resolver.visit(value, "", true);

        if resolver.errors.is_empty() {
            // All environment and path references (including transitive path chains, escaped
            // `$${` literals, and nested defaults) are resolved in one dependency-ordered pass
            // without re-scanning resolved values, so return `false` to finish
            // `ConfigLoader::construct`.
            Ok(false)
        } else {
            Err(StrictVarError(resolver.errors).into())
        }
    }
}

#[derive(Debug)]
struct StrictVarError(Vec<String>);

impl fmt::Display for StrictVarError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (index, message) in self.0.iter().enumerate() {
            if index > 0 {
                f.write_str("; ")?;
            }
            f.write_str(message)?;
        }
        Ok(())
    }
}

impl Error for StrictVarError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum VarKind {
    Env,
    Path,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Placeholder<'a> {
    kind: VarKind,
    name: &'a str,
    default: Option<&'a str>,
    /// Byte offset of `default` relative to the opening `$` of this placeholder (0 when `None`).
    default_offset: usize,
    /// Byte length from the opening `$` through the closing `}` (inclusive).
    len: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ParseResult<'a> {
    Valid(Placeholder<'a>),
    Malformed { consumed: usize },
    Unclosed,
}

#[derive(Clone)]
enum PathState {
    InProgress,
    Resolved(String),
    Failed,
}

struct Resolver<'a> {
    root: &'a Value,
    resolved_paths: HashMap<String, PathState>,
    active_stack: Vec<String>,
    errors: Vec<String>,
}

impl<'a> Resolver<'a> {
    fn new(root: &'a Value) -> Self {
        Self {
            root,
            resolved_paths: HashMap::new(),
            active_stack: Vec::new(),
            errors: Vec::new(),
        }
    }

    fn visit(&mut self, value: &mut Value, config_path: &str, path_addressable: bool) {
        match value {
            Value::String(inner) => {
                let resolved = if path_addressable && is_path_var_name(config_path) {
                    self.resolve_table_string(config_path, inner)
                } else {
                    self.expand_str(inner, config_path, 0, 0)
                };
                if let Some(resolved) = resolved {
                    *inner = resolved;
                }
            }
            Value::Array(items) => {
                for (index, item) in items.iter_mut().enumerate() {
                    let child_path = format!("{config_path}[{index}]");
                    self.visit(item, &child_path, false);
                }
            }
            Value::Table(table) => {
                for (key, entry) in table.iter_mut() {
                    let child_path = if config_path.is_empty() {
                        key.clone()
                    } else {
                        format!("{config_path}.{key}")
                    };
                    let child_addressable = path_addressable && is_path_segment(key);
                    self.visit(entry, &child_path, child_addressable);
                }
            }
            _ => {}
        }
    }

    fn resolve_table_string(&mut self, path: &str, raw: &str) -> Option<String> {
        if let Some(state) = self.resolved_paths.get(path) {
            return match state {
                PathState::Resolved(value) => Some(value.clone()),
                PathState::Failed | PathState::InProgress => None,
            };
        }

        self.resolved_paths.insert(path.to_owned(), PathState::InProgress);
        self.active_stack.push(path.to_owned());
        let outcome = self.expand_str(raw, path, 0, 0);
        self.active_stack.pop();

        match outcome {
            Some(resolved) => {
                self.resolved_paths.insert(path.to_owned(), PathState::Resolved(resolved.clone()));
                Some(resolved)
            }
            None => {
                self.resolved_paths.insert(path.to_owned(), PathState::Failed);
                None
            }
        }
    }

    fn expand_str(&mut self, input: &str, config_path: &str, depth: usize, base_offset: usize) -> Option<String> {
        if depth > MAX_NESTING_DEPTH {
            self.errors
                .push(format!("variable substitution exceeded maximum nesting depth at '{config_path}'"));
            return None;
        }

        let mut output = String::with_capacity(input.len());
        let mut cursor = 0;
        let mut had_error = false;

        while let Some(offset) = input[cursor..].find("${") {
            let start = cursor + offset;
            // `$${` escapes a literal `${` without looking back past `cursor`.
            if start > cursor && input.as_bytes()[start - 1] == b'$' {
                output.push_str(&input[cursor..start - 1]);
                output.push_str("${");
                cursor = start + 2;
                continue;
            }

            output.push_str(&input[cursor..start]);

            match parse_placeholder(&input[start..]) {
                ParseResult::Valid(placeholder) => {
                    let placeholder_offset = base_offset + start;
                    match self.resolve_placeholder(placeholder, config_path, depth, placeholder_offset) {
                        Some(value) => output.push_str(&value),
                        None => had_error = true,
                    }
                    cursor = start + placeholder.len;
                }
                ParseResult::Malformed { consumed } => {
                    let abs_offset = base_offset + start;
                    self.errors.push(format!(
                        "invalid placeholder syntax at '{config_path}' (byte offset {abs_offset}); use '$${{' for a literal '${{'"
                    ));
                    had_error = true;
                    cursor = start + consumed;
                }
                ParseResult::Unclosed => {
                    let abs_offset = base_offset + start;
                    self.errors.push(format!(
                        "unclosed placeholder at '{config_path}' (byte offset {abs_offset}); use '$${{' for a literal '${{'"
                    ));
                    return None;
                }
            }
        }

        output.push_str(&input[cursor..]);

        if had_error {
            None
        } else {
            Some(output)
        }
    }

    fn resolve_placeholder(&mut self, placeholder: Placeholder<'_>, config_path: &str, depth: usize, placeholder_offset: usize) -> Option<String> {
        let default = placeholder.default.map(|expr| (expr, placeholder_offset + placeholder.default_offset));
        match placeholder.kind {
            VarKind::Env => self.resolve_env_var(placeholder.name, default, config_path, depth),
            VarKind::Path => self.resolve_path_var(placeholder.name, default, config_path, depth),
        }
    }

    fn apply_default_if_empty(&mut self, value: String, default: Option<(&str, usize)>, config_path: &str, depth: usize) -> Option<String> {
        if value.is_empty() {
            match default {
                Some((default_expr, default_offset)) => self.expand_str(default_expr, config_path, depth + 1, default_offset),
                None => Some(value),
            }
        } else {
            Some(value)
        }
    }

    fn resolve_env_var(&mut self, name: &str, default: Option<(&str, usize)>, config_path: &str, depth: usize) -> Option<String> {
        match std::env::var(name) {
            Ok(value) => self.apply_default_if_empty(value, default, config_path, depth),
            Err(VarError::NotPresent) => match default {
                Some((default_expr, default_offset)) => self.expand_str(default_expr, config_path, depth + 1, default_offset),
                None => {
                    self.errors.push(format!("missing environment variable '{name}' referenced at '{config_path}'"));
                    None
                }
            },
            Err(VarError::NotUnicode(_)) => {
                self.errors
                    .push(format!("environment variable '{name}' referenced at '{config_path}' is not valid UTF-8"));
                None
            }
        }
    }

    fn resolve_path_var(&mut self, target_path: &str, default: Option<(&str, usize)>, config_path: &str, depth: usize) -> Option<String> {
        if let Some(state) = self.resolved_paths.get(target_path).cloned() {
            return match state {
                PathState::Resolved(value) => self.apply_default_if_empty(value, default, config_path, depth),
                PathState::Failed => None,
                PathState::InProgress => {
                    let cycle = self.format_cycle(target_path);
                    self.errors
                        .push(format!("circular configuration variable reference '{cycle}' at '{config_path}'"));
                    None
                }
            };
        }

        match get_value_by_path(self.root, target_path) {
            None => match default {
                Some((default_expr, default_offset)) => self.expand_str(default_expr, config_path, depth + 1, default_offset),
                None => {
                    self.errors
                        .push(format!("missing configuration path '{target_path}' referenced at '{config_path}'"));
                    None
                }
            },
            Some(Value::String(raw)) => {
                let resolved = self.resolve_table_string(target_path, raw)?;
                self.apply_default_if_empty(resolved, default, config_path, depth)
            }
            Some(Value::Integer(number)) => Some(number.to_string()),
            Some(Value::Float(number)) => Some(number.to_string()),
            Some(Value::Boolean(flag)) => Some(flag.to_string()),
            Some(Value::Datetime(dt)) => Some(dt.to_string()),
            Some(other @ (Value::Array(_) | Value::Table(_))) => {
                self.errors.push(format!(
                    "configuration path '{target_path}' referenced at '{config_path}' is a {} and cannot be interpolated as a string",
                    other.type_str()
                ));
                None
            }
        }
    }

    fn format_cycle(&self, target: &str) -> String {
        let start = self.active_stack.iter().position(|entry| entry == target).unwrap_or(0);
        let mut chain = String::new();
        for entry in &self.active_stack[start..] {
            chain.push_str(entry);
            chain.push_str(" -> ");
        }
        chain.push_str(target);
        chain
    }
}

fn get_value_by_path<'a>(root: &'a Value, path: &str) -> Option<&'a Value> {
    let mut current = root;
    for segment in path.split('.') {
        current = current.as_table()?.get(segment)?;
    }
    Some(current)
}

/// Matches `[A-Z][A-Z0-9_]*`.
fn is_env_var_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    first.is_ascii_uppercase() && bytes.all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
}

/// Matches `[a-z][a-z0-9_]*`.
fn is_path_segment(segment: &str) -> bool {
    let mut bytes = segment.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    first.is_ascii_lowercase() && bytes.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

/// Matches `[a-z][a-z0-9_]*(\.[a-z][a-z0-9_]*)*`.
fn is_path_var_name(name: &str) -> bool {
    !name.is_empty() && name.split('.').all(is_path_segment)
}

/// Find the byte index in `s` of the `}` closing the surrounding `${`, tracking nested `{...}`.
fn find_closing_brace(s: &str) -> Option<usize> {
    let mut depth = 0usize;
    for (idx, byte) in s.bytes().enumerate() {
        match byte {
            b'{' => depth += 1,
            b'}' => {
                if depth == 0 {
                    return Some(idx);
                }
                depth -= 1;
            }
            _ => {}
        }
    }
    None
}

fn parse_placeholder(rest: &str) -> ParseResult<'_> {
    let after_open = &rest[2..];
    let bytes = after_open.as_bytes();

    let mut name_end = 0;
    while name_end < bytes.len() {
        match bytes[name_end] {
            b'}' => break,
            b':' if bytes.get(name_end + 1) == Some(&b'-') => break,
            b if b.is_ascii_alphanumeric() || b == b'_' || b == b'.' => name_end += 1,
            _ => {
                return match find_closing_brace(after_open) {
                    Some(close) => ParseResult::Malformed { consumed: 2 + close + 1 },
                    None => ParseResult::Unclosed,
                };
            }
        }
    }

    let name = &after_open[..name_end];
    let kind = if is_env_var_name(name) {
        Some(VarKind::Env)
    } else if is_path_var_name(name) {
        Some(VarKind::Path)
    } else {
        None
    };

    match bytes.get(name_end) {
        Some(b'}') => match kind {
            Some(kind) => ParseResult::Valid(Placeholder {
                kind,
                name,
                default: None,
                default_offset: 0,
                len: 2 + name_end + 1,
            }),
            None => ParseResult::Malformed { consumed: 2 + name_end + 1 },
        },
        Some(b':') if bytes.get(name_end + 1) == Some(&b'-') => {
            let default_start = name_end + 2;
            match find_closing_brace(&after_open[default_start..]) {
                Some(rel_close) => {
                    let close = default_start + rel_close;
                    match kind {
                        Some(kind) => ParseResult::Valid(Placeholder {
                            kind,
                            name,
                            default: Some(&after_open[default_start..close]),
                            default_offset: 2 + default_start,
                            len: 2 + close + 1,
                        }),
                        None => ParseResult::Malformed { consumed: 2 + close + 1 },
                    }
                }
                None => ParseResult::Unclosed,
            }
        }
        _ => ParseResult::Unclosed,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_valid_env_and_path_placeholders() {
        assert_eq!(
            parse_placeholder("${API_KEY}"),
            ParseResult::Valid(Placeholder {
                kind: VarKind::Env,
                name: "API_KEY",
                default: None,
                default_offset: 0,
                len: 10,
            })
        );
        assert_eq!(
            parse_placeholder("${S3_BUCKET_2:-my-bucket}"),
            ParseResult::Valid(Placeholder {
                kind: VarKind::Env,
                name: "S3_BUCKET_2",
                default: Some("my-bucket"),
                default_offset: 15,
                len: 25,
            })
        );
        assert_eq!(
            parse_placeholder("${EMPTY:-}"),
            ParseResult::Valid(Placeholder {
                kind: VarKind::Env,
                name: "EMPTY",
                default: Some(""),
                default_offset: 9,
                len: 10,
            })
        );
        assert_eq!(
            parse_placeholder("${app.db2.host:-127.0.0.1}"),
            ParseResult::Valid(Placeholder {
                kind: VarKind::Path,
                name: "app.db2.host",
                default: Some("127.0.0.1"),
                default_offset: 16,
                len: 26,
            })
        );
        assert_eq!(
            parse_placeholder("${OUTER:-${INNER:-fallback}} trailing"),
            ParseResult::Valid(Placeholder {
                kind: VarKind::Env,
                name: "OUTER",
                default: Some("${INNER:-fallback}"),
                default_offset: 9,
                len: "${OUTER:-${INNER:-fallback}}".len(),
            })
        );
    }

    #[test]
    fn classifies_malformed_and_unclosed_placeholders() {
        for raw in [
            "${}",
            "${123}",
            "${_LEADING_UNDERSCORE}",
            "${MixedCase}",
            "${MixedCase:-default}",
            "${a..b}",
            "${.leading}",
            "${trailing.}",
            "${API_KEY-posix_no_colon}",
            "${API_KEY:bad}",
            "${bad ${GOOD}}",
        ] {
            assert_eq!(
                parse_placeholder(raw),
                ParseResult::Malformed { consumed: raw.len() },
                "expected malformed for {raw}"
            );
        }

        for raw in ["${UNCLOSED", "${UNCLOSED:-default", "${API_KEY-unclosed", "${123", "${a{b}"] {
            assert_eq!(parse_placeholder(raw), ParseResult::Unclosed, "expected unclosed for {raw}");
        }
    }

    #[test]
    fn escapes_double_dollar_placeholders_and_isolates_dotted_keys() {
        let mut value: Value = mofa::toml::from_str(
            r#"
"a.b" = "quoted-key"
price = "$100 $$200"
escaped = "/users/$${id}/posts/$${post_id}"
triple = "$$${literal}"
escaped_unclosed = "$${unclosed"
escaped_and_path = "$${keep}-${a.b}"
ref_escaped = "prefix:${escaped}"

[a]
b = "nested-key"
ref_nested = "${a.b}"
"#,
        )
        .unwrap();

        let modified = StrictVariableProcessor.process(&mut value).expect("resolves cleanly");
        assert!(!modified);
        assert_eq!(value["a.b"].as_str(), Some("quoted-key"));
        assert_eq!(value["price"].as_str(), Some("$100 $$200"));
        assert_eq!(value["escaped"].as_str(), Some("/users/${id}/posts/${post_id}"));
        assert_eq!(value["triple"].as_str(), Some("$${literal}"));
        assert_eq!(value["escaped_unclosed"].as_str(), Some("${unclosed"));
        assert_eq!(value["escaped_and_path"].as_str(), Some("${keep}-nested-key"));
        assert_eq!(value["ref_escaped"].as_str(), Some("prefix:/users/${id}/posts/${post_id}"));
        assert_eq!(value["a"]["ref_nested"].as_str(), Some("nested-key"));
    }

    #[test]
    fn rejects_malformed_and_unclosed_placeholders_without_echoing_value_fragments() {
        for (input, forbidden) in [
            ("prefix-${SecretToken-x}", "SecretToken"),
            ("pw-${MixedCaseSecret}", "MixedCaseSecret"),
            ("pw-${UnclosedSecret", "UnclosedSecret"),
            ("pw-${API_KEY:-hidden-default", "hidden-default"),
        ] {
            let mut value: Value = mofa::toml::from_str(&format!("secret_field = '{input}'\n")).unwrap();
            let error = StrictVariableProcessor.process(&mut value).unwrap_err().to_string();
            assert!(error.contains("secret_field"), "expected config path in error: {error}");
            assert!(error.contains("byte offset"), "expected byte offset in error: {error}");
            assert!(!error.contains(forbidden), "error leaked value fragment '{forbidden}': {error}");
        }
    }

    #[test]
    fn enforces_maximum_nesting_depth_for_defaults() {
        // Construct `${A:-${A:-...}}` deeper than MAX_NESTING_DEPTH using an unset var name.
        let mut expr = String::from("leaf");
        for i in 0..=(MAX_NESTING_DEPTH + 2) {
            expr = format!("${{GOTCHA_NESTING_DEPTH_NEVER_SET_{i}:-{expr}}}");
        }
        let mut value: Value = mofa::toml::from_str(&format!("deep = '{expr}'\n")).unwrap();
        let error = StrictVariableProcessor.process(&mut value).unwrap_err().to_string();
        assert!(error.contains("maximum nesting depth"), "{error}");
        assert!(error.contains("deep"), "{error}");
    }
}
