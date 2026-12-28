//! Serves the docs of the last successful build.

use crate::cargo_doc::Docs;
use axum::body::{self, Body};
use axum::extract::{Request, State};
use axum::http::{HeaderValue, StatusCode, Uri, header};
use axum::response::{Html, IntoResponse as _, Redirect, Response};
use axum::{Json, Router, routing};
use color_eyre::eyre;
use indoc::formatdoc;
use percent_encoding::percent_decode_str;
use serde_json::json;
use std::io::ErrorKind;
use std::sync::Arc;
use tokio::sync::watch;
use tower_http::{services::ServeDir, set_header::SetResponseHeaderLayer};

#[derive(clap::ValueEnum, Clone, Copy, Debug)]
pub enum Theme {
    Light,
    Dark,
    Ayu,
    /// Light or ayu, as the browser prefers
    AutoAyu,
    /// Light or dark, as the browser prefers
    AutoDark,
}

/// What the builds so far have led to.
#[derive(Clone, Debug, Default)]
pub struct Status {
    /// The docs of the last successful build.
    pub docs: Option<Arc<Docs>>,
    /// Whether the last build failed, so that `docs` are older than the sources.
    pub has_failed: bool,
}

#[derive(Clone)]
struct Pages {
    status: watch::Receiver<Status>,
    theme: Option<Theme>,
}

impl Pages {
    async fn answer(&self, uri: Uri) -> eyre::Result<Response> {
        let docs = self.status.borrow().docs.clone();
        let response = match &docs {
            Some(docs) => docs_file(docs, uri).await?,
            None => message(
                StatusCode::SERVICE_UNAVAILABLE,
                "There are no docs yet. They show up here once <code>cargo doc</code> succeeds.",
            ),
        };
        let is_page = response
            .headers()
            .get(header::CONTENT_TYPE)
            .is_some_and(|content_type| content_type.as_bytes().starts_with(b"text/html"));
        if !is_page {
            return Ok(response);
        }
        let script = self.script(docs.as_ref().map_or("", |docs| &docs.revision));
        add_to_head(response, &script).await
    }

    /// Returns the script that themes a page and reloads it once `revision` is outdated.
    fn script(&self, revision: &str) -> String {
        let theme = match self.theme {
            None => "",
            Some(Theme::Light) => "data-light='light' data-dark='light'",
            Some(Theme::Dark) => "data-light='dark' data-dark='dark'",
            Some(Theme::Ayu) => "data-light='ayu' data-dark='ayu'",
            Some(Theme::AutoAyu) => "data-light='light' data-dark='ayu'",
            Some(Theme::AutoDark) => "data-light='light' data-dark='dark'",
        };
        let code = include_str!("page.js");
        format!("<script data-revision='{revision}' {theme}>{code}</script>")
    }
}

/// Returns the service for the docs that `status` holds at the time of each request.
pub fn router(status: watch::Receiver<Status>, theme: Option<Theme>) -> Router {
    Router::new()
        .route("/_watchdoc/status", routing::get(current_status))
        .fallback(page)
        // The next build may change any file, and a browser would otherwise reuse those it has.
        .layer(SetResponseHeaderLayer::overriding(
            header::CACHE_CONTROL,
            HeaderValue::from_static("no-store"),
        ))
        .with_state(Pages { status, theme })
}

async fn current_status(State(pages): State<Pages>) -> Json<serde_json::Value> {
    let status = pages.status.borrow();
    Json(json!({
        "revision": status.docs.as_ref().map_or("", |docs| &docs.revision),
        "hasFailed": status.has_failed,
    }))
}

async fn page(State(pages): State<Pages>, uri: Uri) -> Response {
    pages.answer(uri).await.unwrap_or_else(|err| {
        let text = format!("failed to read the docs: {err:#}");
        (StatusCode::INTERNAL_SERVER_ERROR, text).into_response()
    })
}

async fn docs_file(docs: &Docs, uri: Uri) -> eyre::Result<Response> {
    let is_root = uri.path() == "/";
    let path = percent_decode_str(uri.path()).decode_utf8_lossy();
    let mut file = docs.directory.join(path.trim_start_matches('/'));
    let index = file.join("index.html");
    if docs.pages.contains_key(index.as_std_path()) {
        if !path.ends_with('/') {
            return Ok(Redirect::temporary(&format!("{}/", uri.path())).into_response());
        }
        file = index;
    }
    if let Some(page) = docs.pages.get(file.as_std_path()) {
        let content_type = mime_guess::from_path(&file).first_or_octet_stream();
        let headers = [(header::CONTENT_TYPE, content_type.as_ref())];
        return Ok((headers, page.clone()).into_response());
    }

    // Leaves out the request's headers, so that the answer is always the whole file.
    let request = Request::get(uri).body(Body::empty())?;
    match ServeDir::new(&docs.directory).try_call(request).await {
        Ok(response) if response.status() != StatusCode::NOT_FOUND => Ok(response.map(Body::new)),
        Err(err) if !matches!(err.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
            Err(err.into())
        }
        _ if is_root => {
            Ok(Redirect::temporary(&format!("/{}/", docs.landing_crate)).into_response())
        }
        _ => Ok(message(
            StatusCode::NOT_FOUND,
            "The docs have no such page. <a href='/'>Go to the start page.</a>",
        )),
    }
}

fn message(status: StatusCode, text: &str) -> Response {
    let html = formatdoc! {"
        <!DOCTYPE html>
        <html>
        <head>
        <title>cargo watchdoc</title>
        <meta name='color-scheme' content='light dark'>
        </head>
        <body><p>{text}</p></body>
        </html>
    "};
    (status, Html(html)).into_response()
}

/// Adds `script` to the head of the page in `response`.
async fn add_to_head(response: Response, script: &str) -> eyre::Result<Response> {
    let (mut parts, body) = response.into_parts();
    let html = body::to_bytes(body, usize::MAX).await?;
    // At the end of the head, it runs after rustdoc sets its theme and before the page shows.
    let html = String::from_utf8_lossy(&html).replacen("</head>", &format!("{script}</head>"), 1);
    parts.headers.remove(header::CONTENT_LENGTH);
    Ok(Response::from_parts(parts, Body::from(html)))
}
