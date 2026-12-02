//! Configuration loading, validation, and the built-in defaults.

use std::fmt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::allow::{READ_ONLY_SHELL, Rule};
use crate::provider::dialect::Dialect;

/// The only configuration schema this build understands.
const SUPPORTED_SCHEMA: u32 = 1;

/// Default cap on tool steps in a single turn.
pub const DEFAULT_MAX_STEPS: usize = 32;

/// Default number of seconds a `run_shell` command may run.
pub const DEFAULT_SHELL_TIMEOUT_SECS: u64 = 300;

/// Ceiling on a per-call `timeout_secs`, so a model cannot hang a turn forever.
pub const MAX_SHELL_TIMEOUT_SECS: u64 = 1_800;

/// How many consults a tier gets per turn unless it says otherwise.
pub const DEFAULT_CONSULTS_PER_TURN: u32 = 2;

/// Fraction of a tier's context window at which auto-compression triggers.
pub const DEFAULT_AUTO_COMPACT_AT: f32 = 0.75;

/// Default context window (tokens) assumed for local servers when not set.
pub const DEFAULT_LOCAL_CONTEXT_WINDOW: usize = 32_768;

/// Default context window (tokens) assumed for hosted tiers when not set.
pub const DEFAULT_HOSTED_CONTEXT_WINDOW: usize = 65_536;

/// Default maximum characters kept from a single tool's output.
pub const DEFAULT_TOOL_OUTPUT_CHARS: usize = 16_000;

/// Floor for `tool_output_chars` so tool results stay readable.
pub const MIN_TOOL_OUTPUT_CHARS: usize = 1_000;

/// Default seconds to skip an unreachable tier (e.g. an offline local server)
/// before trying it again automatically on a new turn. `0` disables cooldown.
pub const DEFAULT_UNREACHABLE_COOLDOWN_SECS: u64 = 180;

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("could not determine a configuration directory for your platform")]
    NoConfigDir,

    #[error("cannot read {path}: {source}")]
    Read {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("{path} is not valid TOML:\n{source}{hint}")]
    Parse {
        path: PathBuf,
        // Boxed: the parser's error is large, and this variant is returned by
        // every entry point that loads configuration.
        #[source]
        source: Box<toml::de::Error>,
        /// Extra guidance, or empty. Static because it is one of a few fixed
        /// sentences.
        hint: &'static str,
    },

    #[error("cannot write {path}: {source}")]
    Write {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("{0}")]
    Invalid(String),
}

/// Guidance for the errors people actually hit.
fn parse_hint(error: &toml::de::Error) -> &'static str {
    let message = error.to_string();
    if message.contains("escaped value") || message.contains("unicode value digits") {
        "\n\nHint: inside double quotes a backslash starts an escape, so a Windows path needs \
         either single quotes — workspace = 'C:\\Users\\me' — or doubled backslashes."
    } else {
        ""
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct Config {
    #[serde(default = "default_schema")]
    pub schema: u32,
    #[serde(default)]
    pub general: General,
    #[serde(default, rename = "tier")]
    pub tiers: Vec<Tier>,
    /// Where this configuration came from, recorded by `load`.
    #[serde(skip)]
    pub origin: Origin,
}

/// Which file a configuration was read from, if any.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Origin {
    /// The path `--config` named.
    Given(PathBuf),
    /// The default path, where a file was found.
    Found(PathBuf),
    /// The default path, where there was nothing: the built-in defaults apply.
    Missing(PathBuf),
    /// Parsed from text rather than read from a file.
    #[default]
    Text,
}

impl Origin {
    /// The file involved, whether or not it turned out to exist.
    pub fn path(&self) -> Option<&Path> {
        match self {
            Self::Given(path) | Self::Found(path) | Self::Missing(path) => Some(path),
            Self::Text => None,
        }
    }

