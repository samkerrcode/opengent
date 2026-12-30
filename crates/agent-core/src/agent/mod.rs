//! Agent loop orchestration: the run state machine with real streaming, coalescing,
//! cancellation and per-chat exclusivity; tool calls loop model → policy → approval →
//! tool → result → model for as many steps as the model needs.

#[cfg(test)]
mod append_only_tests;
pub mod asks;
pub(crate) mod attachment_forms;
pub(crate) mod compaction;
pub mod context;
mod coordinator;
mod emitter;
pub mod environment;
pub mod launcher;
mod recorder;
pub mod run_state;
pub mod tools;
mod toolset;

pub use asks::{AskInbox, Question, RunAsks};
pub use coordinator::{FallbackModel, WithoutTools};
pub use coordinator::{RunCoordinator, RunRequest, RunSink};
pub use emitter::{EmitterConfig, RunEmitter};
pub use recorder::RunRecorder;
pub use tools::{
    cap_result, cap_result_with, definitions_tokens, resolve_on_demand, RunTools, ToolEntry,
    ToolFuture, ToolHost, ToolLoading, ToolNamer, ToolOutput, ToolSettings, FIND_TOOLS,
};
