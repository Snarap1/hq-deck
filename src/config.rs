//! Command-line flags and the shared plugin configuration boundary.
//!
//! Flags override defaults; the positional
//! argument (if any) is the repo path, else the current directory.

use std::fmt;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::commit_template::BranchTemplate;

/// Resolved runtime configuration.
#[derive(Clone, Debug)]
pub struct Config {
    pub repo: PathBuf,
    pub poll: Duration,
    pub base: Option<String>,
    pub theme: Option<String>,
    /// `Some(false)` when `--wrap off` is passed; `None` keeps the default (wrap on).
    pub wrap: Option<bool>,
    /// The plugin config directory, resolved once at startup by [`resolve_config_dir`];
    /// every later config read rereads only the file inside it.
    pub plugin_config_dir: Option<PathBuf>,
}

impl Config {
    /// Parse `args` (the process arguments *after* argv\[0\]).
    ///
    /// Recognises `--poll <ms>` (min 200, default 2000), `--base <ref>`,
    /// `--theme <name>`, and `--wrap on|off`; the first non-flag token is the repo path.
    pub fn parse<I: IntoIterator<Item = String>>(args: I) -> Self {
        let mut repo: Option<PathBuf> = None;
        let mut poll_ms: u64 = 2000;
        let mut base: Option<String> = None;
        let mut theme: Option<String> = None;
        let mut wrap: Option<bool> = None;
        let mut it = args.into_iter();
        while let Some(arg) = it.next() {
            match arg.as_str() {
                "--poll" => {
                    if let Some(v) = it.next() {
                        poll_ms = v.parse().unwrap_or(poll_ms);
                    }
                }
                "--base" => base = it.next(),
                "--theme" => theme = it.next(),
                "--wrap" => wrap = it.next().map(|v| v != "off"),
                other if !other.starts_with('-') => repo = Some(PathBuf::from(other)),
                _ => {}
            }
        }
        let repo =
            repo.or_else(|| std::env::current_dir().ok()).unwrap_or_else(|| PathBuf::from("."));
        Self {
            repo,
            poll: Duration::from_millis(poll_ms.max(200)),
            base,
            theme,
            wrap,
            plugin_config_dir: None,
        }
    }

    /// Parse from the real process arguments.
    pub fn from_env() -> Self {
        Self::parse(std::env::args().skip(1))
    }
}

const PLUGIN_CONFIG_KEYS: [&str; 8] = [
    "theme",
    "default_scope",
    "navigator_position",
    "github_host",
    "gitlab_host",
    "editor",
    "keybindings",
    "commit_message",
];

/// `[commit_message]`'s keys, shared by the global config and a per-repo `.hq-deck.toml`
/// override (`commit_message_config`).
const COMMIT_MESSAGE_KEYS: [&str; 10] = [
    "generator",
    "provider",
    "model",
    "extra_args",
    "max_diff_bytes",
    "timeout_secs",
    "instructions",
    "instructions_file",
    "branch_pattern",
    "template",
];

/// The default prompt sent with the diff, unless overridden by `[commit_message].instructions`
/// or `.instructions_file` (draft §4.2). Transport-neutral: `claude` gets the diff on stdin,
/// `pi` in the prompt itself. Ported from `suggest.rs`.
const DEFAULT_COMMIT_INSTRUCTIONS: &str = "Write a git commit message for the provided diff: one imperative subject line under 72 characters, no quotes, no trailing period. Reply with ONLY the message line.";

/// Who writes the ✧ suggestion's summary line: the filename fallback, or one of the agent CLIs.
/// The fallback is the default - asking for a message costs one cheap `git diff --name-only`
/// and never waits on a model; `claude` and `pi` are the opt-ins. The branch template wraps
/// either line the same way.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CommitGenerator {
    #[default]
    None,
    Claude,
    Pi,
}

impl CommitGenerator {
    /// The config-file spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Pi => "pi",
            Self::None => "none",
        }
    }
}

/// The flags that make each CLI a one-shot text transform: `claude -p` is already quiet, while
/// `pi -p` would otherwise load sessions, tools, extensions, and MCP servers - none of which a
/// commit message needs, and tools in particular could touch the worktree.
fn default_extra_args(generator: CommitGenerator) -> &'static [&'static str] {
    match generator {
        CommitGenerator::Claude => &["--strict-mcp-config"],
        CommitGenerator::Pi => &[
            "--no-session",
            "--no-tools",
            "--no-extensions",
            "--no-skills",
            "--no-prompt-templates",
            "--no-context-files",
            "--no-mcp",
        ],
        CommitGenerator::None => &[],
    }
}

/// The AI commit-message generator's configuration. With `generator = "claude"` it runs
/// `claude -p [--model <model>] <extra_args…> <instructions>` and pipes the diff on stdin; with
/// `"pi"` it runs `pi -p [--provider <provider>] [--model <model>] <extra_args…>
/// <instructions + diff>` instead, since `pi -p` reads its prompt only from the arguments.
/// Either way the diff is capped at `max_diff_bytes` and the call is killed after
/// `timeout_secs` — see [`crate::commit_msg`]. Resolved from `[commit_message]` in the shared
/// plugin config, then overridden per repo by `.hq-deck.toml` (`commit_message_config`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommitMessageConfig {
    generator: CommitGenerator,
    /// `pi`'s `--provider`: the model namespace to search. `claude` has no such notion.
    provider: Option<String>,
    /// `None` means the generator's own default: `claude` falls back to `"haiku"`, `pi` to
    /// whatever model its own settings name.
    model: Option<String>,
    /// `None` means the generator's own default, so switching `generator` also switches the
    /// flags unless the user named their own.
    extra_args: Option<Vec<String>>,
    max_diff_bytes: usize,
    timeout_secs: u64,
    instructions: String,
    /// `branch_pattern` + `template`, which come together or not at all. Boxed: rarely set,
    /// and a compiled regex would otherwise weigh on every `PluginConfig` move.
    branch_template: Option<Box<BranchTemplate>>,
}

impl Default for CommitMessageConfig {
    fn default() -> Self {
        Self {
            generator: CommitGenerator::default(),
            provider: None,
            model: None,
            extra_args: None,
            max_diff_bytes: 16 * 1024,
            timeout_secs: 60,
            instructions: DEFAULT_COMMIT_INSTRUCTIONS.to_owned(),
            branch_template: None,
        }
    }
}

impl CommitMessageConfig {
    pub fn generator(&self) -> CommitGenerator {
        self.generator
    }

    /// Whether the summary line comes from the model rather than the filename fallback.
    pub fn uses_model(&self) -> bool {
        self.generator != CommitGenerator::None
    }

    /// The `--model` value: the configured one, else `"haiku"` for `claude`, else `None` so
    /// `pi` uses the model its own settings already picked.
    pub fn model(&self) -> Option<&str> {
        match (&self.model, self.generator) {
            (Some(model), _) => Some(model),
            (None, CommitGenerator::Claude) => Some("haiku"),
            (None, _) => None,
        }
    }

    /// `pi`'s `--provider`; `None` leaves the provider to the model's `provider/model` spelling
    /// or to pi's own default.
    pub fn provider(&self) -> Option<&str> {
        self.provider.as_deref()
    }

    /// The flags the chosen CLI receives before the prompt: the user's `extra_args` when set,
    /// else the generator's default.
    pub fn extra_args(&self) -> Vec<String> {
        match &self.extra_args {
            Some(args) => args.clone(),
            None => {
                default_extra_args(self.generator).iter().map(|arg| (*arg).to_owned()).collect()
            }
        }
    }

    pub fn max_diff_bytes(&self) -> usize {
        self.max_diff_bytes
    }

    pub fn timeout(&self) -> Duration {
        Duration::from_secs(self.timeout_secs)
    }

    pub fn instructions(&self) -> &str {
        &self.instructions
    }

    pub fn branch_template(&self) -> Option<&BranchTemplate> {
        self.branch_template.as_deref()
    }

