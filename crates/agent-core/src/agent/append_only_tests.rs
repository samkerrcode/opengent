//! The append-only invariant (#155, #156), over generated chats whose folders, network rules
//! and tools change as they go: each request a chat makes starts with everything the one
//! before it held, in every provider's own format, except where a trim point made room. The
//! system prompt never changes.

use serde_json::{json, Value};

use super::compaction::{tests::Rng, Plan};
use super::context::{
    compile, render_turn, AttachmentContent, AttachmentContents, CompiledContext, InputPaths,
    PageData, PromptProfile, ToolContext,
};
use super::environment::EnvContext;
use super::run_state::{self, RunState, SentState};
use crate::domain::{ContentBlock, Message, Role};
use crate::providers::anthropic::{self, AnthropicProvider};
use crate::providers::gemini::{self, GeminiProvider};
use crate::providers::openai::{self, OpenAiProvider};
use crate::providers::openai_compat::OpenAiCompatProvider;
use crate::providers::xai::{self, XAiProvider};
use crate::providers::CompletionRequest;

/// A provider's request body, and the opaque state it stores with a reply.
pub(crate) struct Adapter {
    pub name: &'static str,
    body: fn(&CompletionRequest) -> Value,
    /// Where the body holds the history.
    history: &'static str,
    /// Reasoning state streamed before a step's content.
    before: fn(u64) -> Option<ContentBlock>,
    /// State streamed after the call with this id.
    after_call: fn(&str) -> Option<ContentBlock>,
    /// Some servers number a response's calls from zero every time.
    reuses_call_ids: bool,
}

fn opaque(provider: &str, data: Value) -> Option<ContentBlock> {
    Some(ContentBlock::ProviderOpaque {
        provider: provider.into(),
        data,
    })
}

fn reasoning_item(n: u64) -> Value {
    json!({ "item": { "type": "reasoning", "summary": [], "encrypted_content": format!("e{n}") } })
}

pub(crate) const ADAPTERS: [Adapter; 5] = [
    Adapter {
        name: "anthropic",
        body: |r| AnthropicProvider::build_body(r, true),
        history: "messages",
        before: |n| {
            let block = json!({ "type": "thinking", "thinking": "", "signature": format!("s{n}") });
            opaque(anthropic::FAMILY, json!({ "block": block }))
        },
        after_call: |_| None,
        reuses_call_ids: false,
    },
    Adapter {
        name: "openai",
        body: |r| OpenAiProvider::build_body(&openai::DIALECT, r),
        history: "input",
        before: |n| opaque(openai::DIALECT.family, reasoning_item(n)),
        after_call: |_| None,
        reuses_call_ids: false,
    },
    Adapter {
        name: "xai",
        body: XAiProvider::build_body,
        history: "input",
        before: |n| opaque(xai::DIALECT.family, reasoning_item(n)),
        after_call: |_| None,
        reuses_call_ids: false,
    },
    Adapter {
        name: "gemini",
        body: GeminiProvider::build_body,
        history: "input",
        before: |n| {
            let step = json!({ "type": "thought", "signature": format!("t{n}") });
            opaque(gemini::FAMILY, json!({ "step": step }))
        },
        after_call: |id| {
            let signature = json!({ "id": id, "signature": format!("c-{id}") });
            opaque(gemini::FAMILY, json!({ "call_signature": signature }))
        },
        reuses_call_ids: false,
    },
    Adapter {
        name: "openai-compatible",
        body: |r| OpenAiCompatProvider::build_body(r, true),
        history: "messages",
        before: |_| None,
        after_call: |_| None,
        reuses_call_ids: true,
    },
];

impl Adapter {
    /// The history as the provider reads it, as the text that is sent. Anthropic's consecutive messages of one role
    /// are one message that grows, so its content blocks are compared instead. (Whole JSON
    /// bodies can't be: closing brackets follow the history.)
    pub fn read(&self, request: &CompletionRequest) -> Vec<String> {
        let body = (self.body)(request);
        let items = body[self.history].as_array().expect("history").clone();
        if self.name != "anthropic" {
            return items.iter().map(Value::to_string).collect();
        }
        items
            .iter()
            .flat_map(|m| {
                let blocks = m["content"].as_array().expect("content blocks");
                blocks.iter().map(|b| json!([m["role"], b]).to_string())
            })
            .collect()
    }
}

