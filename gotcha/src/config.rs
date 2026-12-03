//! Simplified configuration system built on mofa

mod strict_vars;

use std::fmt;
use std::path::{Path, PathBuf};

/// TOML values held by [`ConfigSource::Defaults`], re-exported from mofa.
pub use mofa::toml;
use mofa::{ConfigLoader, EnvironmentSource, FileSource, Source};
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Simple configuration error
#[derive(Error, Debug)]
pub enum ConfigError {
    #[error("Configuration error: {0}")]
    /// A configuration source could not be read, parsed, or merged.
    Error(String),
}

/// Configuration result type
pub type ConfigResult<T> = Result<T, ConfigError>;

/// How application startup handles a failed configuration load.
/// Strict loading is the default for both the builder and [`crate::GotchaApp`].
#[derive(Default)]
pub enum ConfigErrorPolicy<C> {
    /// Return the loading error without initializing state, binding, or starting tasks.
    #[default]
    Strict,
    /// Log the loading error and use an explicitly chosen fallback configuration.
    Fallback(fn() -> ConfigWrapper<C>),
}

impl<C> ConfigErrorPolicy<C> {
    /// Opt into fallback to default server and application settings after a loading error.
    /// Only selecting this policy requires `C: Default`.
    pub fn fallback_to_default() -> Self
    where
        C: Default,
    {
        Self::Fallback(ConfigWrapper::default)
    }

    pub(crate) fn apply(self, result: crate::GotchaResult<ConfigWrapper<C>>) -> crate::GotchaResult<ConfigWrapper<C>> {
        match (result, self) {
            (Ok(config), _) => Ok(config),
            (Err(error), Self::Strict) => Err(error),
            (Err(error), Self::Fallback(fallback)) => {
                tracing::warn!("Failed to load configuration: {error}, using explicitly configured fallback");
                Ok(fallback())
            }
        }
    }
}

/// Placeholder debug value that formats as `***` without quotes.
struct Redacted;

impl fmt::Debug for Redacted {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("***")
    }
}

/// A wrapper for sensitive configuration values whose [`Debug`](fmt::Debug) output is always
/// redacted as `***`.
///
/// `Secret<T>` deserializes transparently from `T`, so configuration files and environment
/// overrides keep their plain representation. If deserialization fails (for example due to a type
/// mismatch), the error is replaced with a redacted message so invalid secret values are not
/// echoed into startup logs or panic messages:
///
/// ```rust
/// use gotcha::config::Secret;
/// use serde::Deserialize;
///
/// #[derive(Clone, Debug, Deserialize)]
/// struct AppConfig {
///     name: String,
///     api_key: Secret<String>,
/// }
///
/// let config: AppConfig = gotcha::config::toml::from_str(
///     r#"
///     name = "demo"
///     api_key = "test-placeholder-token"
///     "#,
/// )
/// .expect("config deserializes");
///
/// assert_eq!(config.api_key.expose(), "test-placeholder-token");
/// assert_eq!(format!("{:?}", config.api_key), "***");
/// assert!(!format!("{config:?}").contains("test-placeholder-token"));
/// ```
///
/// `Secret<T>` deliberately does **not** implement [`Display`](fmt::Display), [`Serialize`],
/// [`Deref`](std::ops::Deref), or [`PartialEq`]. Omitting `Display` keeps accidental credential
/// formatting such as `format!("Bearer {}", secret)` a compile-time error instead of silently
/// sending `***` at runtime. Read the wrapped value explicitly with [`Self::expose`] or
/// [`Self::into_inner`].
///
/// Note that `Secret<T>` does **not** zeroize memory on drop; if you need memory zeroization,
/// wrap a zeroizing inner type or use a dedicated crate such as `zeroize` or `secrecy`.
#[derive(Clone, Default)]
pub struct Secret<T>(T);

impl<T> Secret<T> {
    /// Wrap `value` as a secret.
    pub const fn new(value: T) -> Self {
        Self(value)
    }

    /// Borrow the underlying value explicitly.
    pub const fn expose(&self) -> &T {
        &self.0
    }

    /// Consume the wrapper and return the underlying value.
    pub fn into_inner(self) -> T {
        self.0
    }
}

impl<T> From<T> for Secret<T> {
    fn from(value: T) -> Self {
        Self(value)
    }
}

impl<T> fmt::Debug for Secret<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("***")
    }
}

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Secret<T> {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        use serde::de::Error as _;
        T::deserialize(deserializer)
            .map(Self)
            .map_err(|_| D::Error::custom("invalid value for secret field (value redacted)"))
    }
}

/// The loaded configuration: the application's own settings plus the framework's.
///
/// The application's settings are **flattened to the top level** of the file, so they read as the
/// primary content and the framework's own settings sit in a reserved `[server]` section:
///
/// ```toml
/// name = "my-app"
/// database_url = "postgres://localhost/app"
///
/// [server]
/// host = "0.0.0.0"
/// port = 8080
/// ```
///
/// This derefs to the application config, so `config.name` reads the application's field directly
/// rather than going through a wrapper level. Handlers usually skip the wrapper entirely and
/// extract `State<YourConfig>` — see the `#[config]` attribute.
///
/// Merely storing, reading, or formatting `ConfigWrapper<T>` adds no bounds on `T`. The derived
/// serde, `Clone`, and `Default` implementations require only the corresponding trait on `T`.
/// `Debug` prints `server` and redacts `app` as `***` so accidentally logging a `ConfigWrapper`
/// cannot expose application secrets; wrap sensitive fields in [`Secret`] so formatting
/// `config.app` or `State<YourConfig>` directly redacts them as well.
#[derive(Clone, Serialize, Deserialize, Default)]
pub struct ConfigWrapper<T> {
    /// Framework settings, from the reserved `[server]` section.
    #[serde(default)]
    pub server: ServerConfig,