    #[cfg(test)]
    pub(crate) fn for_test(
        model: &str,
        extra_args: &[&str],
        max_diff_bytes: usize,
        timeout_secs: u64,
        instructions: &str,
    ) -> Self {
        Self {
            generator: CommitGenerator::Claude,
            provider: None,
            model: Some(model.to_owned()),
            extra_args: Some(extra_args.iter().map(|s| (*s).to_owned()).collect()),
            max_diff_bytes,
            timeout_secs,
            instructions: instructions.to_owned(),
            branch_template: None,
        }
    }
}

/// Where the navigator sits around the read pane.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum NavigatorPosition {
    #[default]
    Right,
    Bottom,
    Left,
    Top,
}

impl NavigatorPosition {
    /// The config-file spelling used in normalized output.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Right => "right",
            Self::Bottom => "bottom",
            Self::Left => "left",
            Self::Top => "top",
        }
    }

    /// The `p` action's clockwise sequence around the read pane.
    #[must_use]
    pub fn clockwise(self) -> Self {
        match self {
            Self::Right => Self::Bottom,
            Self::Bottom => Self::Left,
            Self::Left => Self::Top,
            Self::Top => Self::Right,
        }
    }

    /// Whether this position divides body rows instead of columns.
    pub fn stacked(self) -> bool {
        matches!(self, Self::Top | Self::Bottom)
    }
}

/// One validated snapshot of `config.toml` in the resolved config directory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PluginConfig {
    theme: String,
    default_scope: crate::model::Scope,
    navigator_position: NavigatorPosition,
    github_host: Option<String>,
    gitlab_host: Option<String>,
    editor: Option<String>,
    keymap: crate::keymap::Keymap,
    commit_message: CommitMessageConfig,
}

impl Default for PluginConfig {
    fn default() -> Self {
        Self {
            theme: crate::theme::DEFAULT.to_owned(),
            default_scope: crate::model::Scope::Uncommitted,
            navigator_position: NavigatorPosition::Right,
            github_host: None,
            gitlab_host: None,
            editor: None,
            keymap: crate::keymap::Keymap::default(),
            commit_message: CommitMessageConfig::default(),
        }
    }
}

impl PluginConfig {
    pub fn theme(&self) -> &str {
        &self.theme
    }

    /// The scope a fresh reviewr pane is built with — startup and config recovery. A reread never
    /// switches a running pane's scope.
    pub fn default_scope(&self) -> crate::model::Scope {
        self.default_scope
    }

    pub fn navigator_position(&self) -> NavigatorPosition {
        self.navigator_position
    }

    pub fn github_host(&self) -> Option<&str> {
        self.github_host.as_deref()
    }

    pub fn gitlab_host(&self) -> Option<&str> {
        self.gitlab_host.as_deref()
    }

    /// The forge host set one fetch resolves remotes against.
    pub fn forge_hosts(&self) -> crate::git::ForgeHosts<'_> {
        crate::git::ForgeHosts { github: self.github_host(), gitlab: self.gitlab_host() }
    }

    /// The editor command template, `{file}` and `{line}` substituted.
    pub fn editor(&self) -> Option<&str> {
        self.editor.as_deref()
    }

    /// The resolved keymap: the defaults with this snapshot's `[keybindings]` applied.
    pub fn keymap(&self) -> &crate::keymap::Keymap {
        &self.keymap
    }

    /// The `[commit_message]` section — the base a per-repo `.hq-deck.toml` overrides
    /// (`commit_message_config`).
    pub fn commit_message(&self) -> &CommitMessageConfig {
        &self.commit_message
    }

    /// Stable machine-readable output consumed by the shell entry points.
    pub fn to_json(&self) -> serde_json::Value {
        let keybindings: serde_json::Map<String, serde_json::Value> = self
            .keymap
            .bindings()
            .iter()
            .map(|(action, keys)| {
                let keys: Vec<String> = keys.iter().map(|k| k.config_str()).collect();
                (action.name().to_owned(), serde_json::json!(keys))
            })
            .collect();
        serde_json::json!({
            "theme": self.theme,
            "default_scope": self.default_scope.name(),
            "navigator_position": self.navigator_position.as_str(),
            "github_host": self.github_host,
            "gitlab_host": self.gitlab_host,
            "editor": self.editor,
            "keybindings": keybindings,
            "commit_message": {
                "generator": self.commit_message.generator.as_str(),
                "provider": self.commit_message.provider,
                "model": self.commit_message.model(),
                "extra_args": self.commit_message.extra_args(),
                "max_diff_bytes": self.commit_message.max_diff_bytes,
                "timeout_secs": self.commit_message.timeout_secs,
                "instructions": self.commit_message.instructions,
                "branch_pattern": self.commit_message.branch_template().map(BranchTemplate::pattern),
                "template": self.commit_message.branch_template().map(BranchTemplate::template),
            },
        })
    }
}

/// A whole-file configuration failure. It keeps the path in the value so every entry point can
/// show the same actionable diagnostic.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PluginConfigError {
    path: PathBuf,
    detail: String,
}

impl PluginConfigError {
    fn new(path: &Path, detail: impl Into<String>) -> Self {
        Self { path: path.to_owned(), detail: detail.into() }
    }
}

impl fmt::Display for PluginConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "config {}: {}", self.path.display(), self.detail)
    }
}

impl std::error::Error for PluginConfigError {}

/// The config directory, resolved once at an entrypoint's startup:
/// `$HQ_DECK_CONFIG_DIR` when set, else `hq-deck` under the platform config directory
/// (`$XDG_CONFIG_HOME`, else `~/.config`), else none - and none reads no config file.
pub fn resolve_config_dir() -> Option<PathBuf> {
    config_dir_from(std::env::var_os("HQ_DECK_CONFIG_DIR"), dirs::config_dir())
}

/// The resolution rule behind [`resolve_config_dir`], split out so tests can inject both
/// inputs. An empty value names no directory on either branch - otherwise an empty env var
/// would read `./config.toml` from the repo under review and block the pane on it.
fn config_dir_from(env: Option<std::ffi::OsString>, base: Option<PathBuf>) -> Option<PathBuf> {
    env.filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
        .or_else(|| base.filter(|dir| !dir.as_os_str().is_empty()).map(|dir| dir.join("hq-deck")))
}

/// Read one plugin config snapshot from the resolved config directory. No directory reads no
/// config file, which is the missing-file outcome and uses every default.
pub fn plugin_config(dir: Option<&Path>) -> Result<PluginConfig, PluginConfigError> {
    match dir {
        Some(dir) => plugin_config_in(dir),
        None => Ok(PluginConfig::default()),
    }
}

/// Read one plugin config snapshot from `<dir>/config.toml`.
pub fn plugin_config_in(dir: impl AsRef<Path>) -> Result<PluginConfig, PluginConfigError> {
    parse_plugin_config(&dir.as_ref().join("config.toml"))
}