    /// A stable word for the machine reading the report, as with the spill log's
    /// trigger tokens: the prose may be reworded, this may not.
    pub fn token(&self) -> &'static str {
        match self {
            Self::Given(_) => "given",
            Self::Found(_) => "found",
            Self::Missing(_) => "missing",
            Self::Text => "text",
        }
    }

    /// The configuration file a command can write a rule into.
    pub fn writable_path(&self) -> Result<&Path, String> {
        match self {
            Self::Given(path) | Self::Found(path) => Ok(path),
            Self::Missing(path) => Err(format!(
                "there is no configuration file yet — {} would have to be created first. Run \
                 `spill setup`, or add allow_shell = [...] under [general] yourself",
                path.display()
            )),
            Self::Text => Err(
                "this run has no configuration file to write to, so the rule is in force for \
                 this session only"
                    .to_string(),
            ),
        }
    }

    /// Which origin a load produced, from the two facts it has.
    fn after_load(path: &Path, required: bool, read: bool) -> Self {
        match (read, required) {
            (true, true) => Self::Given(path.to_path_buf()),
            (true, false) => Self::Found(path.to_path_buf()),
            // Nothing there, and nothing named: not set up yet, which is a state
            // to report rather than an error.
            (false, _) => Self::Missing(path.to_path_buf()),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct General {
    #[serde(default = "default_workspace")]
    pub workspace: String,
    #[serde(default)]
    pub sticky_fallback: bool,
    /// Seconds to skip a tier that failed to connect (unreachable) before
    /// retrying it automatically on a new turn. `0` disables cooldown.
    #[serde(default = "default_unreachable_cooldown_secs")]
    pub unreachable_cooldown_secs: u64,
    /// Shell commands that may run without being asked about.
    #[serde(default = "default_allow_shell")]
    pub allow_shell: Vec<String>,
    /// How many tool steps a turn may take before it is judged stuck.
    #[serde(default = "default_max_steps")]
    pub max_steps: usize,
    /// How many seconds a `run_shell` command may run unless the call names
    /// `timeout_secs` of its own.
    #[serde(default = "default_shell_timeout_secs")]
    pub shell_timeout_secs: u64,
    /// Automatically compress older turns and bulky tool outputs as the
    /// session approaches the active tier's context window.
    #[serde(default = "default_true")]
    pub auto_compact: bool,
    /// Fraction of the active tier's `context_window` at which auto-compression
    /// triggers (default 0.75). High-water chunking keeps prompt caches warm.
    #[serde(default = "default_auto_compact_at")]
    pub auto_compact_at: f32,
    /// Maximum characters retained from a single tool call's output (head + tail).
    #[serde(default = "default_tool_output_chars")]
    pub tool_output_chars: usize,
}

impl Default for General {
    fn default() -> Self {
        Self {
            workspace: default_workspace(),
            sticky_fallback: false,
            unreachable_cooldown_secs: default_unreachable_cooldown_secs(),
            allow_shell: default_allow_shell(),
            max_steps: default_max_steps(),
            shell_timeout_secs: default_shell_timeout_secs(),
            auto_compact: true,
            auto_compact_at: default_auto_compact_at(),
            tool_output_chars: default_tool_output_chars(),
        }
    }
}

impl General {
    /// The workspace as an absolute path, expanding a leading `~`.
    pub fn workspace_path(&self) -> PathBuf {
        let raw = self.workspace.trim();
        if raw == "~" {
            return home().unwrap_or_else(|| PathBuf::from(raw));
        }
        if let Some(rest) = raw.strip_prefix("~/") {
            if let Some(home) = home() {
                return home.join(rest);
            }
        }
        PathBuf::from(raw)
    }
}

fn home() -> Option<PathBuf> {
    directories::BaseDirs::new().map(|dirs| dirs.home_dir().to_path_buf())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TierKind {
    /// Any OpenAI-compatible `/chat/completions` endpoint.
    OpenAi,
    /// Any agent CLI that answers a single prompt non-interactively.
    Cli,
}

impl fmt::Display for TierKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::OpenAi => f.write_str("openai"),
            Self::Cli => f.write_str("cli"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum OnStuck {
    /// Abandon this tier and hand the whole turn to the next one.
    Escalate,
    /// Keep this tier driving, and ask the next one a narrow question about it.
    #[default]
    Consult,
}

impl fmt::Display for OnStuck {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Escalate => f.write_str("escalate"),
            Self::Consult => f.write_str("consult"),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct Tier {
    pub id: String,
    pub kind: TierKind,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub base_url: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub api_key_env: Option<String>,
    /// Name of a shipped preset, resolved to `bin`/dialect/flags at runtime.
    #[serde(default)]
    pub preset: Option<String>,
    #[serde(default)]
    pub bin: Option<String>,
    /// Argument templates for a `cli` tier. `{prompt}`, `{model}` and
    /// `{workspace}` are substituted, each into its own argument, and the
    /// command is never run through a shell.
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub model_args: Vec<String>,
    #[serde(default)]
    pub extra_args: Vec<String>,
    #[serde(default)]
    pub approve_args: Vec<String>,
    /// Flags that make this CLI read-only for a single run — a plan mode, a
    /// sandbox policy, a Q&A mode.
    #[serde(default)]
    pub read_only_args: Vec<String>,
    #[serde(default)]
    pub workdir_args: Vec<String>,
    /// Flags that open a session under an id spill chooses, with `{session}`
    /// substituted. Omit for a CLI that mints its own session id.
    #[serde(default)]
    pub session_args: Vec<String>,
    /// Flags that continue the session spill is following, with `{session}`
    /// substituted. Setting these turns on session continuity for this tier:
    /// the CLI keeps the conversation and spill sends only the new turn,
    /// instead of flattening the whole transcript into every prompt.
    #[serde(default)]
    pub resume_args: Vec<String>,
    /// Overrides the dialect the preset would use.
    #[serde(default)]
    pub dialect: Option<Dialect>,
    /// Opt in to running this tier's CLI without its own permission prompts.
    #[serde(default)]
    pub approve_all: bool,
    /// What happens when this tier gets stuck.
    #[serde(default)]
    pub on_stuck: OnStuck,
    /// How many times this tier may consult within a single turn.
    #[serde(
        default = "default_consults_per_turn",
        deserialize_with = "consults_per_turn"
    )]
    pub consults_per_turn: u32,
    /// Context window in tokens for this tier, used to trigger proactive
    /// auto-compression before overflowing. Defaults to 32k for local tiers
    /// and 64k for hosted tiers. Set to 0 to disable proactive compression
    /// on this tier.
    #[serde(default)]
    pub context_window: Option<usize>,
    /// Maximum automatic consults/escalations to this tier in one session.
    /// Useful as a guardrail on expensive frontier tiers.
    #[serde(default)]
    pub max_spills_per_session: Option<u32>,
    /// Maximum total tokens (prompt + completion) this tier may spend in one
    /// session before automatic consults/escalations to it are refused.
    #[serde(default)]
    pub max_session_tokens: Option<u64>,
    #[serde(default)]
    pub limits: LimitOverrides,
}

/// A missing cap takes the default; a present zero is refused.
fn consults_per_turn<'de, D>(deserializer: D) -> Result<u32, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = u32::deserialize(deserializer)?;
    if value == 0 {
        return Err(serde::de::Error::custom(
            "consults_per_turn = 0 would mean consult never happens; omit it to accept the \
             default, or use on_stuck = \"escalate\"",
        ));
    }
    Ok(value)
}

impl Tier {
    pub fn display_name(&self) -> &str {
        self.name.as_deref().unwrap_or(&self.id)
    }
}

/// The limits a tier is judged by at runtime.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    pub first_token_timeout_ms: u64,
    pub idle_timeout_ms: u64,
    pub max_repeat_run: u32,
}

impl Default for Limits {
    fn default() -> Self {
        TierClass::Hosted.default_limits()
    }
}

/// Where a tier's model actually is, which decides the timeouts it is judged by.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TierClass {
    /// A model server on this machine or the LAN.
    Local,
    /// Reached over the network — a hosted endpoint, or a CLI tier.
    Hosted,
}

impl TierClass {
    /// Classify a tier by where its endpoint lives.
    pub fn of_endpoint(base_url: &str) -> Self {
        let host = host_of(base_url);
        if is_local_host(&host) {
            Self::Local
        } else {
            Self::Hosted
        }
    }

    /// The timeouts a tier of this class is judged by, before any overrides.
    pub fn default_limits(self) -> Limits {
        match self {
            // Patient at the start, impatient once running: weights take time to
            // load, but a local server that has gone quiet mid-answer has wedged.
            Self::Local => Limits {
                first_token_timeout_ms: 120_000,
                idle_timeout_ms: 30_000,
                max_repeat_run: default_max_repeat_run(),
            },
            // A hosted endpoint that says nothing for half a minute is broken;
            // once it is answering, network variance is real and is forgiven.
            Self::Hosted => Limits {
                first_token_timeout_ms: 30_000,
                idle_timeout_ms: 60_000,
                max_repeat_run: default_max_repeat_run(),
            },
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::Hosted => "hosted",
        }
    }

    /// Default context window in tokens when a tier does not declare one.
    pub fn default_context_window(self) -> usize {
        match self {
            Self::Local => DEFAULT_LOCAL_CONTEXT_WINDOW,
            Self::Hosted => DEFAULT_HOSTED_CONTEXT_WINDOW,
        }
    }
}

/// The limits a tier's config asks for.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct LimitOverrides {
    #[serde(default)]
    pub first_token_timeout_ms: Option<u64>,
    #[serde(default)]
    pub idle_timeout_ms: Option<u64>,
    #[serde(default)]
    pub max_repeat_run: Option<u32>,
}

impl LimitOverrides {
    /// The limits this tier runs under: its class's defaults, then whatever it
    /// said itself.
    pub fn resolve(&self, class: TierClass) -> Limits {
        let base = class.default_limits();
        Limits {
            first_token_timeout_ms: self
                .first_token_timeout_ms
                .unwrap_or(base.first_token_timeout_ms),
            idle_timeout_ms: self.idle_timeout_ms.unwrap_or(base.idle_timeout_ms),
            max_repeat_run: self.max_repeat_run.unwrap_or(base.max_repeat_run),
        }
    }
}

