use axum::{http::header, response::IntoResponse};

const POLICY: &str = "default-src 'self'; object-src 'none'; base-uri 'none'; frame-ancestors 'none'; form-action 'none'";

pub async fn page() -> impl IntoResponse {
    (
        [
            (header::CONTENT_TYPE, "text/html; charset=utf-8"),
            (header::CONTENT_SECURITY_POLICY, POLICY),
            (header::CACHE_CONTROL, "no-cache"),
            (header::REFERRER_POLICY, "no-referrer"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        include_str!("../web/dist/index.html"),
    )
}

pub async fn css() -> impl IntoResponse {
    asset("text/css; charset=utf-8", include_bytes!("../web/dist/cal.css"))
}

pub async fn javascript() -> impl IntoResponse {
    asset(
        "text/javascript; charset=utf-8",
        include_bytes!("../web/dist/cal.js"),
    )
}

pub async fn mark() -> impl IntoResponse {
    asset("image/svg+xml", include_bytes!("../web/dist/cal-mark.svg"))
}

pub async fn backdrop() -> impl IntoResponse {
    asset("image/jpeg", include_bytes!("../web/dist/cal-backdrop.jpg"))
}

fn asset(mime: &'static str, body: &'static [u8]) -> impl IntoResponse {
    (
        [
            (header::CONTENT_TYPE, mime),
            (header::CACHE_CONTROL, "no-cache"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        body,
    )
}
