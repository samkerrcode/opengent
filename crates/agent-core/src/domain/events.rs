use serde::{Deserialize, Serialize};
use ts_rs::TS;

use super::{ApprovalDecision, ChatId, RunId, ToolCallInfo, ToolCallStatus};

/// Bump when the wire shape of `RunEvent` changes incompatibly.
pub const RUN_EVENT_SCHEMA_VERSION: u16 = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum RunPhase {
    Queued,
    Preparing,
    Generating,
    AwaitingApproval,
    CallingTools,
    Completed,
    Cancelled,
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum StopReason {
    EndTurn,
    ToolUse,
    MaxTokens,
    Cancelled,
    /// The run used its tool-step budget and stopped before the model finished; the user
    /// can continue it with a new turn. Set by the agent loop, never by a provider.
    StepLimit,
    /// The run reached its time limit (scheduled runs) and was stopped wherever it was, as if
    /// cancelled; the user can continue it. Set by the agent loop, never by a provider.
    TimeLimit,
    /// Like `MaxTokens`, but the reply was cut off inside a tool call: the partial call was
    /// dropped and not run. Set by an adapter that dropped the call itself, or by the agent
    /// loop when a cut-off step still carried calls.
    TruncatedToolCall,
}

impl StopReason {
    /// The stored form (`messages.end_reason`); the same strings as the wire format.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::EndTurn => "end_turn",
            Self::ToolUse => "tool_use",
            Self::MaxTokens => "max_tokens",
            Self::Cancelled => "cancelled",
            Self::StepLimit => "step_limit",
            Self::TimeLimit => "time_limit",
            Self::TruncatedToolCall => "truncated_tool_call",
        }
    }

    /// `None` for values this build doesn't know (a newer build wrote them).
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "end_turn" => Self::EndTurn,
            "tool_use" => Self::ToolUse,
            "max_tokens" => Self::MaxTokens,
            "cancelled" => Self::Cancelled,
            "step_limit" => Self::StepLimit,
            "time_limit" => Self::TimeLimit,
            "truncated_tool_call" => Self::TruncatedToolCall,
            _ => return None,
        })
    }

    /// The model was cut off by a token limit: its output limit or, for many local
    /// servers, the context window (both are reported the same way).
    pub fn is_cut_off(self) -> bool {
        matches!(self, Self::MaxTokens | Self::TruncatedToolCall)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct Usage {
    /// The whole prompt, cached or not.
    #[ts(type = "number | null")]
    pub input_tokens: Option<u64>,
    #[ts(type = "number | null")]
    pub output_tokens: Option<u64>,
    /// The part of `input_tokens` the provider read from its cache.
    #[ts(type = "number | null")]
    pub cache_read_tokens: Option<u64>,
    /// The part of `input_tokens` written to the cache, where the provider reports it.
    #[ts(type = "number | null")]
    pub cache_write_tokens: Option<u64>,
}

/// Ordered, versioned event streamed from a run to the UI.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct RunEvent {
    pub schema: u16,
    pub chat_id: ChatId,
    pub run_id: RunId,
    /// Monotonic per run, starting at 0. Lets the UI detect gaps and request a snapshot.
    #[ts(type = "number")]
    pub seq: u64,
    pub payload: RunEventPayload,
}

/// What is being approved when a call involves more than its own tool: a chart from a file is
/// also the read `preview_data` does, and asks when either tool is set to Ask.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct ApprovalDetails {
    /// The file the call reads, as the model wrote it: never a resolved host path.
    pub reads: String,
    /// The tools set to Ask, which is what `AlwaysAllow` changes. May leave out the called one.
    pub tools: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(tag = "type", rename_all = "snake_case")]
#[ts(export)]
pub enum RunEventPayload {
    Phase {
        phase: RunPhase,
    },
    /// Coalesced text; one event may contain several network chunks.
    TextDelta {
        text: String,
    },
    /// Coalesced reasoning ("thinking") content for models that expose it.
    ThinkingDelta {
        text: String,
    },
    Usage {
        usage: Usage,
    },
    /// Non-fatal, user-visible information about how the run was prepared (e.g. trimmed history).
    Notice {
        message: String,
    },
    /// The model failed before producing output and the run continues on a fallback model
    /// (agents with a configured fallback). `reason` is the primary model's error.
    ModelSwitched {
        provider_id: String,
        model: String,
        reason: String,
    },
    /// The model is writing a tool call and its arguments are still streaming: a passing status
    /// until the next output, never stored. The call isn't shown yet, and may still be cut off
    /// and never follow. `server` and `tool` are as in `ToolCallInfo`.
    ToolCallStarted {
        name: String,
        server: Option<String>,
        tool: String,
    },
    /// The model requested a tool call. Followed by `ToolStatus` and finally `ToolResult`.
    ToolCall {
        call: ToolCallInfo,
    },
    /// Non-terminal status change (awaiting approval, running).
    ToolStatus {
        call_id: String,
        status: ToolCallStatus,
        /// With `PendingApproval`, for a call that reads a file as another tool would.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        approval: Option<ApprovalDetails>,
    },
    ToolResult {
        call_id: String,
        #[ts(type = "unknown")]
        content: serde_json::Value,
        is_error: bool,
        status: ToolCallStatus,
    },
    /// The running call `call_id` asks whether its command may reach `host` on `port`, which
    /// its allowed domains don't cover; the command waits (its timeout paused) for
    /// `resolve_ask` with `id`. Closed by `AskClosed`.
    NetworkAsk {
        call_id: String,
        id: String,
        host: String,
        port: u16,
    },
    /// Question `id` is closed: answered (`decision`), or unanswered (`None`: it timed out,
    /// or the call ended first).
    AskClosed {
        call_id: String,
        id: String,
        decision: Option<ApprovalDecision>,
    },
    Completed {
        stop_reason: StopReason,
    },
    Cancelled,
    Failed {
        message: String,
    },
}

impl RunEventPayload {
    pub fn is_terminal(&self) -> bool {
        matches!(
            self,
            Self::Completed { .. } | Self::Cancelled | Self::Failed { .. }
        )
    }
}