fn parse_plugin_config(path: &Path) -> Result<PluginConfig, PluginConfigError> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(PluginConfig::default()),
        Err(error) => {
            return Err(PluginConfigError::new(path, format!("read failed: {error}")));
        }
    };
    let table: toml::Table = text.parse().map_err(|error: toml::de::Error| {
        PluginConfigError::new(path, format!("syntax error: {}", error.message()))
    })?;
    if let Some(key) = table.keys().find(|key| !PLUGIN_CONFIG_KEYS.contains(&key.as_str())) {
        return Err(unknown_key_error(path, key, &PLUGIN_CONFIG_KEYS.join(", ")));
    }

    let mut config = PluginConfig::default();
    if let Some(value) = table.get("theme") {
        let theme = string_value(path, "theme", value, "a built-in theme name")?;
        if !crate::theme::is_known(theme) {
            return Err(PluginConfigError::new(
                path,
                format!("invalid value for `theme`: {theme:?}; expected a built-in theme name"),
            ));
        }
        theme.clone_into(&mut config.theme);
    }
    if let Some(value) = table.get("default_scope") {
        config.default_scope = match string_value(
            path,
            "default_scope",
            value,
            "one of uncommitted, branch, last-turn",
        )? {
            "uncommitted" => crate::model::Scope::Uncommitted,
            "branch" => crate::model::Scope::Branch,
            "last-turn" => crate::model::Scope::LastTurn,
            // `commits` needs a pick the pane does not yet hold, so it is not a start scope
            // and falls to the error.
            _ => {
                return Err(value_error(
                    path,
                    "default_scope",
                    "one of uncommitted, branch, last-turn",
                ));
            }
        };
    }
    if let Some(value) = table.get("navigator_position") {
        config.navigator_position = match string_value(
            path,
            "navigator_position",
            value,
            "one of right, bottom, left, top",
        )? {
            "right" => NavigatorPosition::Right,
            "bottom" => NavigatorPosition::Bottom,
            "left" => NavigatorPosition::Left,
            "top" => NavigatorPosition::Top,
            _ => {
                return Err(value_error(
                    path,
                    "navigator_position",
                    "one of right, bottom, left, top",
                ));
            }
        };
    }
    if let Some(value) = table.get("github_host") {
        config.github_host = Some(parse_forge_host(path, "github_host", value)?);
    }
    if let Some(value) = table.get("gitlab_host") {
        config.gitlab_host = Some(parse_forge_host(path, "gitlab_host", value)?);
    }
    if let Some(value) = table.get("editor") {
        let command = value
            .as_str()
            .filter(|c| !c.trim().is_empty())
            .ok_or_else(|| value_error(path, "editor", "a non-empty command"))?;
        // `{file}` and `{line}` are the whole grammar, so a typo for one of them would
        // otherwise reach the editor as a literal word and open a file named after the typo
        if let Some(unknown) = unknown_placeholder(command) {
            return Err(value_error(
                path,
                "editor",
                &format!("`{{file}}` and `{{line}}` as the only placeholders, not `{unknown}`"),
            ));
        }
        config.editor = Some(command.to_owned());
    }
    // A hostname is recognized by at most one forge; a cross-key collision is an invalid
    // value under CFG-WHOLE-FILE. Scanned as a set so a new key joins by
    // being listed, in the parse order above: the later key's error names the earlier owner.
    let host_keys = [("github_host", &config.github_host), ("gitlab_host", &config.gitlab_host)];
    for (index, (key, value)) in host_keys.iter().enumerate() {
        let Some(value) = value else { continue };
        if let Some((owner, _)) =
            host_keys[..index].iter().find(|(_, earlier)| earlier.as_ref() == Some(value))
        {
            return Err(PluginConfigError::new(
                path,
                format!(
                    "invalid value for `{key}`; expected a hostname no other forge recognizes, but {value:?} is already `{owner}`"
                ),
            ));
        }
    }
    if let Some(value) = table.get("keybindings") {
        config.keymap = parse_keybindings(path, value)?;
    }
    if let Some(value) = table.get("commit_message") {
        let base_dir = path.parent().unwrap_or(Path::new("."));
        config.commit_message =
            apply_commit_message_table(path, value, base_dir, CommitMessageConfig::default())?;
    }
    Ok(config)
}

/// Apply `[commit_message]` on top of `base` — only the keys present in `value` change; every
/// omitted key keeps `base`'s value. Used both for the global `config.toml` (`base` is the
/// built-in default) and for a per-repo `.hq-deck.toml` override (`base` is the resolved
/// global section, `commit_message_config`). `base_dir` resolves a relative
/// `instructions_file`: the directory holding `config.toml` for the global section, the repo
/// root for the override.
fn apply_commit_message_table(
    path: &Path,
    value: &toml::Value,
    base_dir: &Path,
    mut config: CommitMessageConfig,
) -> Result<CommitMessageConfig, PluginConfigError> {
    let Some(table) = value.as_table() else {
        return Err(value_error(path, "commit_message", "a table"));
    };
    if let Some(key) = table.keys().find(|key| !COMMIT_MESSAGE_KEYS.contains(&key.as_str())) {
        return Err(unknown_key_error(
            path,
            &format!("commit_message.{key}"),
            &COMMIT_MESSAGE_KEYS.join(", "),
        ));
    }
    if let Some(value) = table.get("generator") {
        let expected = "one of claude, pi, none";
        let generator = string_value(path, "commit_message.generator", value, expected)?;
        config.generator = match generator {
            "claude" => CommitGenerator::Claude,
            "pi" => CommitGenerator::Pi,
            "none" => CommitGenerator::None,
            other => {
                return Err(PluginConfigError::new(
                    path,
                    format!(
                        "invalid value for `commit_message.generator`: {other:?}; expected {expected}"
                    ),
                ));
            }
        };
    }
    if let Some(value) = table.get("provider") {
        let expected = "a non-empty provider name";
        let provider = string_value(path, "commit_message.provider", value, expected)?;
        if provider.trim().is_empty() {
            return Err(value_error(path, "commit_message.provider", expected));
        }
        config.provider = Some(provider.to_owned());
    }
    if let Some(value) = table.get("model") {
        let model = string_value(path, "commit_message.model", value, "a non-empty model name")?;
        if model.trim().is_empty() {
            return Err(value_error(path, "commit_message.model", "a non-empty model name"));
        }
        config.model = Some(model.to_owned());
    }
    if let Some(value) = table.get("extra_args") {
        let expected = "an array of strings";
        let Some(items) = value.as_array() else {
            return Err(value_error(path, "commit_message.extra_args", expected));
        };
        let mut args = Vec::with_capacity(items.len());
        for item in items {
            let Some(s) = item.as_str() else {
                return Err(value_error(path, "commit_message.extra_args", expected));
            };
            args.push(s.to_owned());
        }
        config.extra_args = Some(args);
    }
    if let Some(value) = table.get("max_diff_bytes") {
        let n = positive_integer(path, "commit_message.max_diff_bytes", value)?;
        config.max_diff_bytes = usize::try_from(n).map_err(|_| {
            value_error(path, "commit_message.max_diff_bytes", "a positive integer")
        })?;
    }
    if let Some(value) = table.get("timeout_secs") {
        config.timeout_secs = positive_integer(path, "commit_message.timeout_secs", value)?;
    }
    let instructions = table.get("instructions");
    let instructions_file = table.get("instructions_file");
    if instructions.is_some() && instructions_file.is_some() {
        return Err(PluginConfigError::new(
            path,
            "invalid value for `commit_message`: expected at most one of `instructions` or `instructions_file`, not both",
        ));
    }
    if let Some(value) = instructions {
        let text = string_value(path, "commit_message.instructions", value, "a non-empty prompt")?;
        if text.trim().is_empty() {
            return Err(value_error(path, "commit_message.instructions", "a non-empty prompt"));
        }
        text.clone_into(&mut config.instructions);
    }
    if let Some(value) = instructions_file {
        let expected = "a path to a non-empty prompt file";
        let rel = string_value(path, "commit_message.instructions_file", value, expected)?;
        let file_path = base_dir.join(rel);
        let text = std::fs::read_to_string(&file_path).map_err(|error| {
            PluginConfigError::new(
                path,
                format!(
                    "invalid value for `commit_message.instructions_file`: {}: read failed: {error}",
                    file_path.display()
                ),
            )
        })?;
        let text = text.trim();
        if text.is_empty() {
            return Err(value_error(path, "commit_message.instructions_file", expected));
        }
        text.clone_into(&mut config.instructions);
    }
    apply_provider_choice(path, &config)?;
    apply_branch_template(path, table, &mut config)?;
    Ok(config)
}