    /// The application's own settings, living at the top level of the file.
    #[serde(flatten)]
    pub app: T,
}

impl<T> fmt::Debug for ConfigWrapper<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ConfigWrapper").field("server", &self.server).field("app", &Redacted).finish()
    }
}

impl<T> std::ops::Deref for ConfigWrapper<T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.app
    }
}

/// Where the server binds, from the reserved `[server]` section.
#[derive(Clone, Deserialize, Serialize, Debug)]
pub struct ServerConfig {
    /// Address the server binds to.
    pub host: String,
    /// Port the server listens on.
    pub port: u16,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            host: "127.0.0.1".to_string(),
            port: 3000,
        }
    }
}

/// The conventional base file of the standard sources.
const APPLICATION_FILE: &str = "configurations/application.toml";

/// The environment prefix of the standard sources.
const APPLICATION_ENV_PREFIX: &str = "APP";

/// The profile selected by `GOTCHA_ACTIVE_PROFILE`, the only place that reads the variable.
fn active_profile() -> Option<String> {
    std::env::var("GOTCHA_ACTIVE_PROFILE").ok()
}

/// The conventional file of a profile.
fn profile_file(profile: &str) -> PathBuf {
    PathBuf::from(format!("configurations/application_{profile}.toml"))
}

/// Whether two paths name the same file, as far as that can be told without touching the file
/// system. Making them absolute settles `.` components and repeated separators; `..` components
/// and symlinks stay unresolved, so paths that differ by those count as different files.
fn same_file(left: &Path, right: &Path) -> bool {
    match (std::path::absolute(left), std::path::absolute(right)) {
        (Ok(left), Ok(right)) => left == right,
        // An empty path, or a working directory that cannot be read.
        _ => left == right,
    }
}

/// One configuration source, read when [`ConfigBuilder::build`] is called.
///
/// This enum is `#[non_exhaustive]`: a later release may add a variant, so a `match` outside this
/// crate needs a wildcard arm.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum ConfigSource {
    /// A TOML configuration file.
    File {
        /// Path to the file, resolved at build time.
        path: PathBuf,
        /// Whether a missing file is an error. Other read or parse errors always fail.
        required: bool,
    },
    /// The optional `configurations/application_{profile}.toml` of the profile named by
    /// `GOTCHA_ACTIVE_PROFILE`. The variable is read when this source loads, not when it is
    /// registered; when it is unset, this source contributes nothing.
    ActiveProfile,
    /// Environment variables with the given prefix.
    Env {
        /// Prefix understood by mofa's environment source, such as `APP`.
        prefix: String,
    },
    /// Typed default values, merged beneath every file and environment source.
    ///
    /// Keeping real TOML types here lets mofa coerce environment strings against them, so
    /// `APP_SERVER__PORT=9000` reaches a `u16` even when no file supplies `server.port`.
    Defaults {
        /// The default values.
        value: mofa::toml::Value,
    },
}

impl Source for ConfigSource {
    fn load(&self) -> Result<mofa::toml::Value, Box<dyn std::error::Error>> {
        match self {
            Self::Env { prefix } => EnvironmentSource::new(prefix).load(),
            Self::Defaults { value } => Ok(value.clone()),
            Self::ActiveProfile => match active_profile() {
                Some(profile) => Self::File {
                    path: profile_file(&profile),
                    required: false,
                }
                .load(),
                None => Ok(mofa::toml::Value::Table(Default::default())),
            },
            Self::File { path, required } => match FileSource::new(path.clone()).load() {
                Ok(value) => Ok(value),
                Err(error)
                    if error
                        .downcast_ref::<std::io::Error>()
                        .is_some_and(|error| error.kind() == std::io::ErrorKind::NotFound) =>
                {
                    if *required {
                        Err(format!("required configuration file not found: {}", path.display()).into())
                    } else {
                        Ok(mofa::toml::Value::Table(Default::default()))
                    }
                }
                Err(error) => Err(format!("could not load configuration file {}: {error}", path.display()).into()),
            },
        }
    }
}

/// A reusable configuration description, not a snapshot of loaded values.
///
/// Sources are read in insertion order; later sources override earlier values. Cloning or
/// restoring this state preserves that order, file requirements, lenient variable substitution,
/// and typed defaults. Defaults always stay beneath files and environment variables.
///
/// Strict variable mode ([`ConfigBuilder::strict_vars`]) is held on [`ConfigBuilder`] rather than
/// `ConfigState` so existing struct literals remain source-compatible; restoring a builder with
/// [`ConfigBuilder::from_state`] starts in the default lenient mode. Check
/// [`ConfigBuilder::is_strict_vars`] before calling [`ConfigBuilder::state`] if you need to
/// preserve strict mode across a round-trip.
#[derive(Clone, Debug, Default)]
pub struct ConfigState {
    /// Configuration sources, in the order they were added.
    pub sources: Vec<ConfigSource>,
    /// Whether `${VAR}` substitution is enabled.
    pub enable_vars: bool,
}

/// Builds configuration from an ordered list of sources.
///
/// Registration does no file I/O. Files and environment variables are read by [`Self::build`].
#[derive(Clone)]
pub struct ConfigBuilder {
    state: ConfigState,
    strict_vars: bool,
}

