//! App-wide, non-secret preferences in `settings.json` at the data root.
//!
//! One typed [`Settings`] struct with a sub-struct per Settings section. Every struct is
//! `#[serde(default)]`, so a file written by a build with fewer fields loads with defaults
//! for the new ones and adding a field needs no migration. Fields a newer build wrote are
//! kept on save, so downgrading doesn't lose them. A missing file means defaults; a corrupt
//! one is moved aside and defaults are used, so the app still starts.
//!
//! Adding a setting: add the field (with its default) to its section, check its range in
//! the section's `validate` (and bring it to canonical form in `normalize`, if it has one),
//! run `npm run gen:types`. Don't use `skip_serializing_if` on
//! fields: a partial update only accepts keys that appear in the serialized settings.
//! Secrets never go here; use `SecretRef` + `SecretStore`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use ts_rs::TS;

use crate::config::{write_private, DataRoot};
use crate::domain::ToolPolicy;
use crate::mcp::permissions::{clean_tool_name, MAX_SCOPE_TOOLS};
use crate::sandbox::network::normalize_domains;
use crate::{Error, Result};

pub const FILE_NAME: &str = "settings.json";
const VERSION: u16 = 1;

/// All app-wide preferences, one field per Settings section.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, TS)]
#[serde(default)]
#[ts(export)]
pub struct Settings {
    pub general: GeneralSettings,
    pub appearance: AppearanceSettings,
    pub native_tools: NativeToolsSettings,
    pub artifacts: ArtifactSettings,
}

/// Settings → Native tools: the built-in file tools (`crate::native`). Read live at every
/// tool dispatch, so turning them off also stops calls in running chats.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(default)]
#[ts(export)]
pub struct NativeToolsSettings {
    /// Off until the user turns them on: tool calls send file contents to the provider.
    pub enabled: bool,
    /// Policy of each built-in tool without its own entry in `tool_policies` (Allow or Ask).
    pub default_policy: ToolPolicy,
    /// Per-tool policies, the defaults for every chat and agent. `Block` is a ceiling: no
    /// chat or agent can turn that tool on. Names this build doesn't know are kept, unused.
    #[ts(type = "Record<string, ToolPolicy>")]
    pub tool_policies: BTreeMap<String, ToolPolicy>,
    /// `run_command` may run commands without a sandbox while no sandbox backend is
    /// available. Off by default; only the app turns it on, after a native confirmation
    /// dialog (`SettingsStore::set_unsandboxed_commands`), never a plain settings update.
    pub allow_unsandboxed_commands: bool,
    /// Sandboxed commands may have network where the sandbox can't also stop them looking
    /// up domain names (Windows: `SandboxStatus::network_resolves_names`); without it they
    /// get none there. Off by default; only the app turns it on, after a native
    /// confirmation dialog (`SettingsStore::set_name_lookups`), never a plain settings update.
    pub allow_name_lookups: bool,
    /// What sandboxed commands may reach on the network.
    pub network: CommandNetwork,
    /// Domains every chat's and agent's commands may reach (`crate::sandbox::network`'s
    /// rules, canonical), besides the chat's or agent's own.
    pub allowed_domains: Vec<String>,
    /// Domains no command may reach, whatever any list says; never asked about.
    pub blocked_domains: Vec<String>,
    /// Who commands' git commits are authored by where a repository doesn't set its own
    /// (`native::git`); `None` = the app itself. The user's choice: set only in Settings.
    pub git_author: Option<GitIdentity>,
}

/// A git name and email, as `user.name` / `user.email` would hold them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct GitIdentity {
    pub name: String,
    pub email: String,
}

/// Longest name and email a git identity may have, in characters.
const MAX_GIT_NAME: usize = 100;
const MAX_GIT_EMAIL: usize = 254;

impl GitIdentity {
    /// Both values trimmed; what `validate` checks.
    fn normalize(&mut self) {
        for v in [&mut self.name, &mut self.email] {
            let trimmed = v.trim();
            if trimmed.len() != v.len() {
                *v = trimmed.to_owned();
            }
        }
    }

    /// Both values present, without control characters (they'd break the config file git
    /// reads them from) or angle brackets (git can't put them in a commit), and the email
    /// without spaces and with an `@`.
    pub fn validate(&self) -> Result<()> {
        let invalid = |m: &str| Err(Error::InvalidInput(m.into()));
        for (what, v, max) in [
            ("name", &self.name, MAX_GIT_NAME),
            ("email", &self.email, MAX_GIT_EMAIL),
        ] {
            if v.trim().is_empty() {
                return invalid(&format!("the git {what} is empty"));
            }
            if v.chars().count() > max {
                return invalid(&format!("the git {what} is longer than {max} characters"));
            }
            if v.chars().any(|c| c.is_control() || c == '<' || c == '>') {
                return invalid(&format!(
                    "the git {what} can't contain `<`, `>` or control characters"
                ));
            }
        }
        if self.email.chars().any(char::is_whitespace) || !self.email.contains('@') {
            return invalid("the git email must be an address like name@example.com");
        }
        Ok(())
    }
}

impl Default for NativeToolsSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            default_policy: ToolPolicy::AlwaysAllow,
            tool_policies: BTreeMap::new(),
            allow_unsandboxed_commands: false,
            allow_name_lookups: false,
            network: CommandNetwork::default(),
            allowed_domains: Vec::new(),
            blocked_domains: Vec::new(),
            git_author: None,
        }
    }
}

/// What `run_command`'s sandboxed commands may reach on the network. They reach it only
/// through a proxy of their own, which lets through only allowed domains, and a private
/// address only where an allowed address or range entry covers it (on its ports, if it lists
/// any). Unsandboxed commands aren't held to any of this.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum CommandNetwork {
    /// No network.
    Off,
    /// Only the allowed domains: Settings' and the chat's or agent's own.
    Allowed,
    /// The allowed domains, and the user is asked about any other while the command waits.
    /// Runs nobody is watching (schedules, piped CLI runs) can't ask: they get `Allowed`.
    #[default]
    Ask,
}

/// The built-in tool that runs shell commands. Without its own entry in `tool_policies` it
/// asks before every call, whatever the group default.
pub const RUN_COMMAND: &str = "run_command";

