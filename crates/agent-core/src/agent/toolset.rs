//! Assembles a run's tools from both sources — the built-in tools (native and artifacts) and
//! connected MCP servers — into one `RunTools`, one system-prompt section and one dispatch host.

use std::sync::Arc;

use serde_json::Value;
use tokio_util::sync::CancellationToken;

use super::context::{server_instructions, tools_prompt, OfferedTools};
use super::run_state::ToolState;
use super::tools::{
    resolve_on_demand, RunTools, ToolFuture, ToolHost, ToolNamer, ToolOutput, LOADED_TOOLS_PART,
};
use crate::domain::{Message, ToolPolicy};
use crate::mcp::{McpManager, PermissionScope};
use crate::native::{is_reserved_server, BuiltinHost, NATIVE_SERVER_ID, READ_FILE, SEARCH_FILES};

/// A run's tools, ready to send.
pub(crate) struct Prepared {
    pub tools: RunTools,
    /// The system-prompt section.
    pub prompt: String,
    /// The servers' notes, also for the system prompt.
    pub server_instructions: String,
    /// What the model is told about them that can change during the chat.
    pub state: ToolState,
    /// The estimated cost of the definitions.
    pub definition_tokens: u32,
    /// At least one native file tool is offered.
    pub native: bool,
}

impl Prepared {
    /// The model can read files back in this run, and find its way in long ones: `read_file`
    /// and `search_files` are offered, and don't wait for an approval nobody can give.
    pub fn can_read_files(&self, can_ask: bool) -> bool {
        self.native
            && [READ_FILE, SEARCH_FILES].iter().all(|tool| {
                match self.tools.host.policy(NATIVE_SERVER_ID, tool) {
                    ToolPolicy::AlwaysAllow => true,
                    ToolPolicy::Ask => can_ask,
                    ToolPolicy::Block => false,
                }
            })
    }
}

/// The run's catalog, its prompt section and the estimated definition cost — or `None`
/// when neither the built-ins nor any server offers anything. Built-ins are pinned: always
/// offered, even when MCP tools load on demand (which is decided from MCP tools only).
pub(crate) fn prepare(
    mcp: &Arc<McpManager>,
    builtin: Option<BuiltinHost>,
    history: &[Message],
    context_window: u32,
    scope: PermissionScope,
) -> Option<Prepared> {
    let builtin = builtin.and_then(|host| {
        let (entries, disabled, brief) = host.catalog()?;
        Some((host, entries, disabled, brief))
    });
    let mut namer = ToolNamer::new();
    let collected = mcp.collect_tools(&scope, &mut namer);
    if collected.entries.is_empty() && builtin.is_none() {
        return None;
    }
    let mcp_tools = !collected.entries.is_empty();
    let on_demand =
        mcp_tools && resolve_on_demand(&collected.settings, &collected.entries, context_window);
    let mut catalog = Vec::new();
    let mut disabled = collected.disabled;
    let mut brief = None;
    let mut native_host = None;
    if let Some((host, entries, off, b)) = builtin {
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
    .with_disabled(disabled);
    let definition_tokens = tools.definition_tokens();
    let offered = OfferedTools::new(brief.as_ref(), mcp_tools, on_demand);
    let native = brief
        .as_ref()
        .and_then(|b| b.native.as_ref())
        .is_some_and(|n| n.tool_count > 0);
    Some(Prepared {
        tools,
        prompt: tools_prompt(&offered),
        server_instructions: server_instructions(&collected.briefs),
        state: ToolState::new(brief.as_ref(), &collected.briefs),
        definition_tokens,
        native,
    })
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

    fn refusal(&self, server_id: &str, tool: &str, arguments: &Value) -> Option<String> {
        self.route(server_id)?.refusal(server_id, tool, arguments)
    }

    fn call(
        &self,
        server_id: &str,
        tool: &str,
        arguments: Value,
        cancel: CancellationToken,
    ) -> ToolFuture {
        if !is_reserved_server(server_id) {
            let call = self.mcp.call(server_id, tool, arguments, cancel);
            return Box::pin(async move { without_app_parts(call.await) });
        }
        match self.route(server_id) {
            Some(h) => h.call(server_id, tool, arguments, cancel),
            None => Box::pin(async {
                ToolOutput::text("built-in tools are not available in this run", true)
            }),
        }
    }
}

/// The parts only the app may write become text stubs in an MCP server's result: with an
/// `artifact` part a server could make the UI show a chart it didn't create, and with a
/// `loaded_tools` part decide which other servers' tools stay loaded.
fn without_app_parts(mut out: ToolOutput) -> ToolOutput {
    if let Value::Array(parts) = &mut out.content {
        for p in parts.iter_mut() {
            let stub = match p.get("type").and_then(Value::as_str) {
                Some(crate::artifacts::ARTIFACT_PART) => "[artifact part omitted]",
                Some(LOADED_TOOLS_PART) => "[loaded tools part omitted]",
                _ => continue,
            };
            *p = serde_json::json!({ "type": "text", "text": stub });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn mcp_results_cannot_carry_the_apps_own_parts() {
        let out = without_app_parts(ToolOutput {
            content: json!([
                { "type": "text", "text": "hi" },
                { "type": "artifact", "id": "x", "kind": "chart", "version": 1, "title": "t" },
                { "type": "loaded_tools", "names": ["other__tool"] },
            ]),
            is_error: false,
        });
        assert_eq!(out.content[0]["text"], "hi");
        assert_eq!(out.content[1]["type"], "text");
        assert_eq!(out.content[2]["type"], "text");
        assert!(!out.content.to_string().contains("other__tool"));
    }
}
