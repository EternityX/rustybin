use axum::{
    Json,
    extract::{Request, State},
    http::{StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};
use jsonwebtoken::{Algorithm, DecodingKey, EncodingKey, Header, Validation, decode, encode};
use rand::{RngCore, rngs::OsRng};
use sha2::{Digest, Sha256};
use std::env;
use std::sync::{Arc, PoisonError, RwLock};

use crate::error::json_error;
use crate::models::admin::Claims;
use crate::security::constant_time_eq;

/// Shorter secrets are trivially brute-forced even with login rate limits.
pub const MIN_ADMIN_SECRET_LEN: usize = 16;

const COOKIE_NAME: &str = "admin_token";
const TOKEN_SUBJECT: &str = "admin";

/// Admin authentication state, built once at startup.
///
/// Session JWTs are signed with a random per-process key rather than the
/// admin secret itself: a leaked token reveals nothing about the secret,
/// logout rotates the key (revoking every outstanding session), and a
/// restart invalidates all sessions.
pub struct AdminAuth {
    secret_digest: [u8; 32],
    signing_key: RwLock<[u8; 32]>,
    session_secs: u64,
    secure_cookie: bool,
}

impl AdminAuth {
    /// Load from `ADMIN_SECRET`, `ADMIN_SESSION_HOURS` and `RUST_ENV`.
    /// Returns `None` (dashboard disabled) when the secret is unset, empty,
    /// or too short.
    pub fn from_env() -> Option<Self> {
        let secret = env::var("ADMIN_SECRET").unwrap_or_default();
        if secret.trim().is_empty() {
            tracing::warn!("ADMIN_SECRET not set, admin dashboard is disabled");
            return None;
        }

        let session_hours = env::var("ADMIN_SESSION_HOURS")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(24);
        let secure_cookie = env::var("RUST_ENV").unwrap_or_default() == "production";

        match Self::new(&secret, session_hours, secure_cookie) {
            Ok(auth) => Some(auth),
            Err(msg) => {
                tracing::error!("{msg}; admin dashboard is disabled");
                None
            }
        }
    }

    pub fn new(secret: &str, session_hours: u64, secure_cookie: bool) -> Result<Self, String> {
        if secret.trim().chars().count() < MIN_ADMIN_SECRET_LEN {
            return Err(format!(
                "ADMIN_SECRET must be at least {MIN_ADMIN_SECRET_LEN} characters"
            ));
        }
        Ok(Self {
            secret_digest: Sha256::digest(secret.as_bytes()).into(),
            signing_key: RwLock::new(random_key()),
            session_secs: session_hours.clamp(1, 24 * 7) * 3600,
            secure_cookie,
        })
    }

    /// Constant-time secret check. Comparing digests keeps the comparison
    /// fixed-length so the secret's length is not observable either.
    pub fn verify_secret(&self, candidate: &str) -> bool {
        let digest: [u8; 32] = Sha256::digest(candidate.as_bytes()).into();
        constant_time_eq(&digest, &self.secret_digest)
    }

    /// Issue a session token; returns the token and its expiry (unix secs).
    pub fn issue_token(&self) -> Result<(String, usize), jsonwebtoken::errors::Error> {
        let now = jsonwebtoken::get_current_timestamp() as usize;
        let exp = now + self.session_secs as usize;
        let claims = Claims {
            sub: TOKEN_SUBJECT.to_string(),
            exp,
            iat: now,
        };
        let key = *self.signing_key.read().unwrap_or_else(PoisonError::into_inner);
        let token = encode(
            &Header::new(Algorithm::HS256),
            &claims,
            &EncodingKey::from_secret(&key),
        )?;
        Ok((token, exp))
    }

    pub fn validate_token(&self, token: &str) -> bool {
        let mut validation = Validation::new(Algorithm::HS256);
        validation.set_required_spec_claims(&["exp", "iat", "sub"]);
        validation.sub = Some(TOKEN_SUBJECT.to_string());

        let key = *self.signing_key.read().unwrap_or_else(PoisonError::into_inner);
        decode::<Claims>(token, &DecodingKey::from_secret(&key), &validation).is_ok()
    }

    /// Invalidate every outstanding session token.
    pub fn revoke_all_sessions(&self) {
        *self.signing_key.write().unwrap_or_else(PoisonError::into_inner) = random_key();
    }

    pub fn session_cookie(&self, token: &str) -> String {
        self.cookie(token, self.session_secs)
    }

    pub fn expired_cookie(&self) -> String {
        self.cookie("", 0)
    }

    fn cookie(&self, value: &str, max_age: u64) -> String {
        let attrs = if self.secure_cookie {
            "HttpOnly; Secure; SameSite=Strict"
        } else {
            "HttpOnly; SameSite=Lax"
        };
        format!("{COOKIE_NAME}={value}; {attrs}; Path=/v1/admin; Max-Age={max_age}")
    }
}

fn random_key() -> [u8; 32] {
    let mut key = [0u8; 32];
    OsRng.fill_bytes(&mut key);
    key
}

/// Extract a cookie value by exact name from a Cookie header string.
fn extract_cookie<'a>(cookie_header: &'a str, name: &str) -> Option<&'a str> {
    cookie_header.split(';').find_map(|pair| {
        let (key, value) = pair.split_once('=')?;
        (key.trim() == name).then(|| value.trim())
    })
}

