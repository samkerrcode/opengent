//! Running canvases (model-authored HTML, `canvas.v1`) in isolated frames: the `artifact`
//! scheme that serves them ([`scheme`]) and the tokens that say which frame may load which
//! canvas ([`tokens`]). The UI asks for a token with `mint_canvas_token` when the user starts
//! a canvas, uses the returned URL as the sandboxed frame's `src`, and revokes the token with
//! `revoke_canvas_token` on Stop or unmount. Exporting a canvas as a file ([`export`])
//! runs nothing and needs none of that.

pub mod export;
mod scheme;
mod tokens;

use agent_core::artifacts::canvas::CANVAS_VERSION;
use agent_core::artifacts::ArtifactPayload;
use agent_core::domain::{ArtifactId, ChatId};
use agent_core::storage::{artifacts as repo, Db};
use agent_core::Error;
use serde::Serialize;
use ts_rs::TS;

pub use scheme::handle;
pub use tokens::{CanvasToken, CanvasTokens};

pub use crate::isolation::ARTIFACT_SCHEME as SCHEME;
use crate::isolation::{self, Isolation};

/// Where a started canvas loads from.
// No `Debug`: it carries the token, which must never be logged.
#[derive(Clone, Serialize, TS)]
#[ts(export)]
pub struct CanvasFrame {
    /// The sandboxed frame's `src`: this platform's artifact URL, token included.
    pub url: String,
    /// Revokes the frame's access (`revoke_canvas_token`) on Stop and when the card unmounts.
    pub token: String,
}

/// Starts `artifact` of `chat`: refuses unless isolation is enforced (waiting for the
/// startup check if needed) and the artifact is that chat's canvas.
pub async fn mint(
    isolation: &Isolation,
    tokens: &CanvasTokens,
    db: &Db,
    chat: ChatId,
    artifact: ArtifactId,
) -> Result<CanvasFrame, Error> {
    let status = isolation.status().await;
    if !status.enforced {
        return Err(unavailable(status.reason.as_deref()));
    }
    let stored = db.call(move |c| repo::get(c, chat, artifact)).await?;
    if !matches!(stored.payload, ArtifactPayload::Canvas(_)) || stored.version != CANVAS_VERSION {
        return Err(Error::InvalidInput(
            "this artifact isn't a canvas this version can run".into(),
        ));
    }
    // Checks isolation again, without waiting: it may have been revoked meanwhile.
    let token = tokens
        .mint(chat, artifact)
        .ok_or_else(|| unavailable(None))?;
    tracing::debug!(chat = %chat, artifact = %artifact, "started a canvas");
    Ok(CanvasFrame {
        url: frame_url(chat, artifact, &token),
        token: token.as_str().to_owned(),
    })
}

fn unavailable(reason: Option<&str>) -> Error {
    Error::InvalidInput(match reason {
        Some(reason) => format!("canvases can't run on this computer: {reason}"),
        None => "canvases can't run on this computer: webview isolation is unavailable".into(),
    })
}

