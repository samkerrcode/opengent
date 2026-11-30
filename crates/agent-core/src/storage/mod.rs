//! SQLite persistence. A single worker thread owns the connection; async callers submit
//! closures over a bounded queue and await the result, so database work never blocks Tokio's
//! worker threads and writes are naturally serialized.

pub mod agents;
pub mod artifacts;
pub mod attachments;
pub mod chats;
mod db;
mod migrations;

pub use artifacts::Artifact;
pub use attachments::{
    AttachmentKind, AttachmentMeta, AttachmentSource, AttachmentStore, LoadedFile, PageRef,
    PreparedAttachment, MAX_ATTACHMENT_BYTES, MAX_PDF_BYTES,
};
pub use chats::{ChatDetail, ChatSummary, MessageStatus, StoredMessage};
pub use db::{Db, ProcessLock};
