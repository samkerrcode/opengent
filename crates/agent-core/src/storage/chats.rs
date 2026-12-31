use std::collections::HashMap;

use rusqlite::{params, Connection, OptionalExtension, Row};
use serde::{Deserialize, Serialize};
use ts_rs::TS;

use super::db::{now_ms, sql_err};
use crate::agent::run_state::SentState;
use crate::artifacts;
use crate::domain::{
    AgentId, ChatId, ContentBlock, Message, Role, RunId, ScheduleId, StopReason, Usage,
};
use crate::mcp::permissions::ChatToolOverrides;
use crate::native::{NativeToolsConfig, ARTIFACTS_SERVER_ID};
use crate::{Error, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum MessageStatus {
    Complete,
    Streaming,
    /// The app exited while this message was still being generated.
    Interrupted,
    Cancelled,
    Failed,
}

impl MessageStatus {
    fn as_str(self) -> &'static str {
        match self {
            Self::Complete => "complete",
            Self::Streaming => "streaming",
            Self::Interrupted => "interrupted",
            Self::Cancelled => "cancelled",
            Self::Failed => "failed",
        }
    }
    fn parse(s: &str) -> Self {
        match s {
            "streaming" => Self::Streaming,
            "interrupted" => Self::Interrupted,
            "cancelled" => Self::Cancelled,
            "failed" => Self::Failed,
            _ => Self::Complete,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct ChatSummary {
    pub id: ChatId,
    pub title: String,
    #[ts(type = "number")]
    pub created_at: i64,
    #[ts(type = "number")]
    pub updated_at: i64,
    pub provider_id: Option<String>,
    pub model: Option<String>,
    #[ts(type = "number")]
    pub message_count: i64,
    /// Set for chats with a user-configured agent; `agent_name` is its current name.
    pub agent_id: Option<AgentId>,
    pub agent_name: Option<String>,
    /// Set for chats created by a schedule run.
    pub schedule_id: Option<ScheduleId>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct StoredMessage {
    pub id: String,
    pub chat_id: ChatId,
    #[ts(type = "number")]
    pub seq: i64,
    pub role: Role,
    pub blocks: Vec<ContentBlock>,
    pub status: MessageStatus,
    pub model: Option<String>,
    pub run_id: Option<RunId>,
    pub usage: Option<Usage>,
    pub error: Option<String>,
    /// Why a completed assistant reply ended (e.g. `step_limit`: the tool-step budget ran
    /// out before the model finished). `None` for user messages, replies that didn't
    /// complete, and replies stored before this was recorded.
    pub end_reason: Option<StopReason>,
    #[ts(type = "number")]
    pub created_at: i64,
}

impl StoredMessage {
    pub fn to_message(&self) -> Message {
        Message {
            role: self.role,
            blocks: self.blocks.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct ChatDetail {
    pub chat: ChatSummary,
    pub messages: Vec<StoredMessage>,
}

impl ChatDetail {
    /// The view sent to the webview: provider continuation state is replay data for the
    /// model only, so it never crosses IPC.
    pub fn for_display(mut self) -> Self {
        for m in &mut self.messages {
            m.blocks
                .retain(|b| !matches!(b, ContentBlock::ProviderOpaque { .. }));
        }
        self
    }
}

fn role_str(r: Role) -> &'static str {
    match r {
        Role::System => "system",
        Role::User => "user",
        Role::Assistant => "assistant",
        Role::Tool => "tool",
    }
}
fn parse_role(s: &str) -> Role {
    match s {
        "system" => Role::System,
        "assistant" => Role::Assistant,
        "tool" => Role::Tool,
        _ => Role::User,
    }
}

pub(super) fn json<T: Serialize>(v: &T) -> Result<String> {
    serde_json::to_string(v).map_err(|e| Error::Internal(e.to_string()))
}
pub(super) fn parse_id<T: std::str::FromStr>(s: String, what: &str) -> Result<T> {
    s.parse()
        .map_err(|_| Error::Internal(format!("corrupt {what} id `{s}`")))
}

type SummaryRow = (
    String,
    String,
    i64,
    i64,
    Option<String>,
    Option<String>,
    i64,
    Option<String>,
    Option<String>,
    Option<String>,
);

fn summary_from_row(r: &Row<'_>) -> rusqlite::Result<SummaryRow> {
    Ok((
        r.get(0)?,
        r.get(1)?,
        r.get(2)?,
        r.get(3)?,
        r.get(4)?,
        r.get(5)?,
        r.get(6)?,
        r.get(7)?,
        r.get(8)?,
        r.get(9)?,
    ))
}
fn to_summary(t: SummaryRow) -> Result<ChatSummary> {
    Ok(ChatSummary {
        id: parse_id(t.0, "chat")?,
        title: t.1,
        created_at: t.2,
        updated_at: t.3,
        provider_id: t.4,
        model: t.5,
        message_count: t.6,
        agent_id: t.7.map(|s| parse_id(s, "agent")).transpose()?,
        agent_name: t.8,
        schedule_id: t.9.map(|s| parse_id(s, "schedule")).transpose()?,
    })
}

const SUMMARY_SELECT: &str =
    "SELECT c.id, c.title, c.created_at, c.updated_at, c.provider_id, c.model,
    (SELECT COUNT(*) FROM messages m WHERE m.chat_id = c.id), c.agent_id, a.name, c.schedule_id
    FROM chats c LEFT JOIN agents a ON a.id = c.agent_id";

/// Marks messages left in `streaming` state by a previous process as interrupted.
pub(crate) fn recover_interrupted(conn: &Connection) -> Result<()> {
    let n = conn
        .execute(
            "UPDATE messages SET status = 'interrupted', updated_at = ?1 WHERE status = 'streaming'",
            params![now_ms()],
        )
        .map_err(sql_err)?;
    if n > 0 {
        tracing::warn!(
            count = n,
            "marked unfinished messages from a previous session as interrupted"
        );
    }
    Ok(())
}

pub fn create_chat(conn: &Connection, title: &str) -> Result<ChatSummary> {
    create_chat_with(conn, title, None, None)
}

/// Creates a chat, optionally bound to an agent (and the schedule that started it).
pub fn create_chat_with(
    conn: &Connection,
    title: &str,
    agent_id: Option<AgentId>,
    schedule_id: Option<ScheduleId>,
) -> Result<ChatSummary> {
    if let Some(agent) = agent_id {
        super::agents::get_agent(conn, agent)?;
    }
    let id = ChatId::new();
    let now = now_ms();
    conn.execute(
        "INSERT INTO chats (id, title, created_at, updated_at, agent_id, schedule_id)
         VALUES (?1, ?2, ?3, ?3, ?4, ?5)",
        params![
            id.to_string(),
            title,
            now,
            agent_id.map(|a| a.to_string()),
            schedule_id.map(|s| s.to_string())
        ],
    )
    .map_err(sql_err)?;
    get_summary(conn, id)
}

pub fn get_summary(conn: &Connection, id: ChatId) -> Result<ChatSummary> {
    conn.query_row(
        &format!("{SUMMARY_SELECT} WHERE c.id = ?1"),
        params![id.to_string()],
        summary_from_row,
    )
    .optional()
    .map_err(sql_err)?
    .ok_or_else(|| Error::NotFound(format!("chat {id}")))
    .and_then(to_summary)
}

pub fn list_chats(conn: &Connection, limit: usize) -> Result<Vec<ChatSummary>> {
    let mut stmt = conn
        .prepare_cached(&format!(
            "{SUMMARY_SELECT} ORDER BY c.updated_at DESC LIMIT ?1"
        ))
        .map_err(sql_err)?;
    let rows = stmt
        .query_map(params![limit as i64], summary_from_row)
        .map_err(sql_err)?;
    rows.map(|r| r.map_err(sql_err).and_then(to_summary))
        .collect()
}

/// Case-insensitive substring search over titles and message text. Only text and thinking
/// content matches — not tool arguments, ids or provider state (base64 signatures would
/// match almost any short query). The raw `blocks LIKE` is a cheap prefilter so JSON is
/// only expanded for rows that can match.
pub fn search_chats(conn: &Connection, query: &str, limit: usize) -> Result<Vec<ChatSummary>> {
    let pattern = format!("%{}%", query.replace('%', "\\%").replace('_', "\\_"));
    let mut stmt = conn
        .prepare_cached(&format!(
            "{SUMMARY_SELECT} WHERE c.title LIKE ?1 ESCAPE '\\' OR EXISTS (
                SELECT 1 FROM messages m, json_each(m.blocks) b
                WHERE m.chat_id = c.id AND m.blocks LIKE ?1 ESCAPE '\\'
                  AND json_extract(b.value, '$.type') IN ('text', 'thinking')
                  AND json_extract(b.value, '$.text') LIKE ?1 ESCAPE '\\')
             ORDER BY c.updated_at DESC LIMIT ?2"
        ))
        .map_err(sql_err)?;
    let rows = stmt
        .query_map(params![pattern, limit as i64], summary_from_row)
        .map_err(sql_err)?;
    rows.map(|r| r.map_err(sql_err).and_then(to_summary))
        .collect()
}

pub fn get_chat(conn: &Connection, id: ChatId) -> Result<ChatDetail> {
    let chat = get_summary(conn, id)?;
    Ok(ChatDetail {
        chat,
        messages: list_messages(conn, id)?,
    })
}

pub fn list_messages(conn: &Connection, chat_id: ChatId) -> Result<Vec<StoredMessage>> {
    let mut stmt = conn
        .prepare_cached(
            "SELECT id, chat_id, seq, role, blocks, status, model, run_id, usage, error, created_at,
                    end_reason
             FROM messages WHERE chat_id = ?1 ORDER BY seq",
        )
        .map_err(sql_err)?;
    let rows = stmt
        .query_map(params![chat_id.to_string()], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, String>(5)?,
                r.get::<_, Option<String>>(6)?,
                r.get::<_, Option<String>>(7)?,
                r.get::<_, Option<String>>(8)?,
                r.get::<_, Option<String>>(9)?,
                r.get::<_, i64>(10)?,
                r.get::<_, Option<String>>(11)?,
            ))
        })
        .map_err(sql_err)?;
    rows.map(|r| {
        let (
            id,
            chat_id,
            seq,
            role,
            blocks,
            status,
            model,
            run_id,
            usage,
            error,
            created_at,
            end_reason,
        ) = r.map_err(sql_err)?;
        Ok(StoredMessage {
            id,
            chat_id: parse_id(chat_id, "chat")?,
            seq,
            role: parse_role(&role),
            blocks: serde_json::from_str(&blocks)
                .map_err(|e| Error::Internal(format!("corrupt message blocks: {e}")))?,
            status: MessageStatus::parse(&status),
            model,
            run_id: run_id.map(|s| parse_id(s, "run")).transpose()?,
            usage: usage
                .map(|s| serde_json::from_str(&s))
                .transpose()
                .map_err(|e| Error::Internal(e.to_string()))?,
            error,
            end_reason: end_reason.as_deref().and_then(StopReason::parse),
            created_at,
        })
    })
    .collect()
}

pub fn rename_chat(conn: &Connection, id: ChatId, title: &str) -> Result<()> {
    let title = title.trim();
    if title.is_empty() || title.chars().count() > 120 {
        return Err(Error::InvalidInput("title must be 1–120 characters".into()));
    }
    let n = conn
        .execute(
            "UPDATE chats SET title = ?2, updated_at = ?3 WHERE id = ?1",
            params![id.to_string(), title, now_ms()],
        )
        .map_err(sql_err)?;
    if n == 0 {
        return Err(Error::NotFound(format!("chat {id}")));
    }
    Ok(())
}

pub fn delete_chat(conn: &Connection, id: ChatId) -> Result<()> {
    let n = conn
        .execute("DELETE FROM chats WHERE id = ?1", params![id.to_string()])
        .map_err(sql_err)?;
    if n == 0 {
        return Err(Error::NotFound(format!("chat {id}")));
    }
    Ok(())
}

/// The chat's tool permission overrides (empty if none were set).
pub fn get_tool_overrides(conn: &Connection, id: ChatId) -> Result<ChatToolOverrides> {
    let raw: Option<String> = conn
        .query_row(
            "SELECT tool_overrides FROM chats WHERE id = ?1",
            params![id.to_string()],
            |r| r.get(0),
        )
        .optional()
        .map_err(sql_err)?
        .ok_or_else(|| Error::NotFound(format!("chat {id}")))?;
    let Some(s) = raw else {
        return Ok(ChatToolOverrides::default());
    };
    let mut o: ChatToolOverrides = serde_json::from_str(&s)
        .map_err(|e| Error::Internal(format!("corrupt chat tool overrides: {e}")))?;
    if let Some(artifacts) = o.servers.get_mut(ARTIFACTS_SERVER_ID) {
        artifacts::migrate_renamed_policies(&mut artifacts.policies);
    }
    Ok(o)
}

pub fn set_tool_overrides(conn: &Connection, id: ChatId, o: &ChatToolOverrides) -> Result<()> {
    let value = if o.servers.is_empty() {
        None
    } else {
        Some(json(o)?)
    };
    let n = conn
        .execute(
            "UPDATE chats SET tool_overrides = ?2 WHERE id = ?1",
            params![id.to_string(), value],
        )
        .map_err(sql_err)?;
    if n == 0 {
        return Err(Error::NotFound(format!("chat {id}")));
    }
    Ok(())
}

/// A plain chat's native tool folders (`None` if never set).
pub fn get_native_tools(conn: &Connection, id: ChatId) -> Result<Option<NativeToolsConfig>> {
    let raw: Option<String> = conn
        .query_row(
            "SELECT native_tools FROM chats WHERE id = ?1",
            params![id.to_string()],
            |r| r.get(0),
        )
        .optional()
        .map_err(sql_err)?
        .ok_or_else(|| Error::NotFound(format!("chat {id}")))?;
    raw.map(|s| {
        serde_json::from_str(&s)
            .map_err(|e| Error::Internal(format!("corrupt chat native tools: {e}")))
    })
    .transpose()
}

/// Stores a plain chat's native tool folders and allowed domains; an empty config is stored
/// as unset.
pub fn set_native_tools(conn: &Connection, id: ChatId, config: &NativeToolsConfig) -> Result<()> {
    let value = if *config == NativeToolsConfig::default() {
        None
    } else {
        Some(json(config)?)
    };
    let n = conn
        .execute(
            "UPDATE chats SET native_tools = ?2 WHERE id = ?1",
            params![id.to_string(), value],
        )
        .map_err(sql_err)?;
    if n == 0 {
        return Err(Error::NotFound(format!("chat {id}")));
    }
    Ok(())
}

/// The id a provider is given to recognize the chat's requests by (`CompletionRequest::cache_key`),
/// made the first time it is asked for and kept from then on, so it stays the same after a
/// restart and in every process. Random, never the chat's own id or anything derived from it:
/// it goes to the provider and must not lead back to local data. Not in `ChatSummary`, which
/// goes to the webview.
pub fn cache_key(conn: &Connection, id: ChatId) -> Result<String> {
    // Only a chat without one is written to, so of two processes asking at once one sets it.
    conn.execute(
        "UPDATE chats SET cache_key = ?2 WHERE id = ?1 AND cache_key IS NULL",
        params![id.to_string(), uuid::Uuid::new_v4().to_string()],
    )
    .map_err(sql_err)?;
    conn.query_row(
        "SELECT cache_key FROM chats WHERE id = ?1",
        params![id.to_string()],
        |r| r.get(0),
    )
    .optional()
    .map_err(sql_err)?
    .ok_or_else(|| Error::NotFound(format!("chat {id}")))
}

/// Ids of all chats, or one agent's.
pub fn list_chat_ids(conn: &Connection, agent: Option<AgentId>) -> Result<Vec<ChatId>> {
    let mut stmt = conn
        .prepare_cached("SELECT id FROM chats WHERE ?1 IS NULL OR agent_id = ?1")
        .map_err(sql_err)?;
    let rows = stmt
        .query_map(params![agent.map(|a| a.to_string())], |r| {
            r.get::<_, String>(0)
        })
        .map_err(sql_err)?;
    rows.map(|r| r.map_err(sql_err).and_then(|s| parse_id(s, "chat")))
        .collect()
}

fn next_seq(conn: &Connection, chat_id: ChatId) -> Result<i64> {
    conn.query_row(
        "SELECT COALESCE(MAX(seq), -1) + 1 FROM messages WHERE chat_id = ?1",
        params![chat_id.to_string()],
        |r| r.get(0),
    )
    .map_err(sql_err)
}

/// Appends a complete message (user turns, tool results). Returns its id.
pub fn append_message(
    conn: &mut Connection,
    chat_id: ChatId,
    role: Role,
    blocks: &[ContentBlock],
    attachment_ids: &[String],
) -> Result<String> {
    let tx = conn.transaction().map_err(sql_err)?;
    let id = insert_message(&tx, chat_id, role, blocks, attachment_ids)?;
    tx.commit().map_err(sql_err)?;
    Ok(id)
}

/// Whether a reply in the chat is still being generated — by this process or another one
/// sharing the database (or left by a process that died; see `recover_interrupted`).
pub fn has_streaming(conn: &Connection, chat_id: ChatId) -> Result<bool> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM messages WHERE chat_id = ?1 AND status = 'streaming')",
        params![chat_id.to_string()],
        |r| r.get(0),
    )
    .map_err(sql_err)
}