fn frame_url(chat: ChatId, artifact: ArtifactId, token: &CanvasToken) -> String {
    format!(
        "{}/{chat}/{artifact}/{}",
        isolation::artifact_origin(),
        token.as_str()
    )
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::sync::{Arc, Mutex, PoisonError};

    use agent_core::artifacts::{CanvasSpec, ChartSource, ChartSpec, ChartType};
    use agent_core::storage::chats;
    use tauri::http::{Method, Uri};

    use super::*;

    /// Held by every test that reaches the canvas log statements (minting, serving).
    /// tracing caches each call site's interest globally, and a site another thread is
    /// registering while [`captured`] installs its subscriber can stay cached as "never",
    /// which would hide events from the log test.
    static LOGGING: Mutex<()> = Mutex::new(());

    /// Runs `future` to completion, holding [`LOGGING`].
    pub(super) fn block_on<F: std::future::Future>(future: F) -> F::Output {
        let _serial = LOGGING.lock().unwrap_or_else(PoisonError::into_inner);
        run(future)
    }

    fn run<F: std::future::Future>(future: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(future)
    }

    fn enforced() -> (Isolation, CanvasTokens) {
        tokens::tests::enforced()
    }

    async fn chat_with(payload: ArtifactPayload) -> (Db, ChatId, ArtifactId) {
        let db = Db::in_memory().unwrap();
        let (chat, id) = db
            .call(move |c| {
                let chat = chats::create_chat(c, "t")?.id;
                Ok((chat, repo::insert(c, chat, &payload)?))
            })
            .await
            .unwrap();
        (db, chat, id)
    }

    fn canvas() -> ArtifactPayload {
        ArtifactPayload::Canvas(CanvasSpec {
            title: "Counter".into(),
            html: "<button>0</button>".into(),
        })
    }

    #[test]
    fn minting_returns_this_platforms_frame_url() {
        block_on(async {
            let (db, chat, id) = chat_with(canvas()).await;
            let (isolation, tokens) = enforced();
            let frame = mint(&isolation, &tokens, &db, chat, id).await.unwrap();
            let origin = if cfg!(windows) {
                "http://artifact.localhost"
            } else {
                "artifact://localhost"
            };
            assert_eq!(frame.url, format!("{origin}/{chat}/{id}/{}", frame.token));
            let token = CanvasToken::parse(&frame.token).expect("a well-formed token");
            assert!(tokens.allows(chat, id, &token));
        });
    }

    #[test]
    fn minting_refuses_when_isolation_is_unavailable() {
        block_on(async {
            let (db, chat, id) = chat_with(canvas()).await;
            let isolation = Isolation::default();
            isolation.publish(Err("WebRTC could not be turned off".into()));
            let tokens = CanvasTokens::new(isolation.clone());
            let e = mint(&isolation, &tokens, &db, chat, id)
                .await
                .err()
                .expect("refused");
            assert!(
                e.to_string().contains("WebRTC could not be turned off"),
                "{e}"
            );
            assert_eq!(tokens.live_count(), 0);

            // Revoked after the startup check passed.
            let (isolation, tokens) = enforced();
            isolation.revoke("a frame could not be guarded".into());
            assert!(mint(&isolation, &tokens, &db, chat, id).await.is_err());
            assert_eq!(tokens.live_count(), 0);
        });
    }

    #[test]
    fn minting_refuses_other_chats_and_other_kinds() {
        block_on(async {
            let (db, chat, id) = chat_with(canvas()).await;
            let (isolation, tokens) = enforced();
            let other = db
                .call(|c| Ok(chats::create_chat(c, "o")?.id))
                .await
                .unwrap();
            let e = mint(&isolation, &tokens, &db, other, id)
                .await
                .err()
                .unwrap();
            assert!(matches!(e, Error::NotFound(_)), "{e}");
            assert!(mint(&isolation, &tokens, &db, chat, ArtifactId::new())
                .await
                .is_err());

            let chart = ArtifactPayload::Chart(ChartSpec {
                chart_type: ChartType::Line,
                title: "t".into(),
                x_label: None,
                y_label: None,
                unit: None,
                series: vec![],
                source: ChartSource::Inline,
            });
            let (db, chat, id) = chat_with(chart).await;
            let e = mint(&isolation, &tokens, &db, chat, id)
                .await
                .err()
                .unwrap();
            assert!(e.to_string().contains("isn't a canvas"), "{e}");
            assert_eq!(tokens.live_count(), 0);

            // A deleted chat's canvas can't be started.
            let (db, chat, id) = chat_with(canvas()).await;
            db.call(move |c| chats::delete_chat(c, chat)).await.unwrap();
            assert!(mint(&isolation, &tokens, &db, chat, id).await.is_err());
        });
    }

    /// Everything logged while `f` runs, at every level. Holds [`LOGGING`] throughout, so
    /// `f` must not use [`block_on`].
    fn captured(f: impl FnOnce()) -> String {
        let _serial = LOGGING.lock().unwrap_or_else(PoisonError::into_inner);
        #[derive(Clone, Default)]
        struct Buffer(Arc<Mutex<Vec<u8>>>);
        impl Write for Buffer {
            fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(data);
                Ok(data.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let buffer = Buffer::default();
        let writer = buffer.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::TRACE)
            .with_writer(move || writer.clone())
            .with_ansi(false)
            .finish();
        tracing::subscriber::with_default(subscriber, f);
        let bytes = buffer.0.lock().unwrap().clone();
        String::from_utf8(bytes).unwrap()
    }

    #[test]
    fn tokens_never_appear_in_logs() {
        let mut seen = Vec::new();
        let logs = captured(|| {
            run(async {
                let (db, chat, id) = chat_with(canvas()).await;
                let (isolation, tokens) = enforced();
                let frame = mint(&isolation, &tokens, &db, chat, id).await.unwrap();
                let token = CanvasToken::parse(&frame.token).unwrap();
                seen.push(frame.token.clone());
                let uri = |chat: ChatId| -> Uri {
                    format!("artifact://localhost/{chat}/{id}/{}", frame.token)
                        .parse()
                        .unwrap()
                };
                // Served, refused for another chat, refused for a bad method, then revoked.
                assert!(scheme::lookup(&tokens, &db, &Method::GET, &uri(chat))
                    .await
                    .is_some());
                assert!(
                    scheme::lookup(&tokens, &db, &Method::GET, &uri(ChatId::new()))
                        .await
                        .is_none()
                );
                assert!(scheme::lookup(&tokens, &db, &Method::POST, &uri(chat))
                    .await
                    .is_none());
                tokens.revoke(&token);
                assert!(scheme::lookup(&tokens, &db, &Method::GET, &uri(chat))
                    .await
                    .is_none());
                // Isolation revoked with a token live, and a refused mint.
                let live = mint(&isolation, &tokens, &db, chat, id).await.unwrap();
                seen.push(live.token);
                isolation.revoke("a frame could not be guarded".into());
                assert!(mint(&isolation, &tokens, &db, chat, id).await.is_err());
            });
        });
        assert!(
            logs.contains("served a canvas"),
            "the flow was logged: {logs}"
        );
        assert!(logs.contains("without a live token"), "{logs}");
        for token in seen {
            assert!(!logs.contains(&token), "token logged: {logs}");
            assert!(!logs.contains(&token[..16]), "token prefix logged: {logs}");
        }
    }
}
