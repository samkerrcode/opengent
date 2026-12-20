//! Per-model metadata in OpenAI-compatible model listings (`GET /models`). The protocol
//! defines only `id`; servers and aggregators add fields of their own, and these shared
//! conventions are read here:
//!
//! | Field | Sent by | Read as |
//! |---|---|---|
//! | `context_length` | OpenRouter, Hugging Face router (per backend), llama.cpp router mode | context window |
//! | `max_model_len` | vLLM | context window |
//! | `loaded_context_length`, `max_context_length` | LM Studio (`/api/v0/models`) | context window |
//! | `supported_parameters` containing `tools` | OpenRouter | tool support |
//! | `supports_tools` | Hugging Face router (per backend) | tool support |
//!
//! A single-model llama.cpp server lists only the context its model was trained with
//! (`meta.n_ctx_train`), which isn't what it serves; see `llamacpp_single`.
//!
//! Listings are untrusted: a field of the wrong type or with an absurd value is ignored, as if
//! it were missing, and missing fields keep the app's defaults.

use std::collections::HashMap;
use std::ops::RangeInclusive;

use serde_json::Value;

use super::DiscoveredModel;

/// Context windows outside this range are ignored: below it not even the system prompt fits,
/// above it no model is served.
const CONTEXT_RANGE: RangeInclusive<f64> = 512.0..=10_000_000.0;

/// Context fields by preference: what a server serves (LM Studio's loaded instance, vLLM's
/// `max_model_len`) before what it advertises.
const CONTEXT_KEYS: [&str; 4] = [
    "loaded_context_length",
    "max_model_len",
    "context_length",
    "max_context_length",
];

/// Backends read per routed model; the rest are ignored.
const MAX_BACKENDS: usize = 32;

/// A listed context window: a whole number of tokens within `CONTEXT_RANGE`. Strings and
/// other types are ignored.
pub fn context_tokens(v: &Value) -> Option<u32> {
    let n = v.as_f64()?;
    (n.fract() == 0.0 && CONTEXT_RANGE.contains(&n)).then_some(n as u32)
}

fn context(entry: &Value) -> Option<u32> {
    CONTEXT_KEYS
        .iter()
        .find_map(|k| entry.get(*k).and_then(context_tokens))
}

/// The names in a capability list (OpenRouter's `supported_parameters`, Ollama's
/// `capabilities`). Only a non-empty list of strings counts: anything else says nothing
/// about what the model lacks, so it is treated as missing rather than as a list without
/// `tools`.
pub fn names(list: &Value) -> Option<Vec<&str>> {
    let items = list.as_array().filter(|items| !items.is_empty())?;
    items.iter().map(Value::as_str).collect()
}

fn tools(entry: &Value) -> Option<bool> {
    entry
        .get("supports_tools")
        .and_then(Value::as_bool)
        .or_else(|| {
            let params = names(entry.get("supported_parameters")?)?;
            Some(params.contains(&"tools"))
        })
}

fn own_details(entry: &Value) -> DiscoveredModel {
    DiscoveredModel {
        context_window: context(entry),
        tools: tools(entry),
        ..Default::default()
    }
}

/// One backend serving a routed model (the Hugging Face router's `providers[]`).
struct Backend<'a> {
    name: &'a str,
    /// The router sends unpinned requests only to live backends. One that doesn't say is
    /// taken as live.
    live: bool,
    details: DiscoveredModel,
}

fn backends(entry: &Value) -> Vec<Backend<'_>> {
    entry
        .get("providers")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .take(MAX_BACKENDS)
        .filter_map(|b| {
            let name = b.get("provider")?.as_str()?;
            if name.is_empty() || name.len() > 64 || name.contains(':') {
                return None;
            }
            Some(Backend {
                name,
                live: b
                    .get("status")
                    .and_then(Value::as_str)
                    .is_none_or(|s| s == "live"),
                details: own_details(b),
            })
        })
        .collect()
}

