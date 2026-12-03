//! Strict variable substitution processor for `mofa::ConfigLoader`.
//!
//! Unlike `mofa`'s built-in processors, this processor fails configuration loading whenever a
//! referenced environment variable or configuration path variable is missing, unless an explicit
//! default is provided (`${VAR:-default}` or `${VAR:-}`). Error messages name the missing variable
//! and configuration path and never include resolved or raw values.

use std::collections::HashMap;
use std::env::VarError;
use std::error::Error;
use std::fmt;

use mofa::toml::Value;
use mofa::Processor;

/// Guard against pathological nesting such as deeply nested defaults (`${A:-${B:-...}}`).
const MAX_NESTING_DEPTH: usize = 32;

/// `mofa::Processor` that resolves `${VAR}` / `${VAR:-default}` and `${path}` / `${path:-default}`
/// placeholders strictly, returning an error when any referenced variable is missing.
pub(crate) struct StrictVariableProcessor;

impl Processor for StrictVariableProcessor {
    fn process(&self, value: &mut Value) -> Result<bool, Box<dyn Error>> {
        let snapshot = value.clone();
        let mut resolver = Resolver::new(&snapshot);
        resolver.visit(value, "", true);

        if resolver.errors.is_empty() {
            // All environment and path references (including transitive path chains and nested
            // defaults) are resolved in one dependency-ordered pass without re-scanning resolved
            // environment variable values, so return `false` to finish `ConfigLoader::construct`.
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
    /// Byte length from the opening `$` through the closing `}` (inclusive).
    len: usize,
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
                    self.expand_str(inner, config_path, 0)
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
        let outcome = self.expand_str(raw, path, 0);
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

    fn expand_str(&mut self, input: &str, config_path: &str, depth: usize) -> Option<String> {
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
            output.push_str(&input[cursor..start]);

            if let Some(placeholder) = parse_placeholder(&input[start..]) {
                match self.resolve_placeholder(placeholder, config_path, depth) {
                    Some(value) => output.push_str(&value),
                    None => had_error = true,
                }
                cursor = start + placeholder.len;
            } else {
                output.push_str("${");
                cursor = start + 2;
            }
        }

        output.push_str(&input[cursor..]);

        if had_error {
            None
        } else {
            Some(output)
        }
    }

    fn resolve_placeholder(&mut self, placeholder: Placeholder<'_>, config_path: &str, depth: usize) -> Option<String> {
        match placeholder.kind {
            VarKind::Env => self.resolve_env_var(placeholder.name, placeholder.default, config_path, depth),
            VarKind::Path => self.resolve_path_var(placeholder.name, placeholder.default, config_path, depth),
        }
    }

    fn apply_default_if_empty(&mut self, value: String, default: Option<&str>, config_path: &str, depth: usize) -> Option<String> {
        if value.is_empty() {
            match default {
                Some(default_expr) => self.expand_str(default_expr, config_path, depth + 1),
                None => Some(value),
            }
        } else {
            Some(value)
        }
    }

    fn resolve_env_var(&mut self, name: &str, default: Option<&str>, config_path: &str, depth: usize) -> Option<String> {
        match std::env::var(name) {
            Ok(value) => self.apply_default_if_empty(value, default, config_path, depth),
            Err(VarError::NotPresent) => match default {
                Some(default_expr) => self.expand_str(default_expr, config_path, depth + 1),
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

    fn resolve_path_var(&mut self, target_path: &str, default: Option<&str>, config_path: &str, depth: usize) -> Option<String> {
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
                Some(default_expr) => self.expand_str(default_expr, config_path, depth + 1),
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
            Some(other) => {
                self.errors.push(format!(
                    "configuration path '{target_path}' referenced at '{config_path}' is not a string (found {})",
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

fn parse_placeholder(rest: &str) -> Option<Placeholder<'_>> {
    let after_open = rest.strip_prefix("${")?;
    let bytes = after_open.as_bytes();

    let mut name_end = 0;
    while name_end < bytes.len() {
        match bytes[name_end] {
            b'}' => break,
            b':' if bytes.get(name_end + 1) == Some(&b'-') => break,
            b if b.is_ascii_alphanumeric() || b == b'_' || b == b'.' => name_end += 1,
            _ => return None,
        }
    }

    let name = &after_open[..name_end];
    let kind = if is_env_var_name(name) {
        VarKind::Env
    } else if is_path_var_name(name) {
        VarKind::Path
    } else {
        return None;
    };

    match bytes.get(name_end) {
        Some(b'}') => Some(Placeholder {
            kind,
            name,
            default: None,
            len: 2 + name_end + 1,
        }),
        Some(b':') if bytes.get(name_end + 1) == Some(&b'-') => {
            let default_start = name_end + 2;
            let mut idx = default_start;
            let mut depth = 0usize;
            while idx < bytes.len() {
                match bytes[idx] {
                    b'{' => depth += 1,
                    b'}' => {
                        if depth == 0 {
                            return Some(Placeholder {
                                kind,
                                name,
                                default: Some(&after_open[default_start..idx]),
                                len: 2 + idx + 1,
                            });
                        }
                        depth -= 1;
                    }
                    _ => {}
                }
                idx += 1;
            }
            None
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_valid_env_and_path_placeholders() {
        assert_eq!(
            parse_placeholder("${API_KEY}"),
            Some(Placeholder {
                kind: VarKind::Env,
                name: "API_KEY",
                default: None,
                len: 10,
            })
        );
        assert_eq!(
            parse_placeholder("${S3_BUCKET_2:-my-bucket}"),
            Some(Placeholder {
                kind: VarKind::Env,
                name: "S3_BUCKET_2",
                default: Some("my-bucket"),
                len: 25,
            })
        );
        assert_eq!(
            parse_placeholder("${EMPTY:-}"),
            Some(Placeholder {
                kind: VarKind::Env,
                name: "EMPTY",
                default: Some(""),
                len: 10,
            })
        );
        assert_eq!(
            parse_placeholder("${app.db2.host:-127.0.0.1}"),
            Some(Placeholder {
                kind: VarKind::Path,
                name: "app.db2.host",
                default: Some("127.0.0.1"),
                len: 26,
            })
        );
        assert_eq!(
            parse_placeholder("${OUTER:-${INNER:-fallback}} trailing"),
            Some(Placeholder {
                kind: VarKind::Env,
                name: "OUTER",
                default: Some("${INNER:-fallback}"),
                len: "${OUTER:-${INNER:-fallback}}".len(),
            })
        );
    }

    #[test]
    fn ignores_malformed_or_unrecognized_placeholders() {
        for raw in [
            "${}",
            "${123}",
            "${_LEADING_UNDERSCORE}",
            "${MixedCase}",
            "${a..b}",
            "${.leading}",
            "${trailing.}",
            "${UNCLOSED",
            "${UNCLOSED:-default",
            "${API_KEY-posix_no_colon}",
            "${API_KEY:bad}",
        ] {
            assert_eq!(parse_placeholder(raw), None, "unexpected match for {raw}");
        }
    }

    #[test]
    fn leaves_unmatched_dollar_and_braces_literal_and_isolates_dotted_keys() {
        let mut value: Value = mofa::toml::from_str(
            r#"
"a.b" = "quoted-key"
price = "$100 ${unclosed ${MixedCase}"

[a]
b = "nested-key"
ref_nested = "${a.b}"
"#,
        )
        .unwrap();

        let modified = StrictVariableProcessor.process(&mut value).expect("resolves cleanly");
        assert!(!modified);
        assert_eq!(value["a.b"].as_str(), Some("quoted-key"));
        assert_eq!(value["price"].as_str(), Some("$100 ${unclosed ${MixedCase}"));
        assert_eq!(value["a"]["ref_nested"].as_str(), Some("nested-key"));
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
