//! TOML runtime configuration: parsing, validation, and defaults.

use std::path::PathBuf;

use serde::Deserialize;
use url::Url;

use crate::{auth::scopes::Scope, vault::path::normalize_vault_path};

/// Capture default pattern. `A` = inline daily append; `B` = dated capture records.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureDefaultPattern {
    /// Inline marker append.
    A,
    /// Captures-as-files (default).
    B,
}

/// Authentication mode.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthMode {
    /// Validate bearer JWTs against issuer JWKS.
    Jwt,
    /// Local-loopback development tokens.
    Development,
}

/// Accepted JWT signing algorithm.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JwtAlgorithm {
    /// RS256.
    Rs256,
    /// ES256.
    Es256,
}

/// Fully validated server configuration.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct ServerConfig {
    /// `host:port` listen address.
    pub listen: String,
    /// Public base URL used in discovery metadata.
    pub public_base_url: Url,
    /// Absolute vault directory.
    pub vault_path: String,
    /// Absolute runtime-state directory.
    pub state_path: String,
    /// Auth settings.
    pub auth: AuthConfig,
    /// Index settings.
    pub index: IndexConfig,
    /// Write settings.
    pub writes: WritesConfig,
    /// Soft deletion configuration.
    pub deletes: DeletesConfig,
    /// Audit settings.
    pub audit: AuditConfig,
    /// Framework settings.
    pub framework: FrameworkConfig,
    /// Daily-note settings.
    pub daily_note: DailyNoteConfig,
    /// OCR feature flag.
    pub ocr: OcrConfig,
    /// Logging settings.
    pub logging: LoggingConfig,
    /// Trace export settings, absent when disabled.
    pub otlp: Option<OtlpConfig>,
    /// Vault skill maps.
    pub skills: SkillsConfig,
    /// Security policy settings.
    pub security: SecurityConfig,
}

/// Vault-backed prompt configuration.
#[derive(Debug, Clone, Default)]
#[non_exhaustive]
pub struct SkillsConfig {
    /// Normalized vault-relative skill maps.
    pub map_paths: Vec<String>,
}

/// Security policy configuration.
#[derive(Debug, Clone, Default)]
#[non_exhaustive]
pub struct SecurityConfig {
    /// Paths blocked from ordinary vault reads, writes and searches.
    /// Configured skills remain a separately authorized `skills:read` surface.
    pub blocked_paths: Vec<String>,
}

/// Auth configuration.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct AuthConfig {
    /// Auth mode.
    pub mode: AuthMode,
    /// Expected token audience.
    pub audience: String,
    /// Trusted token issuers.
    pub trusted_issuers: Vec<Url>,
    /// Issuer advertised in discovery metadata.
    pub discovery_authorization_server: Url,
    /// JWKS cache TTL (seconds).
    pub jwks_cache_ttl_seconds: u64,
    /// Accepted signing algorithms.
    pub jwt_algorithms: Vec<JwtAlgorithm>,
    /// Default scopes granted to dev tokens without an explicit scope claim.
    pub development_default_scopes: Vec<Scope>,
    /// Permit `http://` issuers in JWT mode (local testing only).
    pub allow_insecure_issuers: bool,
    /// Development auth was permitted on a non-loopback listener by environment override.
    pub development_override_active: bool,
}

/// Index configuration.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct IndexConfig {
    /// SQLite index path (defaults to `{state}/index.sqlite`).
    pub sqlite_path: String,
    /// Use polling instead of native file watching.
    pub watcher_polling: bool,
    /// Globs excluded from indexing.
    pub ignored_globs: Vec<String>,
    /// Paths softly excluded from direct reads, indexing and listings (not write-blocking).
    pub blocked_paths: Vec<String>,
    /// Seconds between background scans for external vault changes (0 disables).
    pub refresh_interval_seconds: u64,
}

/// Write configuration.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct WritesConfig {
    /// Cooldown window before overwriting an existing file (seconds).
    pub cooldown_seconds: u64,
}

/// Soft deletion settings.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct DeletesConfig {
    /// Vault-relative trash directory.
    pub trash_path: String,
}

/// Audit configuration.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct AuditConfig {
    /// Rotate when successful-write rows exceed this (0 = disabled).
    pub retention_max_rows: u64,
    /// Optional archive directory (defaults to `{state}/audit-archive`).
    pub archive_path: Option<String>,
    /// Allow a mutation to proceed when the audit start record cannot be persisted.
    pub best_effort: bool,
}

