//! The built-in tools' `ToolHost` for one run, and their view in a permission scope.

use std::sync::{Arc, Mutex};

use serde_json::Value;
use tokio_util::sync::CancellationToken;

use super::files::{self, TOOLS};
use super::paths::{Root, Roots};
use super::{NativeTools, NATIVE_DISPLAY_NAME, NATIVE_SERVER_ID};
use crate::agent::tools::{definitions_tokens, ToolEntry, ToolFuture, ToolHost, ToolOutput};
use crate::domain::{ChatId, ToolPolicy};
use crate::mcp::{McpManager, PermissionScope, ScopePolicies, ScopedServerView, ScopedToolView};
use crate::providers::ToolSpec;
use crate::settings::SettingsStore;
use crate::storage::{AttachmentMeta, AttachmentStore};

/// What the system prompt says about the built-in tools.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct BuiltinBrief {
    /// `(alias, writable)` of each granted folder.
    pub folders: Vec<(String, bool)>,
    pub tool_count: usize,
    /// Built-ins turned off in this scope.
    pub disabled: Vec<String>,
}

struct Inner {
    native: Arc<NativeTools>,
    attachments: Arc<AttachmentStore>,
    chat_id: ChatId,
    folders: Vec<Root>,
    inputs: Vec<AttachmentMeta>,
    result_cap: usize,
    /// Set by the run's first call: the workspace exists and inputs were copied.
    roots: Mutex<Option<Arc<Roots>>>,
}

impl Inner {
    /// The run's roots. The caller holds this chat's workspace lifecycle read lock, so
    /// deletion cannot remove the directory while a blocking filesystem operation uses it.
    fn roots(&self, cancel: &CancellationToken) -> crate::Result<Arc<Roots>> {
        let mut guard = self.roots.lock().expect("roots lock");
        if let Some(r) = guard.as_ref() {
            return Ok(r.clone());
        }
        let workspace = self.native.open_workspace(self.chat_id)?;
        workspace.copy_inputs(&self.inputs, &self.attachments, cancel);
        if cancel.is_cancelled() {
            return Err(crate::Error::InvalidInput("cancelled".into()));
        }
        let roots = Arc::new(Roots {
            workspace: Root {
                alias: None,
                path: workspace.path().to_path_buf(),
                writable: true,
            },
            folders: self.folders.clone(),
        });
        *guard = Some(roots.clone());
        Ok(roots)
    }
}

/// Runs the built-in file tools for one run. Policies resolve in the run's scope at every
/// dispatch, with Settings → Native tools read live (off = blocked).
#[derive(Clone)]
pub(crate) struct BuiltinHost {
    inner: Arc<Inner>,
    settings: Arc<SettingsStore>,
    mcp: Arc<McpManager>,
    scope: PermissionScope,
}

impl BuiltinHost {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        native: Arc<NativeTools>,
        attachments: Arc<AttachmentStore>,
        settings: Arc<SettingsStore>,
        mcp: Arc<McpManager>,
        chat_id: ChatId,
        scope: PermissionScope,
        folders: Vec<Root>,
        inputs: Vec<AttachmentMeta>,
        result_cap: usize,
    ) -> Self {
        Self {
            inner: Arc::new(Inner {
                native,
                attachments,
                chat_id,
                folders,
                inputs,
                result_cap,
                roots: Mutex::new(None),
            }),
            settings,
            mcp,
            scope,
        }
    }

    /// The run's built-in entries, the names it must report as disabled, and the prompt
    /// brief — or `None` when native tools are off in Settings or the scope doesn't use them.
    pub fn catalog(&self) -> Option<(Vec<ToolEntry>, Vec<String>, BuiltinBrief)> {
        let settings = self.settings.get().native_tools;
        if !settings.enabled {
            return None;
        }
        let policies = self.mcp.scope_policies(&self.scope);
        if !policies.allows_server(NATIVE_SERVER_ID) {
            return None;
        }
        let mut entries = Vec::new();
        let mut disabled = Vec::new();
        for t in &TOOLS {
            let Some(r) = policies.resolve(NATIVE_SERVER_ID, t.name, settings.policy(t.name))
            else {
                continue;
            };
            if r.policy == ToolPolicy::Block {
                disabled.push(t.name.to_owned());
                continue;
            }
            let spec = ToolSpec {
                name: t.name.into(),
                description: t.description.into(),
                parameters: (t.parameters)(),
            };
            let def_tokens = definitions_tokens([&spec]);
            entries.push(ToolEntry {
                spec,
                server_id: NATIVE_SERVER_ID.into(),
                server_name: NATIVE_DISPLAY_NAME.into(),
                tool: t.name.into(),
                def_tokens,
            });
        }
        if entries.is_empty() && disabled.is_empty() {
            return None;
        }
        let brief = BuiltinBrief {
            folders: self
                .inner
                .folders
                .iter()
                .filter_map(|f| Some((f.alias.clone()?, f.writable)))
                .collect(),
            tool_count: entries.len(),
            disabled: disabled.clone(),
        };
        Some((entries, disabled, brief))
    }
}