/// Middleware requiring a valid admin session cookie; 401 otherwise.
pub async fn require_admin_auth(
    State(auth): State<Arc<AdminAuth>>,
    req: Request,
    next: Next,
) -> Response {
    let token = req
        .headers()
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .find_map(|h| extract_cookie(h, COOKIE_NAME))
        .filter(|t| !t.is_empty());

    match token {
        Some(token) if auth.validate_token(token) => next.run(req).await,
        Some(_) => (StatusCode::UNAUTHORIZED, Json(json_error("Session expired"))).into_response(),
        None => (
            StatusCode::UNAUTHORIZED,
            Json(json_error("Authentication required")),
        )
            .into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECRET: &str = "correct horse battery staple";

    #[test]
    fn rejects_empty_and_short_secrets() {
        assert!(AdminAuth::new("", 24, true).is_err());
        assert!(AdminAuth::new("               x", 24, true).is_err());
        assert!(AdminAuth::new("fifteen-chars!!", 24, true).is_err());
        assert!(AdminAuth::new("sixteen-chars!!!", 24, true).is_ok());
    }

    #[test]
    fn verifies_only_the_exact_secret() {
        let auth = AdminAuth::new(SECRET, 24, true).unwrap();
        assert!(auth.verify_secret(SECRET));
        assert!(!auth.verify_secret(""));
        assert!(!auth.verify_secret("correct horse battery stapl"));
        assert!(!auth.verify_secret("correct horse battery staple "));
    }

    #[test]
    fn logout_revokes_existing_tokens() {
        let auth = AdminAuth::new(SECRET, 24, true).unwrap();
        let (token, _) = auth.issue_token().unwrap();
        assert!(auth.validate_token(&token));

        auth.revoke_all_sessions();
        assert!(!auth.validate_token(&token));

        let (fresh, _) = auth.issue_token().unwrap();
        assert!(auth.validate_token(&fresh));
    }

    #[test]
    fn rejects_tokens_signed_with_the_admin_secret_or_another_instance() {
        let auth = AdminAuth::new(SECRET, 24, true).unwrap();
        let now = jsonwebtoken::get_current_timestamp() as usize;
        let claims = Claims {
            sub: TOKEN_SUBJECT.to_string(),
            exp: now + 3600,
            iat: now,
        };
        let forged = encode(
            &Header::new(Algorithm::HS256),
            &claims,
            &EncodingKey::from_secret(SECRET.as_bytes()),
        )
        .unwrap();
        assert!(!auth.validate_token(&forged));

        let other = AdminAuth::new(SECRET, 24, true).unwrap();
        let (other_token, _) = other.issue_token().unwrap();
        assert!(!auth.validate_token(&other_token));
        assert!(!auth.validate_token("not.a.jwt"));
    }

    #[test]
    fn cookie_lookup_requires_exact_name() {
        assert_eq!(extract_cookie("a=1; admin_token=tok", COOKIE_NAME), Some("tok"));
        assert_eq!(extract_cookie("admin_token2=tok", COOKIE_NAME), None);
        assert_eq!(extract_cookie("xadmin_token=tok", COOKIE_NAME), None);
    }

    #[test]
    fn production_cookie_is_secure_and_strict() {
        let auth = AdminAuth::new(SECRET, 24, true).unwrap();
        let cookie = auth.session_cookie("tok");
        assert!(cookie.contains("HttpOnly"));
        assert!(cookie.contains("Secure"));
        assert!(cookie.contains("SameSite=Strict"));
        assert!(cookie.contains("Path=/v1/admin"));
    }
}
