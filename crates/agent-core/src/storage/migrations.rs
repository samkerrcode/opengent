use rusqlite::Connection;

use super::db::sql_err;
use crate::config::product;
use crate::{Error, Result};

/// Append-only. Each entry runs inside a transaction and bumps `PRAGMA user_version`.
const MIGRATIONS: &[&str] = &[
    // v1: chats, messages, attachments
    "CREATE TABLE chats (
        id          TEXT PRIMARY KEY,
        title       TEXT NOT NULL,
        created_at  INTEGER NOT NULL,
        updated_at  INTEGER NOT NULL,
        provider_id TEXT,
        model       TEXT
    );
    CREATE INDEX chats_updated ON chats(updated_at DESC);

    CREATE TABLE messages (
        id          TEXT PRIMARY KEY,
        chat_id     TEXT NOT NULL REFERENCES chats(id) ON DELETE CASCADE,
        seq         INTEGER NOT NULL,
        role        TEXT NOT NULL,
        blocks      TEXT NOT NULL,
        status      TEXT NOT NULL,
        model       TEXT,
        run_id      TEXT,
        usage       TEXT,
        error       TEXT,
        created_at  INTEGER NOT NULL,
        updated_at  INTEGER NOT NULL,
        UNIQUE(chat_id, seq)
    );
    CREATE INDEX messages_chat ON messages(chat_id, seq);

    CREATE TABLE attachments (
        id          TEXT PRIMARY KEY,
        sha256      TEXT NOT NULL UNIQUE,
        name        TEXT NOT NULL,
        mime        TEXT NOT NULL,
        size_bytes  INTEGER NOT NULL,
        char_count  INTEGER NOT NULL,
        created_at  INTEGER NOT NULL
    );

    CREATE TABLE message_attachments (
        message_id    TEXT NOT NULL REFERENCES messages(id) ON DELETE CASCADE,
        attachment_id TEXT NOT NULL REFERENCES attachments(id),
        PRIMARY KEY (message_id, attachment_id)
    );",
    // v2: user-configured agents, their schedules, and agent/schedule links on chats.
    // Deleting an agent removes its schedules but keeps its chats (as plain chats).
    "CREATE TABLE agents (
        id          TEXT PRIMARY KEY,
        name        TEXT NOT NULL,
        config      TEXT NOT NULL,
        created_at  INTEGER NOT NULL,
        updated_at  INTEGER NOT NULL
    );

    CREATE TABLE agent_schedules (
        id            TEXT PRIMARY KEY,
        agent_id      TEXT NOT NULL REFERENCES agents(id) ON DELETE CASCADE,
        prompt        TEXT NOT NULL,
        recurrence    TEXT NOT NULL,
        missed_policy TEXT NOT NULL,
        enabled       INTEGER NOT NULL,
        next_run_at   INTEGER,
        last_run_at   INTEGER,
        last_outcome  TEXT,
        last_chat_id  TEXT,
        created_at    INTEGER NOT NULL,
        updated_at    INTEGER NOT NULL
    );
    CREATE INDEX agent_schedules_due ON agent_schedules(enabled, next_run_at);
    CREATE INDEX agent_schedules_agent ON agent_schedules(agent_id);

    ALTER TABLE chats ADD COLUMN agent_id TEXT REFERENCES agents(id) ON DELETE SET NULL;
    ALTER TABLE chats ADD COLUMN schedule_id TEXT;
    CREATE INDEX chats_agent ON chats(agent_id);",
    // v3: per-chat tool permission overrides (JSON `ChatToolOverrides`; NULL = none).
    "ALTER TABLE chats ADD COLUMN tool_overrides TEXT;",
    // v4: PDF attachments — pages in the document, and one image blob per rendered page.
    "ALTER TABLE attachments ADD COLUMN page_count INTEGER;
    CREATE TABLE attachment_pages (
        attachment_id TEXT NOT NULL REFERENCES attachments(id),
        page_index    INTEGER NOT NULL,
        sha256        TEXT NOT NULL,
        mime          TEXT NOT NULL,
        PRIMARY KEY (attachment_id, page_index)
    );",
    // v5: renderer output version (`pdf::RENDER_VERSION`), a page-1 thumbnail blob, and
    // page rows that cascade with their attachment (SQLite can't ALTER in a foreign key,
    // so the table is rebuilt).
    "ALTER TABLE attachments ADD COLUMN render_version INTEGER;
    ALTER TABLE attachments ADD COLUMN thumbnail_sha256 TEXT;
    ALTER TABLE attachments ADD COLUMN thumbnail_mime TEXT;
    CREATE TABLE attachment_pages_cascade (
        attachment_id TEXT NOT NULL REFERENCES attachments(id) ON DELETE CASCADE,
        page_index    INTEGER NOT NULL,
        sha256        TEXT NOT NULL,
        mime          TEXT NOT NULL,
        PRIMARY KEY (attachment_id, page_index)
    );
    INSERT INTO attachment_pages_cascade SELECT * FROM attachment_pages;
    DROP TABLE attachment_pages;
    ALTER TABLE attachment_pages_cascade RENAME TO attachment_pages;",
    // v6: a plain chat's native tool folders (JSON `NativeToolsConfig`; NULL = none).
    "ALTER TABLE chats ADD COLUMN native_tools TEXT;",
    // v7: artifacts (charts) created by built-in tools; the payload is the validated spec
    // as JSON, bounded by `storage::artifacts::MAX_PAYLOAD_BYTES`.
    "CREATE TABLE artifacts (
        id         TEXT PRIMARY KEY,
        chat_id    TEXT NOT NULL REFERENCES chats(id) ON DELETE CASCADE,
        kind       TEXT NOT NULL,
        version    INTEGER NOT NULL,
        title      TEXT NOT NULL,
        payload    TEXT NOT NULL,
        created_at INTEGER NOT NULL
    );
    CREATE INDEX artifacts_by_chat ON artifacts(chat_id);",
    // v8: why a completed assistant reply ended (`domain::StopReason` as snake_case:
    // `end_turn`, `step_limit`, `max_tokens`, …). NULL for older rows and for replies that
    // didn't complete (their `status` says why). Unknown values read as NULL.
    "ALTER TABLE messages ADD COLUMN end_reason TEXT;",
    // v9: the file name each attachment of a chat was copied to in the chat's native tool
    // workspace (`inputs/<name>`), so the path the model is shown never changes between turns.
    "CREATE TABLE workspace_inputs (
        chat_id       TEXT NOT NULL REFERENCES chats(id) ON DELETE CASCADE,
        attachment_id TEXT NOT NULL REFERENCES attachments(id) ON DELETE CASCADE,
        name          TEXT NOT NULL,
        PRIMARY KEY (chat_id, attachment_id)
    );
    CREATE INDEX workspace_inputs_by_attachment ON workspace_inputs(attachment_id);",
    // v10: a rendered PDF page that came out (almost) all white (`pdf::looks_blank`, #69).
    // Pages stored before are unknown (0); `pdf::RENDER_VERSION` 3 re-renders them when the
    // file is attached again.
    "ALTER TABLE attachment_pages ADD COLUMN looks_blank INTEGER NOT NULL DEFAULT 0;",
    // v11: what the model was told about the chat's folders, network and tools with a user
    // message (JSON `agent::run_state::SentState`, #156). NULL for older messages, for
    // replies, and for a message whose request was never sent.
    "ALTER TABLE messages ADD COLUMN run_state TEXT;",
    // v12: a random id that tells providers which requests belong to one chat, so they reuse
    // its cached prompt (`chats::cache_key`, #158). NULL until the chat's next run.
    "ALTER TABLE chats ADD COLUMN cache_key TEXT;",
];