/// The stored status of one message and, for a completed reply, why it ended; `None` if
/// the message no longer exists. How a host learns a run's durable outcome: read after the
/// terminal event, it is queued behind the run's final write (see `launcher::launch`).
pub fn message_status(
    conn: &Connection,
    message_id: &str,
) -> Result<Option<(MessageStatus, Option<StopReason>)>> {
    conn.query_row(
        "SELECT status, end_reason FROM messages WHERE id = ?1",
        params![message_id],
        |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?)),
    )
    .optional()
    .map_err(sql_err)
    .map(|row| {
        row.map(|(status, reason)| {
            (
                MessageStatus::parse(&status),
                reason.as_deref().and_then(StopReason::parse),
            )
        })
    })
}

/// Stores a new turn in one write transaction: after a retry's truncation, the user message
/// and the assistant placeholder the run streams into. Rejected with `RunBusy`, before
/// anything changes, while another reply in the chat is streaming; SQLite serializes
/// writers, so of two processes (or two launches in one) starting a turn in the same chat
/// exactly one gets it. Returns `(user message id, assistant message id)`.
#[allow(clippy::too_many_arguments)]
pub fn start_turn(
    conn: &mut Connection,
    chat_id: ChatId,
    replace_from: Option<&str>,
    blocks: &[ContentBlock],
    attachment_ids: &[String],
    run_id: RunId,
    provider_id: &str,
    model: &str,
) -> Result<(String, String)> {
    let tx = conn
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(sql_err)?;
    if has_streaming(&tx, chat_id)? {
        return Err(Error::RunBusy);
    }
    if let Some(from) = replace_from {
        truncate_from(&tx, chat_id, from)?;
        // The replaced turns' charts go with them; no run is streaming here (checked above).
        super::artifacts::sweep_chat(&tx, chat_id)?;
    }
    let user = insert_message(&tx, chat_id, Role::User, blocks, attachment_ids)?;
    let assistant = insert_placeholder(&tx, chat_id, run_id, provider_id, model)?;
    tx.commit().map_err(sql_err)?;
    Ok((user, assistant))
}

