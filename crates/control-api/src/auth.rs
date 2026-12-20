//! Bearer-token authentication for the control plane.
//!
//! The token is compared in constant time so a timing side channel cannot leak
//! it byte by byte.

use axum::http::header::AUTHORIZATION;
use axum::http::{Request, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use thiserror::Error;

/// Failure while authenticating a request.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum AuthError {
    #[error("missing authorization header")]
    Missing,
    #[error("malformed authorization header")]
    Malformed,
    #[error("invalid bearer token")]
    Invalid,
}

impl AuthError {
    /// The HTTP status this failure maps to.
    #[must_use]
    pub fn status(&self) -> StatusCode {
        match self {
            Self::Missing | Self::Malformed => StatusCode::UNAUTHORIZED,
            Self::Invalid => StatusCode::FORBIDDEN,
        }
    }
}

impl IntoResponse for AuthError {
    fn into_response(self) -> Response {
        (self.status(), self.to_string()).into_response()
    }
}

/// Compares two byte strings in constant time.
///
/// Returns `false` immediately when the lengths differ, which leaks only the
/// length — never the content.
#[must_use]
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Checks an `Authorization` header value against the expected token.
///
/// # Errors
/// Returns [`AuthError`] when the header is absent, malformed, or the token
/// does not match.
pub fn check_header(value: &str, expected: &str) -> Result<String, AuthError> {
    let token = value
        .strip_prefix("Bearer ")
        .or_else(|| value.strip_prefix("bearer "))
        .ok_or(AuthError::Malformed)?
        .trim();
    if token.is_empty() {
        return Err(AuthError::Malformed);
    }
    if !constant_time_eq(token.as_bytes(), expected.as_bytes()) {
        return Err(AuthError::Invalid);
    }
    Ok(token.to_string())
}

/// Axum middleware that enforces the bearer token.
///
/// The expected token travels in the middleware state, so it never has to be
/// smuggled through a generic extractor.
pub async fn require_bearer(
    axum::extract::State(token): axum::extract::State<std::sync::Arc<str>>,
    request: Request<axum::body::Body>,
    next: Next,
) -> Response {
    // Only stream endpoints may carry the token as a query parameter, so it
    // is parsed from the request URI rather than extracted for every route.
    let query = request.uri().query().and_then(|query| {
        query.split('&').find_map(|pair| {
            let (key, value) = pair.split_once('=')?;
            (key == "token").then(|| value.to_string())
        })
    });
    let header = request
        .headers()
        .get(AUTHORIZATION)
        .and_then(|v| v.to_str().ok());
    if let Some(header) = header {
        return match check_header(header, &token) {
            Ok(_) => next.run(request).await,
            Err(e) => e.into_response(),
        };
    }
    // Browser WebSockets cannot set an Authorization header, so a `token`
    // query parameter is accepted for stream endpoints only. Never for the
    // plain REST API, where the header is always available.
    let is_stream = request.uri().path().ends_with("/events")
        || request.uri().path().ends_with("/logs")
        || request.uri().path().ends_with("/commands");
    if is_stream && let Some(candidate) = query {
        if constant_time_eq(candidate.as_bytes(), token.as_bytes()) {
            return next.run(request).await;
        }
        return AuthError::Invalid.into_response();
    }
    AuthError::Missing.into_response()
}

#[cfg(test)]
mod tests {
    use super::{AuthError, check_header, constant_time_eq};

    #[test]
    fn accepts_a_correct_token() {
        let result = check_header("Bearer secret", "secret");
        assert_eq!(result.unwrap(), "secret");
    }

    #[test]
    fn rejects_a_wrong_token() {
        assert_eq!(
            check_header("Bearer wrong", "secret"),
            Err(AuthError::Invalid)
        );
    }

    #[test]
    fn rejects_a_missing_scheme() {
        assert_eq!(check_header("secret", "secret"), Err(AuthError::Malformed));
    }

    #[test]
    fn rejects_an_empty_token() {
        assert_eq!(check_header("Bearer ", "secret"), Err(AuthError::Malformed));
    }

    #[test]
    fn constant_time_eq_matches_std_eq() {
        assert!(constant_time_eq(b"abc", b"abc"));
        assert!(!constant_time_eq(b"abc", b"abd"));
        assert!(!constant_time_eq(b"abc", b"ab"));
    }
}