impl NativeToolsSettings {
    /// The global policy of one built-in tool, before any chat or agent applies its own: its
    /// own entry, else (`search_files`) the stricter of the policies of the tools it follows,
    /// else the default.
    pub fn policy(&self, tool: &str) -> ToolPolicy {
        let entry = |t: &str| self.tool_policies.get(t).copied();
        match entry(tool) {
            Some(p) => p,
            None if tool == RUN_COMMAND => ToolPolicy::Ask,
            None => crate::native::policy_fallback(crate::native::NATIVE_SERVER_ID, tool)
                .iter()
                .map(|from| entry(from).unwrap_or(self.default_policy))
                .reduce(ToolPolicy::stricter)
                .unwrap_or(self.default_policy),
        }
    }
}

/// Settings → Artifacts: the built-in tools that show the user charts (`crate::artifacts`).
/// Read live at every tool dispatch, like the native tools.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(default)]
#[ts(export)]
pub struct ArtifactSettings {
    /// On by default: inline charts send the provider nothing the model didn't write.
    pub enabled: bool,
    /// Policy of each artifact tool without its own entry in `tool_policies`.
    pub default_policy: ToolPolicy,
    /// Per-tool policies, the defaults for every chat and agent; `Block` is a ceiling.
    #[ts(type = "Record<string, ToolPolicy>")]
    pub tool_policies: BTreeMap<String, ToolPolicy>,
    /// Explain, before a canvas is exported, that the saved file runs outside the app's
    /// sandbox. On until the user ticks "Don't show this again".
    pub warn_before_canvas_export: bool,
}

impl Default for ArtifactSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            default_policy: ToolPolicy::AlwaysAllow,
            tool_policies: BTreeMap::new(),
            warn_before_canvas_export: true,
        }
    }
}

impl ArtifactSettings {
    /// Reads policies saved under a tool's old name as its current name's.
    fn migrate_renamed_tools(&mut self) {
        crate::artifacts::migrate_renamed_policies(&mut self.tool_policies);
    }

    /// The global policy of one artifact tool, before any chat or agent applies its own.
    pub fn policy(&self, tool: &str) -> ToolPolicy {
        self.tool_policies
            .get(tool)
            .copied()
            .unwrap_or(self.default_policy)
    }
}

/// Tool steps a reply may take when nothing else is set.
pub const DEFAULT_TOOL_STEPS: u32 = 25;
/// Hard ceiling for every tool-step limit (global or per agent): bounds runaway loops and
/// cost, especially in unattended runs.
pub const MAX_TOOL_STEPS: u32 = 100;
/// Unattended runs (schedules, a piped CLI agent run) of an agent without its own limit use
/// at most this many, whatever the global setting: nobody is watching what they cost.
pub const UNATTENDED_TOOL_STEPS: u32 = 8;

/// The tool-step budget of one run: the agent's own limit if it has one; otherwise the
/// global setting, capped at `UNATTENDED_TOOL_STEPS` when nobody is watching. Always within
/// 1..=`MAX_TOOL_STEPS`.
pub fn resolve_tool_steps(global: u32, agent: Option<u32>, unattended: bool) -> usize {
    let steps = match agent {
        Some(n) => n,
        None if unattended => global.min(UNATTENDED_TOOL_STEPS),
        None => global,
    };
    steps.clamp(1, MAX_TOOL_STEPS) as usize
}

/// A tool-step limit is within 1..=`MAX_TOOL_STEPS`.
pub fn validate_tool_steps(steps: u32) -> Result<()> {
    if (1..=MAX_TOOL_STEPS).contains(&steps) {
        Ok(())
    } else {
        Err(Error::InvalidInput(format!(
            "the tool step limit must be 1–{MAX_TOOL_STEPS}"
        )))
    }
}

/// Minutes a scheduled run may take when nothing else is set: enough for a slow local model
/// to use all its tool steps.
pub const DEFAULT_SCHEDULED_RUN_MINUTES: u32 = 120;
/// Longest limit a scheduled run can have (a day); 0 means no limit.
pub const MAX_SCHEDULED_RUN_MINUTES: u32 = 24 * 60;

/// Settings → General. Its About group is read-only (`get_app_info`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(default)]
#[ts(export)]
pub struct GeneralSettings {
    /// Send the OS, time zone and each user message's local send time to models
    /// (`agent::environment`). Read when a run starts.
    pub share_environment: bool,
    /// Tool steps (model turns whose tool calls are run) one reply may take before it stops
    /// and offers Continue. Agents may set their own. Read when a run starts.
    pub max_tool_steps: u32,
    /// Minutes a scheduled run may take in all before it is stopped, 0 for no limit: nobody
    /// watches it, and a stuck one would keep its run slot. Read when a run starts.
    pub scheduled_run_minutes: u32,
}

impl GeneralSettings {
    /// The time limit of a run started by a schedule.
    pub fn scheduled_run_limit(&self) -> Option<Duration> {
        (self.scheduled_run_minutes > 0)
            .then(|| Duration::from_secs(u64::from(self.scheduled_run_minutes) * 60))
    }
}

impl Default for GeneralSettings {
    fn default() -> Self {
        Self {
            share_environment: true,
            max_tool_steps: DEFAULT_TOOL_STEPS,
            scheduled_run_minutes: DEFAULT_SCHEDULED_RUN_MINUTES,
        }
    }
}

/// Settings → Appearance.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, TS)]
#[serde(default)]
#[ts(export)]
pub struct AppearanceSettings {
    pub theme: Theme,
}

/// Light or dark UI. `System` follows the OS setting; the others override it for this app
/// only. The shell applies it to the window, so the webview's `prefers-color-scheme` follows.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum Theme {
    #[default]
    System,
    Light,
    Dark,
}

/// Semantic checks beyond what deserialization enforces (ranges, combinations). Runs on
/// every update and on load; a stored value that fails it counts as a corrupt file.
trait Validate {
    fn validate(&self) -> Result<()>;
    /// Brings values with more than one spelling to their canonical one, before `validate`
    /// (on update and on load); an `Err` says why a value can't be.
    fn normalize(&mut self) -> Result<()> {
        Ok(())
    }
}

impl Validate for Settings {
    fn validate(&self) -> Result<()> {
        self.general.validate()?;
        self.appearance.validate()?;
        self.native_tools.validate()?;
        self.artifacts.validate()
    }

    fn normalize(&mut self) -> Result<()> {
        self.native_tools.normalize()
    }
}

