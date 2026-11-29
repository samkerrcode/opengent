//! Assembles a run's tools from both sources — the built-in native tools and connected MCP
//! servers — into one `RunTools`, one system-prompt section and one dispatch host.

use std::sync::Arc;

use serde_json::Value;
use tokio_util::sync::CancellationToken;

use super::context::tools_prompt;
use super::tools::{resolve_on_demand, RunTools, ToolFuture, ToolHost, ToolNamer, ToolOutput};
use crate::domain::{Message, ToolPolicy};
use crate::mcp::{McpManager, PermissionScope};
use crate::native::{is_reserved_server, BuiltinHost};

/// The run's catalog, its prompt section and the estimated definition cost — or `None`
/// when neither the built-ins nor any server offers anything. Built-ins are pinned: always
/// offered, even when MCP tools load on demand (which is decided from MCP tools only).
pub(crate) fn prepare(
    mcp: &Arc<McpManager>,
    builtin: Option<BuiltinHost>,
    history: &[Message],
    context_window: u32,
    scope: PermissionScope,
) -> Option<(RunTools, String, u32)> {
    let builtin = builtin.and_then(|host| {
        let (entries, disabled, brief) = host.catalog()?;
        Some((host, entries, disabled, brief))
    });
    let mut namer = ToolNamer::new();
    let collected = mcp.collect_tools(&scope, &mut namer);
    if collected.entries.is_empty() && builtin.is_none() {
        return None;
    }
    let on_demand = !collected.entries.is_empty()
        && resolve_on_demand(&collected.settings, &collected.entries, context_window);
    let mut catalog = Vec::new();
    let mut disabled = collected.disabled;
    let mut pinned = Vec::new();
    let mut brief = None;
    let mut native_host = None;
    if let Some((host, entries, off, b)) = builtin {
        pinned.extend(entries.iter().map(|e| e.spec.name.clone()));
        catalog.extend(entries);
        disabled.extend(off);
        brief = Some(b);
        native_host = Some(host);
    }
    catalog.extend(collected.entries);
    let host: Arc<dyn ToolHost> = Arc::new(CompositeHost {
        builtin: native_host,
        mcp: mcp.scoped_host(scope),
    });
    let tools = RunTools::new(
        host,
        catalog,
        on_demand,
        collected.settings.search_limit as usize,
        history,
        context_window,
    )
    .with_disabled(disabled)
    .with_pinned(pinned);
    let def_tokens = tools.definition_tokens();
    let prompt = tools_prompt(&collected.briefs, brief.as_ref(), on_demand);
    Some((tools, prompt, def_tokens))
}

/// Routes reserved `builtin:` ids to the built-in host and everything else to MCP.
struct CompositeHost {
    builtin: Option<BuiltinHost>,
    mcp: Arc<dyn ToolHost>,
}

impl CompositeHost {
    fn route(&self, server_id: &str) -> Option<&dyn ToolHost> {
        if is_reserved_server(server_id) {
            self.builtin.as_ref().map(|b| b as &dyn ToolHost)
        } else {
            Some(self.mcp.as_ref())
        }
    }
}

impl ToolHost for CompositeHost {
    fn policy(&self, server_id: &str, tool: &str) -> ToolPolicy {
        self.route(server_id)
            .map_or(ToolPolicy::Block, |h| h.policy(server_id, tool))
    }

    fn set_policy(&self, server_id: &str, tool: &str, policy: ToolPolicy) {
        if let Some(h) = self.route(server_id) {
            h.set_policy(server_id, tool, policy);
        }
    }

    fn call(
        &self,
        server_id: &str,
        tool: &str,
        arguments: Value,
        cancel: CancellationToken,
    ) -> ToolFuture {
        match self.route(server_id) {
            Some(h) => h.call(server_id, tool, arguments, cancel),
            None => Box::pin(async {
                ToolOutput::text("native tools are not available in this run", true)
            }),
        }
    }
}