/// The host part of a base URL, lowercased.
fn host_of(base_url: &str) -> String {
    let rest = match base_url.find("://") {
        Some(at) => &base_url[at + 3..],
        None => base_url,
    };

    // Authority ends at the first path, query, or fragment.
    let authority = rest
        .split(['/', '?', '#'])
        .next()
        .unwrap_or_default()
        .rsplit('@') // credentials, if any, are not the host
        .next()
        .unwrap_or_default();

    let host = if let Some(rest) = authority.strip_prefix('[') {
        // A bracketed IPv6 literal: the port, if any, is outside the brackets.
        match rest.find(']') {
            Some(close) => &rest[..close],
            None => rest,
        }
    } else {
        match authority.rfind(':') {
            Some(colon) => &authority[..colon],
            None => authority,
        }
    };

    host.trim().trim_end_matches('.').to_lowercase()
}

/// Whether a host names this machine or something on the LAN.
fn is_local_host(host: &str) -> bool {
    if host.is_empty() {
        return false;
    }
    if host == "localhost" || host == "0.0.0.0" || host.ends_with(".localhost") {
        return true;
    }
    // mDNS names resolve on the local link by definition.
    if host.ends_with(".local") {
        return true;
    }
    if host == "host.docker.internal" || host == "host.containers.internal" {
        return true;
    }

    // IPv6: loopback, or unique-local (fc00::/7).
    if host.contains(':') {
        let first = host.split(':').next().unwrap_or_default();
        return host == "::1"
            || host.starts_with("::ffff:127.")
            || first.starts_with("fd")
            || first.starts_with("fc");
    }

    let octets: Vec<u8> = match host
        .split('.')
        .map(|part| part.parse::<u8>())
        .collect::<Result<_, _>>()
    {
        Ok(octets) => octets,
        // Not an IPv4 literal, so a name: only the names already matched above
        // are known to be local, and a bare hostname could resolve anywhere.
        Err(_) => return false,
    };

    match octets.as_slice() {
        // 127.0.0.0/8 is a whole loopback block, not just .0.1.
        [127, ..] => true,
        [10, ..] => true,
        // 172.16.0.0/12 — the third octet decides, so 172.32 is public.
        [172, second, ..] => (16..=31).contains(second),
        [192, 168, ..] => true,
        // Link-local.
        [169, 254, ..] => true,
        _ => false,
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            schema: default_schema(),
            general: General::default(),
            tiers: Vec::new(),
            origin: Origin::default(),
        }
    }
}

fn default_schema() -> u32 {
    SUPPORTED_SCHEMA
}

fn default_allow_shell() -> Vec<String> {
    READ_ONLY_SHELL
        .iter()
        .map(|rule| rule.to_string())
        .collect()
}

fn default_max_steps() -> usize {
    DEFAULT_MAX_STEPS
}

fn default_shell_timeout_secs() -> u64 {
    DEFAULT_SHELL_TIMEOUT_SECS
}

fn default_auto_compact_at() -> f32 {
    DEFAULT_AUTO_COMPACT_AT
}

fn default_tool_output_chars() -> usize {
    DEFAULT_TOOL_OUTPUT_CHARS
}

fn default_unreachable_cooldown_secs() -> u64 {
    DEFAULT_UNREACHABLE_COOLDOWN_SECS
}

/// A TOML array holding the rules.
fn toml_array(rules: &[String]) -> String {
    let quoted: Vec<String> = rules.iter().map(|rule| format!("{rule:?}")).collect();
    format!("[{}]", quoted.join(", "))
}

/// The key a line sets, if it sets one: everything before its first `=`.
fn key_of(line: &str) -> Option<&str> {
    let trimmed = line.trim();
    if trimmed.starts_with('#') {
        return None;
    }
    let (key, _) = trimmed.split_once('=')?;
    let key = key.trim();
    // A table header is not a key, and neither is an array element.
    (!key.starts_with('[')).then_some(key)
}

/// The table a line opens, if it opens one: `[general]` reads as `general`.
fn table_of(line: &str) -> Option<&str> {
    let trimmed = line.trim();
    if !trimmed.starts_with('[') || trimmed.starts_with("[[") {
        return None;
    }
    let (name, _) = trimmed.trim_start_matches('[').split_once(']')?;
    Some(name.trim())
}

/// The line ending this file uses, so an inserted line matches the rest.
fn ending_of(line: &str) -> &'static str {
    if line.ends_with("\r\n") { "\r\n" } else { "\n" }
}

/// Replace the `allow_shell` line inside `[general]`, if there is one.
fn replace_allow_line(text: &str, line: &str) -> Option<String> {
    let mut in_general = false;
    let mut replaced = false;
    let mut out = String::with_capacity(text.len() + line.len() + 1);

    for existing in text.split_inclusive('\n') {
        if let Some(table) = table_of(existing) {
            in_general = table == "general";
        } else if in_general && !replaced && key_of(existing) == Some("allow_shell") {
            out.push_str(line);
            out.push_str(ending_of(existing));
            replaced = true;
            continue;
        }
        out.push_str(existing);
    }

    replaced.then_some(out)
}

/// Put the line directly under the `[general]` header.
fn insert_allow_line(text: &str, line: &str) -> Option<String> {
    let mut inserted = false;
    let mut out = String::with_capacity(text.len() + line.len() + 1);

    for existing in text.split_inclusive('\n') {
        out.push_str(existing);
        if !inserted && table_of(existing) == Some("general") {
            out.push_str(line);
            out.push_str(ending_of(existing));
            inserted = true;
        }
    }

    inserted.then_some(out)
}

/// Replace a file's contents in one step, keeping the mode it already had.
fn write_atomically(path: &Path, text: &str) -> Result<(), ConfigError> {
    let temporary = path.with_extension("toml.tmp");
    std::fs::write(&temporary, text).map_err(|source| ConfigError::Write {
        path: temporary.clone(),
        source,
    })?;

    // A configuration is not secret, but it may have been made so deliberately.
    // Keeping the mode it had is the only choice that cannot surprise anyone.
    if let Ok(metadata) = std::fs::metadata(path) {
        let _ = std::fs::set_permissions(&temporary, metadata.permissions());
    }

    std::fs::rename(&temporary, path).map_err(|source| ConfigError::Write {
        path: path.to_path_buf(),
        source,
    })
}
fn default_true() -> bool {
    true
}
fn default_workspace() -> String {
    "~".to_string()
}
fn default_max_repeat_run() -> u32 {
    4
}
fn default_consults_per_turn() -> u32 {
    DEFAULT_CONSULTS_PER_TURN
}

/// `~/.config/spill/config.toml` (or the platform equivalent).
pub fn default_path() -> Result<PathBuf, ConfigError> {
    let dirs = directories::ProjectDirs::from("", "", "spill").ok_or(ConfigError::NoConfigDir)?;
    Ok(dirs.config_dir().join("config.toml"))
}

