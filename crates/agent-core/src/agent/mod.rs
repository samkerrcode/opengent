//! Agent loop orchestration: the run state machine with real streaming, coalescing,
//! cancellation and per-chat exclusivity; tool calls loop model → policy → approval →
//! tool → result → model for as many steps as the model needs.

pub mod asks;
pub mod context;
mod coordinator;
mod emitter;
pub mod environment;
pub mod launcher;
mod recorder;
pub mod tools;
mod toolset;

pub use asks::{AskInbox, Question, RunAsks};
pub use coordinator::FallbackModel;
pub use coordinator::{RunCoordinator, RunRequest, RunSink};
pub use emitter::{EmitterConfig, RunEmitter};
pub use recorder::RunRecorder;
pub use tools::{
    cap_result, cap_result_with, definitions_tokens, resolve_on_demand, RunTools, ToolEntry,
    ToolFuture, ToolHost, ToolLoading, ToolNamer, ToolOutput, ToolSettings, FIND_TOOLS,
};