impl ConfigBuilder {
    /// Create new builder
    pub fn new() -> Self {
        Self {
            state: ConfigState::default(),
            strict_vars: false,
        }
    }

    /// Add an environment source, overriding matching values from earlier sources.
    pub fn env(mut self, prefix: &str) -> Self {
        self.state.sources.push(ConfigSource::Env { prefix: prefix.to_string() });
        self
    }

    /// Add a required file source. Unlike [`ConfigBuilder::file_optional`], a
    /// missing file here causes `build()` to fail.
    pub fn file<P: AsRef<Path>>(mut self, path: P) -> Self {
        self.state.sources.push(ConfigSource::File {
            path: path.as_ref().to_path_buf(),
            required: true,
        });
        self
    }

    /// Add an optional file source. Only a missing file is ignored; read and parse errors fail.
    pub fn file_optional<P: AsRef<Path>>(mut self, path: P) -> Self {
        self.state.sources.push(ConfigSource::File {
            path: path.as_ref().to_path_buf(),
            required: false,
        });
        self
    }

    /// Add the optional file of the profile named by `GOTCHA_ACTIVE_PROFILE`, overriding matching
    /// values from earlier sources. The variable is read by [`Self::build`]; when it is unset or
    /// the file is missing, this source contributes nothing.
    pub fn active_profile_file(mut self) -> Self {
        self.state.sources.push(ConfigSource::ActiveProfile);
        self
    }

    /// Enable lenient variable substitution (`mofa`'s built-in processors).
    ///
    /// Unset `${VAR}` and `${path}` placeholders resolve to an empty string. Call
    /// [`Self::strict_vars`] instead (or after this) to fail [`Self::build`] when a referenced
    /// variable is missing.
    pub fn enable_vars(mut self) -> Self {
        self.state.enable_vars = true;
        self
    }

    /// Enable strict variable substitution, failing [`Self::build`] when any referenced
    /// environment variable or configuration path variable is missing, or when a `${` sequence is
    /// malformed or unclosed.
    ///
    /// This also enables variable substitution (as [`Self::enable_vars`] does). Supported
    /// placeholder forms:
    ///
    /// - `${VAR}` — environment variable matching `[A-Z][A-Z0-9_]*`. Fails if unset or not valid
    ///   UTF-8.
    /// - `${VAR:-default}` and `${VAR:-}` — environment variable with an explicit fallback used
    ///   when `VAR` is unset or empty. Defaults may nest other placeholders, such as
    ///   `${PRIMARY_HOST:-${FALLBACK_HOST:-127.0.0.1}}`.
    /// - `${path.to.key}` and `${path.to.key:-default}` — configuration path matching
    ///   `[a-z][a-z0-9_]*(\.[a-z][a-z0-9_]*)*`. Strings and scalar values (integers, floats,
    ///   booleans, and datetimes) are interpolated as strings; missing paths, tables, arrays, and
    ///   circular references fail loading.
    /// - `$${...}` — escapes a literal `${...}` (for example `/users/$${id}` becomes
    ///   `/users/${id}`). Any unescaped `${` that does not form a valid placeholder fails loading.
    ///
    /// Unlike the default lenient mode (which delegates to `mofa`'s built-in processors and
    /// accepts only ASCII letters and single underscores such as `[A-Z]+(_[A-Z]+)*` and
    /// `[a-z]+(_[a-z]+)*`), strict mode also matches digits in names (such as `${S3_BUCKET}` or
    /// `${db2.host}`) and does not re-scan values fetched from `${VAR}` for further placeholders.
    /// Strict substitution errors report the variable name, configuration path, or byte offset and
    /// never include values; other errors outside strict substitution (such as `mofa`'s type
    /// coercion errors when overriding a typed field with an unparsable environment string) may
    /// still report the offending value.
    ///
    /// Because [`ConfigState`] keeps its public fields unchanged for backwards compatibility,
    /// strict mode is not stored inside [`ConfigState`]; check [`Self::is_strict_vars`] and call
    /// `.strict_vars()` again after [`Self::from_state`] if you need strict resolution on a
    /// restored builder.
    pub fn strict_vars(mut self) -> Self {
        self.state.enable_vars = true;
        self.strict_vars = true;
        self
    }

    /// Whether strict variable substitution is enabled on this builder.
    ///
    /// Because [`ConfigState`] does not store this flag, callers round-tripping through
    /// [`Self::state`] and [`Self::from_state`] can read it here and re-apply
    /// [`Self::strict_vars`] when needed.
    pub fn is_strict_vars(&self) -> bool {
        self.strict_vars
    }

    /// Set strict variable substitution without disabling `enable_vars` when turning it off.
    pub(crate) fn set_strict_vars(mut self, strict: bool) -> Self {
        self.strict_vars = strict;
        if strict {
            self.state.enable_vars = true;
        }
        self
    }

    /// Add typed default values beneath every registered source.
    ///
    /// Defaults are merged first, in the order they are added, so files and environment
    /// variables override them. Registering real types (for example a port stored as an
    /// integer) also lets environment variables override typed fields without a
    /// configuration file: `APP_SERVER__PORT=9000` coerces against the default `u16`.
    ///
    /// Returns an error when `value` cannot be represented as TOML.
    ///
    /// ```rust
    /// use gotcha::config::{ConfigBuilder, ServerConfig};
    /// use serde::Serialize;
    ///
    /// #[derive(Serialize)]
    /// struct Defaults {
    ///     database_url: String,
    ///     server: ServerConfig,
    /// }
    ///
    /// let builder = ConfigBuilder::new()
    ///     .defaults(Defaults {
    ///         database_url: "postgres://localhost/app".into(),
    ///         server: ServerConfig { host: "0.0.0.0".into(), port: 8700 },
    ///     })
    ///     .expect("defaults serialize")
    ///     .env("APP");
    /// ```
    pub fn defaults<V: Serialize>(mut self, value: V) -> ConfigResult<Self> {
        let value = mofa::toml::Value::try_from(value).map_err(|error| ConfigError::Error(format!("could not serialize configuration defaults: {error}")))?;
        self.push_defaults(value);
        Ok(self)
    }

