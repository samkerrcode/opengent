//! The `artifact` URI scheme: serves a stored canvas to a sandboxed frame. Requests from the
//! frame carry `Origin: null` or no `Origin`/`Referer` at all, so the scheme can't tell who
//! is asking; the token in the URL is what ties a request to the chat it came from. The
//! navigation guard lets a frame navigate to any artifact URL, so without a live token for
//! that exact chat and artifact a canvas can't load another one.
//!
//! The URL is `artifact://localhost/<chat id>/<artifact id>/<token>` on macOS and
//! `http://artifact.localhost/…` on Windows; wry hands Windows requests to the handler in
//! the first form too. Anything else gets a 404 with no body. Every response carries the
//! artifact CSP, `no-store` (a revoked token must never be answered from a cache) and
//! `no-referrer`.
//!
//! Tokens must never be logged: nothing here logs a URL, and wry records request URIs only
//! with its `tracing` feature, which this app doesn't enable.

use agent_core::artifacts::canvas::CANVAS_VERSION;
use agent_core::artifacts::ArtifactPayload;
use agent_core::domain::{ArtifactId, ChatId};
use agent_core::storage::{artifacts as repo, Db};
use agent_core::Error;
use tauri::http::{header, Method, Request, Response, StatusCode, Uri};
use tauri::{AppHandle, Manager, UriSchemeContext, UriSchemeResponder, Url, Wry};

use super::tokens::{CanvasToken, CanvasTokens};
use crate::isolation::{self, ARTIFACT_SCHEME};
use crate::window::MAIN_LABEL;
use crate::AppState;

/// The artifact CSP, without `frame-ancestors`. Inline script and style only; images and
/// fonts from `data:`/`blob:`; no fetch, form, base or frame target anywhere.
const ARTIFACT_POLICY: &str = "default-src 'none'; script-src 'unsafe-inline'; \
     style-src 'unsafe-inline'; img-src data: blob:; font-src data: blob:; \
     connect-src 'none'; form-action 'none'; base-uri 'none'";

/// The artifact CSP for this platform: only the app may embed a canvas (its origin in this
/// platform's form only, plus the dev server in dev builds).
pub fn artifact_csp(dev_url: Option<&Url>) -> String {
    csp_for(isolation::app_origin(), dev_url)
}

fn csp_for(app_origin: &str, dev_url: Option<&Url>) -> String {
    let mut ancestors = app_origin.to_owned();
    if let Some(dev) = dev_url {
        ancestors.push(' ');
        ancestors.push_str(&dev.origin().ascii_serialization());
    }
    format!("{ARTIFACT_POLICY}; frame-ancestors {ancestors}")
}

/// A well-formed canvas request.
#[derive(Debug, PartialEq)]
pub(super) struct CanvasRequest {
    pub chat: ChatId,
    pub artifact: ArtifactId,
    pub token: CanvasToken,
}

/// `GET artifact://localhost/<chat>/<artifact>/<token>`, exactly: no other method, host,
/// port, query or path shape.
pub(super) fn parse(method: &Method, uri: &Uri) -> Option<CanvasRequest> {
    if method != Method::GET
        || uri.scheme_str() != Some(ARTIFACT_SCHEME)
        || uri.host() != Some("localhost")
        || uri.port().is_some()
        || uri.query().is_some()
    {
        return None;
    }
    let mut parts = uri.path().strip_prefix('/')?.split('/');
    let chat = parts.next()?.parse().ok()?;
    let artifact = parts.next()?.parse().ok()?;
    let token = CanvasToken::parse(parts.next()?)?;
    if parts.next().is_some() {
        return None;
    }
    Some(CanvasRequest {
        chat,
        artifact,
        token,
    })
}

/// The canvas a request may load: its token is live for exactly this chat and artifact,
/// and the artifact is that chat's stored canvas. `None` for anything else.
pub(super) async fn lookup(
    tokens: &CanvasTokens,
    db: &Db,
    method: &Method,
    uri: &Uri,
) -> Option<String> {
    let Some(req) = parse(method, uri) else {
        tracing::debug!("refused a malformed artifact request");
        return None;
    };
    let (chat, id) = (req.chat, req.artifact);
    if !tokens.allows(chat, id, &req.token) {
        tracing::debug!(chat = %chat, artifact = %id, "refused an artifact request without a live token");
        return None;
    }
    let html = match db.call(move |c| repo::get(c, chat, id)).await {
        Ok(a) if a.version == CANVAS_VERSION => match a.payload {
            ArtifactPayload::Canvas(spec) => spec.html,
            _ => {
                tracing::debug!(chat = %chat, artifact = %id, "refused an artifact that isn't a canvas");
                return None;
            }
        },
        Ok(_) => return None,
        Err(Error::NotFound(_)) => {
            tracing::debug!(chat = %chat, artifact = %id, "refused an artifact that no longer exists");
            return None;
        }
        Err(e) => {
            tracing::warn!(chat = %chat, artifact = %id, error = %e, "could not read a canvas");
            return None;
        }
    };
    // Revoked while it was read (Stop, the chat being deleted): don't serve it after all.
    if !tokens.allows(chat, id, &req.token) {
        return None;
    }
    tracing::debug!(chat = %chat, artifact = %id, "served a canvas");
    Some(html)
}

