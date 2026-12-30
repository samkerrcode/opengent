use serde::{Deserialize, Serialize};
use ts_rs::TS;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum Role {
    System,
    User,
    Assistant,
    Tool,
}

/// How a text attachment was sent when not whole. Later requests repeat it, whatever the
/// model, its window or its tools are by then.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "form", rename_all = "snake_case")]
#[ts(export)]
pub enum SentForm {
    /// A description or the first lines, with the workspace path the model reads the file at.
    Preview {
        path: String,
        lines: u32,
        text: String,
    },
    /// At most this many characters from its start.
    Start { chars: u32 },
}

/// Typed content blocks. Provider-specific continuation data (reasoning items, thought
/// signatures, etc.) is preserved verbatim in `ProviderOpaque` so it can be replayed to the
/// same provider and never leaked to a different one.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(tag = "type", rename_all = "snake_case")]
#[ts(export)]
pub enum ContentBlock {
    Text {
        text: String,
    },
    /// Model reasoning streamed before the answer (OpenAI `reasoning_content`, Anthropic
    /// thinking). Displayed to the user but never sent back in request history.
    Thinking {
        text: String,
    },
    /// Reference to an imported attachment; expanded to labeled text when compiling context.
    Attachment {
        id: String,
        name: String,
        mime: String,
        #[ts(type = "number")]
        char_count: i64,
        /// PDFs only: pages in the document. Absent from blocks stored before PDF support.
        #[serde(default)]
        page_count: Option<u32>,
        /// PDFs only: leading pages sent as images when the message was sent.
        #[serde(default)]
        pages_rendered: Option<u32>,
        /// Text only: how it was sent, where that isn't all of it (`agent::attachment_forms`).
        /// Decided once, when the message is sent. Absent from blocks stored before that.
        #[serde(default)]
        sent: Option<SentForm>,
        /// Text only: the user asked for the file itself rather than a preview.
        #[serde(default)]
        send_in_full: bool,
    },
    /// An image ready to send to a vision-capable provider (`data` is base64). Produced by
    /// context compilation for the request path only — never persisted in message blocks.
    /// Shared, not copied, from the attachment payloads it was compiled from.
    Image {
        mime: String,
        #[ts(type = "string")]
        data: std::sync::Arc<str>,
    },
    /// A model-requested tool call. Assistant messages interleave text, calls and their
    /// results in stream order, so one stored message holds a whole multi-step run.
    ToolCall {
        id: String,
        /// Name exposed to the model.
        name: String,
        #[ts(type = "unknown")]
        arguments: serde_json::Value,
        /// Display metadata: MCP server name and original tool name (absent for built-ins).
        #[serde(default)]
        server: Option<String>,
        #[serde(default)]
        tool: Option<String>,
    },
    /// `content` is an array of MCP-style parts (`{"type":"text","text":…}`, …).
    ToolResult {
        call_id: String,
        #[ts(type = "unknown")]
        content: serde_json::Value,
        is_error: bool,
        #[serde(default)]
        status: Option<super::ToolCallStatus>,
    },
    ProviderOpaque {
        provider: String,
        #[ts(type = "unknown")]
        data: serde_json::Value,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct Message {
    pub role: Role,
    pub blocks: Vec<ContentBlock>,
}

impl Message {
    pub fn text(role: Role, text: impl Into<String>) -> Self {
        Self {
            role,
            blocks: vec![ContentBlock::Text { text: text.into() }],
        }
    }
}