/// `provider` names the namespace `model` is looked up in, which only `pi` has; it is also
/// useless without a model. Validated after the merge, so a global `provider` with a repo's
/// `generator`/`model` is judged as the pair the app will actually run.
fn apply_provider_choice(
    path: &Path,
    config: &CommitMessageConfig,
) -> Result<(), PluginConfigError> {
    if config.provider.is_none() {
        return Ok(());
    }
    if config.generator == CommitGenerator::Claude {
        return Err(PluginConfigError::new(
            path,
            "invalid value for `commit_message.provider`: only `commit_message.generator = \"pi\"` has a provider",
        ));
    }
    if config.model.is_none() {
        return Err(PluginConfigError::new(
            path,
            "invalid value for `commit_message.provider`: `commit_message.model` must be set with it",
        ));
    }
    Ok(())
}

/// `branch_pattern` and `template` merge per key over `config`'s pair like every other key,
/// then must still come together: a repo override naming only `template` recompiles it against
/// the global `branch_pattern`, and a pair with one side missing after the merge is invalid.
fn apply_branch_template(
    path: &Path,
    table: &toml::Table,
    config: &mut CommitMessageConfig,
) -> Result<(), PluginConfigError> {
    let pattern = table.get("branch_pattern");
    let template = table.get("template");
    if pattern.is_none() && template.is_none() {
        return Ok(());
    }
    let current = config.branch_template.as_deref();
    let pattern = match pattern {
        Some(value) => Some(string_value(path, "commit_message.branch_pattern", value, "a regex")?),
        None => current.map(BranchTemplate::pattern),
    };
    let template = match template {
        Some(value) => Some(string_value(path, "commit_message.template", value, "a string")?),
        None => current.map(BranchTemplate::template),
    };
    let (Some(pattern), Some(template)) = (pattern, template) else {
        return Err(PluginConfigError::new(
            path,
            "invalid value for `commit_message`: expected `branch_pattern` and `template` together, not one alone",
        ));
    };
    config.branch_template =
        Some(Box::new(BranchTemplate::parse(pattern, template).map_err(|error| {
            PluginConfigError::new(
                path,
                format!("invalid value for `commit_message.{}`: {}", error.key, error.detail),
            )
        })?));
    Ok(())
}

/// A TOML integer strictly greater than zero — `max_diff_bytes` and `timeout_secs` share this
/// grammar; neither means anything at zero or negative.
fn positive_integer(path: &Path, key: &str, value: &toml::Value) -> Result<u64, PluginConfigError> {
    let expected = "a positive integer";
    let n = value.as_integer().ok_or_else(|| value_error(path, key, expected))?;
    if n <= 0 {
        return Err(value_error(path, key, expected));
    }
    Ok(u64::try_from(n).expect("checked positive above"))
}

/// `.hq-deck.toml` in the repo root overrides `[commit_message]` per repo (draft §4.2, plan
/// M5 step 4) — a model or prompt tuned for one codebase without touching the shared
/// `$HERDR_PLUGIN_CONFIG_DIR/config.toml`. A missing file keeps `plugin`'s section unchanged; a
/// present but invalid one is reported rather than silently ignored, same `CFG-WHOLE-FILE` shape
/// as the global config — but scoped to this one section, so the caller decides how to degrade
/// (M5 note: this file is read only when a suggestion is requested, not gated into the
/// per-frame recovery screen the way `config.toml` is — a stray typo here should not block the
/// rest of the pane's review work).
pub fn commit_message_config(
    plugin: &PluginConfig,
    repo: &Path,
) -> Result<CommitMessageConfig, PluginConfigError> {
    let path = repo.join(".hq-deck.toml");
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == ErrorKind::NotFound => {
            return Ok(plugin.commit_message.clone());
        }
        Err(error) => return Err(PluginConfigError::new(&path, format!("read failed: {error}"))),
    };
    let table: toml::Table = text.parse().map_err(|error: toml::de::Error| {
        PluginConfigError::new(&path, format!("syntax error: {}", error.message()))
    })?;
    if let Some(key) = table.keys().find(|key| key.as_str() != "commit_message") {
        return Err(unknown_key_error(&path, key, "commit_message"));
    }
    match table.get("commit_message") {
        Some(value) => {
            apply_commit_message_table(&path, value, repo, plugin.commit_message.clone())
        }
        None => Ok(plugin.commit_message.clone()),
    }
}

/// One `[keybindings]` key string → a [`Key`](crate::keymap::Key): a bare character or a
/// named key, alone or behind a `ctrl+`/`alt+` prefix. The character is
/// one visible cell — a positive display width also rejects the zero-width class `is_control`
/// misses (format chars, combining marks).
fn parse_key(text: &str) -> Option<crate::keymap::Key> {
    use crate::keymap::KeyCode;
    let (ctrl, alt, rest) = if let Some(rest) = text.strip_prefix("ctrl+") {
        (true, false, rest)
    } else if let Some(rest) = text.strip_prefix("alt+") {
        (false, true, rest)
    } else {
        (false, false, text)
    };
    if let Some(code) = KeyCode::by_name(rest) {
        return Some(crate::keymap::Key { ctrl, alt, code });
    }
    let mut it = rest.chars();
    match (it.next(), it.next()) {
        (Some(ch), None)
            if !ch.is_whitespace()
                && unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0) > 0 =>
        {
            Some(crate::keymap::Key { ctrl, alt, code: KeyCode::Char(ch) })
        }
        _ => None,
    }
}

/// Parse and resolve the `[keybindings]` table:
/// action names from the keymap table in, each bound to a non-empty array of
/// keys, a bare character or a `ctrl+`/`alt+` chord.
fn parse_keybindings(
    path: &Path,
    value: &toml::Value,
) -> Result<crate::keymap::Keymap, PluginConfigError> {
    use crate::keymap::{Action, Keymap};
    let Some(entries) = value.as_table() else {
        return Err(value_error(path, "keybindings", "a table of action bindings"));
    };
    let mut overrides = Vec::with_capacity(entries.len());
    let mut names_by_action = Vec::with_capacity(entries.len());
    // Loop-invariant, and this parse runs per frame (`CFG-*` snapshots): build it once.
    let expected = format!(
        "a non-empty array of keys, each a character or a named key ({}), alone or behind ctrl+/alt+",
        crate::keymap::KeyCode::names().collect::<Vec<_>>().join(", ")
    );
    for (name, keys) in entries {
        let Some(action) = Action::by_config_name(name) else {
            return Err(unknown_key_error(
                path,
                &format!("keybindings.{name}"),
                &Action::names().collect::<Vec<_>>().join(", "),
            ));
        };
        if let Some((_, first_name)) =
            names_by_action.iter().find(|(bound, _): &&(Action, &str)| *bound == action)
        {
            return Err(PluginConfigError::new(
                path,
                format!(
                    "invalid value for `keybindings`: `{first_name}` and `{name}` name the same action"
                ),
            ));
        }
        names_by_action.push((action, name.as_str()));
        let entry_key = format!("keybindings.{name}");
        let expected = expected.as_str();
        let Some(values) = keys.as_array() else {
            return Err(value_error(path, &entry_key, expected));
        };
        if values.is_empty() {
            return Err(value_error(path, &entry_key, expected));
        }
        let mut keys = Vec::with_capacity(values.len());
        for value in values {
            let Some(text) = value.as_str() else {
                return Err(value_error(path, &entry_key, expected));
            };
            match parse_key(text) {
                Some(key) => keys.push(key),
                None => return Err(value_error(path, &entry_key, expected)),
            }
        }
        overrides.push((action, keys));
    }
    Keymap::resolve(&overrides).map_err(|detail| {
        PluginConfigError::new(path, format!("invalid value for `keybindings`: {detail}"))
    })
}

fn string_value<'a>(
    path: &Path,
    key: &str,
    value: &'a toml::Value,
    expected: &str,
) -> Result<&'a str, PluginConfigError> {
    value.as_str().ok_or_else(|| value_error(path, key, expected))
}

fn value_error(path: &Path, key: &str, expected: &str) -> PluginConfigError {
    PluginConfigError::new(path, format!("invalid value for `{key}`; expected {expected}"))
}

/// The one `CFG-WHOLE-FILE` unknown-key grammar, shared by the top-level table and `[keybindings]`.
fn unknown_key_error(path: &Path, key: &str, options: &str) -> PluginConfigError {
    PluginConfigError::new(path, format!("unknown key {key:?}; expected one of {options}"))
}