fn text(text: impl Into<String>) -> ContentBlock {
    ContentBlock::Text { text: text.into() }
}

/// A chat that grows the way a real one does: replies are stored as the recorder stores
/// them, and a run appends to its first request as the coordinator does.
struct Chat<'a> {
    adapter: &'a Adapter,
    rng: Rng,
    window: u32,
    history: Vec<Message>,
    contents: AttachmentContents,
    paths: InputPaths,
    stamps: Vec<Option<String>>,
    state: RunState,
    sent: Vec<Option<SentState>>,
    ids: u64,
}

impl<'a> Chat<'a> {
    fn new(adapter: &'a Adapter, seed: u64, window: u32) -> Self {
        Self {
            adapter,
            rng: Rng(seed),
            window,
            history: Vec::new(),
            contents: AttachmentContents::new(),
            paths: InputPaths::new(),
            stamps: Vec::new(),
            state: RunState::default(),
            sent: Vec::new(),
            ids: 0,
        }
    }

    fn id(&mut self) -> u64 {
        self.ids += 1;
        self.ids
    }

    fn words(&mut self, most: u64) -> String {
        let n = 1 + self.rng.below(most);
        "word ".repeat(n as usize)
    }

    fn attach(&mut self, blocks: &mut Vec<ContentBlock>) {
        // A file can be attached again, whatever became of it in an older message.
        let again = self
            .history
            .iter()
            .flat_map(|m| &m.blocks)
            .find_map(|b| match b {
                ContentBlock::Attachment { .. } => Some(b.clone()),
                _ => None,
            });
        if let Some(again) = again.filter(|b| !blocks.contains(b)) {
            if self.rng.chance(15) {
                blocks.push(again);
                return;
            }
        }
        let id = format!("a{}", self.id());
        let page = |n: u64| PageData::new("image/png".into(), format!("page {n}").as_bytes());
        let (name, content) = match self.rng.below(3) {
            0 => ("notes.txt", AttachmentContent::Text(self.words(8_000))),
            1 => (
                "photo.png",
                AttachmentContent::image("image/png".into(), id.as_bytes()),
            ),
            _ => {
                let shown = 1 + self.rng.below(20);
                let pages = (0..shown).map(page).collect();
                ("paper.pdf", AttachmentContent::Pages { total: 40, pages })
            }
        };
        self.paths.insert(id.clone(), format!("inputs/{id}-{name}"));
        self.contents.insert(id.clone(), content);
        blocks.push(ContentBlock::Attachment {
            id,
            name: name.into(),
            mime: "application/x".into(),
            char_count: 0,
            page_count: None,
            pages_rendered: None,
        });
    }

    fn ask(&mut self) -> CompiledContext {
        let mut blocks = Vec::new();
        while self.rng.chance(25) {
            self.attach(&mut blocks);
        }
        blocks.push(text(self.words(60)));
        self.history.push(Message {
            role: Role::User,
            blocks,
        });
        self.stamps
            .push(Some(format!("[turn {}]", self.history.len())));
        if self.rng.chance(30) {
            self.state = run_state::tests::random(&mut self.rng);
        }
        // Tools loaded on demand as the chat goes.
        let definition_tokens = 200 + 10 * self.history.len() as u32;
        // Now and then there is no record, as after a crash.
        let recorded = self.sent.is_empty() || !self.rng.chance(5);
        let sent = SentState::new(self.state.clone(), definition_tokens);
        self.sent.push(recorded.then_some(sent));
        compile(
            "model",
            &self.history,
            Some(self.window),
            None,
            &self.contents,
            true,
            &ToolContext {
                prompt: "\n\n## Tools".into(),
                definition_tokens,
                sent: self.sent.clone(),
                input_paths: self.paths.clone().into(),
                ..ToolContext::default()
            },
            &PromptProfile::Default,
            &EnvContext {
                stamps: self.stamps.clone(),
                ..EnvContext::default()
            },
        )
    }