    /// Insert a defaults source above earlier defaults and below every other source.
    fn push_defaults(&mut self, value: mofa::toml::Value) {
        let index = self
            .state
            .sources
            .iter()
            .position(|source| !matches!(source, ConfigSource::Defaults { .. }))
            .unwrap_or(self.state.sources.len());
        self.state.sources.insert(index, ConfigSource::Defaults { value });
    }

    /// The automatic configuration sources, the one definition behind [`Gotcha::new`](crate::Gotcha::new),
    /// the builder's `with_*` methods, the default [`GotchaApp::config`](crate::GotchaApp::config),
    /// and [`Config::load_default`]. From lowest to highest precedence:
    ///
    /// 1. the framework's typed server defaults,
    /// 2. `configurations/application.toml`, if it exists,
    /// 3. the file of the profile named by `GOTCHA_ACTIVE_PROFILE`, if set and the file exists,
    /// 4. environment variables with the `APP` prefix.
    ///
    /// `${VAR}` and path substitution is enabled. As with every source, nothing is read until
    /// [`Self::build`], including the profile variable.
    ///
    /// **A source added to the result applies in insertion order, above all of these.**
    /// `ConfigBuilder::standard().file_optional("first.toml")` lets `first.toml` override the `APP`
    /// environment, while [`Gotcha::with_optional_config`](crate::Gotcha::with_optional_config)
    /// keeps the same file below it.
    ///
    /// ```rust,no_run
    /// use gotcha::config::{ConfigBuilder, ConfigWrapper};
    ///
    /// let config: ConfigWrapper<gotcha::EmptyConfig> = ConfigBuilder::standard()
    ///     .build()
    ///     .expect("configuration loads");
    /// ```
    pub fn standard() -> Self {
        Self::new().standard_sources()
    }

    /// Add the [standard sources](Self::standard) this builder does not have yet and enable
    /// variable substitution. This is how a
    /// [`Gotcha::build_config`](crate::Gotcha::build_config) closure opts into them.
    ///
    /// The framework defaults go beneath everything else; the others are appended in order. A
    /// source already listed keeps its place, whether or not a file was registered as required, so
    /// `.env("APP").standard_sources()` leaves `configurations/application.toml` and the profile
    /// file **above** `APP`. Call this first to get the standard order.
    ///
    /// Because a builder applies sources in insertion order, a file added **after** this call
    /// overrides the `APP` environment, unlike with
    /// [`Gotcha::with_file_config`](crate::Gotcha::with_file_config).
    ///
    /// ```rust,no_run
    /// # fn demo() -> gotcha::GotchaResult<()> {
    /// use gotcha::Gotcha;
    /// use serde::Serialize;
    ///
    /// #[derive(Serialize)]
    /// struct Defaults {
    ///     name: String,
    /// }
    ///
    /// let app = Gotcha::new().build_config(|builder| {
    ///     builder
    ///         .defaults(Defaults { name: "my-app".into() })
    ///         .expect("defaults serialize")
    ///         .standard_sources()
    /// })?;
    /// # Ok(()) }
    /// ```
    pub fn standard_sources(mut self) -> Self {
        let framework = ConfigSource::Defaults {
            value: framework_default_values(),
        };
        if !self.state.sources.contains(&framework) {
            self.state.sources.insert(0, framework);
        }
        if self.listed_file(Path::new(APPLICATION_FILE)).is_none() {
            self = self.file_optional(APPLICATION_FILE);
        }
        for source in [
            ConfigSource::ActiveProfile,
            ConfigSource::Env {
                prefix: APPLICATION_ENV_PREFIX.into(),
            },
        ] {
            if !self.state.sources.contains(&source) {
                self.state.sources.push(source);
            }
        }
        self.enable_vars()
    }

    /// The `required` flag of the file source for `path`, if one is listed. See [`same_file`].
    fn listed_file(&mut self, path: &Path) -> Option<&mut bool> {
        self.state.sources.iter_mut().find_map(|source| match source {
            ConfigSource::File { path: listed, required } if same_file(listed, path) => Some(required),
            _ => None,
        })
    }

    /// Add a file the way the builder's `with_*` methods do.
    ///
    /// This and [`Self::add_env`] are where their precedence lives. mofa merges sources in list
    /// order with later values winning, so the list is kept as defaults, then files, then
    /// environment, each in call order: a new file goes above every other file and below every
    /// environment source, whenever it is added. A file already listed (see [`same_file`]) keeps
    /// its place, so it is not read twice, and stays required once any registration requires it.
    pub(crate) fn add_file(mut self, path: &Path, required: bool) -> Self {
        if let Some(listed_required) = self.listed_file(path) {
            *listed_required |= required;
            return self;
        }
        let index = self
            .state
            .sources
            .iter()
            .position(|source| matches!(source, ConfigSource::Env { .. }))
            .unwrap_or(self.state.sources.len());
        self.state.sources.insert(
            index,
            ConfigSource::File {
                path: path.to_path_buf(),
                required,
            },
        );
        self
    }