/// A built-in tool group's default (Allow or Ask, never Block) and per-tool policies.
fn validate_tool_policies(
    group: &str,
    default_policy: ToolPolicy,
    tool_policies: &BTreeMap<String, ToolPolicy>,
) -> Result<()> {
    if default_policy == ToolPolicy::Block {
        return Err(Error::InvalidInput(format!(
            "the {group} default must be Allow or Ask"
        )));
    }
    if tool_policies.len() > MAX_SCOPE_TOOLS {
        return Err(Error::InvalidInput(format!("too many {group} policies")));
    }
    for name in tool_policies.keys() {
        if clean_tool_name(name)? != *name {
            return Err(Error::InvalidInput(format!("invalid tool name `{name}`")));
        }
    }
    Ok(())
}

impl Validate for NativeToolsSettings {
    fn validate(&self) -> Result<()> {
        validate_tool_policies("native tools", self.default_policy, &self.tool_policies)?;
        for (what, list) in self.domain_lists() {
            if normalize_domains(list).as_ref() != Ok(list) {
                return Err(Error::InvalidInput(format!(
                    "the {what} domains aren't in canonical form"
                )));
            }
        }
        if let Some(author) = &self.git_author {
            author.validate()?;
        }
        Ok(())
    }

    fn normalize(&mut self) -> Result<()> {
        if let Some(author) = &mut self.git_author {
            author.normalize();
        }
        for (what, list) in [
            ("allowed", &mut self.allowed_domains),
            ("blocked", &mut self.blocked_domains),
        ] {
            *list = normalize_domains(list)
                .map_err(|e| Error::InvalidInput(format!("{what} domains: {e}")))?;
        }
        Ok(())
    }
}

impl NativeToolsSettings {
    fn domain_lists(&self) -> [(&'static str, &Vec<String>); 2] {
        [
            ("allowed", &self.allowed_domains),
            ("blocked", &self.blocked_domains),
        ]
    }
}

impl Validate for ArtifactSettings {
    fn validate(&self) -> Result<()> {
        validate_tool_policies("artifact tools", self.default_policy, &self.tool_policies)
    }
}

impl Validate for GeneralSettings {
    fn validate(&self) -> Result<()> {
        validate_tool_steps(self.max_tool_steps)?;
        if self.scheduled_run_minutes > MAX_SCHEDULED_RUN_MINUTES {
            return Err(Error::InvalidInput(format!(
                "the time limit for scheduled runs must be 0–{MAX_SCHEDULED_RUN_MINUTES} minutes"
            )));
        }
        Ok(())
    }
}

impl Validate for AppearanceSettings {
    fn validate(&self) -> Result<()> {
        Ok(())
    }
}

pub struct SettingsStore {
    path: PathBuf,
    state: Mutex<State>,
    /// See `load_read_only`.
    read_only: bool,
}

struct State {
    settings: Settings,
    /// The file as last read or written, including fields this build doesn't know.
    raw: Map<String, Value>,
}

impl SettingsStore {
    pub fn load(data_root: &DataRoot) -> Result<Self> {
        Self::load_with(data_root, false)
    }

    /// For a process that shares the data root with the app (the CLI): the same settings,
    /// but nothing is ever written — a corrupt file is left in place (defaults are used) and
    /// `update` fails.
    pub fn load_read_only(data_root: &DataRoot) -> Result<Self> {
        Self::load_with(data_root, true)
    }

    fn load_with(data_root: &DataRoot, read_only: bool) -> Result<Self> {
        let path = data_root.path().join(FILE_NAME);
        let (mut settings, raw): (Settings, _) = match std::fs::read(&path) {
            Ok(bytes) => decode(&bytes).unwrap_or_else(|e| {
                let aside = (!read_only).then(|| set_aside(&path)).flatten();
                tracing::warn!(error = %e, kept = ?aside, "settings file is corrupt; using defaults");
                Default::default()
            }),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Default::default(),
            Err(e) => return Err(e.into()),
        };
        // Written back under the new name with the next change to Settings.
        settings.artifacts.migrate_renamed_tools();
        Ok(Self {
            path,
            state: Mutex::new(State { settings, raw }),
            read_only,
        })
    }

    pub fn get(&self) -> Settings {
        self.state.lock().unwrap().settings.clone()
    }

    /// Applies a partial update — `{ section: { field: value } }`, each value replacing the
    /// stored one — validates and persists it, and returns the new settings. Unknown keys
    /// and invalid values are rejected; on any error nothing changes. Settings that need a
    /// confirmation outside the webview (`allow_unsandboxed_commands`, `allow_name_lookups`)
    /// can't be changed here.
    pub fn update(&self, patch: &Value) -> Result<Settings> {
        self.apply(|current| {
            let next: Settings = apply_patch(current, patch)?;
            if next.native_tools.allow_unsandboxed_commands
                != current.native_tools.allow_unsandboxed_commands
            {
                return Err(Error::InvalidInput(
                    "running commands without a sandbox is changed with its own confirmation"
                        .into(),
                ));
            }
            if next.native_tools.allow_name_lookups != current.native_tools.allow_name_lookups {
                return Err(Error::InvalidInput(
                    "letting commands look up domain names is changed with its own confirmation"
                        .into(),
                ));
            }
            Ok(next)
        })
    }

    /// Lets commands have network where they can also look up domain names, or stops it.
    /// The host calls this only after the user confirmed turning it on in a native dialog.
    pub fn set_name_lookups(&self, allow: bool) -> Result<Settings> {
        self.apply(|current| {
            let mut next = current.clone();
            next.native_tools.allow_name_lookups = allow;
            Ok(next)
        })
    }

    /// Turns unsandboxed commands on or off. The host calls this only after the user
    /// confirmed turning it on in a native dialog.
    pub fn set_unsandboxed_commands(&self, allow: bool) -> Result<Settings> {
        self.apply(|current| {
            let mut next = current.clone();
            next.native_tools.allow_unsandboxed_commands = allow;
            Ok(next)
        })
    }

    fn apply(&self, edit: impl FnOnce(&Settings) -> Result<Settings>) -> Result<Settings> {
        if self.read_only {
            return Err(Error::InvalidInput(
                "settings can only be changed in the app".into(),
            ));
        }
        let mut state = self.state.lock().unwrap();
        let next = edit(&state.settings)?;
        next.validate()?;
        if next == state.settings {
            return Ok(next);
        }
        let raw = encode(&next, &state.raw)?;
        self.persist(&raw)?;
        *state = State {
            settings: next.clone(),
            raw,
        };
        Ok(next)
    }

