use crate::app::App;
use axum::Router;
use axum::extract::Path;
use axum::http::header;
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::get;
use std::sync::Arc;

const INDEX: &str = include_str!("../studio/index.html");
const FILES: [(&str, &str, &[u8]); 8] = [
    ("app.js", "text/javascript; charset=utf-8", include_bytes!("../studio/app.js")),
    ("screens.js", "text/javascript; charset=utf-8", include_bytes!("../studio/screens.js")),
    ("app.css", "text/css; charset=utf-8", include_bytes!("../studio/app.css")),
    ("icons.svg", "image/svg+xml", include_bytes!("../studio/icons.svg")),
    ("geist.woff2", "font/woff2", include_bytes!("../studio/geist.woff2")),
    ("geist-cyr.woff2", "font/woff2", include_bytes!("../studio/geist-cyr.woff2")),
    ("mono.woff2", "font/woff2", include_bytes!("../studio/mono.woff2")),
    ("manifest.json", "application/manifest+json", include_bytes!("../studio/manifest.json")),
];

pub fn router() -> Router<Arc<App>> {
    Router::new()
        .route("/", get(|| async { Redirect::temporary("/studio") }))
        .route("/studio", get(|| async { page() }))
        .route("/studio/{file}", get(file))
}

pub fn page() -> Response {
    let csp = "default-src 'none'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; connect-src 'self'; font-src 'self'; form-action 'self'; frame-src 'self' blob:; base-uri 'none'; frame-ancestors 'none'; manifest-src 'self'";
    ([(header::CONTENT_SECURITY_POLICY, csp)], Html(INDEX)).into_response()
}

async fn file(Path(name): Path<String>) -> Response {
    match FILES.iter().find(|f| f.0 == name) {
        Some((_, mime, body)) => {
            ([(header::CONTENT_TYPE, *mime), (header::CACHE_CONTROL, "no-cache")], *body).into_response()
        }
        None => page(),
    }
}
