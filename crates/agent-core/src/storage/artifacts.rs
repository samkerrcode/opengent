//! Stored artifacts (`crate::artifacts`). Rows belong to a chat and go with it, and live only
//! as long as a stored message references them: retry/edit truncation and runs that end
//! before recording their tool result leave rows that `sweep_chat` removes (startup runs
//! `sweep_all` for anything a crash left behind).

use std::collections::HashSet;

use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;
use serde_json::Value;
use ts_rs::TS;

use super::db::{now_ms, sql_err};
use crate::artifacts::ArtifactPayload;
use crate::domain::{ArtifactId, ChatId};
use crate::{Error, Result};

/// Largest stored payload (the spec as JSON).
pub const MAX_PAYLOAD_BYTES: usize = 2 * 1024 * 1024;

/// An artifact as the UI fetches it.
#[derive(Debug, Clone, PartialEq, Serialize, TS)]
#[ts(export)]
pub struct Artifact {
    pub id: ArtifactId,
    pub chat_id: ChatId,
    pub version: u32,
    pub title: String,
    #[ts(type = "number")]
    pub created_at: i64,
    pub payload: ArtifactPayload,
}

/// Stores `payload` for `chat_id` and returns its id.
pub fn insert(conn: &Connection, chat_id: ChatId, payload: &ArtifactPayload) -> Result<ArtifactId> {
    let json = serde_json::to_string(payload).map_err(|e| Error::Internal(e.to_string()))?;
    if json.len() > MAX_PAYLOAD_BYTES {
        return Err(Error::InvalidInput(format!(
            "the artifact is {} KB; the limit is {} KB",
            json.len() / 1024,
            MAX_PAYLOAD_BYTES / 1024
        )));
    }
    let id = ArtifactId::new();
    conn.execute(
        "INSERT INTO artifacts (id, chat_id, kind, version, title, payload, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            id.to_string(),
            chat_id.to_string(),
            payload.kind(),
            payload.version(),
            payload.title(),
            json,
            now_ms()
        ],
    )
    .map_err(sql_err)?;
    Ok(id)
}

/// The chat's artifact `id`; `NotFound` if it doesn't exist or belongs to another chat.
pub fn get(conn: &Connection, chat_id: ChatId, id: ArtifactId) -> Result<Artifact> {
    let row = conn
        .query_row(
            "SELECT version, title, payload, created_at FROM artifacts
             WHERE id = ?1 AND chat_id = ?2",
            params![id.to_string(), chat_id.to_string()],
            |r| {
                Ok((
                    r.get::<_, u32>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, i64>(3)?,
                ))
            },
        )
        .optional()
        .map_err(sql_err)?
        .ok_or_else(|| Error::NotFound(format!("artifact {id}")))?;
    let (version, title, payload, created_at) = row;
    let payload = serde_json::from_str(&payload)
        .map_err(|e| Error::Internal(format!("artifact {id} can't be read: {e}")))?;
    Ok(Artifact {
        id,
        chat_id,
        version,
        title,
        created_at,
        payload,
    })
}

/// Deletes `chat_id`'s artifacts that no stored message references and returns how many.
/// Callers make sure no run is streaming in the chat (its tool result may not be stored yet);
/// a chat with a message whose blocks can't be read keeps everything.
pub(crate) fn sweep_chat(conn: &Connection, chat_id: ChatId) -> Result<usize> {
    let chat = chat_id.to_string();
    let Some(referenced) = referenced_ids(conn, &chat)? else {
        tracing::warn!(chat = %chat, "kept artifacts: a message's blocks couldn't be read");
        return Ok(0);
    };
    let mut stmt = conn
        .prepare("SELECT id FROM artifacts WHERE chat_id = ?1")
        .map_err(sql_err)?;
    let orphans: Vec<String> = stmt
        .query_map(params![chat], |r| r.get::<_, String>(0))
        .map_err(sql_err)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(sql_err)?
        .into_iter()
        .filter(|id| !referenced.contains(id))
        .collect();
    for id in &orphans {
        conn.execute("DELETE FROM artifacts WHERE id = ?1", params![id])
            .map_err(sql_err)?;
    }
    Ok(orphans.len())
}

/// `sweep_chat` for every chat that has artifacts and no streaming message. Only for a
/// process that is alone on the database, after `chats::recover_interrupted`.
pub(crate) fn sweep_all(conn: &Connection) -> Result<usize> {
    let mut stmt = conn
        .prepare(
            "SELECT DISTINCT a.chat_id FROM artifacts a WHERE NOT EXISTS
             (SELECT 1 FROM messages m WHERE m.chat_id = a.chat_id AND m.status = 'streaming')",
        )
        .map_err(sql_err)?;
    let chats = stmt
        .query_map([], |r| r.get::<_, String>(0))
        .map_err(sql_err)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(sql_err)?;
    let mut removed = 0;
    for chat in chats {
        removed += sweep_chat(conn, super::chats::parse_id(chat, "chat")?)?;
    }
    Ok(removed)
}