    fn persist(&self, doc: &Map<String, Value>) -> Result<()> {
        debug_assert!(!self.read_only);
        let tmp = self.path.with_extension("json.tmp");
        let bytes = serde_json::to_vec_pretty(doc).map_err(|e| Error::Internal(e.to_string()))?;
        write_private(&tmp, &bytes)?;
        std::fs::rename(&tmp, &self.path)?;
        Ok(())
    }
}

/// The git author saved in the settings file at `data_root` now, rather than in a
/// [`SettingsStore`] loaded earlier: the command line loads settings once per run, so its
/// copy can still hold an author the user has since cleared in the app (`native::git`).
/// `None` (the app's own identity) if none is saved or the file can't be read.
pub(crate) fn saved_git_author(data_root: &Path) -> Option<GitIdentity> {
    let bytes = match std::fs::read(data_root.join(FILE_NAME)) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
        Err(e) => {
            tracing::warn!(error = %e, "couldn't read the settings file for the git author");
            return None;
        }
    };
    match decode::<Settings>(&bytes) {
        Ok((settings, _)) => settings.native_tools.git_author,
        Err(e) => {
            tracing::warn!(error = %e, "settings file is corrupt; commands commit as the app");
            None
        }
    }
}

/// Moves a corrupt file to `settings.json.corrupt-<unix secs>` so it can be inspected.
fn set_aside(path: &Path) -> Option<PathBuf> {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let mut name = path.file_name()?.to_os_string();
    name.push(format!(".corrupt-{secs}"));
    let aside = path.with_file_name(name);
    std::fs::rename(path, &aside).ok().map(|()| aside)
}

fn decode<T: DeserializeOwned + Validate>(bytes: &[u8]) -> Result<(T, Map<String, Value>)> {
    let invalid = |e: serde_json::Error| Error::InvalidInput(e.to_string());
    let raw: Map<String, Value> = serde_json::from_slice(bytes).map_err(invalid)?;
    let mut value: T = serde_json::from_value(Value::Object(raw.clone())).map_err(invalid)?;
    value.normalize()?;
    value.validate()?;
    Ok((value, raw))
}

/// The file to write: `raw` (so unknown fields survive) overlaid with `value`, per section.
fn encode<T: Serialize>(value: &T, raw: &Map<String, Value>) -> Result<Map<String, Value>> {
    let mut doc = raw.clone();
    for (section, fields) in to_map(value)? {
        match (doc.get_mut(&section), fields) {
            (Some(Value::Object(target)), Value::Object(fields)) => target.extend(fields),
            (_, fields) => {
                doc.insert(section, fields);
            }
        }
    }
    doc.insert("version".into(), VERSION.into());
    Ok(doc)
}

fn apply_patch<T: Serialize + DeserializeOwned + Validate>(
    current: &T,
    patch: &Value,
) -> Result<T> {
    let invalid = |m: String| Error::InvalidInput(m);
    let Value::Object(patch) = patch else {
        return Err(invalid("settings update must be an object".into()));
    };
    let mut doc = to_map(current)?;
    for (section, fields) in patch {
        let Some(Value::Object(target)) = doc.get_mut(section) else {
            return Err(invalid(format!("unknown settings section `{section}`")));
        };
        let Value::Object(fields) = fields else {
            return Err(invalid(format!(
                "settings section `{section}` must be an object"
            )));
        };
        for (field, value) in fields {
            let slot = target
                .get_mut(field)
                .ok_or_else(|| invalid(format!("unknown setting `{section}.{field}`")))?;
            *slot = value.clone();
        }
    }
    let mut next: T = serde_json::from_value(Value::Object(doc))
        .map_err(|e| invalid(format!("invalid setting: {e}")))?;
    next.normalize()?;
    next.validate()?;
    Ok(next)
}