    /// Add an environment prefix above every other source, the way the builder's `with_*` methods
    /// do. See [`Self::add_file`]. A prefix already listed keeps its place.
    pub(crate) fn add_env(self, prefix: &str) -> Self {
        let source = ConfigSource::Env { prefix: prefix.to_string() };
        if self.state.sources.contains(&source) {
            self
        } else {
            self.env(prefix)
        }
    }

    /// Create a builder with the framework's typed server defaults beneath every other source,
    /// and nothing else. Use [`Self::standard`] for the complete automatic sources.
    ///
    /// Files and environment variables then have typed `server.host` and `server.port` values to
    /// override and coerce against. A manually assembled loader, such as a custom
    /// [`GotchaApp::config`](crate::GotchaApp::config) implementation that does not want the
    /// standard sources, should start here: without a typed base, mofa cannot coerce
    /// `APP_SERVER__PORT` to a port number when no file supplies `server.port`.
    ///
    /// ```rust,no_run
    /// use gotcha::config::{ConfigBuilder, ConfigWrapper};
    ///
    /// let config: ConfigWrapper<gotcha::EmptyConfig> = ConfigBuilder::framework_defaults()
    ///     .file_optional("configurations/application.toml")
    ///     .env("APP")
    ///     .enable_vars()
    ///     .build()
    ///     .expect("configuration loads");
    /// ```
    pub fn framework_defaults() -> Self {
        let mut builder = Self::new();
        builder.push_defaults(framework_default_values());
        builder
    }

    /// Read and merge sources in insertion order, then resolve variables and deserialize.
    ///
    /// Later sources override earlier matching values. File existence is checked here, so
    /// files created after registration are included and required files removed since then fail.
    pub fn build<T: for<'de> Deserialize<'de>>(self) -> ConfigResult<T> {
        let mut loader = ConfigLoader::new();
        for source in self.state.sources {
            loader.add_source(source);
        }
        if self.state.enable_vars {
            if self.strict_vars {
                loader.add_processor(strict_vars::StrictVariableProcessor);
            } else {
                loader.enable_path_variable_processor();
                loader.enable_environment_variable_processor();
            }
        }

        loader.construct().map_err(|e| ConfigError::Error(e.to_string()))
    }

    /// Copy the complete source description without loading any values.
    ///
    /// Note that strict variable mode ([`Self::strict_vars`]) is held on [`ConfigBuilder`] rather
    /// than [`ConfigState`].
    pub fn state(&self) -> ConfigState {
        self.state.clone()
    }

    /// Restore the source description without reordering or reading its sources.
    ///
    /// The restored builder starts in the default lenient variable mode; chain
    /// [`Self::strict_vars`] to enable strict variable substitution.
    pub fn from_state(state: ConfigState) -> Self {
        Self { state, strict_vars: false }
    }
}

impl Default for ConfigBuilder {
    fn default() -> Self {
        Self::new()
    }
}

/// The framework's own settings as typed TOML values.
fn framework_default_values() -> mofa::toml::Value {
    #[derive(Serialize)]
    struct FrameworkDefaults {
        server: ServerConfig,
    }
    mofa::toml::Value::try_from(FrameworkDefaults {
        server: ServerConfig::default(),
    })
    .expect("server defaults contain only a string and an integer")
}

/// Simple config loader
pub struct Config;

impl Config {
    /// Create new builder
    ///
    /// This does not install the framework's typed server defaults. Use
    /// [`ConfigBuilder::framework_defaults`] for a loader that also coerces environment-only
    /// server settings.
    pub fn builder() -> ConfigBuilder {
        ConfigBuilder::new()
    }

    /// Load the [standard sources](ConfigBuilder::standard), including the profile file named by
    /// `GOTCHA_ACTIVE_PROFILE`.
    ///
    /// Returns the loading error instead of falling back to `T::default()`. For an explicit
    /// fallback, choose it at the call site or use
    /// [`ConfigErrorPolicy::fallback_to_default`](crate::ConfigErrorPolicy::fallback_to_default)
    /// in startup.
    pub fn load_default<T: for<'de> Deserialize<'de>>() -> ConfigResult<T> {
        ConfigBuilder::standard().build()
    }
}

/// Legacy loader for backward compatibility
pub struct GotchaConfigLoader;