/// Ids referenced by the chat's stored tool results; `None` if any message's blocks aren't
/// valid JSON (then nothing can be proven unreferenced).
fn referenced_ids(conn: &Connection, chat: &str) -> Result<Option<HashSet<String>>> {
    // Blocks are written by serde_json (no whitespace), so any reference contains this;
    // matching rows are then parsed, so the filter only has to avoid false negatives.
    let mut stmt = conn
        .prepare(
            "SELECT blocks FROM messages WHERE chat_id = ?1
             AND instr(blocks, ?2) > 0",
        )
        .map_err(sql_err)?;
    let needle = format!("\"{}\"", crate::artifacts::ARTIFACT_PART);
    let rows = stmt
        .query_map(params![chat, needle], |r| r.get::<_, String>(0))
        .map_err(sql_err)?;
    let mut ids = HashSet::new();
    for blocks in rows {
        let Ok(blocks) = serde_json::from_str::<Value>(&blocks.map_err(sql_err)?) else {
            return Ok(None);
        };
        collect_ids(&blocks, &mut ids);
    }
    Ok(Some(ids))
}

/// Artifact part ids inside `tool_result` blocks (`ContentBlock::ToolResult`).
fn collect_ids(blocks: &Value, ids: &mut HashSet<String>) {
    let results = blocks
        .as_array()
        .into_iter()
        .flatten()
        .filter(|b| b.get("type").and_then(Value::as_str) == Some("tool_result"));
    for result in results {
        let parts = result.get("content").and_then(Value::as_array);
        for part in parts.into_iter().flatten() {
            if part.get("type").and_then(Value::as_str) == Some(crate::artifacts::ARTIFACT_PART) {
                if let Some(id) = part.get("id").and_then(Value::as_str) {
                    ids.insert(id.to_owned());
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::artifacts::{ChartPoint, ChartSeries, ChartSource, ChartSpec, ChartType, ChartX};
    use crate::domain::StopReason;
    use crate::domain::{ContentBlock, RunId};
    use crate::storage::chats::{self, MessageStatus};
    use serde_json::json;

    fn conn() -> Connection {
        let mut c = Connection::open_in_memory().unwrap();
        c.execute_batch("PRAGMA foreign_keys = ON;").unwrap();
        super::super::migrations::apply(&mut c).unwrap();
        c
    }

    fn chart(points: usize) -> ArtifactPayload {
        ArtifactPayload::Chart(ChartSpec {
            chart_type: ChartType::Line,
            title: "t".into(),
            x_label: None,
            y_label: None,
            unit: None,
            series: vec![ChartSeries {
                name: "s".into(),
                points: (0..points)
                    .map(|i| ChartPoint {
                        x: ChartX::Number(i as f64),
                        y: Some(1.5),
                    })
                    .collect(),
            }],
            source: ChartSource::Inline,
        })
    }

    #[test]
    fn round_trips_scoped_to_its_chat_and_cascades() {
        let c = conn();
        let chat = chats::create_chat(&c, "x").unwrap();
        let other = chats::create_chat(&c, "y").unwrap();
        let id = insert(&c, chat.id, &chart(3)).unwrap();
        let a = get(&c, chat.id, id).unwrap();
        assert_eq!(a.payload, chart(3));
        assert_eq!((a.version, a.title.as_str()), (1, "t"));
        assert!(matches!(get(&c, other.id, id), Err(Error::NotFound(_))));
        chats::delete_chat(&c, chat.id).unwrap();
        assert!(matches!(get(&c, chat.id, id), Err(Error::NotFound(_))));
    }

    #[test]
    fn oversized_payloads_are_refused() {
        let c = conn();
        let chat = chats::create_chat(&c, "x").unwrap();
        assert!(matches!(
            insert(&c, chat.id, &chart(100_000)),
            Err(Error::InvalidInput(_))
        ));
    }

    fn ids(c: &Connection, chat: ChatId) -> Vec<String> {
        let mut stmt = c
            .prepare("SELECT id FROM artifacts WHERE chat_id = ?1 ORDER BY id")
            .unwrap();
        let mut v: Vec<String> = stmt
            .query_map(params![chat.to_string()], |r| r.get(0))
            .unwrap()
            .map(|r| r.unwrap())
            .collect();
        v.sort();
        v
    }

    fn sorted(mut v: Vec<String>) -> Vec<String> {
        v.sort();
        v
    }

    fn result_with(id: ArtifactId) -> Vec<ContentBlock> {
        vec![ContentBlock::ToolResult {
            call_id: "c".into(),
            content: json!([
                { "type": "text", "text": "summary" },
                crate::artifacts::artifact_part(id, &chart(2)),
            ]),
            is_error: false,
            status: None,
        }]
    }

    /// Starts a turn (replacing from `replace` if set) whose run stores a chart and ends
    /// with `status`, recording the tool result only if `recorded`. Returns
    /// `(user message id, artifact id)`.
    fn turn(
        c: &mut Connection,
        chat: ChatId,
        replace: Option<&str>,
        status: MessageStatus,
        recorded: bool,
    ) -> (String, ArtifactId) {
        let prompt = [ContentBlock::Text {
            text: "chart".into(),
        }];
        let (user, assistant) =
            chats::start_turn(c, chat, replace, &prompt, &[], RunId::new(), "p", "m").unwrap();
        let id = insert(c, chat, &chart(2)).unwrap();
        let blocks = if recorded { result_with(id) } else { vec![] };
        chats::finalize_assistant_message(c, &assistant, &blocks, status, None, None, None)
            .unwrap();
        (user, id)
    }

    #[test]
    fn retry_and_edit_remove_the_replaced_turns_artifacts() {
        let mut c = conn();
        let chat = chats::create_chat(&c, "x").unwrap().id;
        let other = chats::create_chat(&c, "y").unwrap().id;
        let (_, kept) = turn(&mut c, chat, None, MessageStatus::Complete, true);
        let (_, elsewhere) = turn(&mut c, other, None, MessageStatus::Complete, true);
        let (second, _) = turn(&mut c, chat, None, MessageStatus::Complete, true);
        // Retry the last turn twice: only the latest attempt's chart is left.
        let (retried, _) = turn(&mut c, chat, Some(&second), MessageStatus::Complete, true);
        let (_, latest) = turn(&mut c, chat, Some(&retried), MessageStatus::Complete, true);
        assert_eq!(
            ids(&c, chat),
            sorted(vec![kept.to_string(), latest.to_string()])
        );
        // Edit and resend the first prompt: everything after it goes too.
        let first = chats::list_messages(&c, chat).unwrap()[0].id.clone();
        let (_, edited) = turn(&mut c, chat, Some(&first), MessageStatus::Complete, true);
        assert_eq!(ids(&c, chat), vec![edited.to_string()]);
        assert_eq!(
            ids(&c, other),
            vec![elsewhere.to_string()],
            "other chats untouched"
        );
    }

    #[test]
    fn a_run_that_ends_before_recording_its_result_leaves_no_artifact() {
        let mut c = conn();
        let chat = chats::create_chat(&c, "x").unwrap().id;
        let (_, kept) = turn(&mut c, chat, None, MessageStatus::Complete, true);
        turn(&mut c, chat, None, MessageStatus::Cancelled, false);
        turn(&mut c, chat, None, MessageStatus::Failed, false);
        let (_, recorded) = turn(&mut c, chat, None, MessageStatus::Cancelled, true);
        assert_eq!(
            ids(&c, chat),
            sorted(vec![kept.to_string(), recorded.to_string()])
        );
        // Complete, but stopped by the time limit like a cancelled run.
        let (_, reply) =
            chats::start_turn(&mut c, chat, None, &[], &[], RunId::new(), "p", "m").unwrap();
        insert(&c, chat, &chart(2)).unwrap();
        chats::finalize_assistant_message(
            &c,
            &reply,
            &[],
            MessageStatus::Complete,
            Some(StopReason::TimeLimit),
            None,
            None,
        )
        .unwrap();
        assert_eq!(
            ids(&c, chat),
            sorted(vec![kept.to_string(), recorded.to_string()])
        );
    }

    #[test]
    fn startup_sweep_removes_orphans_but_spares_streaming_and_unreadable_chats() {
        let mut c = conn();
        let swept = chats::create_chat(&c, "a").unwrap().id;
        let (_, kept) = turn(&mut c, swept, None, MessageStatus::Complete, true);
        insert(&c, swept, &chart(2)).unwrap(); // e.g. left by a crash mid-run

        // A run in progress: its chart isn't referenced until the result is recorded.
        let live = chats::create_chat(&c, "b").unwrap().id;
        chats::begin_assistant_message(&mut c, live, RunId::new(), "p", "m").unwrap();
        let pending = insert(&c, live, &chart(2)).unwrap();

        // A message whose blocks can't be parsed proves nothing unreferenced.
        let odd = chats::create_chat(&c, "c").unwrap().id;
        let unproven = insert(&c, odd, &chart(2)).unwrap();
        c.execute(
            "INSERT INTO messages (id, chat_id, seq, role, blocks, status, created_at, updated_at)
             VALUES ('m', ?1, 0, 'assistant', '[{\"type\":\"artifact\"', 'complete', 0, 0)",
            params![odd.to_string()],
        )
        .unwrap();

        assert_eq!(sweep_all(&c).unwrap(), 1);
        assert_eq!(ids(&c, swept), vec![kept.to_string()]);
        assert_eq!(ids(&c, live), vec![pending.to_string()]);
        assert_eq!(ids(&c, odd), vec![unproven.to_string()]);
    }
}