    /// One response: reasoning, state and text in any mix, then its calls (if any).
    fn respond(&mut self, calls: u64) -> Vec<ContentBlock> {
        let mut blocks = Vec::new();
        if self.rng.chance(60) {
            blocks.push(ContentBlock::Thinking { text: "hmm".into() });
            let n = self.id();
            blocks.extend((self.adapter.before)(n));
        }
        if self.rng.chance(20) {
            blocks.push(text("\n\n"));
        }
        if calls == 0 || self.rng.chance(50) {
            blocks.push(text(self.words(80)));
            if self.rng.chance(30) {
                blocks.push(ContentBlock::Thinking {
                    text: "wait".into(),
                });
                blocks.push(text(self.words(20)));
            }
        }
        for n in 0..calls {
            let id = match self.adapter.reuses_call_ids {
                true => format!("call_{n}"),
                false => format!("call_{}", self.id()),
            };
            blocks.push(ContentBlock::ToolCall {
                id: id.clone(),
                name: "fs__read".into(),
                arguments: json!({ "path": id }),
                server: Some("fs".into()),
                tool: Some("read".into()),
            });
            blocks.extend((self.adapter.after_call)(&id));
            // Text after a call, before the next one.
            if self.rng.chance(15) {
                blocks.push(text("and"));
            }
        }
        blocks
    }

    fn result(&mut self, call_id: String) -> ContentBlock {
        let long = self.rng.chance(40);
        let output = self.words(if long { 6_000 } else { 100 });
        ContentBlock::ToolResult {
            call_id,
            content: json!([{ "type": "text", "text": output }]),
            is_error: self.rng.chance(10),
            status: None,
        }
    }

    /// Asks, runs the tool steps, stores the reply. Returns every request made, and the
    /// plan behind the first.
    fn turn(&mut self) -> (Vec<CompletionRequest>, Plan) {
        let compiled = self.ask();
        let mut requests = vec![compiled.request];
        let mut reply = Vec::new();
        let mut stopped = false;
        for _ in 0..self.rng.below(4) {
            let calls = 1 + self.rng.below(3);
            let mut step = self.respond(calls);
            let ids: Vec<String> = step
                .iter()
                .filter_map(|b| match b {
                    ContentBlock::ToolCall { id, .. } => Some(id.clone()),
                    _ => None,
                })
                .collect();
            // Stopped by the user during one of the calls.
            stopped = self.rng.chance(5);
            let done = ids.len() - usize::from(stopped);
            for id in ids.into_iter().take(done) {
                let result = self.result(id);
                step.push(result);
            }
            reply.extend(step.clone());
            if stopped {
                break;
            }
            let mut next = requests.last().expect("a request").clone();
            next.messages.extend(render_turn(
                &Message {
                    role: Role::Assistant,
                    blocks: step,
                },
                &AttachmentContents::new(),
                false,
            ));
            requests.push(next);
        }
        if !stopped {
            reply.extend(self.respond(0));
        }
        self.history.push(Message {
            role: Role::Assistant,
            blocks: reply,
        });
        self.stamps.push(None);
        self.sent.push(None);
        (requests, compiled.plan)
    }
}

/// Runs a chat of `turns` turns and returns at how many of them it was trimmed.
fn check(adapter: &Adapter, seed: u64, window: u32, turns: usize) -> usize {
    let mut chat = Chat::new(adapter, seed, window);
    let forms = |p: Plan| {
        [
            p.first_kept,
            p.short_results_before,
            p.short_attachments_before,
            p.no_images_before,
        ]
    };
    let mut trims = 0;
    let mut last: Option<(Vec<Message>, Vec<String>, Plan)> = None;
    let mut system = None;
    for turn in 0..turns {
        let (requests, plan) = chat.turn();
        let trimmed = last
            .as_ref()
            .is_some_and(|(_, _, before)| forms(*before) != forms(plan));
        trims += usize::from(trimmed);
        for (step, request) in requests.iter().enumerate() {
            let sent = adapter.read(request);
            let first = system.get_or_insert_with(|| request.system.clone());
            assert_eq!(*first, request.system, "{} seed {seed}", adapter.name);
            if let Some((messages, body, _)) = last.as_ref().filter(|_| step > 0 || !trimmed) {
                let at = format!("{} seed {seed} turn {turn} step {step}", adapter.name);
                assert!(request.messages.starts_with(messages), "messages: {at}");
                let same = body.iter().zip(&sent).take_while(|(a, b)| a == b).count();
                assert_eq!(same, body.len(), "body: {at}: {:?}", body.get(same));
            }
            last = Some((request.messages.clone(), sent, plan));
        }
    }
    trims
}