/// Framework configuration.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct FrameworkConfig {
    /// Vault-relative base schema path.
    pub schema_path: String,
}

/// Daily-note configuration.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct DailyNoteConfig {
    /// Default capture pattern.
    pub capture_default_pattern: CaptureDefaultPattern,
}

/// OCR configuration.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct OcrConfig {
    /// Whether OCR tools are advertised.
    pub enabled: bool,
}

/// OTLP/HTTP trace export settings.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct OtlpConfig {
    /// Complete traces URL, including the signal path.
    pub endpoint: Url,
    /// OpenTelemetry service.name.
    pub service_name: String,
    /// Optional deployment environment reported to the collector.
    pub environment: Option<String>,
    /// Optional header name and environment variable containing its value.
    pub authentication: Option<(axum::http::HeaderName, String)>,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct RawOtlp {
    enabled: bool,
    endpoint: String,
    service_name: String,
    environment: Option<String>,
    api_key_env: Option<String>,
    api_key_header: Option<String>,
}

impl RawOtlp {
    fn validate(self) -> Result<Option<OtlpConfig>, ConfigError> {
        if !self.enabled {
            return Ok(None);
        }
        let endpoint = parse_http_url(&self.endpoint, "otlp.endpoint")?;
        if !endpoint.username().is_empty()
            || endpoint.password().is_some()
            || endpoint.fragment().is_some()
        {
            return Err(invalid(
                "otlp.endpoint cannot contain credentials or a fragment",
            ));
        }
        if self
            .environment
            .as_ref()
            .is_some_and(|name| name.trim().is_empty())
        {
            return Err(invalid("otlp.environment must not be blank"));
        }
        let authentication = match (self.api_key_header, self.api_key_env) {
            (None, None) => None,
            (Some(header), Some(env)) => {
                if endpoint.scheme() != "https"
                    && !matches!(
                        endpoint.host_str(),
                        Some("localhost" | "127.0.0.1" | "[::1]")
                    )
                {
                    return Err(invalid(
                        "authenticated otlp.endpoint requires HTTPS outside loopback",
                    ));
                }
                let header = header
                    .parse()
                    .map_err(|_| invalid("invalid otlp.api_key_header"))?;
                Some((header, non_empty(env, "otlp.api_key_env")?))
            }
            _ => return Err(invalid("set both otlp.api_key_header and otlp.api_key_env")),
        };
        Ok(Some(OtlpConfig {
            endpoint,
            service_name: non_empty(self.service_name, "otlp.service_name")?,
            environment: self.environment,
            authentication,
        }))
    }
}

/// Logging configuration.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct LoggingConfig {
    /// Whether to log raw tool arguments (sensitive; default false).
    pub log_args: bool,
}