/// Records what a user message was sent with. Called once the run is prepared and before
/// its request goes out, so a message without a state was never sent with one.
pub fn set_run_state(conn: &Connection, message_id: &str, state: &SentState) -> Result<()> {
    let n = conn
        .execute(
            "UPDATE messages SET run_state = ?2 WHERE id = ?1",
            params![message_id, json(state)?],
        )
        .map_err(sql_err)?;
    if n == 0 {
        return Err(Error::NotFound(format!("message {message_id}")));
    }
    Ok(())
}

/// What a chat's user messages were sent with, by message id. Kept out of `StoredMessage`,
/// which goes to the webview.
pub fn run_states(conn: &Connection, chat_id: ChatId) -> Result<HashMap<String, SentState>> {
    let mut stmt = conn
        .prepare_cached(
            "SELECT id, run_state FROM messages WHERE chat_id = ?1 AND run_state IS NOT NULL",
        )
        .map_err(sql_err)?;
    let rows = stmt
        .query_map(params![chat_id.to_string()], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })
        .map_err(sql_err)?;
    let mut out = HashMap::new();
    for row in rows {
        let (id, stored) = row.map_err(sql_err)?;
        if let Some(state) = SentState::parse(&stored) {
            out.insert(id, state);
        }
    }
    Ok(out)
}

