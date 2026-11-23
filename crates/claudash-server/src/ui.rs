//! The built-in UI (§14): `web/dist` embedded with rust-embed, with a
//! single-page-app fallback to `index.html`. Builds without `web/dist`
//! (a placeholder page is served then).

use axum::body::Body;
use axum::http::{HeaderValue, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use rust_embed::RustEmbed;

#[derive(RustEmbed)]
#[folder = "../../web/dist"]
#[allow_missing = true]
struct Assets;

const PLACEHOLDER: &str = "<!doctype html>\n<html><head><meta charset=\"utf-8\"><title>claudash</title></head>\n\
<body style=\"font-family: sans-serif; margin: 2rem\"><h1>claudash</h1>\n\
<p>The server is running, but this build has no UI (web/dist was missing when it was compiled).</p>\n\
<p>API: <code>/api/health</code>, <code>/api/v1/rpc</code>, <code>/api/v1/ws</code>, <code>/api/v1/ingest</code>.</p>\n\
</body></html>\n";

fn file(path: &str) -> Option<Response> {
    let f = Assets::get(path)?;
    let mime = mime_guess::from_path(path).first_or_octet_stream();
    let cache = if path.starts_with("assets/") { "public, max-age=31536000, immutable" } else { "no-cache" };
    let mut r = Response::new(Body::from(f.data.into_owned()));
    let h = r.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_str(mime.as_ref()).unwrap_or(HeaderValue::from_static("application/octet-stream")));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static(cache));
    Some(r)
}

pub async fn serve(uri: Uri) -> Response {
    let path = uri.path().trim_start_matches('/');
    if path == "api" || path.starts_with("api/") {
        return (StatusCode::NOT_FOUND, "no such API endpoint").into_response();
    }
    if !path.is_empty()
        && let Some(r) = file(path)
    {
        return r;
    }
    // A missing build asset is a 404; every other path is an app route
    // (run refs and sources may contain dots, e.g. `/fields/my.source`).
    if path.starts_with("assets/") {
        return (StatusCode::NOT_FOUND, "not found").into_response();
    }
    file("index.html").unwrap_or_else(|| {
        ([(header::CONTENT_TYPE, "text/html; charset=utf-8"), (header::CACHE_CONTROL, "no-cache")], PLACEHOLDER).into_response()
    })
}