/// The first `{` in `command` that opens neither `{file}` nor `{line}`.
///
/// A brace that closes nothing opens nothing either: `code {fil` would otherwise reach the
/// editor as the literal argument `{fil`, which is the typo this rule exists to catch
fn unknown_placeholder(command: &str) -> Option<String> {
    let mut rest = command;
    while let Some(at) = rest.find('{') {
        rest = &rest[at + 1..];
        let Some(tail) = rest.strip_prefix("file}").or_else(|| rest.strip_prefix("line}")) else {
            // Name what was typed, stopping at its close or at whatever ended it.
            let end = rest.find(['{', '}']).unwrap_or(rest.len());
            let closed = rest[end..].starts_with('}');
            return Some(format!("{{{}{}", &rest[..end], if closed { "}" } else { "" }));
        };
        rest = tail;
    }
    None
}

/// Parse one self-hosted forge key: a bare hostname naming no built-in forge host — a
/// hostname is recognized by at most one forge. The built-in set has
/// one authority, `git::forge_for_host`, asked here with no self-hosted keys.
fn parse_forge_host(
    path: &Path,
    key: &str,
    value: &toml::Value,
) -> Result<String, PluginConfigError> {
    let expected = "a bare hostname outside the built-in forge hosts";
    let host = string_value(path, key, value, expected)?;
    let lower = host.to_ascii_lowercase();
    let built_in = crate::git::forge_for_host(&lower, &crate::git::ForgeHosts::default());
    if !valid_host_syntax(host) || built_in.is_some() {
        return Err(value_error(path, key, expected));
    }
    Ok(lower)
}

/// The bare ASCII DNS-name grammar shared by configured and selected canonical hosts.
pub(crate) fn valid_host_syntax(host: &str) -> bool {
    if host.len() > 253 {
        return false;
    }
    let mut labels = host.split('.').peekable();
    if labels.peek().is_none() {
        return false;
    }
    labels.all(|label| {
        !label.is_empty()
            && label.len() <= 63
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
    })
}