fn insert_message(
    tx: &Connection,
    chat_id: ChatId,
    role: Role,
    blocks: &[ContentBlock],
    attachment_ids: &[String],
) -> Result<String> {
    let id = uuid::Uuid::new_v4().to_string();
    let now = now_ms();
    let seq = next_seq(tx, chat_id)?;
    tx.execute(
        "INSERT INTO messages (id, chat_id, seq, role, blocks, status, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, 'complete', ?6, ?6)",
        params![
            id,
            chat_id.to_string(),
            seq,
            role_str(role),
            json(&blocks)?,
            now
        ],
    )
    .map_err(sql_err)?;
    for att in attachment_ids {
        tx.execute(
            "INSERT OR IGNORE INTO message_attachments (message_id, attachment_id) VALUES (?1, ?2)",
            params![id, att],
        )
        .map_err(sql_err)?;
    }
    // Title from the first user message; bump recency.
    if seq == 0 && role == Role::User {
        if let Some(ContentBlock::Text { text }) = blocks
            .iter()
            .find(|b| matches!(b, ContentBlock::Text { .. }))
        {
            let title: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
            let title = if title.chars().count() > 60 {
                format!("{}…", title.chars().take(60).collect::<String>())
            } else {
                title
            };
            if !title.is_empty() {
                tx.execute(
                    "UPDATE chats SET title = ?2 WHERE id = ?1",
                    params![chat_id.to_string(), title],
                )
                .map_err(sql_err)?;
            }
        }
    }
    tx.execute(
        "UPDATE chats SET updated_at = ?2 WHERE id = ?1",
        params![chat_id.to_string(), now],
    )
    .map_err(sql_err)?;
    Ok(id)
}