#[test]
fn a_chat_that_fits_only_ever_appends() {
    for adapter in &ADAPTERS {
        for seed in 0..6 {
            // Few enough turns to stay within the image allowance.
            assert_eq!(check(adapter, seed, 20_000_000, 8), 0, "{}", adapter.name);
        }
    }
}

#[test]
fn a_long_chat_is_rewritten_only_at_trim_points() {
    for adapter in &ADAPTERS {
        let trims: usize = (0..4).map(|seed| check(adapter, seed, 200_000, 40)).sum();
        // Over 160 turns: it is trimmed, and most turns still aren't.
        assert!((4..=50).contains(&trims), "{}: {trims}", adapter.name);
    }
}

/// A file shortened in an old message is sent in full where it is attached again, and
/// neither changes what was sent before.
#[test]
fn a_file_attached_again_only_appends() {
    let file = |id: &str| ContentBlock::Attachment {
        id: id.into(),
        name: format!("{id}.txt"),
        mime: "text/plain".into(),
        char_count: 0,
        page_count: None,
        pages_rendered: None,
    };
    let contents = AttachmentContents::from([
        ("a".into(), AttachmentContent::Text("a".repeat(9_000))),
        // Makes the trim point free enough for the first file to fit again.
        ("b".into(), AttachmentContent::Text("b".repeat(30_000))),
    ]);
    let paths = InputPaths::from(["a", "b"].map(|id| (id.into(), format!("inputs/{id}.txt"))));
    let (full, short) = ("a".repeat(9_000), "a".repeat(2_000));
    for adapter in &ADAPTERS {
        let mut history = Vec::new();
        let mut ask = |blocks: Vec<ContentBlock>| {
            history.push(Message {
                role: Role::User,
                blocks,
            });
            let compiled = compile(
                "model",
                &history,
                Some(20_000),
                None,
                &contents,
                true,
                &ToolContext {
                    prompt: "\n\n## Tools".into(),
                    input_paths: paths.clone().into(),
                    ..ToolContext::default()
                },
                &PromptProfile::Default,
                &EnvContext::default(),
            );
            assert_eq!(compiled.trimmed_messages, 0, "{}", adapter.name);
            let mut reply: Vec<_> = (adapter.before)(history.len() as u64).into_iter().collect();
            reply.push(text("ok"));
            history.push(Message {
                role: Role::Assistant,
                blocks: reply,
            });
            adapter.read(&compiled.request)
        };
        let count = |sent: &[String], what: &str| sent.concat().matches(what).count();

        let first = ask(vec![file("a"), file("b"), text("read these")]);
        assert_eq!(count(&first, &full), 1, "{}", adapter.name);
        // Over the window: the trim point shortens both files.
        let trimmed = ask(vec![text("x".repeat(9_000))]);
        assert_eq!(count(&trimmed, &full), 0, "{}", adapter.name);
        assert_eq!(count(&trimmed, &short), 1, "{}", adapter.name);
        let next = ask(vec![text("and?")]);
        assert!(next.starts_with(&trimmed), "{}", adapter.name);
        let again = ask(vec![file("a"), text("look again")]);
        assert!(again.starts_with(&next), "{}", adapter.name);
        assert_eq!(count(&again[next.len()..], &full), 1, "{}", adapter.name);
        let last = ask(vec![text("thanks")]);
        assert!(last.starts_with(&again), "{}", adapter.name);
    }
}

/// A chat whose model is changed, or whose run falls back after tool calls: the new provider
/// reads another one's calls and state, and its own requests still only append.
#[test]
fn a_chat_switched_to_another_provider_only_appends() {
    for from in &ADAPTERS {
        for to in ADAPTERS.iter().filter(|to| to.name != from.name) {
            for seed in 0..3 {
                let mut chat = Chat::new(from, seed, 20_000_000);
                let mut last: Vec<String> = Vec::new();
                for turn in 0..8 {
                    if turn == 4 {
                        chat.adapter = to;
                    }
                    let (requests, _) = chat.turn();
                    // A fallback takes over the run's requests as they are, so the turn before
                    // the change is read as the new provider would read it, too.
                    for request in requests.iter().filter(|_| turn >= 3) {
                        let sent = to.read(request);
                        let at = format!("{} to {} seed {seed} turn {turn}", from.name, to.name);
                        assert!(sent.starts_with(&last), "{at}");
                        last = sent;
                    }
                }
            }
        }
    }
}