/// Print the normalized configuration as JSON (`--print-config`), for checking what a
/// `config.toml` resolves to without starting the UI.
pub fn print_plugin_config() -> Result<(), PluginConfigError> {
    crate::log::init();
    let dir = resolve_config_dir();
    println!("{}", plugin_config(dir.as_deref())?.to_json());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{Config, NavigatorPosition, PluginConfig};
    use crate::keymap::KeyCode;
    use crate::model::Scope;
    use std::time::Duration;

    fn parse(args: &[&str]) -> Config {
        Config::parse(args.iter().map(|s| (*s).to_string()))
    }

    #[test]
    fn defaults_when_no_args() {
        let c = parse(&[]);
        assert_eq!(c.poll, Duration::from_secs(2));
        assert_eq!(c.base, None);
    }

    #[test]
    fn flags_and_positional_repo() {
        let c = parse(&["--poll", "500", "--base", "origin/dev", "/tmp/work"]);
        assert_eq!(c.poll, Duration::from_millis(500));
        assert_eq!(c.base.as_deref(), Some("origin/dev"));
        assert_eq!(c.repo.to_str(), Some("/tmp/work"));
    }

    #[test]
    fn poll_has_a_floor() {
        assert_eq!(parse(&["--poll", "10"]).poll, Duration::from_millis(200));
        assert_eq!(parse(&["--poll", "garbage"]).poll, Duration::from_secs(2));
    }

    #[test]
    fn config_dir_prefers_the_env_and_falls_back_to_the_platform_dir() {
        use std::path::PathBuf;
        let base = || Some(PathBuf::from("/home/u/.config"));
        assert_eq!(
            super::config_dir_from(Some("/tmp/cfg".into()), base()),
            Some("/tmp/cfg".into())
        );
        assert_eq!(super::config_dir_from(None, base()), Some("/home/u/.config/hq-deck".into()));
        // An empty env value names no directory and falls through the same way.
        assert_eq!(
            super::config_dir_from(Some("".into()), base()),
            Some("/home/u/.config/hq-deck".into())
        );
        // An empty base names no directory either - `PathBuf::from("")` would read
        // `./config.toml` from the repo under review.
        assert_eq!(super::config_dir_from(None, Some(PathBuf::new())), None);
        assert_eq!(super::config_dir_from(None, None), None);
    }

    #[test]
    fn no_config_directory_reads_no_file_and_uses_defaults() {
        assert_eq!(super::plugin_config(None).unwrap(), PluginConfig::default());
    }

    #[test]
    fn missing_file_uses_all_defaults() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(super::plugin_config_in(dir.path()).unwrap(), PluginConfig::default());
    }

    #[test]
    fn omitted_keys_keep_their_defaults() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("config.toml"), "theme = \"gruvbox\"\n").unwrap();
        let config = super::plugin_config_in(dir.path()).unwrap();
        assert_eq!(config.theme(), "gruvbox");
        assert_eq!(config.default_scope(), Scope::Uncommitted);
        assert_eq!(config.navigator_position(), NavigatorPosition::Right);
        assert_eq!(config.github_host(), None);
    }

    #[test]
    fn reads_complete_valid_file_as_one_value() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("config.toml"),
            concat!(
                "theme = \"tokyo-night\"\n",
                "default_scope = \"last-turn\"\n",
                "navigator_position = \"bottom\"\n",
                "github_host = \"GitHub.Example.COM\"\n",
            ),
        )
        .unwrap();
        let config = super::plugin_config_in(dir.path()).unwrap();
        assert_eq!(config.theme(), "tokyo-night");
        assert_eq!(config.default_scope(), Scope::LastTurn);
        assert_eq!(config.navigator_position(), NavigatorPosition::Bottom);
        assert_eq!(config.github_host(), Some("github.example.com"));
    }

    #[test]
    fn the_editor_key_carries_its_whole_command_and_reaches_the_resolved_json() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "editor = \"code -g {file}:{line}\"\n").unwrap();
        let config = super::plugin_config_in(dir.path()).unwrap();
        assert_eq!(config.editor(), Some("code -g {file}:{line}"));

        assert_eq!(config.to_json()["editor"], "code -g {file}:{line}");

        // A value naming no placeholder is valid: the path is appended to it
        // A tightening that demanded `{file}` would block the whole file
        // for anyone who spelled their editor the short way.
        for value in ["vim", "myed --at {line}"] {
            std::fs::write(&path, format!("editor = \"{value}\"\n")).unwrap();
            let config = super::plugin_config_in(dir.path()).expect(value);
            assert_eq!(config.editor(), Some(value));
        }

        // Unset, the key resolves to null and the environment supplies the editor instead
        std::fs::write(&path, "theme = \"tokyo-night\"\n").unwrap();
        let config = super::plugin_config_in(dir.path()).unwrap();
        assert_eq!(config.editor(), None);
        assert!(config.to_json()["editor"].is_null());
    }

    #[test]
    fn unknown_key_and_syntax_error_fail_the_whole_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "theme = \"gruvbox\"\npoll = 500\n").unwrap();
        let error = super::plugin_config_in(dir.path()).unwrap_err().to_string();
        assert!(error.contains(path.to_str().unwrap()));
        assert!(error.contains("unknown key \"poll\""));

        // The retired `base_branches` key fails like any unknown key: the base is a picked,
        // per-repo choice now, never configuration.
        std::fs::write(&path, "base_branches = [\"dev\"]\n").unwrap();
        let error = super::plugin_config_in(dir.path()).unwrap_err().to_string();
        assert!(error.contains("unknown key \"base_branches\""));

        std::fs::write(&path, "theme = [\n").unwrap();
        assert!(
            super::plugin_config_in(dir.path()).unwrap_err().to_string().contains("syntax error")
        );
    }

    #[test]
    fn every_invalid_value_fails_instead_of_falling_back() {
        let cases = [
            ("theme = \"unknown\"\n", "`theme`"),
            ("default_scope = \"weekly\"\n", "`default_scope`"),
            ("default_scope = \"last turn\"\n", "`default_scope`"),
            // `commits` is never a start scope: the pane holds no pick yet.
            ("default_scope = \"commits\"\n", "`default_scope`"),
            ("navigator_position = \"center\"\n", "`navigator_position`"),
            ("github_host = \"https://github.example.com\"\n", "`github_host`"),
            ("editor = \"\"\n", "`editor`"),
            ("editor = \"   \"\n", "`editor`"),
            ("editor = 42\n", "`editor`"),
            ("editor = \"code {filename}\"\n", "`editor`"),
            ("editor = \"code {FILE}:{line}\"\n", "`editor`"),
            // A brace that closes nothing opens nothing: `{fil` would reach the editor whole.
            ("editor = \"code {fil\"\n", "`editor`"),
            ("editor = \"code {fi{le} {file}\"\n", "`editor`"),
            ("github_host = \"github.com\"\n", "`github_host`"),
            ("github_host = \"gitlab.com\"\n", "`github_host`"),
            ("gitlab_host = \"gitlab.com\"\n", "`gitlab_host`"),
            ("gitlab_host = \"github.com\"\n", "`gitlab_host`"),
            ("gitlab_host = \"https://git.corp.example\"\n", "`gitlab_host`"),
            ("[commit_message]\ngenerator = \"gpt\"\n", "`commit_message.generator`"),
            ("[commit_message]\ngenerator = 7\n", "`commit_message.generator`"),
            ("[commit_message]\ngenerator = \"\"\n", "`commit_message.generator`"),
            ("[commit_message]\nmodel = \"\"\n", "`commit_message.model`"),
            ("[commit_message]\nmodel = 7\n", "`commit_message.model`"),
            ("[commit_message]\nextra_args = \"x\"\n", "`commit_message.extra_args`"),
            ("[commit_message]\nextra_args = [1]\n", "`commit_message.extra_args`"),
            ("[commit_message]\nmax_diff_bytes = 0\n", "`commit_message.max_diff_bytes`"),
            ("[commit_message]\nmax_diff_bytes = -1\n", "`commit_message.max_diff_bytes`"),
            ("[commit_message]\ntimeout_secs = 0\n", "`commit_message.timeout_secs`"),
            ("[commit_message]\ninstructions = \"\"\n", "`commit_message.instructions`"),
            (
                "[commit_message]\ninstructions = \"a\"\ninstructions_file = \"b\"\n",
                "`commit_message`",
            ),
            ("[commit_message]\nfoo = 1\n", "\"commit_message.foo\""),
        ];
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        for (text, key) in cases {
            std::fs::write(&path, text).unwrap();
            let error = super::plugin_config_in(dir.path()).unwrap_err().to_string();
            assert!(error.contains(key), "{text}: {error}");
            assert!(error.contains("expected"), "{text}: {error}");
        }
    }

    #[test]
    fn gitlab_host_parses_and_a_cross_key_collision_fails_naming_both_keys() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "gitlab_host = \"Git.Corp.EXAMPLE\"\n").unwrap();
        let config = super::plugin_config_in(dir.path()).unwrap();
        assert_eq!(config.gitlab_host(), Some("git.corp.example"));

        // The same hostname under two forge keys is an invalid file (CFG-WHOLE-FILE): a
        // hostname is recognized by at most one forge.
        std::fs::write(
            &path,
            "github_host = \"code.corp.example\"\ngitlab_host = \"code.corp.example\"\n",
        )
        .unwrap();
        let error = super::plugin_config_in(dir.path()).unwrap_err().to_string();
        assert!(error.contains("gitlab_host"), "{error}");
        assert!(error.contains("github_host"), "{error}");
        assert!(error.contains("code.corp.example"), "{error}");
        assert!(error.contains("expected"), "{error}");
    }

    #[test]
    fn github_host_accepts_a_literal_github_com_prefix() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("config.toml"), "github_host = \"github.com-work\"\n")
            .unwrap();
        let config = super::plugin_config_in(dir.path()).expect("valid literal Enterprise host");
        assert_eq!(config.github_host(), Some("github.com-work"));
    }

    #[test]
    fn commit_message_omitted_keys_default_and_present_keys_override() {
        let dir = tempfile::tempdir().unwrap();
        let config = super::plugin_config_in(dir.path()).unwrap();
        assert_eq!(config.commit_message(), &super::CommitMessageConfig::default());

        std::fs::write(
            dir.path().join("config.toml"),
            concat!(
                "[commit_message]\n",
                "generator = \"claude\"\n",
                "model = \"sonnet\"\n",
                "extra_args = []\n",
                "max_diff_bytes = 4096\n",
                "timeout_secs = 30\n",
                "instructions = \"be terse\"\n",
            ),
        )
        .unwrap();
        let config = super::plugin_config_in(dir.path()).unwrap();
        let commit_message = config.commit_message();
        assert_eq!(commit_message.generator(), super::CommitGenerator::Claude);
        assert!(commit_message.uses_model());
        assert_eq!(commit_message.model(), Some("sonnet"));
        assert!(commit_message.extra_args().is_empty());
        assert_eq!(commit_message.max_diff_bytes(), 4096);
        assert_eq!(commit_message.timeout(), std::time::Duration::from_secs(30));
        assert_eq!(commit_message.instructions(), "be terse");
        assert_eq!(config.to_json()["commit_message"]["generator"], "claude");
        assert_eq!(config.to_json()["commit_message"]["model"], "sonnet");
    }

    #[test]
    fn an_unset_generator_is_the_filename_fallback_and_claude_is_opt_in() {
        let dir = tempfile::tempdir().unwrap();
        let config = super::plugin_config_in(dir.path()).unwrap();
        assert_eq!(config.commit_message().generator(), super::CommitGenerator::None);
        assert!(!config.commit_message().uses_model());
        assert_eq!(config.to_json()["commit_message"]["generator"], "none");

        std::fs::write(dir.path().join("config.toml"), "[commit_message]\ngenerator = \"none\"\n")
            .unwrap();
        let config = super::plugin_config_in(dir.path()).unwrap();
        assert_eq!(config.commit_message().generator(), super::CommitGenerator::None);
    }

    #[test]
    fn the_generator_picks_its_own_default_extra_args_unless_the_user_sets_them() {
        let dir = tempfile::tempdir().unwrap();
        let config = super::plugin_config_in(dir.path()).unwrap();
        assert!(config.commit_message().extra_args().is_empty());

        std::fs::write(dir.path().join("config.toml"), "[commit_message]\ngenerator = \"pi\"\n")
            .unwrap();
        let config = super::plugin_config_in(dir.path()).unwrap();
        let commit_message = config.commit_message();
        assert_eq!(commit_message.generator(), super::CommitGenerator::Pi);
        assert!(commit_message.uses_model());
        assert_eq!(commit_message.model(), None);
        assert!(commit_message.extra_args().contains(&"--no-tools".to_owned()));
        assert_eq!(config.to_json()["commit_message"]["generator"], "pi");

        std::fs::write(
            dir.path().join("config.toml"),
            "[commit_message]\ngenerator = \"claude\"\n",
        )
        .unwrap();
        let config = super::plugin_config_in(dir.path()).unwrap();
        assert_eq!(config.commit_message().model(), Some("haiku"));
        assert_eq!(config.commit_message().extra_args(), ["--strict-mcp-config"]);

        // An explicit list wins over both defaults.
        std::fs::write(
            dir.path().join("config.toml"),
            "[commit_message]\ngenerator = \"pi\"\nextra_args = [\"--foo\"]\n",
        )
        .unwrap();
        let config = super::plugin_config_in(dir.path()).unwrap();
        assert_eq!(config.commit_message().extra_args(), ["--foo"]);
    }

    #[test]
    fn pi_can_name_a_provider_and_claude_cannot() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("config.toml"),
            "[commit_message]\ngenerator = \"pi\"\nprovider = \"zai\"\nmodel = \"glm-5.3-flash\"\n",
        )
        .unwrap();
        let config = super::plugin_config_in(dir.path()).unwrap();
        assert_eq!(config.commit_message().provider(), Some("zai"));
        assert_eq!(config.commit_message().model(), Some("glm-5.3-flash"));
        assert_eq!(config.to_json()["commit_message"]["provider"], "zai");

        // A provider searches for a model, so there must be one.
        std::fs::write(
            dir.path().join("config.toml"),
            "[commit_message]\ngenerator = \"pi\"\nprovider = \"zai\"\n",
        )
        .unwrap();
        let error = super::plugin_config_in(dir.path()).unwrap_err().to_string();
        assert!(error.contains("commit_message.model"), "{error}");

        // claude has no provider flag.
        std::fs::write(
            dir.path().join("config.toml"),
            "[commit_message]\ngenerator = \"claude\"\nprovider = \"zai\"\nmodel = \"haiku\"\n",
        )
        .unwrap();
        let error = super::plugin_config_in(dir.path()).unwrap_err().to_string();
        assert!(error.contains("only `commit_message.generator = \"pi\"`"), "{error}");
    }

    #[test]
    fn a_repo_can_pick_pi_for_a_provider_named_in_the_global_config() {
        let config_dir = tempfile::tempdir().unwrap();
        std::fs::write(
            config_dir.path().join("config.toml"),
            "[commit_message]\nprovider = \"zai\"\nmodel = \"glm-5.3-flash\"\n",
        )
        .unwrap();
        let plugin = super::plugin_config_in(config_dir.path()).unwrap();
        assert_eq!(plugin.commit_message().generator(), super::CommitGenerator::None);
        assert_eq!(plugin.commit_message().provider(), Some("zai"));

        let repo = tempfile::tempdir().unwrap();
        std::fs::write(repo.path().join(".hq-deck.toml"), "[commit_message]\ngenerator = \"pi\"\n")
            .unwrap();
        let resolved = super::commit_message_config(&plugin, repo.path()).unwrap();
        assert_eq!(resolved.generator(), super::CommitGenerator::Pi);
        assert_eq!(resolved.provider(), Some("zai"));
        assert_eq!(resolved.model(), Some("glm-5.3-flash"));
    }

    #[test]
    fn commit_message_branch_template_parses_and_normalizes() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("config.toml"),
            "[commit_message]\nbranch_pattern = '(?P<t>T-\\d+)'\ntemplate = \"{t} {summary}\"\n",
        )
        .unwrap();
        let config = super::plugin_config_in(dir.path()).unwrap();
        let template = config.commit_message().branch_template().unwrap();
        assert_eq!(template.render("T-7-x", "s").as_deref(), Some("T-7 s"));
        assert_eq!(config.to_json()["commit_message"]["branch_pattern"], "(?P<t>T-\\d+)");
        assert_eq!(config.to_json()["commit_message"]["template"], "{t} {summary}");

        // Unset, both normalize to null.
        let empty = tempfile::tempdir().unwrap();
        let config = super::plugin_config_in(empty.path()).unwrap();
        assert!(config.to_json()["commit_message"]["branch_pattern"].is_null());
    }

    #[test]
    fn commit_message_branch_template_rejects_a_lone_key_and_a_bad_pair() {
        let error = |body: &str| {
            let dir = tempfile::tempdir().unwrap();
            std::fs::write(dir.path().join("config.toml"), format!("[commit_message]\n{body}"))
                .unwrap();
            super::plugin_config_in(dir.path()).unwrap_err().to_string()
        };
        let e = error("branch_pattern = 'x'\n");
        assert!(e.contains("`branch_pattern` and `template` together"), "{e}");
        let e = error("template = \"{summary}\"\n");
        assert!(e.contains("`branch_pattern` and `template` together"), "{e}");
        let e = error("branch_pattern = '('\ntemplate = \"{summary}\"\n");
        assert!(e.contains("commit_message.branch_pattern"), "{e}");
        let e = error("branch_pattern = 'x'\ntemplate = \"{ticket} {summary}\"\n");
        assert!(e.contains("commit_message.template") && e.contains("{ticket}"), "{e}");
        let e = error("branch_pattern = 'x'\ntemplate = \"no summary\"\n");
        assert!(e.contains("no `{summary}` placeholder"), "{e}");
        let e = error("branch_pattern = 'x'\ntemplate = 7\n");
        assert!(e.contains("commit_message.template"), "{e}");
    }

    #[test]
    fn a_repo_override_merges_the_branch_template_per_key() {
        let config_dir = tempfile::tempdir().unwrap();
        std::fs::write(
            config_dir.path().join("config.toml"),
            "[commit_message]\nbranch_pattern = '(?P<t>T-\\d+)'\ntemplate = \"{t} {summary}\"\n",
        )
        .unwrap();
        let plugin = super::plugin_config_in(config_dir.path()).unwrap();
        let repo = tempfile::tempdir().unwrap();
        let override_with = |body: &str| {
            std::fs::write(repo.path().join(".hq-deck.toml"), format!("[commit_message]\n{body}"))
                .unwrap();
            super::commit_message_config(&plugin, repo.path())
        };

        // A template alone recompiles against the global pattern.
        let resolved = override_with("template = \"[{t}] {summary}\"\n").unwrap();
        assert_eq!(
            resolved.branch_template().unwrap().render("T-1", "s").as_deref(),
            Some("[T-1] s")
        );
        // A pattern alone must still satisfy the global template's placeholders.
        let error = override_with("branch_pattern = '(?P<other>x)'\n").unwrap_err().to_string();
        assert!(error.contains("commit_message.template") && error.contains("{t}"), "{error}");
        // Unrelated keys keep the global pair.
        let resolved = override_with("model = \"sonnet\"\n").unwrap();
        assert_eq!(resolved.branch_template(), plugin.commit_message().branch_template());
    }

    #[test]
    fn commit_message_instructions_file_reads_and_trims_the_named_file() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("prompt.txt"), "  from a file  \n\n").unwrap();
        std::fs::write(
            dir.path().join("config.toml"),
            "[commit_message]\ninstructions_file = \"prompt.txt\"\n",
        )
        .unwrap();
        let config = super::plugin_config_in(dir.path()).unwrap();
        assert_eq!(config.commit_message().instructions(), "from a file");
    }

    #[test]
    fn commit_message_instructions_file_missing_is_reported_not_silently_defaulted() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("config.toml"),
            "[commit_message]\ninstructions_file = \"missing.txt\"\n",
        )
        .unwrap();
        let error = super::plugin_config_in(dir.path()).unwrap_err().to_string();
        assert!(error.contains("commit_message.instructions_file"), "{error}");
        assert!(error.contains("read failed"), "{error}");
    }

    #[test]
    fn keybindings_alias_and_replace_per_action() {
        use crate::keymap::{Action, Key};
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("config.toml"),
            "[keybindings]\ncomment = [\"c\", \"ㅊ\"]\ncopy = [\"X\"]\n",
        )
        .unwrap();
        let config = super::plugin_config_in(dir.path()).unwrap();
        let keymap = config.keymap();
        assert_eq!(keymap.action_for(Key::plain('ㅊ')), Some(Action::Comment));
        assert_eq!(keymap.action_for(Key::plain('c')), Some(Action::Comment));
        assert_eq!(keymap.action_for(Key::plain('X')), Some(Action::Copy));
        assert_eq!(keymap.action_for(Key::plain('y')), None, "a binding replaces its defaults");
        assert_eq!(keymap.action_for(Key::plain('Y')), None);
        assert_eq!(keymap.action_for(Key::plain('v')), Some(Action::Select), "unbound keep theirs");
    }

    #[test]
    fn find_binds_to_a_chord_and_round_trips() {
        use crate::keymap::{Action, Key};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");

        // The default `find` chord resolves and serializes in config syntax.
        std::fs::write(&path, "theme = \"catppuccin\"\n").unwrap();
        let config = super::plugin_config_in(dir.path()).unwrap();
        assert_eq!(config.keymap().action_for(Key::ctrl('f')), Some(Action::Find));
        let bindings = config.to_json()["keybindings"].as_object().unwrap().clone();
        assert_eq!(bindings["find"], serde_json::json!(["ctrl+f"]));

        // A rebind to another chord takes, and the old default frees.
        std::fs::write(&path, "[keybindings]\nfind = [\"alt+x\"]\n").unwrap();
        let config = super::plugin_config_in(dir.path()).unwrap();
        assert_eq!(
            config.keymap().action_for(Key { ctrl: false, alt: true, code: KeyCode::Char('x') }),
            Some(Action::Find)
        );
        assert_eq!(config.keymap().action_for(Key::ctrl('f')), None);
        // The `alt+` chord serializes back in config syntax, not the glyph.
        assert_eq!(config.to_json()["keybindings"]["find"], serde_json::json!(["alt+x"]));

        // A malformed chord is an invalid value.
        std::fs::write(&path, "[keybindings]\nfind = [\"ctrl+\"]\n").unwrap();
        let error = super::plugin_config_in(dir.path()).unwrap_err().to_string();
        assert!(error.contains("`keybindings.find`") && error.contains("expected"), "{error}");
    }

    #[test]
    fn named_keys_bind_spell_by_name_and_round_trip() {
        use crate::keymap::{Action, Key};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");

        std::fs::write(&path, "[keybindings]\ncollapse = [\"h\", \"left\"]\n").unwrap();
        let config = super::plugin_config_in(dir.path()).unwrap();
        assert_eq!(config.keymap().action_for(Key::plain('h')), Some(Action::Collapse));
        assert_eq!(config.keymap().action_for(Key::named(KeyCode::Left)), Some(Action::Collapse));
        let json = config.to_json();
        assert_eq!(json["keybindings"]["collapse"], serde_json::json!(["h", "left"]));
        assert_eq!(json["keybindings"]["expand"], serde_json::json!(["right"]));
        assert_eq!(json["keybindings"]["down"], serde_json::json!(["j", "down"]));
        assert_eq!(json["keybindings"]["half-up"], serde_json::json!(["ctrl+u"]));

        // The resolved output re-parses: every emitted spelling is valid config grammar.
        let resolved = json["keybindings"].as_object().unwrap().clone();
        let toml: String = std::iter::once("[keybindings]\n".to_string())
            .chain(resolved.iter().map(|(action, keys)| format!("{action} = {keys}\n")))
            .collect();
        std::fs::write(&path, toml).unwrap();
        let reparsed = super::plugin_config_in(dir.path()).unwrap();
        assert_eq!(reparsed.to_json()["keybindings"], json["keybindings"]);

        // The display spelling of a named key is not the config spelling.
        std::fs::write(&path, "[keybindings]\npage-up = [\"PageUp\"]\n").unwrap();
        let error = super::plugin_config_in(dir.path()).unwrap_err().to_string();
        assert!(error.contains("`keybindings.page-up`") && error.contains("pageup"), "{error}");
    }

    #[test]
    fn a_rebind_colliding_with_a_default_names_both_actions() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("config.toml"), "[keybindings]\nexpand = [\"l\"]\n")
            .unwrap();
        let error = super::plugin_config_in(dir.path()).unwrap_err().to_string();
        assert!(
            error.contains("`expand`") && error.contains("`comments`") && error.contains('l'),
            "{error}"
        );
    }

    #[test]
    fn legacy_navigator_actions_resolve_to_canonical_actions() {
        use crate::keymap::{Action, Key};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "[keybindings]\nlist-wider = [\"+\"]\nlist-narrower = [\"-\"]\n")
            .unwrap();
        let config = super::plugin_config_in(dir.path()).unwrap();
        assert_eq!(config.keymap().action_for(Key::plain('+')), Some(Action::NavigatorGrow));
        assert_eq!(config.keymap().action_for(Key::plain('-')), Some(Action::NavigatorShrink));
        let json = config.to_json();
        let bindings = json["keybindings"].as_object().unwrap();
        assert!(bindings.contains_key("navigator-grow"));
        assert!(bindings.contains_key("navigator-shrink"));
        assert!(!bindings.contains_key("list-wider"));
        assert!(!bindings.contains_key("list-narrower"));

        std::fs::write(&path, "[keybindings]\nnavigator-grow = [\"g\"]\nlist-wider = [\"h\"]\n")
            .unwrap();
        let error = super::plugin_config_in(dir.path()).unwrap_err().to_string();
        assert!(error.contains("same action"), "{error}");
        assert!(error.contains("navigator-grow") && error.contains("list-wider"), "{error}");
    }

    #[test]
    fn a_new_default_collision_invalidates_the_resolved_keymap() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("config.toml"), "[keybindings]\npreview = [\"p\"]\n")
            .unwrap();
        let error = super::plugin_config_in(dir.path()).unwrap_err().to_string();
        assert!(error.contains("`preview`") && error.contains("`navigator-position`"), "{error}");
        assert!(error.contains("p is bound"), "{error}");
    }

    #[test]
    fn key_is_one_printable_codepoint() {
        let cases = [
            "comment = [\"cc\"]\n",
            "comment = [\"\"]\n",
            "comment = [\" \"]\n",
            "comment = [\"\\u0007\"]\n",
            "comment = [\"e\\u0301\"]\n",
            "comment = [\"\\u200B\"]\n",
            "comment = [\"\\u0301\"]\n",
            "comment = []\n",
            "comment = \"c\"\n",
            "comment = [1]\n",
        ];
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        for entry in cases {
            std::fs::write(&path, format!("[keybindings]\n{entry}")).unwrap();
            let error = super::plugin_config_in(dir.path()).unwrap_err().to_string();
            assert!(error.contains("`keybindings.comment`"), "{entry}: {error}");
            assert!(error.contains("expected"), "{entry}: {error}");
        }
    }

    #[test]
    fn keybinding_collision_names_each_action() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");

        std::fs::write(&path, "[keybindings]\ncomment = [\"v\"]\n").unwrap();
        let error = super::plugin_config_in(dir.path()).unwrap_err().to_string();
        assert!(error.contains("`comment`") && error.contains("`select`"), "{error}");

        std::fs::write(&path, "[keybindings]\ncomment = [\"c\", \"c\"]\n").unwrap();
        let error = super::plugin_config_in(dir.path()).unwrap_err().to_string();
        assert!(error.contains("bound twice") && error.contains("`comment`"), "{error}");
    }

    #[test]
    fn unknown_action_is_an_unknown_key() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("config.toml"), "[keybindings]\nfoo = [\"x\"]\n").unwrap();
        let error = super::plugin_config_in(dir.path()).unwrap_err().to_string();
        assert!(error.contains("unknown key \"keybindings.foo\""), "{error}");
        assert!(error.contains("comment"), "the error lists the action names: {error}");
    }

    #[test]
    #[cfg(unix)]
    fn unreadable_config_path_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("config.toml")).unwrap();
        let error = super::plugin_config_in(dir.path()).unwrap_err().to_string();
        assert!(error.contains("read failed"));
        assert!(error.contains("config.toml"));
    }

    #[test]
    fn normalized_json_contains_every_key() {
        let value = PluginConfig::default().to_json();
        let object = value.as_object().unwrap();
        assert_eq!(object.len(), super::PLUGIN_CONFIG_KEYS.len(), "one JSON key per config key");
        assert_eq!(object["default_scope"], "uncommitted");
        assert_eq!(object["navigator_position"], "right");
        assert!(object["github_host"].is_null());
        let keybindings = object["keybindings"].as_object().unwrap();
        assert_eq!(
            keybindings.len(),
            crate::keymap::Action::names().count(),
            "every action is present, resolved"
        );
        assert_eq!(keybindings["copy"], serde_json::json!(["y", "Y"]));
    }
}