/// Creates the assistant placeholder a run streams into. Returns its id.
pub fn begin_assistant_message(
    conn: &mut Connection,
    chat_id: ChatId,
    run_id: RunId,
    provider_id: &str,
    model: &str,
) -> Result<String> {
    let tx = conn.transaction().map_err(sql_err)?;
    let id = insert_placeholder(&tx, chat_id, run_id, provider_id, model)?;
    tx.commit().map_err(sql_err)?;
    Ok(id)
}

fn insert_placeholder(
    tx: &Connection,
    chat_id: ChatId,
    run_id: RunId,
    provider_id: &str,
    model: &str,
) -> Result<String> {
    let id = uuid::Uuid::new_v4().to_string();
    let now = now_ms();
    let seq = next_seq(tx, chat_id)?;
    tx.execute(
        "INSERT INTO messages (id, chat_id, seq, role, blocks, status, model, run_id, created_at, updated_at)
         VALUES (?1, ?2, ?3, 'assistant', '[]', 'streaming', ?4, ?5, ?6, ?6)",
        params![id, chat_id.to_string(), seq, model, run_id.to_string(), now],
    )
    .map_err(sql_err)?;
    tx.execute(
        "UPDATE chats SET provider_id = ?2, model = ?3, updated_at = ?4 WHERE id = ?1",
        params![chat_id.to_string(), provider_id, model, now],
    )
    .map_err(sql_err)?;
    Ok(id)
}

/// Periodic checkpoint of partial assistant content while streaming.
pub fn checkpoint_assistant_blocks(
    conn: &Connection,
    message_id: &str,
    blocks: &[ContentBlock],
) -> Result<()> {
    conn.execute(
        "UPDATE messages SET blocks = ?2, updated_at = ?3 WHERE id = ?1 AND status = 'streaming'",
        params![message_id, json(&blocks)?, now_ms()],
    )
    .map_err(sql_err)?;
    Ok(())
}

/// Stores a reply's final content and outcome. `end_reason` is kept only for a complete
/// reply; the other statuses already say why the reply ended.
pub fn finalize_assistant_message(
    conn: &Connection,
    message_id: &str,
    blocks: &[ContentBlock],
    status: MessageStatus,
    end_reason: Option<StopReason>,
    usage: Option<Usage>,
    error: Option<&str>,
) -> Result<()> {
    let end_reason = end_reason.filter(|_| status == MessageStatus::Complete);
    // The time limit stops a run anywhere, like a cancel.
    let cut_short = status != MessageStatus::Complete || end_reason == Some(StopReason::TimeLimit);
    conn.execute(
        "UPDATE messages SET blocks = ?2, status = ?3, end_reason = ?4, usage = ?5, error = ?6,
         updated_at = ?7 WHERE id = ?1",
        params![
            message_id,
            json(&blocks)?,
            status.as_str(),
            end_reason.map(StopReason::as_str),
            usage.map(|u| json(&u)).transpose()?,
            error,
            now_ms()
        ],
    )
    .map_err(sql_err)?;
    if cut_short {
        // A run that stopped between storing an artifact and recording its tool result
        // leaves the row unreferenced. Best effort: the message is already final, and
        // startup sweeps whatever this misses.
        if let Err(e) = sweep_chat_of(conn, message_id) {
            tracing::warn!(error = %e, "couldn't remove an ended run's unreferenced artifacts");
        }
    }
    Ok(())
}