/// The response for a lookup: the canvas, or a 404 with no body. Both carry `csp`.
pub(super) fn response(html: Option<String>, csp: &str) -> Response<Vec<u8>> {
    let builder = Response::builder()
        .header(header::CONTENT_SECURITY_POLICY, csp)
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .header(header::CACHE_CONTROL, "no-store")
        .header(header::REFERRER_POLICY, "no-referrer");
    let built = match html {
        Some(html) => builder
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "text/html; charset=utf-8")
            .body(html.into_bytes()),
        None => builder.status(StatusCode::NOT_FOUND).body(Vec::new()),
    };
    built.expect("fixed, valid headers")
}

/// The scheme handler (`register_asynchronous_uri_scheme_protocol`). Only the main window's
/// webview is answered; the database is read off the webview's thread.
pub fn handle(
    ctx: UriSchemeContext<'_, Wry>,
    request: Request<Vec<u8>>,
    responder: UriSchemeResponder,
) {
    let app = ctx.app_handle().clone();
    let from_main = ctx.webview_label() == MAIN_LABEL;
    tauri::async_runtime::spawn(async move {
        let csp = artifact_csp(isolation::dev_url(&app).as_ref());
        let html = match services(&app) {
            Some((tokens, db)) if from_main => {
                lookup(&tokens, &db, request.method(), request.uri()).await
            }
            _ => None,
        };
        #[cfg(feature = "isolation-harness")]
        let response = crate::harness::override_csp(request.uri(), response(html, &csp));
        #[cfg(not(feature = "isolation-harness"))]
        let response = response(html, &csp);
        responder.respond(response);
    });
}