fn to_map<T: Serialize>(value: &T) -> Result<Map<String, Value>> {
    match serde_json::to_value(value) {
        Ok(Value::Object(map)) => Ok(map),
        Ok(_) => Err(Error::Internal(
            "settings must serialize to an object".into(),
        )),
        Err(e) => Err(Error::Internal(e.to_string())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::resolve_data_root;
    use serde_json::json;

    fn root() -> (DataRoot, PathBuf) {
        let tmp = std::env::temp_dir().join(format!("opengent-settings-{}", uuid::Uuid::new_v4()));
        (resolve_data_root(Some(&tmp)).unwrap(), tmp)
    }

    // A stand-in with real fields, so field-level behavior is tested before any section
    // has settings of its own.
    #[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
    #[serde(default)]
    struct Fake {
        appearance: FakeAppearance,
        tools: FakeTools,
    }

    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
    #[serde(default)]
    struct FakeAppearance {
        theme: String,
        font_size: u8,
    }

    impl Default for FakeAppearance {
        fn default() -> Self {
            Self {
                theme: "system".into(),
                font_size: 14,
            }
        }
    }

    #[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
    #[serde(default)]
    struct FakeTools {
        sandbox: bool,
    }

    impl Validate for Fake {
        fn validate(&self) -> Result<()> {
            if !(10..=24).contains(&self.appearance.font_size) {
                return Err(Error::InvalidInput("font size out of range".into()));
            }
            Ok(())
        }
    }

    #[test]
    fn missing_file_means_defaults() {
        let (root, tmp) = root();
        let store = SettingsStore::load(&root).unwrap();
        assert_eq!(store.get(), Settings::default());
        assert!(store.get().general.share_environment, "on by default");
        assert!(!tmp.join(FILE_NAME).exists(), "loading must not write");
        std::fs::remove_dir_all(tmp).unwrap();
    }

    #[test]
    fn corrupt_file_is_kept_aside_and_defaults_used() {
        let (root, tmp) = root();
        for bad in [&b"{ not json"[..], b"[1, 2]", br#"{"general": 7}"#] {
            std::fs::write(tmp.join(FILE_NAME), bad).unwrap();
            let store = SettingsStore::load(&root).unwrap();
            assert_eq!(store.get(), Settings::default());
            assert!(!tmp.join(FILE_NAME).exists());
            let kept: Vec<_> = std::fs::read_dir(&tmp)
                .unwrap()
                .filter_map(|e| e.ok())
                .filter(|e| {
                    e.file_name()
                        .to_string_lossy()
                        .starts_with("settings.json.corrupt-")
                })
                .collect();
            assert_eq!(std::fs::read(kept[0].path()).unwrap(), bad);
            std::fs::remove_file(kept[0].path()).unwrap();
        }
        std::fs::remove_dir_all(tmp).unwrap();
    }

    #[test]
    fn read_only_store_never_writes() {
        let (root, tmp) = root();
        std::fs::write(tmp.join(FILE_NAME), b"{ not json").unwrap();
        let store = SettingsStore::load_read_only(&root).unwrap();
        assert_eq!(store.get(), Settings::default());
        assert_eq!(std::fs::read(tmp.join(FILE_NAME)).unwrap(), b"{ not json");
        assert!(store
            .update(&json!({ "general": { "share_environment": false } }))
            .is_err());
        assert_eq!(std::fs::read(tmp.join(FILE_NAME)).unwrap(), b"{ not json");
        std::fs::remove_dir_all(tmp).unwrap();
    }

    #[test]
    fn store_round_trips_and_keeps_fields_from_newer_builds() {
        let (root, tmp) = root();
        let newer = json!({
            "version": 1,
            "general": { "share_environment": true, "future_flag": true },
            "future_section": { "x": 1 }
        });
        std::fs::write(tmp.join(FILE_NAME), newer.to_string()).unwrap();
        let store = SettingsStore::load(&root).unwrap();
        assert_eq!(store.get(), Settings::default());
        store.update(&json!({ "general": {} })).unwrap();
        let written = encode(&store.get(), &store.state.lock().unwrap().raw).unwrap();
        store.persist(&written).unwrap();
        let on_disk: Value =
            serde_json::from_slice(&std::fs::read(tmp.join(FILE_NAME)).unwrap()).unwrap();
        // Unknown fields survive; sections this build knows are written with their values.
        let mut expected = newer.clone();
        expected["general"]["max_tool_steps"] = json!(DEFAULT_TOOL_STEPS);
        expected["general"]["scheduled_run_minutes"] = json!(DEFAULT_SCHEDULED_RUN_MINUTES);
        expected["appearance"] = json!({ "theme": "system" });
        expected["native_tools"] = json!({
            "enabled": false,
            "default_policy": "always_allow",
            "tool_policies": {},
            "allow_unsandboxed_commands": false,
            "allow_name_lookups": false,
            "network": "ask",
            "allowed_domains": [],
            "blocked_domains": [],
            "git_author": null
        });
        expected["artifacts"] = json!({
            "enabled": true,
            "default_policy": "always_allow",
            "tool_policies": {},
            "warn_before_canvas_export": true
        });
        assert_eq!(on_disk, expected);
        assert_eq!(SettingsStore::load(&root).unwrap().get(), store.get());
        assert!(store.update(&json!({ "general": { "nope": 1 } })).is_err());
        assert!(store.update(&json!({ "nope": {} })).is_err());
        assert!(store.update(&json!([])).is_err());
        std::fs::remove_dir_all(tmp).unwrap();
    }

    #[test]
    fn share_environment_can_be_turned_off_and_persists() {
        let (root, tmp) = root();
        let store = SettingsStore::load(&root).unwrap();
        let next = store
            .update(&json!({ "general": { "share_environment": false } }))
            .unwrap();
        assert!(!next.general.share_environment);
        assert!(
            !SettingsStore::load(&root)
                .unwrap()
                .get()
                .general
                .share_environment
        );
        assert!(store
            .update(&json!({ "general": { "share_environment": "no" } }))
            .is_err());
        std::fs::remove_dir_all(tmp).unwrap();
    }

    #[test]
    fn unsandboxed_commands_need_their_own_setter() {
        let (root, tmp) = root();
        let store = SettingsStore::load(&root).unwrap();
        let on = json!({ "native_tools": { "allow_unsandboxed_commands": true } });
        assert!(matches!(store.update(&on), Err(Error::InvalidInput(_))));
        assert!(!store.get().native_tools.allow_unsandboxed_commands);
        // Sending the current value back (a whole section) is fine.
        let section = serde_json::to_value(&store.get().native_tools).unwrap();
        store.update(&json!({ "native_tools": section })).unwrap();
        assert!(
            store
                .set_unsandboxed_commands(true)
                .unwrap()
                .native_tools
                .allow_unsandboxed_commands
        );
        assert!(
            SettingsStore::load(&root)
                .unwrap()
                .get()
                .native_tools
                .allow_unsandboxed_commands,
            "persisted"
        );
        let off = json!({ "native_tools": { "allow_unsandboxed_commands": false } });
        assert!(
            store.update(&off).is_err(),
            "turning it off goes through the setter too"
        );
        assert!(
            !store
                .set_unsandboxed_commands(false)
                .unwrap()
                .native_tools
                .allow_unsandboxed_commands
        );
        let ro = SettingsStore::load_read_only(&root).unwrap();
        assert!(
            ro.set_unsandboxed_commands(true).is_err(),
            "the CLI can't flip it"
        );
        std::fs::remove_dir_all(tmp).unwrap();
    }

    #[test]
    fn name_lookups_need_their_own_setter() {
        let (root, tmp) = root();
        let store = SettingsStore::load(&root).unwrap();
        let on = json!({ "native_tools": { "allow_name_lookups": true } });
        assert!(matches!(store.update(&on), Err(Error::InvalidInput(_))));
        assert!(!store.get().native_tools.allow_name_lookups);
        let section = serde_json::to_value(&store.get().native_tools).unwrap();
        store.update(&json!({ "native_tools": section })).unwrap();
        assert!(
            store
                .set_name_lookups(true)
                .unwrap()
                .native_tools
                .allow_name_lookups
        );
        assert!(
            SettingsStore::load(&root)
                .unwrap()
                .get()
                .native_tools
                .allow_name_lookups,
            "persisted"
        );
        let off = json!({ "native_tools": { "allow_name_lookups": false } });
        assert!(
            store.update(&off).is_err(),
            "turning it off goes through the setter too"
        );
        assert!(
            !store
                .set_name_lookups(false)
                .unwrap()
                .native_tools
                .allow_name_lookups
        );
        let ro = SettingsStore::load_read_only(&root).unwrap();
        assert!(ro.set_name_lookups(true).is_err(), "the CLI can't flip it");
        std::fs::remove_dir_all(tmp).unwrap();
    }

    #[test]
    fn domain_lists_are_stored_canonical_and_bad_entries_refused() {
        let (root, tmp) = root();
        let store = SettingsStore::load(&root).unwrap();
        assert_eq!(store.get().native_tools.network, CommandNetwork::Ask);
        let next = store
            .update(&json!({ "native_tools": {
                "network": "allowed",
                "allowed_domains": ["https://Example.com/path", "*.npmjs.org", "example.com"],
                "blocked_domains": ["evil.example.com"]
            } }))
            .unwrap();
        assert_eq!(next.native_tools.network, CommandNetwork::Allowed);
        assert_eq!(
            next.native_tools.allowed_domains,
            ["example.com", "*.npmjs.org"]
        );
        assert_eq!(
            SettingsStore::load(&root).unwrap().get().native_tools,
            next.native_tools,
            "persisted"
        );
        for bad in [
            json!(["*"]),
            json!(["localhost"]),
            json!(["169.254.169.254"]),
            json!(["8.8.8.0/24"]),
            json!([1]),
        ] {
            let e = store
                .update(&json!({ "native_tools": { "allowed_domains": bad } }))
                .unwrap_err();
            assert!(matches!(e, Error::InvalidInput(_)), "{bad}");
        }
        let many: Vec<String> = (0..=crate::sandbox::network::MAX_DOMAINS)
            .map(|i| format!("d{i}.example.com"))
            .collect();
        assert!(store
            .update(&json!({ "native_tools": { "blocked_domains": many } }))
            .is_err());
        assert_eq!(store.get().native_tools, next.native_tools, "unchanged");
        assert!(store
            .update(&json!({ "native_tools": { "network": "everything" } }))
            .is_err());

        // A hand-edited file loads in canonical form.
        std::fs::write(
            tmp.join(FILE_NAME),
            json!({ "native_tools": { "allowed_domains": ["API.github.com."] } }).to_string(),
        )
        .unwrap();
        assert_eq!(
            SettingsStore::load(&root)
                .unwrap()
                .get()
                .native_tools
                .allowed_domains,
            ["api.github.com"]
        );
        std::fs::remove_dir_all(tmp).unwrap();
    }

    #[test]
    fn git_author_is_off_by_default_stored_trimmed_and_checked() {
        let (root, tmp) = root();
        let store = SettingsStore::load(&root).unwrap();
        assert_eq!(store.get().native_tools.git_author, None, "the app's own");
        let next = store
            .update(&json!({ "native_tools": { "git_author": {
                "name": "  Ada Lovelace ", "email": "ada@example.com\t"
            } } }))
            .unwrap();
        let ada = GitIdentity {
            name: "Ada Lovelace".into(),
            email: "ada@example.com".into(),
        };
        assert_eq!(next.native_tools.git_author.as_ref(), Some(&ada));
        assert_eq!(
            SettingsStore::load(&root).unwrap().get().native_tools,
            next.native_tools,
            "persisted"
        );
        for (name, email) in [
            ("", "ada@example.com"),
            ("Ada", " "),
            ("Ada\n[core]", "ada@example.com"),
            ("Ada <x@y.z>", "ada@example.com"),
            ("Ada", "ada@example.com>"),
            ("Ada", "ada example.com"),
            ("Ada", "ada at example.com"),
            (&"a".repeat(MAX_GIT_NAME + 1), "ada@example.com"),
        ] {
            let e = store
                .update(
                    &json!({ "native_tools": { "git_author": { "name": name, "email": email } } }),
                )
                .unwrap_err();
            assert!(matches!(e, Error::InvalidInput(_)), "{name:?} {email:?}");
        }
        assert!(store
            .update(&json!({ "native_tools": { "git_author": { "name": "Ada" } } }))
            .is_err());
        assert_eq!(store.get().native_tools.git_author.as_ref(), Some(&ada));
        let cleared = store
            .update(&json!({ "native_tools": { "git_author": null } }))
            .unwrap();
        assert_eq!(cleared.native_tools.git_author, None);
        std::fs::remove_dir_all(tmp).unwrap();
    }

    #[test]
    fn the_saved_git_author_is_read_from_the_file_not_a_loaded_store() {
        let (root, tmp) = root();
        assert_eq!(saved_git_author(root.path()), None, "no file");
        let app = SettingsStore::load(&root).unwrap();
        app.update(&json!({ "native_tools": { "git_author": {
            "name": "Ada", "email": "ada@example.com"
        } } }))
        .unwrap();
        // The command line loaded its settings while the author was set.
        let cli = SettingsStore::load_read_only(&root).unwrap();
        app.update(&json!({ "native_tools": { "git_author": null } }))
            .unwrap();
        assert!(cli.get().native_tools.git_author.is_some(), "a stale copy");
        assert_eq!(saved_git_author(root.path()), None, "the file says cleared");
        app.update(&json!({ "native_tools": { "git_author": {
            "name": "Ada", "email": "ada@example.com"
        } } }))
        .unwrap();
        assert_eq!(
            saved_git_author(root.path()).map(|a| a.email),
            Some("ada@example.com".into())
        );
        // A file that can't be read gives the app's identity.
        std::fs::write(root.path().join(FILE_NAME), "{ not json").unwrap();
        assert_eq!(saved_git_author(root.path()), None);
        std::fs::remove_dir_all(tmp).unwrap();
    }

    #[test]
    fn run_command_asks_unless_set_explicitly() {
        let mut s = NativeToolsSettings::default();
        assert_eq!(s.policy("read_file"), ToolPolicy::AlwaysAllow);
        assert_eq!(s.policy(RUN_COMMAND), ToolPolicy::Ask);
        s.tool_policies
            .insert(RUN_COMMAND.into(), ToolPolicy::AlwaysAllow);
        assert_eq!(s.policy(RUN_COMMAND), ToolPolicy::AlwaysAllow);
    }

    #[test]
    fn search_files_follows_read_and_list_until_set() {
        use ToolPolicy::*;
        let mut s = NativeToolsSettings {
            default_policy: Ask,
            ..NativeToolsSettings::default()
        };
        assert_eq!(
            s.policy("search_files"),
            Ask,
            "the default, with no entries"
        );
        // The stricter of the two, each its own entry or the default.
        let cases = [
            (Some(AlwaysAllow), None, Ask),
            (Some(AlwaysAllow), Some(AlwaysAllow), AlwaysAllow),
            (Some(AlwaysAllow), Some(Ask), Ask),
            (None, Some(AlwaysAllow), Ask),
            (Some(Block), Some(AlwaysAllow), Block),
            (Some(AlwaysAllow), Some(Block), Block),
        ];
        for (read, list, want) in cases {
            for (tool, p) in [("read_file", read), ("list_files", list)] {
                match p {
                    Some(p) => s.tool_policies.insert(tool.into(), p),
                    None => s.tool_policies.remove(tool),
                };
            }
            assert_eq!(
                s.policy("search_files"),
                want,
                "read {read:?}, list {list:?}"
            );
        }
        let all_allowed = NativeToolsSettings::default();
        assert_eq!(all_allowed.default_policy, AlwaysAllow);
        assert_eq!(all_allowed.policy("search_files"), AlwaysAllow);
        // Its own entry wins, either way.
        s.tool_policies.insert("search_files".into(), AlwaysAllow);
        assert_eq!(s.policy("search_files"), AlwaysAllow);
        s.tool_policies.insert("read_file".into(), AlwaysAllow);
        s.tool_policies.insert("list_files".into(), AlwaysAllow);
        s.tool_policies.insert("search_files".into(), Block);
        assert_eq!(s.policy("search_files"), Block);
        // No other tool follows them.
        s.tool_policies.clear();
        s.tool_policies.insert("read_file".into(), Block);
        assert_eq!(s.policy("list_files"), Ask);
        assert_eq!(s.policy("write_file"), Ask);
    }

    #[cfg(unix)]
    #[test]
    fn file_is_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let (root, tmp) = root();
        let store = SettingsStore::load(&root).unwrap();
        store
            .persist(&encode(&store.get(), &Map::new()).unwrap())
            .unwrap();
        let mode = std::fs::metadata(tmp.join(FILE_NAME))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
        std::fs::remove_dir_all(tmp).unwrap();
    }

    #[test]
    fn file_with_fewer_fields_loads_defaults_for_new_ones() {
        let (old, _) = decode::<Fake>(br#"{"version":1,"appearance":{"theme":"dark"}}"#).unwrap();
        assert_eq!(old.appearance.theme, "dark");
        assert_eq!(old.appearance.font_size, 14);
        assert_eq!(old.tools, FakeTools::default());
        let (empty, _) = decode::<Fake>(b"{}").unwrap();
        assert_eq!(empty, Fake::default());
    }

    #[test]
    fn stored_value_failing_validation_is_corrupt() {
        assert!(decode::<Fake>(br#"{"appearance":{"font_size":99}}"#).is_err());
        assert!(decode::<Fake>(br#"{"appearance":{"font_size":"big"}}"#).is_err());
    }

    #[test]
    fn patch_replaces_only_named_fields() {
        let next = apply_patch(
            &Fake::default(),
            &json!({ "appearance": { "theme": "dark" } }),
        )
        .unwrap();
        assert_eq!(next.appearance.theme, "dark");
        assert_eq!(next.appearance.font_size, 14);
        let next = apply_patch(&next, &json!({ "tools": { "sandbox": true } })).unwrap();
        assert_eq!(next.appearance.theme, "dark");
        assert!(next.tools.sandbox);
    }

    #[test]
    fn patch_rejects_unknown_keys_wrong_types_and_invalid_values() {
        let base = Fake::default();
        for bad in [
            json!(null),
            json!({ "nope": {} }),
            json!({ "appearance": "dark" }),
            json!({ "appearance": { "colour": "red" } }),
            json!({ "appearance": { "font_size": "big" } }),
            json!({ "appearance": { "font_size": 99 } }),
        ] {
            assert!(
                matches!(apply_patch(&base, &bad), Err(Error::InvalidInput(_))),
                "accepted {bad}"
            );
        }
    }

    #[test]
    fn encode_overlays_known_fields_on_the_raw_file() {
        let (value, raw) = decode::<Fake>(
            br#"{"version":1,"appearance":{"theme":"dark","accent":"teal"},"later":{"a":1}}"#,
        )
        .unwrap();
        let next = apply_patch(&value, &json!({ "appearance": { "theme": "light" } })).unwrap();
        let doc = Value::Object(encode(&next, &raw).unwrap());
        assert_eq!(
            doc,
            json!({
                "version": 1,
                "appearance": { "theme": "light", "font_size": 14, "accent": "teal" },
                "tools": { "sandbox": false },
                "later": { "a": 1 }
            })
        );
    }

    #[test]
    fn theme_defaults_to_system_and_accepts_only_known_values() {
        assert_eq!(Settings::default().appearance.theme, Theme::System);
        let base = Settings::default();
        for (value, theme) in [
            ("system", Theme::System),
            ("light", Theme::Light),
            ("dark", Theme::Dark),
        ] {
            let next = apply_patch(&base, &json!({ "appearance": { "theme": value } })).unwrap();
            assert_eq!(next.appearance.theme, theme);
        }
        for bad in [json!("Dark"), json!("sepia"), json!(1), json!(null)] {
            assert!(
                matches!(
                    apply_patch(&base, &json!({ "appearance": { "theme": bad } })),
                    Err(Error::InvalidInput(_))
                ),
                "accepted {bad}"
            );
        }
    }

    #[test]
    fn native_tools_default_off_and_reject_a_block_default() {
        let base = Settings::default();
        assert!(!base.native_tools.enabled);
        assert_eq!(base.native_tools.default_policy, ToolPolicy::AlwaysAllow);
        let (old, _) = decode::<Settings>(br#"{"version":1,"general":{}}"#).unwrap();
        assert_eq!(old.native_tools, NativeToolsSettings::default());
        let next = apply_patch(
            &base,
            &json!({ "native_tools": { "enabled": true, "default_policy": "ask" } }),
        )
        .unwrap();
        assert!(next.native_tools.enabled);
        assert_eq!(next.native_tools.default_policy, ToolPolicy::Ask);
        assert!(matches!(
            apply_patch(
                &base,
                &json!({ "native_tools": { "default_policy": "block" } })
            ),
            Err(Error::InvalidInput(_))
        ));
    }

    #[test]
    fn native_tool_policies_override_the_default_and_may_disable() {
        let base = Settings::default();
        let next = apply_patch(
            &base,
            &json!({ "native_tools": { "default_policy": "ask", "tool_policies": {
                "read_file": "always_allow", "write_file": "block", "future_tool": "ask"
            } } }),
        )
        .unwrap()
        .native_tools;
        assert_eq!(next.policy("read_file"), ToolPolicy::AlwaysAllow);
        assert_eq!(next.policy("write_file"), ToolPolicy::Block);
        assert_eq!(next.policy("edit_file"), ToolPolicy::Ask, "falls back");
        assert!(next.tool_policies.contains_key("future_tool"), "kept");
        for bad in [
            json!({ " read_file": "ask" }),
            json!({ "": "ask" }),
            json!({ "read_file": "sometimes" }),
            json!(["read_file"]),
        ] {
            assert!(
                apply_patch(&base, &json!({ "native_tools": { "tool_policies": bad } })).is_err(),
                "accepted {bad}"
            );
        }
    }

    #[test]
    fn artifacts_default_on_and_take_tool_policies() {
        let base = Settings::default();
        assert!(base.artifacts.enabled);
        let (old, _) = decode::<Settings>(br#"{"version":1,"general":{}}"#).unwrap();
        assert_eq!(old.artifacts, ArtifactSettings::default());
        let next = apply_patch(
            &base,
            &json!({ "artifacts": { "enabled": false, "tool_policies": { "show_chart": "ask" } } }),
        )
        .unwrap()
        .artifacts;
        assert!(!next.enabled);
        assert_eq!(next.policy("show_chart"), ToolPolicy::Ask);
        assert!(apply_patch(
            &base,
            &json!({ "artifacts": { "default_policy": "block" } })
        )
        .is_err());
    }

    #[test]
    fn the_canvas_export_notice_is_on_until_turned_off() {
        let base = Settings::default();
        assert!(base.artifacts.warn_before_canvas_export);
        let (old, _) =
            decode::<Settings>(br#"{"version":1,"artifacts":{"enabled":true}}"#).unwrap();
        assert!(old.artifacts.warn_before_canvas_export);
        let next = apply_patch(
            &base,
            &json!({ "artifacts": { "warn_before_canvas_export": false } }),
        )
        .unwrap();
        assert!(!next.artifacts.warn_before_canvas_export);
        assert!(apply_patch(
            &base,
            &json!({ "artifacts": { "warn_before_canvas_export": "no" } })
        )
        .is_err());
    }

    #[test]
    fn artifact_policies_saved_under_an_old_tool_name_carry_over() {
        for (stored, policy) in [
            ("block", ToolPolicy::Block),
            ("ask", ToolPolicy::Ask),
            ("always_allow", ToolPolicy::AlwaysAllow),
        ] {
            let (root, tmp) = root();
            let file = json!({ "version": 1, "artifacts": {
                "default_policy": if stored == "always_allow" { "ask" } else { "always_allow" },
                "tool_policies": { "create_chart": stored, "future_tool": "ask" },
            } });
            std::fs::write(tmp.join(FILE_NAME), file.to_string()).unwrap();
            for store in [
                SettingsStore::load(&root).unwrap(),
                SettingsStore::load_read_only(&root).unwrap(),
            ] {
                let a = store.get().artifacts;
                assert_eq!(a.policy("show_chart"), policy, "{stored}");
                assert!(!a.tool_policies.contains_key("create_chart"));
                assert_eq!(a.policy("future_tool"), ToolPolicy::Ask, "others kept");
            }

            // The next write stores it under the new name only.
            let store = SettingsStore::load(&root).unwrap();
            store
                .update(&json!({ "general": { "share_environment": false } }))
                .unwrap();
            let on_disk: Value =
                serde_json::from_slice(&std::fs::read(tmp.join(FILE_NAME)).unwrap()).unwrap();
            assert_eq!(
                on_disk["artifacts"]["tool_policies"],
                json!({ "show_chart": stored, "future_tool": "ask" })
            );
            std::fs::remove_dir_all(tmp).unwrap();
        }

        // A policy already saved under the new name wins.
        let mut a = ArtifactSettings::default();
        a.tool_policies
            .insert("create_chart".into(), ToolPolicy::Block);
        a.tool_policies.insert("show_chart".into(), ToolPolicy::Ask);
        a.migrate_renamed_tools();
        assert_eq!(
            a.tool_policies,
            BTreeMap::from([("show_chart".into(), ToolPolicy::Ask)])
        );
    }

    #[test]
    fn tool_step_limit_defaults_and_is_bounded() {
        let base = Settings::default();
        assert_eq!(base.general.max_tool_steps, DEFAULT_TOOL_STEPS);
        let (old, _) = decode::<Settings>(br#"{"version":1,"general":{}}"#).unwrap();
        assert_eq!(old.general.max_tool_steps, DEFAULT_TOOL_STEPS);
        for ok in [1, 40, MAX_TOOL_STEPS] {
            let next = apply_patch(&base, &json!({ "general": { "max_tool_steps": ok } })).unwrap();
            assert_eq!(next.general.max_tool_steps, ok);
        }
        for bad in [
            json!(0),
            json!(MAX_TOOL_STEPS + 1),
            json!(-3),
            json!(2.5),
            json!("10"),
        ] {
            assert!(
                apply_patch(&base, &json!({ "general": { "max_tool_steps": bad } })).is_err(),
                "accepted {bad}"
            );
        }
        assert!(decode::<Settings>(br#"{"general":{"max_tool_steps":0}}"#).is_err());
    }

    #[test]
    fn the_scheduled_run_limit_defaults_is_bounded_and_can_be_off() {
        let (old, _) = decode::<Settings>(br#"{"version":1,"general":{}}"#).unwrap();
        assert_eq!(
            old.general.scheduled_run_limit(),
            Some(Duration::from_secs(120 * 60))
        );
        let set = |v: Value| {
            apply_patch(
                &Settings::default(),
                &json!({ "general": { "scheduled_run_minutes": v } }),
            )
        };
        assert_eq!(set(json!(0)).unwrap().general.scheduled_run_limit(), None);
        assert_eq!(
            set(json!(1)).unwrap().general.scheduled_run_limit(),
            Some(Duration::from_secs(60))
        );
        assert!(set(json!(MAX_SCHEDULED_RUN_MINUTES)).is_ok());
        for bad in [json!(MAX_SCHEDULED_RUN_MINUTES + 1), json!(-1), json!(1.5)] {
            assert!(set(bad.clone()).is_err(), "accepted {bad}");
        }
    }

    #[test]
    fn tool_steps_resolve_from_agent_then_global_with_an_unattended_cap() {
        assert_eq!(resolve_tool_steps(25, None, false), 25);
        assert_eq!(resolve_tool_steps(25, Some(40), false), 40);
        assert_eq!(resolve_tool_steps(25, None, true), 8, "unattended cap");
        assert_eq!(resolve_tool_steps(5, None, true), 5, "a lower global wins");
        assert_eq!(
            resolve_tool_steps(25, Some(30), true),
            30,
            "the agent decides"
        );
        assert_eq!(resolve_tool_steps(0, None, false), 1);
        assert_eq!(
            resolve_tool_steps(25, Some(1000), false),
            100,
            "hard ceiling"
        );
    }

    #[test]
    fn theme_persists_across_loads() {
        let (root, tmp) = root();
        let store = SettingsStore::load(&root).unwrap();
        store
            .update(&json!({ "appearance": { "theme": "dark" } }))
            .unwrap();
        let reloaded = SettingsStore::load(&root).unwrap().get();
        assert_eq!(reloaded.appearance.theme, Theme::Dark);
        std::fs::remove_dir_all(tmp).unwrap();
    }
}
