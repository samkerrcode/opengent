//! Stored artifacts (`crate::artifacts`). Rows belong to a chat and go with it.

use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::artifacts::{ChartPoint, ChartSeries, ChartSource, ChartSpec, ChartType, ChartX};
    use crate::storage::chats;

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
}