impl GotchaConfigLoader {
    /// Load configuration from `configurations/application.toml`, then the
    /// profile-specific `configurations/application_{profile}.toml` (if a profile
    /// is given), then the `APP` environment prefix. Returns an error instead of
    /// panicking on failure.
    ///
    /// The framework's typed server defaults sit beneath these sources, so environment-only
    /// configuration such as `APP_SERVER__PORT` is coerced to the field's type. Unlike
    /// [`ConfigBuilder::standard`], the caller names the profile and `GOTCHA_ACTIVE_PROFILE` is
    /// not read.
    pub fn load<T: for<'de> Deserialize<'de>>(profile: Option<String>) -> ConfigResult<T> {
        let mut builder = ConfigBuilder::framework_defaults().file_optional(APPLICATION_FILE);
        if let Some(profile) = profile {
            builder = builder.file_optional(profile_file(&profile));
        }
        builder.env(APPLICATION_ENV_PREFIX).enable_vars().build()
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn error_policy_only_constructs_a_fallback_after_a_loading_error() {
        let config = ConfigWrapper {
            server: ServerConfig::default(),
            app: String::from("loaded"),
        };
        let policy = ConfigErrorPolicy::Fallback(|| panic!("successful loading must not construct fallback values"));
        assert_eq!(policy.apply(Ok(config)).unwrap().app, "loaded");
        let failure = || Err(ConfigError::Error("invalid config".into()).into());
        assert!(ConfigErrorPolicy::<String>::Strict.apply(failure()).is_err());
        let fallback = ConfigErrorPolicy::<String>::fallback_to_default().apply(failure()).unwrap();
        assert_eq!(fallback.app, "");
        assert_eq!(fallback.server.port, 3000);
    }

    #[derive(Serialize, Deserialize, Default, Debug, Clone)]
    #[serde(default)]
    struct TestConfig {
        name: String,
        value: i32,
    }

    /// Run `name` in a child process whose working directory is an empty temporary directory
    /// and whose `APP_*` environment and active profile are removed. Returns `true` in the child.
    /// This keeps default file paths and environment sources isolated from tests running in
    /// parallel.
    pub(crate) fn in_isolated_child(name: &str, variables: &[(&str, &str)]) -> bool {
        const CHILD: &str = "GOTCHA_CONFIG_TESTS_CHILD";
        if std::env::var_os(CHILD).is_some() {
            return true;
        }

        let dir = tempfile::tempdir().unwrap();
        let mut command = std::process::Command::new(std::env::current_exe().unwrap());
        for (key, _) in std::env::vars_os().filter(|(key, _)| key.to_string_lossy().starts_with("APP_")) {
            command.env_remove(key);
        }
        let output = command
            .args(["--exact", name, "--nocapture"])
            .current_dir(dir.path())
            .env(CHILD, "1")
            .env_remove("GOTCHA_ACTIVE_PROFILE")
            .envs(variables.iter().copied())
            .output()
            .unwrap();
        // An unknown name exits successfully with no test run, which would silently disable it.
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("test result: ok. 1 passed"),
            "child failed or did not run {name}:\n{stdout}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        false
    }

    /// Both the trait's default `config()` and builder automatic loading go through this loader.
    #[test]
    fn environment_only_server_settings_load_without_a_configuration_file() {
        if !in_isolated_child(
            "config::tests::environment_only_server_settings_load_without_a_configuration_file",
            &[("APP_SERVER__PORT", "9000")],
        ) {
            return;
        }

        // No `configurations/application.toml` exists in the child's working directory.
        let config: ConfigWrapper<TestConfig> = GotchaConfigLoader::load(None).expect("environment-only configuration loads");

        assert_eq!(config.server.port, 9000, "the typed default lets the environment value coerce");
        assert_eq!(config.server.host, ServerConfig::default().host, "unset fields keep their defaults");
    }

    #[test]
    fn files_and_environment_keep_precedence_over_framework_defaults() {
        if !in_isolated_child(
            "config::tests::files_and_environment_keep_precedence_over_framework_defaults",
            &[("APP_SERVER__PORT", "9000")],
        ) {
            return;
        }

        std::fs::create_dir_all("configurations").unwrap();
        std::fs::write(
            "configurations/application.toml",
            "name = \"file\"\n\n[server]\nhost = \"0.0.0.0\"\nport = 18080\n",
        )
        .unwrap();

        let config: ConfigWrapper<TestConfig> = GotchaConfigLoader::load(None).expect("loads");

        assert_eq!(config.server.port, 9000, "the environment still wins over the file");
        assert_eq!(config.server.host, "0.0.0.0", "the file still wins over the framework default");
        assert_eq!(config.name, "file");
    }

    #[test]
    fn application_defaults_override_framework_defaults_and_yield_to_files() {
        #[derive(Serialize)]
        struct Defaults {
            name: String,
            value: i32,
            server: ServerConfig,
        }
        let defaults = || Defaults {
            name: "default".into(),
            value: 7,
            server: ServerConfig {
                host: "0.0.0.0".into(),
                port: 8700,
            },
        };

        let builder = ConfigBuilder::framework_defaults().defaults(defaults()).expect("defaults serialize");
        let config: ConfigWrapper<TestConfig> = builder.clone().build().expect("loads");
        assert_eq!(config.server.port, 8700, "application defaults win over framework defaults");
        assert_eq!(config.name, "default");

        // Defaults are part of the source description, so restored builders behave the same.
        let config: ConfigWrapper<TestConfig> = ConfigBuilder::from_state(builder.state()).build().expect("loads");
        assert_eq!(config.server.port, 8700);

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("application.toml");
        std::fs::write(&path, "name = \"file\"\nvalue = 1\n\n[server]\nhost = \"10.0.0.1\"\nport = 18080\n").unwrap();
        let config: ConfigWrapper<TestConfig> = builder.file(&path).build().expect("loads");
        assert_eq!(config.server.port, 18080, "a file wins over application defaults");
        assert_eq!(config.server.host, "10.0.0.1");
        assert_eq!(config.name, "file");
    }

    #[test]
    fn environment_overrides_application_defaults() {
        if !in_isolated_child("config::tests::environment_overrides_application_defaults", &[("APP_SERVER__PORT", "9000")]) {
            return;
        }

        #[derive(Serialize)]
        struct Defaults {
            name: String,
            value: i32,
            server: ServerConfig,
        }
        let config: ConfigWrapper<TestConfig> = ConfigBuilder::framework_defaults()
            .defaults(Defaults {
                name: "default".into(),
                value: 7,
                server: ServerConfig {
                    host: "0.0.0.0".into(),
                    port: 8700,
                },
            })
            .expect("defaults serialize")
            .env("APP")
            .build()
            .expect("loads");

        assert_eq!(config.server.port, 9000, "the environment wins over application defaults");
        assert_eq!(config.server.host, "0.0.0.0", "application defaults still beat framework defaults");
    }

    #[test]
    fn defaults_that_cannot_be_represented_as_toml_fail_registration() {
        // TOML table keys are strings; integer keys cannot be represented.
        let unsupported = std::collections::HashMap::from([(1u32, 2u8)]);
        assert!(ConfigBuilder::new().defaults(unsupported).is_err());
    }

    #[test]
    fn load_default_returns_loading_errors_instead_of_falling_back() {
        if !in_isolated_child("config::tests::load_default_returns_loading_errors_instead_of_falling_back", &[]) {
            return;
        }

        // With no file, the framework's typed defaults still produce a complete server section.
        let config: ConfigWrapper<TestConfig> = Config::load_default().expect("defaults load without a file");
        assert_eq!(config.server.port, ServerConfig::default().port);

        std::fs::create_dir_all("configurations").unwrap();
        std::fs::write("configurations/application.toml", "value = [").unwrap();
        assert!(
            Config::load_default::<ConfigWrapper<TestConfig>>().is_err(),
            "a loading error must not become T::default()"
        );
    }

    #[test]
    fn the_active_profile_is_read_when_loading() {
        if !in_isolated_child("config::tests::the_active_profile_is_read_when_loading", &[("GOTCHA_ACTIVE_PROFILE", "review")]) {
            return;
        }

        // The description names the variable, not a file resolved at registration.
        let builder = ConfigBuilder::standard();
        let state = builder.state();
        assert!(state.sources.contains(&ConfigSource::ActiveProfile));
        assert!(!state
            .sources
            .iter()
            .any(|source| matches!(source, ConfigSource::File { path, .. } if path == &profile_file("review"))));

        // A missing profile file is not an error, and is checked again on every build.
        let config: ConfigWrapper<TestConfig> = builder.clone().build().expect("a missing profile file is optional");
        assert_eq!(config.name, "");

        std::fs::create_dir_all("configurations").unwrap();
        std::fs::write("configurations/application.toml", "name = \"base\"\nvalue = 1\n").unwrap();
        std::fs::write("configurations/application_review.toml", "name = \"review\"\n").unwrap();
        for builder in [builder.clone(), ConfigBuilder::from_state(state)] {
            let config: ConfigWrapper<TestConfig> = builder.build().expect("loads");
            assert_eq!(config.name, "review", "the profile file overrides application.toml");
            assert_eq!(config.value, 1, "application.toml still fills the rest");
        }

        std::fs::write("configurations/application_review.toml", "name = [").unwrap();
        assert!(builder.build::<ConfigWrapper<TestConfig>>().is_err(), "only a missing profile file is ignored");
    }

    #[test]
    fn no_profile_file_is_read_without_an_active_profile() {
        if !in_isolated_child("config::tests::no_profile_file_is_read_without_an_active_profile", &[]) {
            return;
        }
        std::fs::create_dir_all("configurations").unwrap();
        std::fs::write("configurations/application.toml", "name = \"base\"\n").unwrap();
        std::fs::write("configurations/application_review.toml", "name = \"review\"\n").unwrap();

        let config: ConfigWrapper<TestConfig> = ConfigBuilder::standard().build().expect("loads");
        assert_eq!(config.name, "base");
    }

    /// The legacy loader takes its profile from the caller, so the variable does not apply.
    #[test]
    fn legacy_loader_uses_the_profile_it_is_given() {
        if !in_isolated_child(
            "config::tests::legacy_loader_uses_the_profile_it_is_given",
            &[("GOTCHA_ACTIVE_PROFILE", "review")],
        ) {
            return;
        }
        std::fs::create_dir_all("configurations").unwrap();
        std::fs::write("configurations/application.toml", "name = \"base\"\n").unwrap();
        std::fs::write("configurations/application_review.toml", "name = \"review\"\n").unwrap();
        std::fs::write("configurations/application_other.toml", "name = \"other\"\n").unwrap();

        let config: ConfigWrapper<TestConfig> = GotchaConfigLoader::load(None).expect("loads");
        assert_eq!(config.name, "base");
        let config: ConfigWrapper<TestConfig> = GotchaConfigLoader::load(Some("other".into())).expect("loads");
        assert_eq!(config.name, "other");
    }

    #[test]
    fn standard_sources_add_only_what_is_missing() {
        let standard = ConfigBuilder::standard().state();
        assert!(standard.enable_vars);
        assert_eq!(
            standard.sources,
            [
                ConfigSource::Defaults {
                    value: framework_default_values(),
                },
                ConfigSource::File {
                    path: "configurations/application.toml".into(),
                    required: false,
                },
                ConfigSource::ActiveProfile,
                ConfigSource::Env { prefix: "APP".into() },
            ]
        );

        assert_eq!(ConfigBuilder::standard().standard_sources().state().sources, standard.sources);
        assert_eq!(ConfigBuilder::framework_defaults().standard_sources().state().sources, standard.sources);

        let framework = standard.sources[0].clone();
        let file = |path: &str, required| ConfigSource::File { path: path.into(), required };
        let profile = ConfigSource::ActiveProfile;
        let app_env = ConfigSource::Env { prefix: "APP".into() };

        // Whatever is listed keeps its place, and what is missing goes after it.
        assert_eq!(
            ConfigBuilder::new().env("APP").standard_sources().state().sources,
            [
                framework.clone(),
                app_env.clone(),
                file("configurations/application.toml", false),
                profile.clone(),
            ]
        );

        // A listed file counts whether or not it is required, however its path is written.
        assert_eq!(
            ConfigBuilder::new()
                .file("configurations/application.toml")
                .file("local.toml")
                .standard_sources()
                .state()
                .sources,
            [
                framework.clone(),
                file("configurations/application.toml", true),
                file("local.toml", true),
                profile.clone(),
                app_env.clone(),
            ]
        );
        assert_eq!(
            ConfigBuilder::new()
                .file_optional("./configurations/application.toml")
                .standard_sources()
                .state()
                .sources,
            [framework, file("./configurations/application.toml", false), profile, app_env]
        );

        // Application defaults stay above the framework's, wherever those get inserted.
        let sources = ConfigBuilder::new()
            .defaults(toml::Table::from_iter([("name".to_string(), toml::Value::from("default"))]))
            .unwrap()
            .standard_sources()
            .state()
            .sources;
        assert_eq!(sources[0], standard.sources[0]);
        assert!(matches!(&sources[1], ConfigSource::Defaults { value } if value.get("name").is_some()));
        assert_eq!(sources[2..], standard.sources[1..]);
    }

    #[test]
    fn test_config_builder() {
        let _result: Result<TestConfig, _> = Config::builder().env("TEST").enable_vars().build();
        // Should not panic
    }

    #[test]
    fn test_config_wrapper() {
        let wrapper = ConfigWrapper {
            server: ServerConfig::default(),
            app: TestConfig::default(),
        };

        assert_eq!(wrapper.app.name, "");
        // Deref reaches the application config without going through a wrapper level.
        assert_eq!(wrapper.name, "");
    }

    #[test]
    fn application_settings_live_at_the_top_level() {
        // The application's own keys sit at the top level of the file; only the framework's
        // settings are nested, under the reserved `[server]` section.
        let dir = std::env::temp_dir().join("gotcha-config-shape");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("application.toml");
        std::fs::write(&path, "name = \"my-app\"\nvalue = 42\n\n[server]\nhost = \"0.0.0.0\"\nport = 9000\n").unwrap();

        let config: ConfigWrapper<TestConfig> = Config::builder().file(&path).build().expect("loads");

        assert_eq!(config.name, "my-app", "application keys read directly");
        assert_eq!(config.value, 42, "non-string types survive flattening");
        assert_eq!(config.server.host, "0.0.0.0");
        assert_eq!(config.server.port, 9000);
    }

    #[test]
    fn server_section_falls_back_to_defaults() {
        let dir = std::env::temp_dir().join("gotcha-config-noserver");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("application.toml");
        std::fs::write(&path, "name = \"only-app\"\nvalue = 1\n").unwrap();

        let config: ConfigWrapper<TestConfig> = Config::builder().file(&path).build().expect("loads");

        assert_eq!(config.name, "only-app");
        assert_eq!(config.server.port, ServerConfig::default().port, "a missing [server] uses defaults");
    }

    /// Environment overrides: `__` separates path segments, so a single underscore is free for
    /// snake_case field names, and a typed field accepts the (necessarily string) env value.
    ///
    /// Serialized because it mutates process-wide environment and working directory.
    #[test]
    fn environment_overrides_typed_and_snake_case_fields() {
        #[derive(Serialize, Deserialize, Default, Debug, Clone)]
        struct App {
            name: String,
            database_url: String,
            max_connections: u32,
        }

        let dir = std::env::temp_dir().join("gotcha-config-env");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("application.toml");
        std::fs::write(
            &path,
            "name = \"from-file\"\ndatabase_url = \"from-file\"\nmax_connections = 1\n\n[server]\nport = 3000\nhost = \"127.0.0.1\"\n",
        )
        .unwrap();

        std::env::set_var("GOTCHATEST_NAME", "from-env");
        std::env::set_var("GOTCHATEST_DATABASE_URL", "postgres://env");
        std::env::set_var("GOTCHATEST_MAX_CONNECTIONS", "99");
        std::env::set_var("GOTCHATEST_SERVER__PORT", "9090");

        let config: ConfigWrapper<App> = Config::builder().file(&path).env("GOTCHATEST").build().expect("loads");

        for key in [
            "GOTCHATEST_NAME",
            "GOTCHATEST_DATABASE_URL",
            "GOTCHATEST_MAX_CONNECTIONS",
            "GOTCHATEST_SERVER__PORT",
        ] {
            std::env::remove_var(key);
        }

        assert_eq!(config.name, "from-env");
        // A single underscore stays part of the field name rather than becoming a path separator.
        assert_eq!(config.database_url, "postgres://env");
        // A typed field accepts the env string and parses it.
        assert_eq!(config.max_connections, 99);
        // `__` addresses a nested section.
        assert_eq!(config.server.port, 9090);
    }

    #[test]
    fn required_missing_file_fails_to_build() {
        let result: ConfigResult<TestConfig> = Config::builder().file("definitely-does-not-exist-abc123.toml").build();
        assert!(result.is_err(), "a missing required file must fail the build");
    }

    #[test]
    fn optional_missing_file_is_not_a_required_error() {
        // A missing optional file must not trigger the required-file error (the config may
        // still fail to deserialize for other reasons, but not because of this file).
        let result: ConfigResult<TestConfig> = Config::builder().file_optional("definitely-does-not-exist-abc123.toml").build();
        if let Err(ConfigError::Error(msg)) = &result {
            assert!(!msg.contains("required configuration file"), "optional file wrongly treated as required: {msg}");
        }
    }
}