impl Config {
    /// Load configuration, falling back to defaults when no file exists.
    pub fn load(explicit: Option<&Path>) -> Result<Self, ConfigError> {
        let path = match explicit {
            Some(path) => path.to_path_buf(),
            None => default_path()?,
        };

        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(source) => {
                if explicit.is_none() && source.kind() == std::io::ErrorKind::NotFound {
                    return Ok(Self {
                        origin: Origin::after_load(&path, false, false),
                        ..Self::default()
                    });
                }
                return Err(ConfigError::Read { path, source });
            }
        };

        let mut config = Self::parse(&path, &text)?;
        config.origin = Origin::after_load(&path, explicit.is_some(), true);
        Ok(config)
    }

    /// Write shell rules into a configuration file, leaving every other byte
    /// alone.
    pub fn save_allow(path: &Path, rules: &[String]) -> Result<(), ConfigError> {
        let text = std::fs::read_to_string(path).map_err(|source| ConfigError::Read {
            path: path.to_path_buf(),
            source,
        })?;

        // Never write a file this build cannot read back.
        Self::parse(path, &text)?;

        for rule in rules {
            Rule::parse(rule).map_err(ConfigError::Invalid)?;
        }

        let line = format!("allow_shell = {}", toml_array(rules));
        let updated = replace_allow_line(&text, &line)
            .or_else(|| insert_allow_line(&text, &line))
            .ok_or_else(|| {
                ConfigError::Invalid(format!(
                    "{} has no [general] table to put allow_shell in. Add one — [general] on a                      line of its own, then allow_shell = [...] under it — or run `spill setup`.",
                    path.display()
                ))
            })?;

        write_atomically(path, &updated)
    }

    pub fn parse(path: &Path, text: &str) -> Result<Self, ConfigError> {
        let config: Self = toml::from_str(text).map_err(|source| ConfigError::Parse {
            path: path.to_path_buf(),
            hint: parse_hint(&source),
            source: Box::new(source),
        })?;
        config.validate()?;
        Ok(config)
    }

    fn validate(&self) -> Result<(), ConfigError> {
        // A lone `\x` is a valid escape, so a path like C:\x86\bin parses into a
        // string holding a control character rather than failing. Nothing would
        // then work, and the cause would be invisible, so it is caught here.
        if self.general.workspace.chars().any(char::is_control) {
            return Err(ConfigError::Invalid(
                "the workspace path in [general] contains a control character, which usually \
                 means a backslash was read as an escape. Write it in single quotes — \
                 workspace = 'C:\\Users\\me' — or double the backslashes."
                    .to_string(),
            ));
        }

        // A rule that cannot be matched would be a line in the file that does
        // nothing, which is worse than a line that fails loudly: it looks like
        // permission and behaves like a question.
        for rule in &self.general.allow_shell {
            if let Err(error) = Rule::parse(rule) {
                return Err(ConfigError::Invalid(format!(
                    "in [general] allow_shell, {rule:?} is not a rule: {error}"
                )));
            }
        }

        if self.general.max_steps == 0 {
            return Err(ConfigError::Invalid(
                "in [general], max_steps = 0 would refuse every tool call; omit it to accept \
                 the default of 32"
                    .to_string(),
            ));
        }
        if self.general.shell_timeout_secs == 0 {
            return Err(ConfigError::Invalid(
                "in [general], shell_timeout_secs = 0 would kill every command immediately; omit \
                 it to accept the default of 300"
                    .to_string(),
            ));
        }
        if self.general.shell_timeout_secs > MAX_SHELL_TIMEOUT_SECS {
            return Err(ConfigError::Invalid(format!(
                "in [general], shell_timeout_secs is capped at {MAX_SHELL_TIMEOUT_SECS}; a \
                 single call can still name timeout_secs up to that"
            )));
        }
        if !(0.1..=0.95).contains(&self.general.auto_compact_at)
            || !self.general.auto_compact_at.is_finite()
        {
            return Err(ConfigError::Invalid(
                "in [general], auto_compact_at must be between 0.1 and 0.95 (default 0.75)"
                    .to_string(),
            ));
        }
        if self.general.tool_output_chars < MIN_TOOL_OUTPUT_CHARS {
            return Err(ConfigError::Invalid(format!(
                "in [general], tool_output_chars must be at least {MIN_TOOL_OUTPUT_CHARS} \
                 (default {DEFAULT_TOOL_OUTPUT_CHARS})"
            )));
        }

        if self.schema != SUPPORTED_SCHEMA {
            return Err(ConfigError::Invalid(format!(
                "this config declares schema {}, but this build understands schema {}; upgrade \
                 spill, or remove the schema line to accept the current one",
                self.schema, SUPPORTED_SCHEMA
            )));
        }

        let mut seen: Vec<&str> = Vec::new();
        for tier in &self.tiers {
            if tier.id.trim().is_empty() {
                return Err(ConfigError::Invalid(
                    "every tier needs a non-empty id, e.g. id = \"local\"".to_string(),
                ));
            }
            if seen.contains(&tier.id.as_str()) {
                return Err(ConfigError::Invalid(format!(
                    "two tiers share the id \"{}\"; tier ids must be unique because the active \
                     tier is reported by id",
                    tier.id
                )));
            }
            seen.push(&tier.id);

            match tier.kind {
                TierKind::OpenAi => {
                    let has_preset = tier
                        .preset
                        .as_deref()
                        .map(str::trim)
                        .is_some_and(|preset| !preset.is_empty());
                    let base_url = tier.base_url.as_deref().unwrap_or("").trim();

                    if base_url.is_empty() && !has_preset {
                        return Err(ConfigError::Invalid(format!(
                            "tier \"{}\" is kind = \"openai\" but has neither a base_url nor a \
                             preset; set preset = \"lmstudio\", or give the API root such as \
                             http://localhost:1234/v1",
                            tier.id
                        )));
                    }
                    if !base_url.is_empty()
                        && !base_url.starts_with("http://")
                        && !base_url.starts_with("https://")
                    {
                        return Err(ConfigError::Invalid(format!(
                            "tier \"{}\" has base_url = \"{}\", which is not an http(s) address",
                            tier.id, base_url
                        )));
                    }
                }
                TierKind::Cli => {
                    let has_preset = tier
                        .preset
                        .as_deref()
                        .map(str::trim)
                        .is_some_and(|preset| !preset.is_empty());
                    let has_bin = tier
                        .bin
                        .as_deref()
                        .map(str::trim)
                        .is_some_and(|bin| !bin.is_empty());

                    if !has_preset && !has_bin {
                        return Err(ConfigError::Invalid(format!(
                            "tier \"{}\" is kind = \"cli\" but names neither a preset nor a bin; \
                             set preset = \"grok\", or bin = \"grok\"",
                            tier.id
                        )));
                    }
                    // Without this there is no way to hand the prompt over, and
                    // the failure would only show up when the tier ran.
                    if !has_preset && tier.args.is_empty() {
                        return Err(ConfigError::Invalid(format!(
                            "tier \"{}\" has no args, so the prompt has no way to reach {}. Set \
                             preset = \"grok\", or give args = [\"-p\", \"{{prompt}}\"]",
                            tier.id,
                            tier.bin.as_deref().unwrap_or("the CLI")
                        )));
                    }
                }
            }

            // Checked against the override rather than the resolved value: a zero
            // is a mistake whoever wrote it, and the class defaults are never
            // zero, so only something the user typed can fail here.
            if tier.limits.first_token_timeout_ms == Some(0) {
                return Err(ConfigError::Invalid(format!(
                    "tier \"{}\" has first_token_timeout_ms = 0, which would fail instantly; omit \
                     it to accept the default for its class",
                    tier.id
                )));
            }
            if tier.limits.idle_timeout_ms == Some(0) {
                return Err(ConfigError::Invalid(format!(
                    "tier \"{}\" has idle_timeout_ms = 0, which would fail on the first quiet \
                     moment; omit it to accept the default for its class",
                    tier.id
                )));
            }
            if tier.limits.max_repeat_run == Some(0) {
                return Err(ConfigError::Invalid(format!(
                    "tier \"{}\" has max_repeat_run = 0, which disables repetition detection; omit \
                     it to accept the default",
                    tier.id
                )));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn parse(text: &str) -> Result<Config, ConfigError> {
        Config::parse(&PathBuf::from("test.toml"), text)
    }

    #[test]
    fn empty_config_is_valid_and_has_no_tiers() {
        let config = parse("").expect("empty config should parse");
        assert_eq!(config.schema, 1);
        assert!(config.tiers.is_empty());
        assert!(!config.general.sticky_fallback);
        assert_eq!(config.general.workspace, "~");
        assert_eq!(config.general.max_steps, DEFAULT_MAX_STEPS);
        assert_eq!(
            config.general.shell_timeout_secs,
            DEFAULT_SHELL_TIMEOUT_SECS
        );
    }

    #[test]
    fn a_zero_step_budget_is_refused() {
        let error = parse("[general]\nmax_steps = 0\n").expect_err("refused");
        let message = error.to_string();
        assert!(message.contains("max_steps"), "{message}");
        assert!(message.contains("32"), "{message}");
    }

    #[test]
    fn a_zero_shell_timeout_is_refused() {
        let error = parse("[general]\nshell_timeout_secs = 0\n").expect_err("refused");
        let message = error.to_string();
        assert!(message.contains("shell_timeout_secs"), "{message}");
    }

    #[test]
    fn a_shell_timeout_above_the_cap_is_refused() {
        let error = parse("[general]\nshell_timeout_secs = 10000\n").expect_err("refused");
        let message = error.to_string();
        assert!(message.contains("1800"), "{message}");
    }

    #[test]
    fn accepts_the_documented_example() {
        let text = include_str!("../config.example.toml");
        let config = parse(text).expect("config.example.toml must stay valid");

        // A working config rather than a template: two tiers, in order, and the
        // second one actually configured — because one tier is not the product.
        // "Local until it isn't" needs a tier to spill to, and an example that
        // ships with the fallback commented out is an example of half a thing.
        assert_eq!(config.tiers.len(), 2);
        assert_eq!(config.tiers[0].id, "deepseek");
        assert_eq!(config.tiers[0].kind, TierKind::Cli);
        assert_eq!(config.tiers[0].preset.as_deref(), Some("command-code"));
        assert_eq!(
            config.tiers[0].model.as_deref(),
            Some("deepseek/deepseek-v4-flash")
        );
        assert_eq!(config.tiers[1].id, "grok");
        assert_eq!(config.tiers[1].kind, TierKind::Cli);
        assert_eq!(config.tiers[1].preset.as_deref(), Some("grok"));

        // The cheap tier consults rather than escalating, and the comment in the
        // example says why: escalating costs the frontier the whole conversation
        // and then every remaining turn of the session. It is also what the tier
        // would get by saying nothing — see `the_stuck_policy_defaults_to_consulting`
        // — so the line is there to be read rather than to change anything.
        assert_eq!(config.tiers[0].on_stuck, OnStuck::Consult);
        assert_eq!(config.tiers[0].consults_per_turn, 2);

        // The second tier says nothing and takes the default with it.
        assert_eq!(config.tiers[1].on_stuck, OnStuck::Consult);
    }

    #[test]
    fn a_load_says_which_file_it_read_and_how_it_was_chosen() {
        // The report's first line. Recorded at load time because this is the
        // only place that knows: afterwards, a found file and a missing one both
        // produce a `Config` that works, and the difference is the first thing
        // anyone asks when the run does not match the file they edited.
        let path = Path::new("/home/you/.config/spill/config.toml");

        assert_eq!(
            Origin::after_load(path, true, true),
            Origin::Given(path.to_path_buf()),
            "named by --config and read"
        );
        assert_eq!(
            Origin::after_load(path, false, true),
            Origin::Found(path.to_path_buf()),
            "the default path, with a file at it"
        );
        assert_eq!(
            Origin::after_load(path, false, false),
            Origin::Missing(path.to_path_buf()),
            "the default path, with nothing there yet"
        );
    }

    #[test]
    fn every_origin_names_itself_and_keeps_its_path() {
        // The token is what a script reads, so it is a contract: reword the
        // prose in the report, never these. The path survives every case, since
        // "not there yet" is only actionable with the place it looked in.
        let path = Path::new("/home/you/.config/spill/config.toml");

        for (origin, token) in [
            (Origin::after_load(path, true, true), "given"),
            (Origin::after_load(path, false, true), "found"),
            (Origin::after_load(path, false, false), "missing"),
            (Origin::Text, "text"),
        ] {
            assert_eq!(origin.token(), token);
            if token != "text" {
                assert_eq!(origin.path(), Some(path), "{token} lost its path");
            }
        }

        assert_eq!(Origin::default(), Origin::Text, "text is the only default");
        assert_eq!(Origin::Text.path(), None);
    }

    #[tokio::test]
    async fn a_real_load_records_an_explicit_path() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("config.toml");
        std::fs::write(
            &path,
            "[[tier]]\nid = \"local\"\nkind = \"openai\"\nbase_url = \"http://127.0.0.1:9/v1\"\n",
        )
        .expect("write");

        let config = Config::load(Some(&path)).expect("an explicit path that exists");
        assert_eq!(config.origin, Origin::Given(path.clone()));
        assert_eq!(config.origin.path(), Some(path.as_path()));

        // And an explicit path that is not there is still an error: a typo must
        // never be silently ignored, which is the rule this feature must not
        // have loosened.
        let missing = dir.path().join("nothing.toml");
        assert!(Config::load(Some(&missing)).is_err());
    }

    #[test]
    fn the_stuck_policy_defaults_to_consulting() {
        // The default is the cheap mistake, not the tidy one. Escalating throws
        // the whole turn at the tier below, and once the session has spilled it
        // stays there, so one bad turn costs the local model every turn after it.
        // A consult asks one question and the driver keeps its job.
        let config = parse(
            r#"
            [[tier]]
            id = "local"
            kind = "openai"
            base_url = "http://localhost:1234/v1"
            "#,
        )
        .expect("a tier with no on_stuck should parse");
        assert_eq!(config.tiers[0].on_stuck, OnStuck::Consult);
        assert_eq!(config.tiers[0].consults_per_turn, 2);
    }

    #[test]
    fn escalating_is_still_available_on_a_tier() {
        // The override, and the reason it has to keep working: a chain of one
        // has nothing to consult, and a tier whose failures are its own fault
        // is better handed over than talked to.
        let config = parse(
            r#"
            [[tier]]
            id = "local"
            kind = "openai"
            base_url = "http://localhost:1234/v1"
            on_stuck = "escalate"
            "#,
        )
        .expect("a tier that asks to escalate should parse");
        assert_eq!(config.tiers[0].on_stuck, OnStuck::Escalate);
    }

    #[test]
    fn consult_can_be_turned_on_and_the_cap_set() {
        let config = parse(
            r#"
            [[tier]]
            id = "local"
            kind = "openai"
            base_url = "http://localhost:1234/v1"
            on_stuck = "consult"
            consults_per_turn = 5
            "#,
        )
        .expect("consult should parse");
        assert_eq!(config.tiers[0].on_stuck, OnStuck::Consult);
        assert_eq!(config.tiers[0].consults_per_turn, 5);
    }

    #[test]
    fn a_consult_cap_of_zero_is_refused_with_the_reason() {
        // Zero would mean "configured but never happens", which is far more
        // likely a mistake than a request.
        let err = parse(
            r#"
            [[tier]]
            id = "local"
            kind = "openai"
            base_url = "http://localhost:1234/v1"
            consults_per_turn = 0
            "#,
        )
        .expect_err("zero must be refused");
        let message = err.to_string();
        assert!(message.contains("consults_per_turn"), "got: {message}");
        assert!(
            message.contains("escalate"),
            "it should say how to turn consult off: {message}"
        );
    }

    #[test]
    fn an_unknown_stuck_policy_is_a_parse_error() {
        let err = parse(
            r#"
            [[tier]]
            id = "local"
            kind = "openai"
            base_url = "http://localhost:1234/v1"
            on_stuck = "panic"
            "#,
        )
        .expect_err("an unknown policy must not be silently accepted");
        assert!(err.to_string().contains("not valid TOML"), "got: {err}");
    }

    #[test]
    fn parses_a_cli_tier_by_preset() {
        let config = parse(
            r#"
            [[tier]]
            id = "grok"
            kind = "cli"
            preset = "grok"
            model = "grok-4.6"
            "#,
        )
        .expect("cli tier with a preset should parse");
        assert_eq!(config.tiers[0].kind, TierKind::Cli);
        assert_eq!(config.tiers[0].display_name(), "grok");
    }

    #[test]
    fn display_name_prefers_name_over_id() {
        let config = parse(
            r#"
            [[tier]]
            id = "local"
            name = "Local (LM Studio)"
            kind = "openai"
            base_url = "http://localhost:1234/v1"
            "#,
        )
        .expect("tier with a name should parse");
        assert_eq!(config.tiers[0].display_name(), "Local (LM Studio)");
    }

    #[test]
    fn rejects_openai_tier_without_base_url() {
        let err = parse(
            r#"
            [[tier]]
            id = "local"
            kind = "openai"
            "#,
        )
        .expect_err("missing base_url must fail");
        assert!(
            err.to_string().contains("neither a base_url nor a preset"),
            "got: {err}"
        );
    }

    #[test]
    fn accepts_an_openai_tier_that_names_a_preset_instead_of_a_url() {
        let config = parse(
            r#"
            [[tier]]
            id = "local"
            kind = "openai"
            preset = "lmstudio"
            "#,
        )
        .expect("a preset is a valid alternative to a base_url");
        assert_eq!(config.tiers[0].preset.as_deref(), Some("lmstudio"));
    }

    #[test]
    fn rejects_base_url_without_a_scheme() {
        let err = parse(
            r#"
            [[tier]]
            id = "local"
            kind = "openai"
            base_url = "localhost:1234/v1"
            "#,
        )
        .expect_err("scheme-less base_url must fail");
        assert!(
            err.to_string().contains("not an http(s) address"),
            "got: {err}"
        );
    }

    #[test]
    fn rejects_cli_tier_without_bin_or_preset() {
        let err = parse(
            r#"
            [[tier]]
            id = "grok"
            kind = "cli"
            "#,
        )
        .expect_err("cli tier needs a bin or preset");
        assert!(
            err.to_string().contains("neither a preset nor a bin"),
            "got: {err}"
        );
    }

    #[test]
    fn rejects_duplicate_tier_ids() {
        let err = parse(
            r#"
            [[tier]]
            id = "local"
            kind = "openai"
            base_url = "http://localhost:1234/v1"

            [[tier]]
            id = "local"
            kind = "openai"
            base_url = "http://localhost:5678/v1"
            "#,
        )
        .expect_err("duplicate ids must fail");
        assert!(err.to_string().contains("unique"), "got: {err}");
    }

    #[test]
    fn rejects_zero_value_limits() {
        let err = parse(
            r#"
            [[tier]]
            id = "local"
            kind = "openai"
            base_url = "http://localhost:1234/v1"
            [tier.limits]
            max_repeat_run = 0
            "#,
        )
        .expect_err("max_repeat_run = 0 must fail");
        assert!(err.to_string().contains("max_repeat_run"), "got: {err}");
    }

    #[test]
    fn rejects_zero_idle_timeout() {
        let err = parse(
            r#"
            [[tier]]
            id = "local"
            kind = "openai"
            base_url = "http://localhost:1234/v1"
            [tier.limits]
            idle_timeout_ms = 0
            "#,
        )
        .expect_err("idle_timeout_ms = 0 must fail");
        assert!(err.to_string().contains("idle_timeout_ms"), "got: {err}");
    }

    #[test]
    fn rejects_an_unknown_schema() {
        let err = parse("schema = 99").expect_err("unknown schema must fail");
        assert!(err.to_string().contains("schema 99"), "got: {err}");
    }

    #[test]
    fn a_windows_path_in_single_quotes_parses() {
        // A literal TOML string takes backslashes as-is, which is the easy way
        // to write a Windows path.
        let config = parse(
            r#"
            [general]
            workspace = 'C:\Users\me\project'
            "#,
        )
        .expect("a literal string should accept backslashes");
        assert_eq!(config.general.workspace, r"C:\Users\me\project");
    }

    #[test]
    fn a_windows_path_in_double_quotes_fails_with_a_hint() {
        // `\U` reads as the start of a unicode escape, which is why this is the
        // error people will actually meet.
        let err = parse(
            r#"
            [general]
            workspace = "C:\Users\me\project"
            "#,
        )
        .expect_err("an unescaped backslash is not valid TOML");

        let message = err.to_string();
        assert!(message.contains("not valid TOML"), "got: {message}");
        assert!(
            message.contains("single quotes"),
            "the error should say how to fix it: {message}"
        );
    }

    #[test]
    fn a_backslash_before_a_letter_also_gets_the_hint() {
        // A different wording from the parser, and a different sentence from us.
        let err = parse(
            r#"
            [general]
            workspace = "C:\mystuff"
            "#,
        )
        .expect_err("an unescaped backslash is not valid TOML");
        assert!(err.to_string().contains("single quotes"), "got: {err}");
    }

    #[test]
    fn a_backslash_that_parses_silently_is_caught_as_a_control_character() {
        // `\x86` IS a valid escape, so this parses happily into a string holding
        // a control character. Left alone it surfaces much later as "file not
        // found", so it is rejected here with an explanation instead.
        let err = parse(
            r#"
            [general]
            workspace = "C:\x86"
            "#,
        )
        .expect_err("a control character in the workspace must be refused");

        let message = err.to_string();
        assert!(message.contains("control character"), "got: {message}");
        assert!(
            message.contains("single quotes"),
            "the error should say how to fix it: {message}"
        );
    }

    #[test]
    fn an_unrelated_toml_error_gets_no_path_hint() {
        // The advice is specific, so it should not appear on a plain syntax slip.
        let err = parse("[[tier]\nid = ").expect_err("bad toml must fail");
        assert!(!err.to_string().contains("single quotes"), "got: {err}");
    }

    #[test]
    fn reports_malformed_toml_with_the_path() {
        let err = parse("[[tier]\nid = ").expect_err("bad toml must fail");
        assert!(err.to_string().contains("test.toml"), "got: {err}");
        assert!(err.to_string().contains("not valid TOML"), "got: {err}");
    }

    #[test]
    fn explicit_missing_path_is_an_error() {
        let err = Config::load(Some(&PathBuf::from("/nonexistent/spill-config.toml")))
            .expect_err("explicit missing path must fail");
        assert!(err.to_string().contains("cannot read"), "got: {err}");
    }

    // ---- tier class and the timeouts it implies ---------------------------

    #[test]
    fn an_endpoint_on_this_machine_or_the_lan_is_local() {
        for endpoint in [
            "http://localhost:1234/v1",
            "http://localhost/v1",
            "http://127.0.0.1:1234/v1",
            // The whole 127/8 block is loopback, not just .0.1.
            "http://127.9.9.9:11434/v1",
            "http://[::1]:1234/v1",
            "http://0.0.0.0:8080/v1",
            "http://10.0.0.5:1234/v1",
            // 172.16.0.0/12 runs to 172.31.
            "http://172.16.0.9:1234/v1",
            "http://172.31.255.254:1234/v1",
            "http://192.168.1.50:1234/v1",
            "http://169.254.10.1/v1",
            "http://my-box.local:1234/v1",
            "http://host.docker.internal:1234/v1",
            // Defensive: config rejects a scheme-less base_url today, but the
            // classifier should not be the thing that gets that wrong.
            "localhost:1234/v1",
        ] {
            assert_eq!(
                TierClass::of_endpoint(endpoint),
                TierClass::Local,
                "{endpoint} should be local"
            );
        }
    }

    #[test]
    fn anything_reached_over_the_network_is_hosted() {
        for endpoint in [
            "https://openrouter.ai/api/v1",
            "https://api.x.ai/v1",
            "http://192.0.2.10:1234/v1",
            // Just outside the private /12 — the third octet decides.
            "http://172.32.0.9:1234/v1",
            "http://172.15.0.9:1234/v1",
            "http://11.0.0.5:1234/v1",
            "http://169.253.1.1/v1",
            // A bare hostname could resolve anywhere, so it is not assumed local.
            "http://my-server:1234/v1",
            "not a url at all",
            "",
        ] {
            assert_eq!(
                TierClass::of_endpoint(endpoint),
                TierClass::Hosted,
                "{endpoint:?} should be hosted"
            );
        }
    }

    #[test]
    fn a_urls_credentials_and_port_are_not_mistaken_for_the_host() {
        assert_eq!(
            TierClass::of_endpoint("http://user:pass@localhost:1234/v1"),
            TierClass::Local
        );
        assert_eq!(
            TierClass::of_endpoint("https://user:pass@openrouter.ai/api/v1"),
            TierClass::Hosted
        );
    }

    #[test]
    fn a_local_tier_is_patient_to_start_and_impatient_once_running() {
        // The two halves of "stop a runaway local model without false spills": a
        // 30B gets time to load its weights, and a server that goes quiet once it
        // is streaming is given up on sooner than a hosted one would be.
        let limits = TierClass::Local.default_limits();

        assert_eq!(limits.first_token_timeout_ms, 120_000);
        assert_eq!(limits.idle_timeout_ms, 30_000);
        assert!(
            limits.first_token_timeout_ms
                > TierClass::Hosted.default_limits().first_token_timeout_ms,
            "a local model must get more time to start than a hosted one"
        );
        assert!(
            limits.idle_timeout_ms < TierClass::Hosted.default_limits().idle_timeout_ms,
            "and less patience once it has started"
        );
    }

    #[test]
    fn a_tier_that_says_nothing_takes_its_class_defaults() {
        let overrides = LimitOverrides::default();

        assert_eq!(
            overrides.resolve(TierClass::Local),
            TierClass::Local.default_limits()
        );
        assert_eq!(
            overrides.resolve(TierClass::Hosted),
            Limits::default(),
            "the hosted profile is what every tier got before classes existed"
        );
    }

    #[test]
    fn one_written_value_does_not_drag_the_others_to_a_global_default() {
        // The case this design exists for: a local tier that sets only its idle
        // budget must keep the patient first-token budget its locality implies,
        // or the false spill it was trying to fix comes straight back.
        let overrides = LimitOverrides {
            idle_timeout_ms: Some(5_000),
            ..LimitOverrides::default()
        };
        let limits = overrides.resolve(TierClass::Local);

        assert_eq!(limits.idle_timeout_ms, 5_000, "what was written");
        assert_eq!(
            limits.first_token_timeout_ms, 120_000,
            "what was not written still follows the class, not a global 30s"
        );
    }

    #[test]
    fn a_written_timeout_wins_over_the_class_default() {
        let overrides = LimitOverrides {
            first_token_timeout_ms: Some(7_000),
            idle_timeout_ms: Some(8_000),
            max_repeat_run: Some(9),
        };
        let limits = overrides.resolve(TierClass::Hosted);

        assert_eq!(limits.first_token_timeout_ms, 7_000);
        assert_eq!(limits.idle_timeout_ms, 8_000);
        assert_eq!(limits.max_repeat_run, 9);
    }

    #[test]
    fn a_limits_block_writes_one_override_and_inherits_the_rest() {
        // A [tier.limits] block that sets two fields and leaves the timeouts
        // alone exercises the merge rather than a wholesale replacement: a field
        // the class provides and the block does not mention has to survive.
        let config = parse(
            r#"
            [[tier]]
            id = "local"
            kind = "openai"
            base_url = "http://127.0.0.1:1234/v1"
            [tier.limits]
            idle_timeout_ms = 45000
            max_repeat_run = 4
            "#,
        )
        .expect("valid");
        let limits = config.tiers[0].limits.resolve(TierClass::Local);

        assert_eq!(limits.idle_timeout_ms, 45_000, "the override applies");
        assert_eq!(
            limits.first_token_timeout_ms, 120_000,
            "and the local class's own first-token budget still gets through"
        );
        assert_eq!(limits.max_repeat_run, 4);
    }

    // ---- the shell rules, and writing one back ------------------------------

    #[test]
    fn the_shell_rules_default_to_the_read_only_set_and_can_be_emptied() {
        // The value is the list, so an absent key and an empty one mean different
        // things and both are honest.
        let config = parse("").expect("valid");
        assert_eq!(config.general.allow_shell, default_allow_shell());
        assert!(!config.general.allow_shell.is_empty());

        let emptied = parse("[general]\nallow_shell = []\n").expect("valid");
        assert!(
            emptied.general.allow_shell.is_empty(),
            "an empty list is how you ask about everything"
        );

        let chosen = parse("[general]\nallow_shell = [\"make\", \"git status\"]\n").expect("valid");
        assert_eq!(
            chosen.general.allow_shell,
            vec!["make".to_string(), "git status".to_string()]
        );
    }

    #[test]
    fn a_rule_this_build_cannot_match_is_refused_rather_than_ignored() {
        // A rule that cannot match would look like permission and behave like a
        // question, which is the one outcome worse than failing loudly.
        let error = parse("[general]\nallow_shell = [\"ls; rm -rf ~\"]\n").expect_err("refused");

        let message = error.to_string();
        assert!(message.contains("allow_shell"), "{message}");
        assert!(message.contains("cannot contain"), "{message}");
    }

    /// A configuration as a person would write it: comments, a general table, and
    /// tiers that have nothing to do with the rules being saved.
    const HAND_WRITTEN: &str = "\
# my spill config, edited by hand
schema = 1

[general]
workspace = \"~/code\"      # where the agent works
sticky_fallback = false

[[tier]]
id = \"local\"
kind = \"openai\"
base_url = \"http://localhost:1234/v1\"

# the one I spill to
[[tier]]
id = \"grok\"
kind = \"cli\"
preset = \"grok\"
";

    fn written(text: &str) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("config.toml");
        std::fs::write(&path, text).expect("write");
        (dir, path)
    }

    fn saved(path: &Path) -> String {
        std::fs::read_to_string(path).expect("read back")
    }

    #[test]
    fn saving_a_rule_keeps_every_other_byte_of_the_file() {
        // The whole reason this is a text edit and not a rewrite: a hand-written
        // configuration's comments are the user's, and a serializer would delete
        // every one of them. Asserted as exact equality, so "every other byte"
        // means it.
        let (_dir, path) = written(HAND_WRITTEN);
        let rules = vec!["git status".to_string(), "ls".to_string()];

        Config::save_allow(&path, &rules).expect("saved");

        let expected = HAND_WRITTEN.replacen(
            "[general]\n",
            "[general]\nallow_shell = [\"git status\", \"ls\"]\n",
            1,
        );
        assert_eq!(saved(&path), expected);
    }

    #[test]
    fn saving_again_replaces_the_line_rather_than_growing_the_file() {
        let (_dir, path) = written(HAND_WRITTEN);

        Config::save_allow(&path, &["ls".to_string()]).expect("saved");
        Config::save_allow(&path, &["make".to_string(), "rg".to_string()]).expect("saved again");

        let text = saved(&path);
        assert_eq!(
            text.matches("allow_shell").count(),
            1,
            "one line, replaced in place: {text}"
        );
        assert!(text.contains("allow_shell = [\"make\", \"rg\"]"), "{text}");
        assert!(
            !text.contains("\"ls\""),
            "the old value should be gone: {text}"
        );
    }

    #[test]
    fn a_saved_file_reads_back_as_the_rules_that_were_written() {
        let (_dir, path) = written(HAND_WRITTEN);
        let rules = vec!["git diff".to_string(), "cargo test".to_string()];

        Config::save_allow(&path, &rules).expect("saved");

        let reloaded = Config::load(Some(&path)).expect("still valid TOML");
        assert_eq!(reloaded.general.allow_shell, rules);
        // And the rest of the file still says what it said.
        assert_eq!(reloaded.general.workspace, "~/code");
        assert!(!reloaded.general.sticky_fallback);
        assert_eq!(reloaded.tiers.len(), 2);
    }

    #[test]
    fn the_line_endings_the_file_already_uses_are_kept() {
        // The same file checked out on Windows. A rewrite that normalised these
        // would show up in every diff the user has.
        let (_dir, path) = written(&HAND_WRITTEN.replace('\n', "\r\n"));

        Config::save_allow(&path, &["ls".to_string()]).expect("saved");

        let text = saved(&path);
        let expected = HAND_WRITTEN.replace('\n', "\r\n").replacen(
            "[general]\r\n",
            "[general]\r\nallow_shell = [\"ls\"]\r\n",
            1,
        );
        assert_eq!(text, expected);
    }

    #[test]
    fn saving_refuses_a_file_it_cannot_place_the_line_in() {
        // No [general] table to add to. Guessing would mean inventing a
        // configuration nobody wrote, so it says what to do instead.
        let (_dir, path) = written("schema = 1\n");

        let error = Config::save_allow(&path, &["ls".to_string()]).expect_err("refused");
        assert!(error.to_string().contains("[general]"), "{error}");
        assert_eq!(saved(&path), "schema = 1\n", "nothing was written");
    }

    #[test]
    fn saving_refuses_a_file_this_build_cannot_read_back() {
        // Writing a file the next start cannot parse would break spill for a
        // change that was supposed to be a convenience.
        let broken = "this is not toml\n";
        let (_dir, path) = written(broken);

        assert!(Config::save_allow(&path, &["ls".to_string()]).is_err());
        assert_eq!(saved(&path), broken, "nothing was written");
    }

    #[test]
    fn saving_refuses_a_rule_that_is_not_a_rule() {
        let (_dir, path) = written(HAND_WRITTEN);

        assert!(Config::save_allow(&path, &["ls | rm -rf ~".to_string()]).is_err());
        assert_eq!(saved(&path), HAND_WRITTEN, "nothing was written");
    }

    #[test]
    fn saving_refuses_a_file_that_is_not_there() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("nothing.toml");

        assert!(Config::save_allow(&path, &["ls".to_string()]).is_err());
        assert!(!path.exists(), "no file should have been created");
    }

    #[test]
    fn a_general_table_with_a_comment_on_it_is_still_found() {
        // The header is matched on its name, not on the line, so an explanation
        // beside it does not hide the table.
        let (_dir, path) = written("# top\n[general] # mine\nworkspace = \"~\"\n");

        Config::save_allow(&path, &["ls".to_string()]).expect("saved");
        assert_eq!(
            saved(&path),
            "# top\n[general] # mine\nallow_shell = [\"ls\"]\nworkspace = \"~\"\n"
        );
    }

    #[test]
    fn a_key_whose_name_merely_starts_with_allow_shell_is_left_alone() {
        // Matching on the key rather than on the text, so nothing else gets
        // overwritten by accident.
        let (_dir, path) = written("[general]\nallow_shell_extra = 1\nworkspace = \"~\"\n");

        Config::save_allow(&path, &["ls".to_string()]).expect("saved");
        let text = saved(&path);
        assert!(text.contains("allow_shell_extra = 1"), "{text}");
        assert!(text.contains("allow_shell = [\"ls\"]"), "{text}");
    }
}