/// What holds for an unpinned request, whichever live backend serves it: the smallest context
/// any of them reports. Tools stay on while any live backend accepts them, since turning them
/// off for a model most backends can serve costs more than a failed request; pinning the
/// backend (`model:provider`) uses that backend's own flag.
fn unpinned(backends: &[Backend<'_>]) -> DiscoveredModel {
    let live = || backends.iter().filter(|b| b.live).map(|b| &b.details);
    DiscoveredModel {
        context_window: live().filter_map(|d| d.context_window).min(),
        tools: live().filter_map(|d| d.tools).reduce(|a, b| a || b),
        ..Default::default()
    }
}

/// Context window and tool support for the models in a `/models` document (`data[]`). A
/// routed model also gets an entry per backend under the router's pin syntax
/// (`model:provider`) wherever that backend differs from the model: an id without an entry
/// of its own takes the base model's (`registry::discovered_for`). Models the listing says
/// nothing about are left out.
pub fn details_from_models(doc: &Value) -> HashMap<String, DiscoveredModel> {
    let mut out = HashMap::new();
    let entries = doc.get("data").and_then(Value::as_array);
    for entry in entries.into_iter().flatten() {
        let Some(id) = entry.get("id").and_then(Value::as_str) else {
            continue;
        };
        let backends = backends(entry);
        let model = unpinned(&backends).or(&own_details(entry));
        for b in &backends {
            if b.details.or(&model) != model {
                out.insert(format!("{id}:{}", b.name), b.details.clone());
            }
        }
        if model != DiscoveredModel::default() {
            out.insert(id.to_owned(), model);
        }
    }
    out
}

/// The model of a single-model llama.cpp server. Its listing reports only the context the
/// model was trained with, so the served one is read from `/props` (`llamacpp_context`). A
/// router-mode server (`llama-server` with several models, as the Llama app runs it) lists
/// every model with a `status` and its own `context_length`; asking it for `/props` could
/// load a model.
pub fn llamacpp_single(doc: &Value) -> Option<&str> {
    let [entry] = doc.get("data")?.as_array()?.as_slice() else {
        return None;
    };
    let llamacpp = entry.get("owned_by").and_then(Value::as_str) == Some("llamacpp");
    if !llamacpp || entry.get("status").is_some() {
        return None;
    }
    entry.get("id")?.as_str()
}

/// The context each request gets on a llama.cpp server, from `GET /props`: a slot's window
/// (`--ctx-size`, shared out between `--parallel` slots).
pub fn llamacpp_context(props: &Value) -> Option<u32> {
    props
        .pointer("/default_generation_settings/n_ctx")
        .and_then(context_tokens)
}

/// Whether a llama.cpp server's model takes images, from `GET /props` (`modalities`).
pub fn llamacpp_vision(props: &Value) -> Option<bool> {
    props.pointer("/modalities/vision").and_then(Value::as_bool)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn d(context_window: Option<u32>, tools: Option<bool>) -> DiscoveredModel {
        DiscoveredModel {
            context_window,
            tools,
            ..Default::default()
        }
    }

    #[test]
    fn hugging_face_router_backends() {
        let doc = json!({
            "object": "list",
            "data": [
                {
                    "id": "deepseek-ai/DeepSeek-R1",
                    "object": "model",
                    "created": 1737331200,
                    "owned_by": "deepseek-ai",
                    "architecture": { "input_modalities": ["text"], "output_modalities": ["text"] },
                    "providers": [
                        { "provider": "novita", "status": "live", "context_length": 64000,
                          "pricing": { "input": 0.7, "output": 2.5 },
                          "supports_tools": false, "supports_structured_output": false },
                        { "provider": "together", "status": "live", "context_length": 163840,
                          "pricing": { "input": 3, "output": 7 },
                          "supports_tools": true, "supports_structured_output": true },
                        { "provider": "sambanova", "status": "staging", "context_length": 16384,
                          "supports_tools": false }
                    ]
                },
                {
                    "id": "Qwen/Qwen3-Coder-480B-A35B-Instruct",
                    "object": "model",
                    "owned_by": "Qwen",
                    "providers": [
                        { "provider": "cerebras", "status": "live", "context_length": 131072, "supports_tools": true },
                        { "provider": "nebius", "status": "live", "context_length": 262144, "supports_tools": true }
                    ]
                },
                {
                    "id": "meta-llama/Llama-3.2-1B-Instruct",
                    "object": "model",
                    "owned_by": "meta-llama",
                    "providers": [{ "provider": "hf-inference", "status": "live", "supports_tools": false }]
                }
            ]
        });
        let got = details_from_models(&doc);
        // Unpinned: the smallest live window; tools while any live backend takes them.
        // The staging backend is left out of both.
        assert_eq!(got["deepseek-ai/DeepSeek-R1"], d(Some(64_000), Some(true)));
        // Pinned backends keep their own values, staging ones too (the user chose them).
        assert_eq!(
            got["deepseek-ai/DeepSeek-R1:novita"],
            d(Some(64_000), Some(false))
        );
        assert_eq!(
            got["deepseek-ai/DeepSeek-R1:together"],
            d(Some(163_840), Some(true))
        );
        assert_eq!(
            got["deepseek-ai/DeepSeek-R1:sambanova"],
            d(Some(16_384), Some(false))
        );
        let qwen = "Qwen/Qwen3-Coder-480B-A35B-Instruct";
        assert_eq!(got[qwen], d(Some(131_072), Some(true)));
        assert_eq!(got[&format!("{qwen}:nebius")], d(Some(262_144), Some(true)));
        assert!(
            !got.contains_key(&format!("{qwen}:cerebras")),
            "a backend like the model needs no entry"
        );
        assert_eq!(
            got["meta-llama/Llama-3.2-1B-Instruct"],
            d(None, Some(false))
        );
        assert_eq!(got.len(), 7);
    }

    #[test]
    fn openrouter_context_and_supported_parameters() {
        let doc = json!({
            "data": [
                {
                    "id": "openai/gpt-4o-mini",
                    "canonical_slug": "openai/gpt-4o-mini",
                    "name": "OpenAI: GPT-4o-mini",
                    "created": 1721260800,
                    "context_length": 128000,
                    "architecture": {
                        "modality": "text+image->text",
                        "input_modalities": ["text", "image", "file"],
                        "output_modalities": ["text"],
                        "tokenizer": "GPT",
                        "instruct_type": null
                    },
                    "pricing": { "prompt": "0.00000015", "completion": "0.0000006" },
                    "top_provider": { "context_length": 128000, "max_completion_tokens": 16384, "is_moderated": true },
                    "supported_parameters": ["max_tokens", "temperature", "tools", "tool_choice", "response_format"]
                },
                {
                    "id": "sao10k/l3-euryale-70b",
                    "name": "Sao10k: Llama 3 Euryale 70B v2.1",
                    "context_length": 8192,
                    "architecture": { "modality": "text->text", "input_modalities": ["text"], "output_modalities": ["text"] },
                    "top_provider": { "context_length": 8192, "max_completion_tokens": 8192, "is_moderated": false },
                    "supported_parameters": ["frequency_penalty", "max_tokens", "temperature", "top_p"]
                }
            ]
        });
        let got = details_from_models(&doc);
        assert_eq!(got["openai/gpt-4o-mini"], d(Some(128_000), Some(true)));
        assert_eq!(got["sao10k/l3-euryale-70b"], d(Some(8192), Some(false)));
        assert_eq!(got.len(), 2);
    }

    #[test]
    fn vllm_max_model_len() {
        let doc = json!({
            "object": "list",
            "data": [
                {
                    "id": "Qwen/Qwen2.5-7B-Instruct",
                    "object": "model",
                    "created": 1734000000,
                    "owned_by": "vllm",
                    "root": "Qwen/Qwen2.5-7B-Instruct",
                    "parent": null,
                    "max_model_len": 32768,
                    "permission": [{
                        "id": "modelperm-1", "object": "model_permission", "created": 1734000000,
                        "allow_create_engine": false, "allow_sampling": true, "allow_logprobs": true,
                        "allow_search_indices": false, "allow_view": true, "allow_fine_tuning": false,
                        "organization": "*", "group": null, "is_blocking": false
                    }]
                },
                {
                    "id": "sql-lora",
                    "object": "model",
                    "owned_by": "vllm",
                    "root": "/adapters/sql-lora",
                    "parent": "Qwen/Qwen2.5-7B-Instruct",
                    "max_model_len": 32768,
                    "permission": []
                }
            ]
        });
        let got = details_from_models(&doc);
        assert_eq!(got["Qwen/Qwen2.5-7B-Instruct"], d(Some(32_768), None));
        assert_eq!(got["sql-lora"], d(Some(32_768), None));
    }

    #[test]
    fn lm_studio_prefers_the_loaded_context() {
        // `/api/v0/models`; its OpenAI-compatible `/v1/models` carries none of this.
        let doc = json!({
            "object": "list",
            "data": [
                {
                    "id": "qwen2.5-7b-instruct", "object": "model", "type": "llm",
                    "publisher": "lmstudio-community", "arch": "qwen2", "compatibility_type": "gguf",
                    "quantization": "Q4_K_M", "state": "loaded",
                    "max_context_length": 32768, "loaded_context_length": 8192
                },
                {
                    "id": "qwen2-vl-7b-instruct", "object": "model", "type": "vlm",
                    "publisher": "mlx-community", "arch": "qwen2_vl", "compatibility_type": "mlx",
                    "quantization": "4bit", "state": "not-loaded", "max_context_length": 32768
                }
            ]
        });
        let got = details_from_models(&doc);
        assert_eq!(got["qwen2.5-7b-instruct"], d(Some(8192), None));
        assert_eq!(got["qwen2-vl-7b-instruct"], d(Some(32_768), None));
    }

    #[test]
    fn llamacpp_router_lists_served_context_and_single_mode_uses_props() {
        // Router mode (the Llama app): every model has a status, loaded ones their window.
        let router = json!({
            "object": "list",
            "data": [
                {
                    "id": "ggml-org/gpt-oss-20b-GGUF:MXFP4", "object": "model", "owned_by": "llamacpp",
                    "created": 0, "status": { "value": "loaded", "args": ["--ctx-size", "32768"] },
                    "context_length": 32768,
                    "architecture": { "input_modalities": ["text"], "output_modalities": ["text"] }
                },
                {
                    "id": "ggml-org/gemma-3-4b-it-GGUF:Q4_K_M", "object": "model", "owned_by": "llamacpp",
                    "created": 0, "status": { "value": "unloaded" },
                    "architecture": { "input_modalities": ["text", "image"], "output_modalities": ["text"] }
                }
            ]
        });
        let got = details_from_models(&router);
        assert_eq!(
            got["ggml-org/gpt-oss-20b-GGUF:MXFP4"],
            d(Some(32_768), None)
        );
        assert_eq!(got.len(), 1);
        assert_eq!(llamacpp_single(&router), None, "router mode isn't probed");

        // Single model: the listing has only the training context, which isn't served.
        let single = json!({
            "object": "list",
            "data": [{
                "id": "Qwen3-8B-Q4_K_M.gguf", "object": "model", "created": 1735000000,
                "owned_by": "llamacpp",
                "architecture": { "input_modalities": ["text"], "output_modalities": ["text"] },
                "meta": { "vocab_type": 2, "n_vocab": 151936, "n_ctx_train": 40960, "n_embd": 4096,
                          "n_params": 8190735360u64, "size": 5027783808u64 }
            }]
        });
        assert!(details_from_models(&single).is_empty());
        assert_eq!(llamacpp_single(&single), Some("Qwen3-8B-Q4_K_M.gguf"));
        let props = json!({
            "default_generation_settings": { "n_ctx": 8192, "params": { "temperature": 0.8 } },
            "total_slots": 4,
            "chat_template": "{{ messages }}",
            "modalities": { "vision": false },
            "build_info": "b6000-0000000"
        });
        assert_eq!(llamacpp_context(&props), Some(8192));
        assert_eq!(llamacpp_vision(&props), Some(false));
        assert_eq!(llamacpp_context(&json!({ "total_slots": 1 })), None);
        assert_eq!(llamacpp_vision(&json!({ "modalities": {} })), None);

        // Other servers aren't llama.cpp.
        let other = json!({ "data": [{ "id": "m", "owned_by": "vllm" }] });
        assert_eq!(llamacpp_single(&other), None);
    }

    #[test]
    fn bad_values_are_ignored() {
        let entry = |extra: Value| {
            let mut e = json!({ "id": "m" });
            e.as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            details_from_models(&json!({ "data": [e] }))
                .remove("m")
                .unwrap_or_default()
        };
        assert_eq!(
            entry(json!({ "context_length": 131072.0 })).context_window,
            Some(131_072)
        );
        for bad in [
            json!("131072"),
            json!(-1),
            json!(0),
            json!(100),
            json!(1e12),
            json!(4096.5),
            json!(null),
            json!([131072]),
        ] {
            assert_eq!(
                entry(json!({ "context_length": bad })).context_window,
                None,
                "{bad}"
            );
        }
        // A bad preferred field falls through to the next one.
        assert_eq!(
            entry(json!({ "loaded_context_length": "x", "max_context_length": 4096 }))
                .context_window,
            Some(4096)
        );
        assert_eq!(entry(json!({ "supports_tools": "yes" })).tools, None);
        assert_eq!(entry(json!({ "supported_parameters": [] })).tools, None);
        for unusable in [
            json!("tools"),
            json!([null]),
            json!([123]),
            json!([{}]),
            json!(["temperature", 1]),
        ] {
            assert_eq!(
                entry(json!({ "supported_parameters": unusable })).tools,
                None,
                "{unusable}"
            );
        }
        assert_eq!(
            entry(json!({ "supported_parameters": ["temperature"] })).tools,
            Some(false)
        );
        assert_eq!(
            details_from_models(&json!({ "data": [{ "context_length": 8192 }] })),
            HashMap::new(),
            "entries without an id are skipped"
        );
        assert_eq!(details_from_models(&json!({ "data": {} })), HashMap::new());
        assert_eq!(details_from_models(&json!([])), HashMap::new());
    }

    #[test]
    fn backends_are_bounded_and_validated() {
        let many: Vec<Value> = (0..100)
            .map(|i| json!({ "provider": format!("p{i}"), "context_length": 4096 + i }))
            .collect();
        let got = details_from_models(&json!({ "data": [{ "id": "m", "providers": many }] }));
        assert_eq!(got["m"].context_window, Some(4096));
        assert_eq!(
            got.len(),
            MAX_BACKENDS,
            "the model + backends after the first"
        );

        let odd = json!({ "data": [{ "id": "m", "context_length": 8192, "providers": [
            { "provider": "a:b", "context_length": 4096 },
            { "provider": "", "context_length": 4096 },
            { "provider": "x".repeat(65), "context_length": 4096 },
            { "context_length": 4096 },
            "together"
        ] }] });
        let got = details_from_models(&odd);
        assert_eq!(got.len(), 1, "{got:?}");
        assert_eq!(
            got["m"],
            d(Some(8192), None),
            "falls back to the entry's own"
        );

        // No live backend: nothing is known about unpinned requests beyond the entry itself.
        let offline = json!({ "data": [{ "id": "m", "providers": [
            { "provider": "a", "status": "offline", "context_length": 4096, "supports_tools": true }
        ] }] });
        let got = details_from_models(&offline);
        assert!(!got.contains_key("m"));
        assert_eq!(got["m:a"], d(Some(4096), Some(true)));
    }
}
