//! The embedded `WebUI`.
//!
//! The React/Vite build in `webui/dist` is embedded into the daemon at compile
//! time and served under `/ui`. Static assets are public because the browser
//! fetches them without an `Authorization` header; every piece of data the UI
//! shows still comes from `/api/v1/*`, which is guarded by the bearer-token
//! middleware. A missing asset falls back to `index.html` so client-side
//! routing works.

use axum::http::{StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use rust_embed::Embed;

/// Assets built from `webui/` by `npm run build`.
#[derive(Embed)]
#[folder = "../../webui/dist"]
struct Assets;

/// Serves one UI asset (or the SPA shell).
pub async fn serve_asset(uri: Uri) -> Response {
    let path = uri.path().trim_start_matches('/');
    let relative = path.strip_prefix("ui").unwrap_or(path);
    let relative = relative.trim_start_matches('/');
    let relative = if relative.is_empty() {
        "index.html"
    } else {
        relative
    };

    if let Some(response) = get(relative) {
        return response;
    }
    // Client-side routes fall back to the shell.
    match get("index.html") {
        Some(response) => response,
        None => (StatusCode::NOT_FOUND, "webui assets are not embedded").into_response(),
    }
}

fn get(path: &str) -> Option<Response> {
    let file = Assets::get(path)?;
    let mime = mime_for(path);
    Some(
        (
            [
                (header::CONTENT_TYPE, mime),
                (header::CACHE_CONTROL, cache_control(path)),
            ],
            file.data.into_owned(),
        )
            .into_response(),
    )
}

fn mime_for(path: &str) -> &'static str {
    match path.rsplit('.').next().unwrap_or_default() {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" | "map" => "application/json",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "ico" => "image/x-icon",
        "woff2" => "font/woff2",
        _ => "application/octet-stream",
    }
}

fn cache_control(path: &str) -> &'static str {
    if path.starts_with("assets/") {
        // Vite emits content-hashed asset names.
        "public, max-age=31536000, immutable"
    } else {
        "no-cache"
    }
}

#[cfg(test)]
mod tests {
    use super::Assets;

    #[test]
    fn the_built_webui_is_embedded() {
        let paths: Vec<String> = Assets::iter().map(std::borrow::Cow::into_owned).collect();
        assert!(
            paths.iter().any(|path| path == "index.html"),
            "index.html must be embedded: {paths:?}"
        );
        assert!(
            paths.iter().any(|path| path.starts_with("assets/")),
            "the Vite bundle must be embedded: {paths:?}"
        );
    }
}