/// Errors from loading or validating configuration.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum ConfigError {
    /// I/O error reading the config file.
    #[error("failed to read config file: {0}")]
    Io(#[from] std::io::Error),
    /// TOML syntax error.
    #[error("failed to parse config TOML: {0}")]
    Toml(#[from] toml::de::Error),
    /// Semantic validation failure.
    #[error("invalid config: {0}")]
    Invalid(String),
}

/// Load and validate configuration from a TOML file.
///
/// # Errors
/// Returns [`ConfigError`] if the file cannot be read, the TOML is malformed,
/// or a value fails semantic validation.
pub fn load_config(path: &str) -> Result<ServerConfig, ConfigError> {
    let source = std::fs::read_to_string(path)?;
    parse_config(&source)
}

/// Parse and validate configuration from a TOML string.
///
/// # Errors
/// Returns [`ConfigError`] if the TOML is malformed or a value fails semantic
/// validation (bad URL, empty issuers, unknown capture pattern, non-loopback
/// dev auth, etc.).
pub fn parse_config(source: &str) -> Result<ServerConfig, ConfigError> {
    let raw: RawConfig = toml::from_str(source)?;
    raw.validate()
}

// --- raw (serde) shapes -------------------------------------------------------

#[derive(Deserialize)]
struct RawConfig {
    listen: String,
    public_base_url: String,
    vault_path: String,
    state_path: String,
    auth: RawAuth,
    index: RawIndex,
    writes: RawWrites,
    #[serde(default)]
    deletes: RawDeletes,
    #[serde(default)]
    audit: RawAudit,
    #[serde(default)]
    framework: RawFramework,
    daily_note: RawDailyNote,
    #[serde(default)]
    ocr: RawOcr,
    logging: RawLogging,
    #[serde(default)]
    otlp: RawOtlp,
    #[serde(default)]
    security: RawSecurity,
    #[serde(default)]
    skills: RawSkills,
}

#[derive(Deserialize, Default)]
struct RawSkills {
    #[serde(default)]
    map_paths: Vec<String>,
}

#[derive(Deserialize, Default)]
struct RawSecurity {
    #[serde(default)]
    blocked_paths: Vec<String>,
}

#[derive(Deserialize)]
struct RawAuth {
    mode: Option<String>,
    audience: String,
    trusted_issuers: Vec<String>,
    discovery_authorization_server: String,
    jwks_cache_ttl_seconds: u64,
    jwt_algorithms: Option<Vec<String>>,
    development_default_scopes: Option<Vec<String>>,
    allow_insecure_issuers: Option<bool>,
}

#[derive(Deserialize)]
struct RawIndex {
    sqlite_path: Option<String>,
    watcher_polling: bool,
    ignored_globs: Vec<String>,
    #[serde(default)]
    blocked_paths: Vec<String>,
    refresh_interval_seconds: Option<u64>,
}

#[derive(Deserialize)]
struct RawWrites {
    cooldown_seconds: u64,
}

#[derive(Deserialize, Default)]
struct RawDeletes {
    trash_path: Option<String>,
}

#[derive(Deserialize, Default)]
struct RawAudit {
    retention_max_rows: Option<u64>,
    archive_path: Option<String>,
    best_effort: Option<bool>,
}

#[derive(Deserialize, Default)]
struct RawFramework {
    schema_path: Option<String>,
}

#[derive(Deserialize)]
struct RawDailyNote {
    capture_default_pattern: String,
}

#[derive(Deserialize, Default)]
struct RawOcr {
    enabled: bool,
}

#[derive(Deserialize)]
struct RawLogging {
    log_args: bool,
}

impl RawDeletes {
    fn validate(self) -> Result<DeletesConfig, ConfigError> {
        let path = non_empty(
            self.trash_path.unwrap_or_else(|| ".trash/mcp".to_owned()),
            "deletes.trash_path",
        )?;
        let trash_path = normalize_vault_path(&path).map_err(|e| invalid(&e.to_string()))?;
        if trash_path.is_empty() {
            return Err(invalid(
                "deletes.trash_path must not resolve to the vault root",
            ));
        }
        Ok(DeletesConfig { trash_path })
    }
}

impl RawAuth {
    fn validate(self, listen: &str) -> Result<AuthConfig, ConfigError> {
        if self.trusted_issuers.is_empty() {
            return Err(invalid("auth.trusted_issuers must not be empty"));
        }
        let trusted_issuers = self
            .trusted_issuers
            .iter()
            .map(|issuer| parse_http_url(issuer, "auth.trusted_issuers"))
            .collect::<Result<Vec<_>, _>>()?;
        let discovery_authorization_server = parse_http_url(
            &self.discovery_authorization_server,
            "auth.discovery_authorization_server",
        )?;

        let mode = match self.mode.as_deref() {
            None | Some("jwt") => AuthMode::Jwt,
            Some("development") => AuthMode::Development,
            Some(_) => return Err(invalid("auth.mode must be jwt or development")),
        };
        let development_override_active = assert_dev_auth_is_local(listen, mode)?;
        let allow_insecure_issuers = self.allow_insecure_issuers.unwrap_or(false);
        if mode == AuthMode::Jwt
            && !allow_insecure_issuers
            && trusted_issuers
                .iter()
                .chain(std::iter::once(&discovery_authorization_server))
                .any(|url| url.scheme() == "http")
        {
            return Err(invalid(
                "auth.trusted_issuers and auth.discovery_authorization_server must use https in jwt mode unless auth.allow_insecure_issuers = true",
            ));
        }

        let jwt_algorithms = read_jwt_algorithms(self.jwt_algorithms)?;
        let development_default_scopes = self
            .development_default_scopes
            .map(|list| {
                list.iter()
                    .filter_map(|scope| Scope::from_wire(scope))
                    .collect()
            })
            .unwrap_or_default();

        Ok(AuthConfig {
            mode,
            audience: non_empty(self.audience, "auth.audience")?,
            trusted_issuers,
            discovery_authorization_server,
            jwks_cache_ttl_seconds: self.jwks_cache_ttl_seconds,
            jwt_algorithms,
            development_default_scopes,
            allow_insecure_issuers,
            development_override_active,
        })
    }
}

impl RawConfig {
    fn validate(self) -> Result<ServerConfig, ConfigError> {
        let public_base_url = parse_http_url(&self.public_base_url, "public_base_url")?;
        let vault_path = expand_home(&self.vault_path);
        let state_path = expand_home(&self.state_path);

        let auth = self.auth.validate(&self.listen)?;

        let capture_default_pattern = match self.daily_note.capture_default_pattern.as_str() {
            "A" => CaptureDefaultPattern::A,
            "B" => CaptureDefaultPattern::B,
            _ => return Err(invalid("daily_note.capture_default_pattern must be A or B")),
        };

        let index_blocked_paths =
            normalize_path_list(&self.index.blocked_paths, "index.blocked_paths")?;
        let security_blocked_paths =
            normalize_path_list(&self.security.blocked_paths, "security.blocked_paths")?;

        let sqlite_path = self
            .index
            .sqlite_path
            .unwrap_or_else(|| join_path(&state_path, "index.sqlite"));
        let schema_path = self
            .framework
            .schema_path
            .unwrap_or_else(|| "_meta/framework.yaml".to_owned());

        Ok(ServerConfig {
            listen: self.listen,
            public_base_url,
            vault_path,
            state_path,
            auth,
            index: IndexConfig {
                sqlite_path,
                watcher_polling: self.index.watcher_polling,
                ignored_globs: self.index.ignored_globs,
                blocked_paths: index_blocked_paths,
                refresh_interval_seconds: self.index.refresh_interval_seconds.unwrap_or(30),
            },
            writes: WritesConfig {
                cooldown_seconds: self.writes.cooldown_seconds,
            },
            deletes: self.deletes.validate()?,
            audit: AuditConfig {
                retention_max_rows: self.audit.retention_max_rows.unwrap_or(0),
                archive_path: self.audit.archive_path,
                best_effort: self.audit.best_effort.unwrap_or(false),
            },
            framework: FrameworkConfig { schema_path },
            daily_note: DailyNoteConfig {
                capture_default_pattern,
            },
            ocr: OcrConfig {
                enabled: self.ocr.enabled,
            },
            otlp: self.otlp.validate()?,
            logging: LoggingConfig {
                log_args: self.logging.log_args,
            },
            skills: SkillsConfig {
                map_paths: normalize_path_list(&self.skills.map_paths, "skills.map_paths")?,
            },
            security: SecurityConfig {
                blocked_paths: security_blocked_paths,
            },
        })
    }
}

fn normalize_path_list(values: &[String], key: &str) -> Result<Vec<String>, ConfigError> {
    values
        .iter()
        .map(|value| {
            normalize_vault_path(value)
                .map_err(|error| ConfigError::Invalid(format!("{key}: {error}")))
        })
        .collect()
}

fn read_jwt_algorithms(value: Option<Vec<String>>) -> Result<Vec<JwtAlgorithm>, ConfigError> {
    match value {
        None => Ok(vec![JwtAlgorithm::Rs256]),
        Some(list) if list.is_empty() => Err(invalid("auth.jwt_algorithms must not be empty")),
        Some(list) => list
            .iter()
            .map(|alg| match alg.as_str() {
                "RS256" => Ok(JwtAlgorithm::Rs256),
                "ES256" => Ok(JwtAlgorithm::Es256),
                _ => Err(invalid("auth.jwt_algorithms must be RS256 or ES256")),
            })
            .collect(),
    }
}

fn invalid(message: &str) -> ConfigError {
    ConfigError::Invalid(message.to_owned())
}

fn non_empty(value: String, name: &str) -> Result<String, ConfigError> {
    if value.is_empty() {
        return Err(ConfigError::Invalid(format!(
            "{name} must be a non-empty string"
        )));
    }
    Ok(value)
}

fn parse_http_url(value: &str, name: &str) -> Result<Url, ConfigError> {
    let parsed = Url::parse(value)
        .map_err(|_| ConfigError::Invalid(format!("{name} must be a valid http(s) URL")))?;
    if parsed.scheme() != "http" && parsed.scheme() != "https" {
        return Err(ConfigError::Invalid(format!(
            "{name} must be a valid http(s) URL"
        )));
    }
    Ok(parsed)
}

fn expand_home(value: &str) -> String {
    if value == "~" {
        return home_dir();
    }
    if let Some(rest) = value.strip_prefix("~/") {
        return join_path(&home_dir(), rest);
    }
    value.to_owned()
}

fn home_dir() -> String {
    std::env::var("HOME").unwrap_or_default()
}

fn join_path(base: &str, rest: &str) -> String {
    let mut path = PathBuf::from(base);
    path.push(rest);
    path.to_string_lossy().into_owned()
}

/// Returns whether the environment override was needed to accept the listener.
fn assert_dev_auth_is_local(listen: &str, mode: AuthMode) -> Result<bool, ConfigError> {
    if mode != AuthMode::Development {
        return Ok(false);
    }
    let host = listen.rsplit_once(':').map_or(listen, |(host, _)| host);
    if matches!(host, "localhost" | "127.0.0.1" | "::1" | "[::1]") {
        return Ok(false);
    }
    if std::env::var("SECOND_BRAIN_ALLOW_DEV_AUTH").as_deref() == Ok("1") {
        return Ok(true);
    }
    Err(invalid(
        "development auth requires a loopback listen address or SECOND_BRAIN_ALLOW_DEV_AUTH=1",
    ))
}

impl ServerConfig {
    /// Configuration that is valid but risky. Each entry is one operator-facing
    /// sentence; `main` logs them at warn level before binding the listener.
    #[must_use]
    pub fn startup_warnings(&self) -> Vec<String> {
        let mut warnings = Vec::new();
        if self.auth.development_override_active {
            warnings.push(
                "SECOND_BRAIN_ALLOW_DEV_AUTH=1 permits development auth on a non-loopback listener; any client reaching this port can choose its own scopes"
                    .to_owned(),
            );
        }
        if self.auth.allow_insecure_issuers {
            warnings.push(
                "auth.allow_insecure_issuers = true: JWKS may be fetched over plain HTTP, exposing token verification to network tampering"
                    .to_owned(),
            );
        }
        for issuer in &self.auth.trusted_issuers {
            if !issuer.path().ends_with('/') {
                warnings.push(format!(
                    "auth.trusted_issuers entry {issuer} has no trailing slash: the JWKS URL drops its last path segment (see docs/AUTHENTICATION.md)"
                ));
            }
        }
        if self.auth.mode == AuthMode::Jwt && self.public_base_url.scheme() == "http" {
            warnings.push(format!(
                "public_base_url {} is plain HTTP while auth.mode = jwt; bearer tokens must be protected by a TLS-terminating proxy",
                self.public_base_url
            ));
        }
        if self.auth.jwks_cache_ttl_seconds == 0 {
            warnings.push(
                "auth.jwks_cache_ttl_seconds = 0 disables key caching; every request may fetch JWKS once the 30-second refresh guard lapses"
                    .to_owned(),
            );
        }
        warnings
    }
}

#[cfg(test)]
pub(crate) mod tests_support {
    /// Minimal valid config reused across module tests.
    pub(crate) const MINIMAL: &str = r#"
listen = "127.0.0.1:3000"
public_base_url = "http://127.0.0.1:3000"
vault_path = "/tmp/vault"
state_path = "/tmp/state"

[auth]
audience = "second-brain-rs"
trusted_issuers = ["https://idp.example.com/o/sb/"]
discovery_authorization_server = "https://idp.example.com/o/sb/"
jwks_cache_ttl_seconds = 3600

[index]
watcher_polling = false
ignored_globs = ["**/.DS_Store"]

[writes]
cooldown_seconds = 2

[daily_note]
capture_default_pattern = "B"

[logging]
log_args = false
"#;
}

#[cfg(test)]
mod tests {
    use super::{tests_support::MINIMAL, *};

    #[test]
    fn otlp_is_optional_and_validates_enabled_settings() {
        let parse = |fields: &str| parse_config(&format!("{MINIMAL}\n[otlp]\n{fields}"));
        assert!(parse_config(MINIMAL).unwrap().otlp.is_none());
        assert!(parse("enabled = false").unwrap().otlp.is_none());
        assert!(parse("enabled = true").is_err());
        let base = r#"enabled = true
endpoint = "https://collector.example/v1/traces"
service_name = "custom-service""#;
        let cfg = parse(base).unwrap().otlp.unwrap();
        assert_eq!(cfg.service_name, "custom-service");
        assert!(cfg.authentication.is_none());
        assert!(cfg.environment.is_none());
        assert!(parse(&format!("{base}\nenvironment = ' '")).is_err());
        let staging = parse(&format!("{base}\nenvironment = 'staging'")).unwrap();
        assert_eq!(
            staging.otlp.unwrap().environment.as_deref(),
            Some("staging")
        );
        let keyed = format!("{base}\napi_key_env = 'TEST_KEY'");
        assert!(parse(&keyed).is_err());
        let keyed = format!("{keyed}\napi_key_header = 'x-ingest-key'");
        assert!(
            parse(&keyed)
                .unwrap()
                .otlp
                .unwrap()
                .authentication
                .is_some()
        );
        assert!(parse(&keyed.replace("https:", "http:")).is_err());
        assert!(parse(&keyed.replace("x-ingest-key", "bad header")).is_err());
    }

    #[test]
    fn parses_minimal_config_with_defaults() {
        let cfg = parse_config(MINIMAL).unwrap();
        assert_eq!(cfg.listen, "127.0.0.1:3000");
        assert_eq!(cfg.auth.mode, AuthMode::Jwt);
        assert_eq!(cfg.auth.jwt_algorithms, vec![JwtAlgorithm::Rs256]);
        assert_eq!(cfg.index.sqlite_path, "/tmp/state/index.sqlite");
        assert_eq!(cfg.audit.retention_max_rows, 0);
        assert_eq!(cfg.framework.schema_path, "_meta/framework.yaml");
        assert!(!cfg.ocr.enabled);
        assert_eq!(
            cfg.daily_note.capture_default_pattern,
            CaptureDefaultPattern::B
        );
    }

    #[test]
    fn rejects_empty_trusted_issuers() {
        let src = MINIMAL.replace(
            r#"trusted_issuers = ["https://idp.example.com/o/sb/"]"#,
            "trusted_issuers = []",
        );
        let err = parse_config(&src).unwrap_err();
        assert!(matches!(err, ConfigError::Invalid(msg) if msg.contains("trusted_issuers")));
    }

    #[test]
    fn rejects_bad_capture_pattern() {
        let src = MINIMAL.replace(
            r#"capture_default_pattern = "B""#,
            r#"capture_default_pattern = "C""#,
        );
        assert!(parse_config(&src).is_err());
    }

    #[test]
    fn blocked_paths_default_empty() {
        let cfg = parse_config(MINIMAL).unwrap();
        assert_eq!(cfg.security.blocked_paths, Vec::<String>::new());
        assert_eq!(cfg.index.blocked_paths, Vec::<String>::new());
    }

    #[test]
    fn blocked_paths_parsed_and_normalized() {
        let src =
            format!("{MINIMAL}\n[security]\nblocked_paths = [\"Private\\\\Secret\", \"a/./b\"]\n");
        // index.blocked_paths goes under the existing [index] table.
        let with_index = MINIMAL.replace(
            "watcher_polling = false",
            "watcher_polling = false\nblocked_paths = [\"cache/x\"]",
        );
        let cfg = parse_config(&with_index).unwrap();
        assert_eq!(cfg.index.blocked_paths, vec!["cache/x"]);

        let cfg = parse_config(&src).unwrap();
        assert_eq!(cfg.security.blocked_paths, vec!["Private/Secret", "a/b"]);
    }

    #[test]
    fn rejects_traversal_in_blocked_paths() {
        let src = format!("{MINIMAL}\n[security]\nblocked_paths = [\"../escape\"]\n");
        let err = parse_config(&src).unwrap_err();
        assert!(matches!(err, ConfigError::Invalid(msg) if msg.contains("security.blocked_paths")));
    }

    #[test]
    fn deletes_trash_path_rejects_empty_normalized_paths() {
        for path in ["", ".", "./", "./.", ".//./", r".\", r".\.", r".\/./\"] {
            let source = format!("{MINIMAL}\n[deletes]\ntrash_path = '{path}'\n");
            let result = parse_config(&source);
            assert!(
                matches!(result, Err(ConfigError::Invalid(ref message)) if message.contains("deletes.trash_path")),
                "trash_path={path:?} must fail validation, got {result:?}"
            );
        }
    }

    #[test]
    fn deletes_trash_path_accepts_defaults_and_normalized_directories() {
        assert_eq!(
            parse_config(MINIMAL).unwrap().deletes.trash_path,
            ".trash/mcp"
        );
        assert_eq!(
            parse_config(&format!("{MINIMAL}\n[deletes]\n"))
                .unwrap()
                .deletes
                .trash_path,
            ".trash/mcp"
        );
        for (path, expected) in [
            ("Trash", "Trash"),
            ("./Trash//./mcp/", "Trash/mcp"),
            (r".trash\mcp", ".trash/mcp"),
            (r".\Trash\.\nested\", "Trash/nested"),
        ] {
            let source = format!("{MINIMAL}\n[deletes]\ntrash_path = '{path}'\n");
            assert_eq!(parse_config(&source).unwrap().deletes.trash_path, expected);
        }
    }

    #[test]
    fn jwt_mode_rejects_http_issuers_unless_allowed() {
        let src = MINIMAL.replace(
            "https://idp.example.com/o/sb/",
            "http://idp.example.com/o/sb/",
        );
        assert!(matches!(
            parse_config(&src),
            Err(ConfigError::Invalid(message)) if message.contains("allow_insecure_issuers")
        ));
        let allowed = src.replace("[auth]", "[auth]\nallow_insecure_issuers = true");
        assert!(parse_config(&allowed).is_ok());
        let dev = src.replace("[auth]", "[auth]\nmode = \"development\"");
        assert!(parse_config(&dev).is_ok());
    }

    #[test]
    fn startup_warnings_cover_known_footguns() {
        let cfg = parse_config(
            &MINIMAL
                .replace(
                    "https://idp.example.com/o/sb/",
                    "https://idp.example.com/o/sb",
                )
                .replace(
                    "jwks_cache_ttl_seconds = 3600",
                    "jwks_cache_ttl_seconds = 0",
                ),
        )
        .unwrap();
        let warnings = cfg.startup_warnings().join("\n");
        assert!(warnings.contains("trailing slash"), "{warnings}");
        assert!(warnings.contains("jwks_cache_ttl_seconds"), "{warnings}");
        assert!(warnings.contains("public_base_url"), "{warnings}");
        let baseline = parse_config(MINIMAL).unwrap().startup_warnings();
        assert_eq!(baseline.len(), 1, "{baseline:?}");
        assert!(
            baseline
                .first()
                .is_some_and(|m| m.contains("public_base_url"))
        );
        let insecure = parse_config(
            &MINIMAL
                .replace(
                    "https://idp.example.com/o/sb/",
                    "http://idp.example.com/o/sb/",
                )
                .replace("[auth]", "[auth]\nallow_insecure_issuers = true"),
        )
        .unwrap();
        assert!(
            insecure
                .startup_warnings()
                .iter()
                .any(|m| m.contains("allow_insecure_issuers"))
        );
    }

    #[test]
    fn index_refresh_interval_defaults_to_30_and_accepts_zero() {
        assert_eq!(
            parse_config(MINIMAL)
                .unwrap()
                .index
                .refresh_interval_seconds,
            30
        );
        let src = MINIMAL.replace(
            "watcher_polling = false",
            "watcher_polling = false\nrefresh_interval_seconds = 0",
        );
        assert_eq!(
            parse_config(&src).unwrap().index.refresh_interval_seconds,
            0
        );
    }

    #[test]
    fn audit_best_effort_defaults_false_and_parses() {
        assert!(!parse_config(MINIMAL).unwrap().audit.best_effort);
        let src = format!("{MINIMAL}\n[audit]\nbest_effort = true\n");
        assert!(parse_config(&src).unwrap().audit.best_effort);
    }

    #[test]
    fn dev_mode_requires_loopback() {
        let src = MINIMAL
            .replace(r#"listen = "127.0.0.1:3000""#, r#"listen = "0.0.0.0:3000""#)
            .replace("[auth]", "[auth]\nmode = \"development\"");
        let err = parse_config(&src).unwrap_err();
        assert!(matches!(err, ConfigError::Invalid(msg) if msg.contains("loopback")));
    }
}