/// The schema version this build creates and understands.
pub fn latest() -> i64 {
    MIGRATIONS.len() as i64
}

fn version(conn: &Connection) -> Result<i64> {
    conn.query_row("PRAGMA user_version", [], |r| r.get(0))
        .map_err(sql_err)
}

fn newer_schema(found: i64) -> Error {
    Error::Io(format!(
        "the database was created by a newer version of {} (schema {found}; this build knows \
         {}) — update this app",
        product().display_name,
        latest()
    ))
}

/// Upgrades the schema to `latest()`. A database from a newer build is refused rather than
/// used: this build can't know what the newer schema means.
pub fn apply(conn: &mut Connection) -> Result<()> {
    let current = version(conn)?;
    if current > latest() {
        return Err(newer_schema(current));
    }
    for (i, sql) in MIGRATIONS.iter().enumerate().skip(current as usize) {
        let tx = conn.transaction().map_err(sql_err)?;
        tx.execute_batch(sql).map_err(sql_err)?;
        tx.pragma_update(None, "user_version", (i + 1) as i64)
            .map_err(sql_err)?;
        tx.commit().map_err(sql_err)?;
        tracing::info!(version = i + 1, "applied database migration");
    }
    Ok(())
}

/// For a process that shares the database with another one: the schema must already be
/// exactly this build's, since only a process that is alone may migrate it.
pub fn require_current(conn: &Connection) -> Result<()> {
    match version(conn)? {
        v if v == latest() => Ok(()),
        v if v > latest() => Err(newer_schema(v)),
        v => Err(Error::Io(format!(
            "the database is in use by an older version of {} (schema {v}; this build needs \
             {}) — close it and try again",
            product().display_name,
            latest()
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migrations_are_idempotent() {
        let mut conn = Connection::open_in_memory().unwrap();
        apply(&mut conn).unwrap();
        apply(&mut conn).unwrap();
        let v: i64 = conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(v as usize, MIGRATIONS.len());
    }

    #[test]
    fn a_newer_or_older_schema_is_refused_where_it_must_be() {
        let mut conn = Connection::open_in_memory().unwrap();
        apply(&mut conn).unwrap();
        require_current(&conn).unwrap();
        conn.pragma_update(None, "user_version", latest() + 1)
            .unwrap();
        let e = apply(&mut conn).unwrap_err().to_string();
        assert!(e.contains("newer version"), "{e}");
        assert!(require_current(&conn)
            .unwrap_err()
            .to_string()
            .contains("newer version"));
        conn.pragma_update(None, "user_version", latest() - 1)
            .unwrap();
        let e = require_current(&conn).unwrap_err().to_string();
        assert!(e.contains("older version"), "{e}");
    }

    /// A database that stopped at v4 (built by a pre-v5 dev build) upgrades cleanly:
    /// the new columns appear, page rows survive the table rebuild, and they cascade.
    #[test]
    fn v5_upgrades_a_database_stopped_at_v4() {
        let mut conn = Connection::open_in_memory().unwrap();
        for (i, sql) in MIGRATIONS.iter().take(4).enumerate() {
            conn.execute_batch(sql).unwrap();
            conn.pragma_update(None, "user_version", i as i64 + 1)
                .unwrap();
        }
        conn.execute(
            "INSERT INTO attachments
                 (id, sha256, name, mime, size_bytes, char_count, page_count, created_at)
             VALUES ('a', 'h', 'n.pdf', 'application/pdf', 1, 0, 2, 0)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO attachment_pages (attachment_id, page_index, sha256, mime)
             VALUES ('a', 0, 'p', 'image/png')",
            [],
        )
        .unwrap();

        apply(&mut conn).unwrap();
        let row: (Option<i64>, Option<String>) = conn
            .query_row(
                "SELECT render_version, thumbnail_sha256 FROM attachments WHERE id = 'a'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(row, (None, None));
        let pages: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM attachment_pages WHERE attachment_id = 'a'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(pages, 1, "page rows survive the rebuild");

        conn.pragma_update(None, "foreign_keys", "ON").unwrap();
        conn.execute("DELETE FROM attachments WHERE id = 'a'", [])
            .unwrap();
        let pages: i64 = conn
            .query_row("SELECT COUNT(*) FROM attachment_pages", [], |r| r.get(0))
            .unwrap();
        assert_eq!(pages, 0, "pages cascade");
    }

    /// A v5 database gains the chats' native tool column; existing chats read as unset.
    #[test]
    fn v6_upgrades_a_database_stopped_at_v5() {
        let mut conn = Connection::open_in_memory().unwrap();
        for (i, sql) in MIGRATIONS.iter().take(5).enumerate() {
            conn.execute_batch(sql).unwrap();
            conn.pragma_update(None, "user_version", i as i64 + 1)
                .unwrap();
        }
        conn.execute(
            "INSERT INTO chats (id, title, created_at, updated_at) VALUES ('c', 't', 0, 0)",
            [],
        )
        .unwrap();
        apply(&mut conn).unwrap();
        let native: Option<String> = conn
            .query_row("SELECT native_tools FROM chats WHERE id = 'c'", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(native, None);
        assert_eq!(version(&conn).unwrap(), latest());
    }

    /// A v6 database gains the artifacts table, which cascades with its chat.
    #[test]
    fn v7_upgrades_a_database_stopped_at_v6() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.pragma_update(None, "foreign_keys", true).unwrap();
        for (i, sql) in MIGRATIONS.iter().take(6).enumerate() {
            conn.execute_batch(sql).unwrap();
            conn.pragma_update(None, "user_version", i as i64 + 1)
                .unwrap();
        }
        conn.execute(
            "INSERT INTO chats (id, title, created_at, updated_at) VALUES ('c', 't', 0, 0)",
            [],
        )
        .unwrap();
        apply(&mut conn).unwrap();
        assert_eq!(version(&conn).unwrap(), latest());
        conn.execute(
            "INSERT INTO artifacts (id, chat_id, kind, version, title, payload, created_at)
             VALUES ('a', 'c', 'chart', 1, 't', '{}', 0)",
            [],
        )
        .unwrap();
        conn.execute("DELETE FROM chats WHERE id = 'c'", [])
            .unwrap();
        let left: i64 = conn
            .query_row("SELECT COUNT(*) FROM artifacts", [], |r| r.get(0))
            .unwrap();
        assert_eq!(left, 0, "artifacts cascade with their chat");
    }

    /// A v7 database gains the messages' end reason; existing replies read as unset.
    #[test]
    fn v8_upgrades_a_database_stopped_at_v7() {
        let mut conn = Connection::open_in_memory().unwrap();
        for (i, sql) in MIGRATIONS.iter().take(7).enumerate() {
            conn.execute_batch(sql).unwrap();
            conn.pragma_update(None, "user_version", i as i64 + 1)
                .unwrap();
        }
        conn.execute_batch(
            "INSERT INTO chats (id, title, created_at, updated_at) VALUES ('c', 't', 0, 0);
             INSERT INTO messages (id, chat_id, seq, role, blocks, status, created_at, updated_at)
             VALUES ('m', 'c', 0, 'assistant', '[]', 'complete', 0, 0);",
        )
        .unwrap();
        apply(&mut conn).unwrap();
        assert_eq!(version(&conn).unwrap(), latest());
        let reason: Option<String> = conn
            .query_row("SELECT end_reason FROM messages WHERE id = 'm'", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(reason, None);
    }

    /// A v9 database gains the pages' blank flag; existing pages read as not blank.
    #[test]
    fn v10_upgrades_a_database_stopped_at_v9() {
        let mut conn = Connection::open_in_memory().unwrap();
        for (i, sql) in MIGRATIONS.iter().take(9).enumerate() {
            conn.execute_batch(sql).unwrap();
            conn.pragma_update(None, "user_version", i as i64 + 1)
                .unwrap();
        }
        conn.execute_batch(
            "INSERT INTO attachments (id, sha256, name, mime, size_bytes, char_count, created_at)
             VALUES ('a', 'h', 'f.pdf', 'application/pdf', 1, 0, 0);
             INSERT INTO attachment_pages (attachment_id, page_index, sha256, mime)
             VALUES ('a', 0, 'p', 'image/png');",
        )
        .unwrap();
        apply(&mut conn).unwrap();
        assert_eq!(version(&conn).unwrap(), latest());
        let blank: bool = conn
            .query_row("SELECT looks_blank FROM attachment_pages", [], |r| r.get(0))
            .unwrap();
        assert!(!blank);
    }

    /// A v10 database gains the messages' run state; existing messages have none.
    #[test]
    fn v11_upgrades_a_database_stopped_at_v10() {
        let mut conn = Connection::open_in_memory().unwrap();
        for (i, sql) in MIGRATIONS.iter().take(10).enumerate() {
            conn.execute_batch(sql).unwrap();
            conn.pragma_update(None, "user_version", i as i64 + 1)
                .unwrap();
        }
        conn.execute_batch(
            "INSERT INTO chats (id, title, created_at, updated_at) VALUES ('c', 't', 0, 0);
             INSERT INTO messages (id, chat_id, seq, role, blocks, status, created_at, updated_at)
             VALUES ('m', 'c', 0, 'user', '[]', 'complete', 0, 0);",
        )
        .unwrap();
        apply(&mut conn).unwrap();
        assert_eq!(version(&conn).unwrap(), latest());
        let state: Option<String> = conn
            .query_row("SELECT run_state FROM messages WHERE id = 'm'", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(state, None);
    }

    /// A v11 database gains the chats' cache key; an existing chat gets one when it is asked for.
    #[test]
    fn v12_upgrades_a_database_stopped_at_v11() {
        let mut conn = Connection::open_in_memory().unwrap();
        for (i, sql) in MIGRATIONS.iter().take(11).enumerate() {
            conn.execute_batch(sql).unwrap();
            conn.pragma_update(None, "user_version", i as i64 + 1)
                .unwrap();
        }
        let id = crate::domain::ChatId::new();
        conn.execute(
            "INSERT INTO chats (id, title, created_at, updated_at) VALUES (?1, 't', 0, 0)",
            [id.to_string()],
        )
        .unwrap();
        apply(&mut conn).unwrap();
        assert_eq!(version(&conn).unwrap(), latest());
        let key: Option<String> = conn
            .query_row("SELECT cache_key FROM chats", [], |r| r.get(0))
            .unwrap();
        assert_eq!(key, None);
        let key = crate::storage::chats::cache_key(&conn, id).unwrap();
        assert_eq!(crate::storage::chats::cache_key(&conn, id).unwrap(), key);
    }
}