/// The token table and database, once the app has finished starting.
fn services(app: &AppHandle) -> Option<(CanvasTokens, Db)> {
    let tokens = app.try_state::<CanvasTokens>()?.inner().clone();
    let db = app.try_state::<AppState>()?.services.db.clone();
    Some((tokens, db))
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use agent_core::artifacts::{CanvasSpec, ChartSource, ChartSpec, ChartType};
    use agent_core::storage::chats;

    use super::super::tests::block_on;
    use super::super::tokens::tests::enforced;
    use super::*;

    const MAC_APP: &str = "tauri://localhost";
    const WINDOWS_APP: &str = "http://tauri.localhost";

    fn url(chat: ChatId, artifact: ArtifactId, token: &str) -> Uri {
        format!("artifact://localhost/{chat}/{artifact}/{token}")
            .parse()
            .unwrap()
    }

    fn canvas(title: &str) -> ArtifactPayload {
        ArtifactPayload::Canvas(CanvasSpec {
            title: title.into(),
            html: format!("<h1>{title}</h1>"),
        })
    }

    /// A database with one chat holding a canvas and a chart.
    async fn stored() -> (Db, ChatId, ArtifactId, ArtifactId) {
        let db = Db::in_memory().unwrap();
        let (chat, canvas, chart) = db
            .call(|c| {
                let chat = chats::create_chat(c, "t")?.id;
                let canvas = repo::insert(c, chat, &canvas("Counter"))?;
                let chart = repo::insert(
                    c,
                    chat,
                    &ArtifactPayload::Chart(ChartSpec {
                        chart_type: ChartType::Bar,
                        title: "Sales".into(),
                        x_label: None,
                        y_label: None,
                        unit: None,
                        series: vec![],
                        source: ChartSource::Inline,
                    }),
                )?;
                Ok((chat, canvas, chart))
            })
            .await
            .unwrap();
        (db, chat, canvas, chart)
    }

    async fn get(tokens: &CanvasTokens, db: &Db, uri: &Uri) -> Option<String> {
        lookup(tokens, db, &Method::GET, uri).await
    }

    #[test]
    fn the_artifact_csp_names_only_this_platforms_app_origin() {
        let policy = "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; \
            img-src data: blob:; font-src data: blob:; connect-src 'none'; form-action 'none'; \
            base-uri 'none'; frame-ancestors";
        assert_eq!(
            csp_for(MAC_APP, None),
            format!("{policy} tauri://localhost")
        );
        assert_eq!(
            csp_for(WINDOWS_APP, None),
            format!("{policy} http://tauri.localhost")
        );
        // The dev server only when passed, which happens in dev builds only.
        let dev = Url::parse("http://localhost:1420/src/main.ts").unwrap();
        assert_eq!(
            csp_for(MAC_APP, Some(&dev)),
            format!("{policy} tauri://localhost http://localhost:1420")
        );
        // This build uses its own platform's form, never both.
        let csp = artifact_csp(None);
        if cfg!(windows) {
            assert!(
                csp.ends_with("frame-ancestors http://tauri.localhost"),
                "{csp}"
            );
        } else {
            assert!(csp.ends_with("frame-ancestors tauri://localhost"), "{csp}");
        }
        assert!(
            !csp.contains("https:") && !csp.contains("localhost:1420"),
            "{csp}"
        );
    }

    #[test]
    fn the_main_csp_frames_only_this_platforms_artifact_form() {
        let csp = crate::context()
            .config()
            .app
            .security
            .csp
            .clone()
            .expect("the app has a CSP");
        let mut directives: HashMap<String, Vec<String>> = HashMap::<_, _>::from(csp)
            .into_iter()
            .map(|(k, v)| (k, v.into()))
            .collect();
        let frame_src = directives.remove("frame-src");
        if cfg!(any(target_os = "macos", windows)) {
            // `tauri.macos.conf.json` / `tauri.windows.conf.json`: one source, this form.
            assert_eq!(
                frame_src,
                Some(vec![isolation::artifact_frame_source().to_owned()])
            );
        } else {
            assert_eq!(frame_src, None, "no isolated frames on this platform");
        }
        assert_eq!(
            isolation::artifact_frame_source(),
            if cfg!(windows) {
                "http://artifact.localhost"
            } else {
                "artifact:"
            }
        );
        // Nothing else in the main CSP lets the app load or frame artifact URLs.
        for (directive, sources) in directives {
            for s in sources {
                assert!(!s.contains("artifact"), "{directive}: {s}");
            }
        }
    }

    #[test]
    fn only_the_exact_url_shape_parses() {
        let (chat, artifact) = (ChatId::new(), ArtifactId::new());
        let token = "a".repeat(64);
        let good = url(chat, artifact, &token);
        let parsed = parse(&Method::GET, &good).unwrap();
        assert_eq!((parsed.chat, parsed.artifact), (chat, artifact));
        assert_eq!(parsed.token.as_str(), token);
        for bad in [
            format!("artifact://localhost/{chat}/{artifact}/{token}/"),
            format!("artifact://localhost/{chat}/{artifact}/{token}/x"),
            format!("artifact://localhost/{chat}/{artifact}/{token}?x=1"),
            format!("artifact://localhost/{chat}/{artifact}"),
            format!("artifact://localhost/{chat}/{artifact}/"),
            format!("artifact://localhost//{chat}/{artifact}/{token}"),
            format!("artifact://localhost/{artifact}/{token}"),
            format!("artifact://localhost/x/{artifact}/{token}"),
            format!("artifact://localhost/{chat}/x/{token}"),
            format!("artifact://localhost/{chat}/{artifact}/{}", "A".repeat(64)),
            format!(
                "artifact://localhost/{chat}/{artifact}/%61{}",
                "a".repeat(63)
            ),
            format!("artifact://evil/{chat}/{artifact}/{token}"),
            format!("artifact://localhost.evil.com/{chat}/{artifact}/{token}"),
            format!("artifact://localhost:8080/{chat}/{artifact}/{token}"),
            format!("http://artifact.localhost/{chat}/{artifact}/{token}"),
            format!("tauri://localhost/{chat}/{artifact}/{token}"),
        ] {
            let uri: Uri = bad.parse().unwrap();
            assert_eq!(parse(&Method::GET, &uri), None, "{bad}");
        }
        for method in [Method::POST, Method::HEAD, Method::PUT, Method::OPTIONS] {
            assert_eq!(parse(&method, &good), None, "{method}");
        }
    }

    #[test]
    fn a_live_token_serves_its_canvas_again_and_again() {
        block_on(async {
            let (db, chat, id, _) = stored().await;
            let (_, tokens) = enforced();
            let token = tokens.mint(chat, id).unwrap();
            let uri = url(chat, id, token.as_str());
            for _ in 0..3 {
                assert_eq!(
                    get(&tokens, &db, &uri).await.as_deref(),
                    Some("<h1>Counter</h1>")
                );
            }
        });
    }

    #[test]
    fn requests_without_a_live_token_for_that_chat_get_nothing() {
        block_on(async {
            let (db, chat, id, chart) = stored().await;
            let (_, tokens) = enforced();
            let token = tokens.mint(chat, id).unwrap();
            // Another chat's canvas, with this chat's token or a token of its own.
            let (other, other_id) = db
                .call(|c| {
                    let other = chats::create_chat(c, "o")?.id;
                    Ok((other, repo::insert(c, other, &canvas("Other"))?))
                })
                .await
                .unwrap();
            assert_eq!(
                get(&tokens, &db, &url(other, other_id, token.as_str())).await,
                None
            );
            assert_eq!(
                get(&tokens, &db, &url(chat, other_id, token.as_str())).await,
                None
            );
            // A token minted for the other chat doesn't open this one.
            let theirs = tokens.mint(other, other_id).unwrap();
            assert_eq!(
                get(&tokens, &db, &url(chat, id, theirs.as_str())).await,
                None
            );
            assert!(get(&tokens, &db, &url(other, other_id, theirs.as_str()))
                .await
                .is_some());
            // An unknown token.
            assert_eq!(
                get(&tokens, &db, &url(chat, id, &"0".repeat(64))).await,
                None
            );
            // A token for something that isn't a canvas (minting refuses one; serving too).
            let charted = tokens.mint(chat, chart).unwrap();
            assert_eq!(
                get(&tokens, &db, &url(chat, chart, charted.as_str())).await,
                None
            );
            // A token whose artifact went with a retry or edit of its turn.
            let gone = ArtifactId::new();
            let orphan = tokens.mint(chat, gone).unwrap();
            assert_eq!(
                get(&tokens, &db, &url(chat, gone, orphan.as_str())).await,
                None
            );
        });
    }

    #[test]
    fn stopping_unmounting_or_deleting_the_chat_ends_serving() {
        block_on(async {
            let (db, chat, id, _) = stored().await;
            let (_, tokens) = enforced();
            let stopped = tokens.mint(chat, id).unwrap();
            let unmounted = tokens.mint(chat, id).unwrap();
            let running = tokens.mint(chat, id).unwrap();
            assert!(tokens.revoke(&stopped));
            assert!(tokens.revoke(&unmounted));
            assert_eq!(
                get(&tokens, &db, &url(chat, id, stopped.as_str())).await,
                None
            );
            assert_eq!(
                get(&tokens, &db, &url(chat, id, unmounted.as_str())).await,
                None
            );
            assert!(get(&tokens, &db, &url(chat, id, running.as_str()))
                .await
                .is_some());

            // A deleted chat: its rows are gone, so even a token still in the table (another
            // process deleted it) serves nothing; the app also revokes the chat's tokens.
            db.call(move |c| chats::delete_chat(c, chat)).await.unwrap();
            assert_eq!(
                get(&tokens, &db, &url(chat, id, running.as_str())).await,
                None
            );
            assert_eq!(tokens.revoke_chat(chat), 1);
        });
    }

    #[test]
    fn revoked_isolation_ends_serving() {
        block_on(async {
            let (db, chat, id, _) = stored().await;
            let (isolation, tokens) = enforced();
            let token = tokens.mint(chat, id).unwrap();
            let uri = url(chat, id, token.as_str());
            assert!(get(&tokens, &db, &uri).await.is_some());
            isolation.revoke("a frame could not be guarded".into());
            assert_eq!(get(&tokens, &db, &uri).await, None);
        });
    }

    #[test]
    fn every_response_carries_the_csp_and_a_404_has_no_body() {
        let csp = artifact_csp(None);
        let ok = response(Some("<p>x</p>".into()), &csp);
        assert_eq!(ok.status(), StatusCode::OK);
        assert_eq!(ok.body(), b"<p>x</p>");
        assert_eq!(
            ok.headers()[header::CONTENT_TYPE],
            "text/html; charset=utf-8"
        );
        let missing = response(None, &csp);
        assert_eq!(missing.status(), StatusCode::NOT_FOUND);
        assert!(missing.body().is_empty());
        assert!(missing.headers().get(header::CONTENT_TYPE).is_none());
        for r in [&ok, &missing] {
            let h = r.headers();
            assert_eq!(h[header::CONTENT_SECURITY_POLICY], csp.as_str());
            assert_eq!(h[header::CACHE_CONTROL], "no-store");
            assert_eq!(h[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
            assert_eq!(h[header::REFERRER_POLICY], "no-referrer");
        }
    }
}