impl ToolHost for BuiltinHost {
    fn policy(&self, server_id: &str, tool: &str) -> ToolPolicy {
        let settings = self.settings.get().native_tools;
        if server_id != NATIVE_SERVER_ID || !settings.enabled || files::def(tool).is_none() {
            return ToolPolicy::Block;
        }
        self.mcp
            .scope_policies(&self.scope)
            .resolve(NATIVE_SERVER_ID, tool, settings.policy(tool))
            .map_or(ToolPolicy::Block, |r| r.policy)
    }

    fn set_policy(&self, server_id: &str, tool: &str, policy: ToolPolicy) {
        self.mcp.grant(&self.scope, server_id, tool, policy);
    }

    fn call(
        &self,
        server_id: &str,
        tool: &str,
        arguments: Value,
        cancel: CancellationToken,
    ) -> ToolFuture {
        let inner = self.inner.clone();
        let host = self.clone();
        let server_id = server_id.to_owned();
        let tool = tool.to_owned();
        Box::pin(async move {
            if cancel.is_cancelled() {
                return ToolOutput::text("cancelled", true);
            }
            if host.policy(&server_id, &tool) == ToolPolicy::Block {
                return ToolOutput::text("this tool is disabled", true);
            }
            let workspace_lock = inner.native.workspace_lock(inner.chat_id);
            let worker_cancel = cancel.clone();
            let ran = tokio::task::spawn_blocking(move || {
                // Even if the async side drops this call after cancellation, the blocking
                // worker re-checks the token before preparation and before committing a
                // write. The read lock also keeps chat deletion from removing the workspace
                // underneath this already-started operation.
                let _read = workspace_lock.read().expect("workspace lock poisoned");
                if worker_cancel.is_cancelled() {
                    return Err("cancelled".into());
                }
                if host.policy(&server_id, &tool) == ToolPolicy::Block {
                    return Err("this tool is disabled".into());
                }
                let roots = inner
                    .roots(&worker_cancel)
                    .map_err(|e| format!("the workspace couldn't be prepared ({e})"))?;
                if worker_cancel.is_cancelled() {
                    return Err("cancelled".into());
                }
                if host.policy(&server_id, &tool) == ToolPolicy::Block {
                    return Err("this tool is disabled".into());
                }
                files::run(&roots, &tool, &arguments, inner.result_cap, &worker_cancel)
            })
            .await;
            match ran {
                Ok(Ok(text)) => ToolOutput::text(text, false),
                Ok(Err(e)) => ToolOutput::text(e, true),
                Err(_) => ToolOutput::text("the tool stopped unexpectedly", true),
            }
        })
    }
}

/// The built-in tools as seen from `scope` (Tools menu, agent editor), in the shape of an
/// MCP server's view. Native tools off in Settings, or a tool disabled there, is a ceiling.
pub fn scoped_view(
    mcp: &McpManager,
    scope: &PermissionScope,
    settings: &SettingsStore,
) -> ScopedServerView {
    let settings = settings.get().native_tools;
    let policies = mcp.scope_policies(scope);
    ScopedServerView {
        server_id: NATIVE_SERVER_ID.into(),
        in_scope: policies.allows_server(NATIVE_SERVER_ID),
        default_policy: match &policies {
            ScopePolicies::Agent(servers) => servers
                .iter()
                .find(|s| s.server_id == NATIVE_SERVER_ID)
                .and_then(|s| s.default_policy),
            _ => None,
        },
        tools: TOOLS
            .iter()
            .map(|t| {
                let r = policies.policy_for(NATIVE_SERVER_ID, t.name, settings.policy(t.name));
                ScopedToolView {
                    name: t.name.into(),
                    in_scope: policies.allows_tool(NATIVE_SERVER_ID, t.name),
                    policy: r.policy,
                    overridden: r.overridden,
                    ceiling: !settings.enabled || r.ceiling,
                    changed: false,
                }
            })
            .collect(),
    }
}
