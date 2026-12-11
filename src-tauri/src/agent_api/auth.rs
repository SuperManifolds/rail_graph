//! Bearer-token check for the agent API. The token is never logged.

use std::sync::Arc;

use axum::extract::{Request, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use base64::Engine;

/// Random bytes in a token.
const TOKEN_BYTES: usize = 32;
const BEARER_SCHEME: &str = "bearer";

/// A new random token, URL-safe base64 without padding.
pub fn generate_token() -> String {
    let bytes: [u8; TOKEN_BYTES] = rand::random();
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

/// Compare in time that depends only on the lengths, not on where the
/// inputs first differ.
fn constant_time_eq(given: &[u8], expected: &[u8]) -> bool {
    if given.len() != expected.len() {
        return false;
    }
    given
        .iter()
        .zip(expected)
        .fold(0u8, |diff, (a, b)| diff | (a ^ b))
        == 0
}

fn bearer_token(headers: &HeaderMap) -> Option<&str> {
    let value = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let (scheme, token) = value.split_once(' ')?;
    scheme
        .eq_ignore_ascii_case(BEARER_SCHEME)
        .then(|| token.trim())
}

/// True when `headers` carry `Authorization: Bearer <expected>`.
pub fn is_authorized(headers: &HeaderMap, expected: &str) -> bool {
    bearer_token(headers).is_some_and(|token| constant_time_eq(token.as_bytes(), expected.as_bytes()))
}

/// Axum middleware: reject requests without the right bearer token with 401.
pub async fn require_bearer(
    State(expected): State<Arc<str>>,
    request: Request,
    next: Next,
) -> Response {
    if !is_authorized(request.headers(), &expected) {
        return (
            StatusCode::UNAUTHORIZED,
            [(header::WWW_AUTHENTICATE, "Bearer")],
            "missing or invalid bearer token",
        )
            .into_response();
    }
    next.run(request).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    fn headers(value: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(header::AUTHORIZATION, HeaderValue::from_str(value).expect("header"));
        headers
    }

    #[test]
    fn tokens_are_random_and_long() {
        let a = generate_token();
        let b = generate_token();
        assert_ne!(a, b);
        assert_eq!(a.len(), 43);
    }

    #[test]
    fn accepts_only_the_exact_bearer_token() {
        assert!(is_authorized(&headers("Bearer secret-token"), "secret-token"));
        assert!(is_authorized(&headers("bearer secret-token"), "secret-token"));
        assert!(!is_authorized(&headers("Bearer secret-tokem"), "secret-token"));
        assert!(!is_authorized(&headers("Bearer secret"), "secret-token"));
        assert!(!is_authorized(&headers("Basic secret-token"), "secret-token"));
        assert!(!is_authorized(&HeaderMap::new(), "secret-token"));
    }
}