fn sweep_chat_of(conn: &Connection, message_id: &str) -> Result<()> {
    let chat: Option<String> = conn
        .query_row(
            "SELECT chat_id FROM messages WHERE id = ?1",
            params![message_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(sql_err)?;
    if let Some(chat) = chat {
        let chat_id: ChatId = parse_id(chat, "chat")?;
        if !has_streaming(conn, chat_id)? {
            super::artifacts::sweep_chat(conn, chat_id)?;
        }
    }
    Ok(())
}

/// Records the model that actually produced a message (after a fallback switch).
pub fn set_message_model(conn: &Connection, message_id: &str, model: &str) -> Result<()> {
    conn.execute(
        "UPDATE messages SET model = ?2 WHERE id = ?1",
        params![message_id, model],
    )
    .map_err(sql_err)?;
    Ok(())
}

/// Removes a message and everything after it (used by retry/regenerate).
pub fn truncate_from(conn: &Connection, chat_id: ChatId, message_id: &str) -> Result<()> {
    conn.execute(
        "DELETE FROM messages WHERE chat_id = ?1 AND seq >= (SELECT seq FROM messages WHERE id = ?2 AND chat_id = ?1)",
        params![chat_id.to_string(), message_id],
    )
    .map_err(sql_err)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn conn() -> Connection {
        let mut c = Connection::open_in_memory().unwrap();
        c.execute_batch("PRAGMA foreign_keys = ON;").unwrap();
        super::super::migrations::apply(&mut c).unwrap();
        c
    }

    #[test]
    fn a_chat_keeps_its_own_random_cache_key() {
        let c = conn();
        let (a, b) = (create_chat(&c, "x").unwrap(), create_chat(&c, "x").unwrap());
        let key = cache_key(&c, a.id).unwrap();
        assert_eq!(cache_key(&c, a.id).unwrap(), key);
        assert_ne!(cache_key(&c, b.id).unwrap(), key);
        assert_ne!(key, a.id.to_string());
        assert!(uuid::Uuid::parse_str(&key).is_ok(), "{key}");
        assert!(matches!(
            cache_key(&c, ChatId::new()),
            Err(Error::NotFound(_))
        ));
    }

    #[test]
    fn message_status_reads_one_row() {
        let mut c = conn();
        let chat = create_chat(&c, "x").unwrap();
        let id = begin_assistant_message(&mut c, chat.id, RunId::new(), "p", "m").unwrap();
        assert_eq!(
            message_status(&c, &id).unwrap(),
            Some((MessageStatus::Streaming, None))
        );
        finalize_assistant_message(
            &c,
            &id,
            &[],
            MessageStatus::Complete,
            Some(StopReason::StepLimit),
            None,
            None,
        )
        .unwrap();
        assert_eq!(
            message_status(&c, &id).unwrap(),
            Some((MessageStatus::Complete, Some(StopReason::StepLimit)))
        );
        assert_eq!(
            get_chat(&c, chat.id).unwrap().messages[0].end_reason,
            Some(StopReason::StepLimit)
        );
        // Only a complete reply keeps a reason: the other statuses already say why.
        finalize_assistant_message(
            &c,
            &id,
            &[],
            MessageStatus::Cancelled,
            Some(StopReason::Cancelled),
            None,
            None,
        )
        .unwrap();
        assert_eq!(
            message_status(&c, &id).unwrap(),
            Some((MessageStatus::Cancelled, None))
        );
        assert_eq!(message_status(&c, "missing").unwrap(), None);
    }

    #[test]
    fn an_unknown_end_reason_reads_as_unset() {
        let mut c = conn();
        let chat = create_chat(&c, "x").unwrap();
        let id = begin_assistant_message(&mut c, chat.id, RunId::new(), "p", "m").unwrap();
        c.execute(
            "UPDATE messages SET status = 'complete', end_reason = 'from_the_future' WHERE id = ?1",
            params![id],
        )
        .unwrap();
        assert_eq!(get_chat(&c, chat.id).unwrap().messages[0].end_reason, None);
        assert_eq!(
            message_status(&c, &id).unwrap(),
            Some((MessageStatus::Complete, None))
        );
    }

    #[test]
    fn tool_overrides_round_trip() {
        let c = conn();
        let chat = create_chat(&c, "x").unwrap();
        assert_eq!(get_tool_overrides(&c, chat.id).unwrap(), Default::default());
        let mut o = ChatToolOverrides::default();
        o.set_server_off("fs", true);
        o.set_tool("web", "fetch", Some(crate::domain::ToolPolicy::AlwaysAllow));
        set_tool_overrides(&c, chat.id, &o).unwrap();
        assert_eq!(get_tool_overrides(&c, chat.id).unwrap(), o);
        set_tool_overrides(&c, chat.id, &ChatToolOverrides::default()).unwrap();
        assert!(get_tool_overrides(&c, chat.id).unwrap().servers.is_empty());
        assert_eq!(list_chat_ids(&c, None).unwrap(), vec![chat.id]);
        assert!(get_tool_overrides(&c, ChatId::new()).is_err());
    }

    #[test]
    fn artifact_overrides_saved_under_an_old_tool_name_carry_over() {
        use crate::domain::ToolPolicy;
        let c = conn();
        let chat = create_chat(&c, "x").unwrap();
        // As 0.3 stored it; an MCP server's tool of the same name is not an artifact tool.
        let stored = serde_json::json!({ "servers": {
            "builtin:artifacts": { "off": false, "policies": { "create_chart": "block" } },
            "charts": { "off": false, "policies": { "create_chart": "ask" } },
        } });
        c.execute(
            "UPDATE chats SET tool_overrides = ?2 WHERE id = ?1",
            params![chat.id.to_string(), stored.to_string()],
        )
        .unwrap();
        let o = get_tool_overrides(&c, chat.id).unwrap();
        let artifacts = &o.servers[ARTIFACTS_SERVER_ID].policies;
        assert_eq!(artifacts.get("show_chart"), Some(&ToolPolicy::Block));
        assert!(!artifacts.contains_key("create_chart"));
        assert_eq!(
            o.servers["charts"].policies.get("create_chart"),
            Some(&ToolPolicy::Ask)
        );
        assert!(!o.servers["charts"].policies.contains_key("show_chart"));
    }

    #[test]
    fn native_tools_round_trip() {
        use crate::native::NativeFolder;
        let c = conn();
        let chat = create_chat(&c, "x").unwrap();
        assert_eq!(get_native_tools(&c, chat.id).unwrap(), None);
        let config = NativeToolsConfig {
            folders: vec![NativeFolder {
                name: "src".into(),
                path: "/tmp/src".into(),
                writable: false,
            }],
            domains: vec!["example.com".into()],
        };
        set_native_tools(&c, chat.id, &config).unwrap();
        assert_eq!(get_native_tools(&c, chat.id).unwrap(), Some(config));
        set_native_tools(&c, chat.id, &NativeToolsConfig::default()).unwrap();
        assert_eq!(get_native_tools(&c, chat.id).unwrap(), None);
        assert!(get_native_tools(&c, ChatId::new()).is_err());
        assert!(set_native_tools(&c, ChatId::new(), &NativeToolsConfig::default()).is_err());
    }

    #[test]
    fn chat_lifecycle_and_title_from_first_prompt() {
        let mut c = conn();
        let chat = create_chat(&c, "New chat").unwrap();
        let text = "  Explain   WAL mode in SQLite please  ";
        append_message(
            &mut c,
            chat.id,
            Role::User,
            &[ContentBlock::Text { text: text.into() }],
            &[],
        )
        .unwrap();
        let detail = get_chat(&c, chat.id).unwrap();
        assert_eq!(detail.chat.title, "Explain WAL mode in SQLite please");
        assert_eq!(detail.messages.len(), 1);
        assert_eq!(detail.chat.message_count, 1);

        let run = RunId::new();
        let mid = begin_assistant_message(&mut c, chat.id, run, "prov", "model-x").unwrap();
        checkpoint_assistant_blocks(
            &c,
            &mid,
            &[ContentBlock::Text {
                text: "partial".into(),
            }],
        )
        .unwrap();
        finalize_assistant_message(
            &c,
            &mid,
            &[
                ContentBlock::Thinking {
                    text: "thinking it through".into(),
                },
                ContentBlock::Text {
                    text: "partial done".into(),
                },
            ],
            MessageStatus::Complete,
            Some(StopReason::EndTurn),
            Some(Usage::default()),
            None,
        )
        .unwrap();
        let detail = get_chat(&c, chat.id).unwrap();
        let last = detail.messages.last().unwrap();
        assert_eq!(last.status, MessageStatus::Complete);
        assert_eq!(last.end_reason, Some(StopReason::EndTurn));
        assert_eq!(
            last.blocks,
            vec![
                ContentBlock::Thinking {
                    text: "thinking it through".into()
                },
                ContentBlock::Text {
                    text: "partial done".into()
                }
            ]
        );
        assert_eq!(last.run_id, Some(run));
        assert_eq!(detail.chat.model.as_deref(), Some("model-x"));

        assert_eq!(search_chats(&c, "wal mode", 10).unwrap().len(), 1);
        assert_eq!(search_chats(&c, "partial done", 10).unwrap().len(), 1);
        assert_eq!(search_chats(&c, "zzz", 10).unwrap().len(), 0);

        rename_chat(&c, chat.id, "Renamed").unwrap();
        assert_eq!(list_chats(&c, 10).unwrap()[0].title, "Renamed");
        delete_chat(&c, chat.id).unwrap();
        assert!(get_chat(&c, chat.id).is_err());
        let n: i64 = c
            .query_row("SELECT COUNT(*) FROM messages", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 0, "cascade delete");
    }

    #[test]
    fn recovery_marks_streaming_as_interrupted() {
        let mut c = conn();
        let chat = create_chat(&c, "x").unwrap();
        let mid = begin_assistant_message(&mut c, chat.id, RunId::new(), "p", "m").unwrap();
        checkpoint_assistant_blocks(
            &c,
            &mid,
            &[ContentBlock::Text {
                text: "half".into(),
            }],
        )
        .unwrap();
        recover_interrupted(&c).unwrap();
        let m = &get_chat(&c, chat.id).unwrap().messages[0];
        assert_eq!(m.status, MessageStatus::Interrupted);
        assert_eq!(
            m.blocks,
            vec![ContentBlock::Text {
                text: "half".into()
            }]
        );
    }

    #[test]
    fn run_states_belong_to_their_message_and_go_with_it() {
        let mut c = conn();
        let chat = create_chat(&c, "x").unwrap();
        let ask = |c: &mut Connection, from: Option<&str>| {
            let text = [ContentBlock::Text { text: "a".into() }];
            let (user, reply) =
                start_turn(c, chat.id, from, &text, &[], RunId::new(), "p", "m").unwrap();
            finalize_assistant_message(c, &reply, &text, MessageStatus::Complete, None, None, None)
                .unwrap();
            user
        };
        let first = ask(&mut c, None);
        let second = ask(&mut c, None);
        assert!(run_states(&c, chat.id).unwrap().is_empty());
        let sent = |tokens| SentState::new(Default::default(), tokens);
        set_run_state(&c, &first, &sent(1)).unwrap();
        set_run_state(&c, &second, &sent(2)).unwrap();
        assert_eq!(run_states(&c, chat.id).unwrap()[&second], sent(2));
        // A retry replaces the message, and what it was sent with.
        let retried = ask(&mut c, Some(&second));
        let states = run_states(&c, chat.id).unwrap();
        assert_eq!(states.len(), 1);
        assert!(states.contains_key(&first) && !states.contains_key(&retried));
        assert!(set_run_state(&c, &second, &sent(3)).is_err(), "gone");
        // One this build can't read is left out; the chat still opens.
        c.execute(
            "UPDATE messages SET run_state = 'x' WHERE id = ?1",
            [&first],
        )
        .unwrap();
        assert!(run_states(&c, chat.id).unwrap().is_empty());
        assert_eq!(list_messages(&c, chat.id).unwrap().len(), 4);
    }

    #[test]
    fn truncate_from_removes_tail() {
        let mut c = conn();
        let chat = create_chat(&c, "x").unwrap();
        let a = append_message(
            &mut c,
            chat.id,
            Role::User,
            &[ContentBlock::Text { text: "a".into() }],
            &[],
        )
        .unwrap();
        let b = begin_assistant_message(&mut c, chat.id, RunId::new(), "p", "m").unwrap();
        append_message(
            &mut c,
            chat.id,
            Role::User,
            &[ContentBlock::Text { text: "c".into() }],
            &[],
        )
        .unwrap();
        truncate_from(&c, chat.id, &b).unwrap();
        let msgs = get_chat(&c, chat.id).unwrap().messages;
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0].id, a);
    }

    #[test]
    fn search_matches_message_text_only_and_display_hides_provider_state() {
        let mut c = conn();
        let chat = create_chat(&c, "Untitled").unwrap();
        append_message(
            &mut c,
            chat.id,
            Role::User,
            &[ContentBlock::Text {
                text: "hello there".into(),
            }],
            &[],
        )
        .unwrap();
        let mid = begin_assistant_message(&mut c, chat.id, RunId::new(), "p", "m").unwrap();
        finalize_assistant_message(
            &c,
            &mid,
            &[
                ContentBlock::Thinking {
                    text: "pondering zebras".into(),
                },
                ContentBlock::ProviderOpaque {
                    provider: "google_gemini".into(),
                    data: serde_json::json!({ "sig": "QmFzZTY0U2lnbmF0dXJl" }),
                },
                ContentBlock::ToolCall {
                    id: "call_xyz".into(),
                    name: "fs__read".into(),
                    arguments: serde_json::json!({ "path": "/etc/quokka" }),
                    server: None,
                    tool: None,
                },
            ],
            MessageStatus::Complete,
            None,
            None,
            None,
        )
        .unwrap();
        assert_eq!(search_chats(&c, "there", 10).unwrap().len(), 1);
        assert_eq!(search_chats(&c, "zebras", 10).unwrap().len(), 1);
        for miss in ["U2lnbmF0", "google_gemini", "quokka", "call_xyz", "sig"] {
            assert!(search_chats(&c, miss, 10).unwrap().is_empty(), "{miss}");
        }

        let detail = get_chat(&c, chat.id).unwrap();
        assert_eq!(detail.messages[1].blocks.len(), 3, "storage keeps state");
        let shown = detail.for_display();
        assert!(!shown.messages[1]
            .blocks
            .iter()
            .any(|b| matches!(b, ContentBlock::ProviderOpaque { .. })));
    }
}
