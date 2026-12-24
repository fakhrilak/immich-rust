use anyhow::{anyhow, Result};
use argon2::{
    password_hash::{rand_core::OsRng, PasswordHash, PasswordHasher, PasswordVerifier, SaltString},
    Argon2, Params,
};
use axum::{
    async_trait,
    extract::FromRequestParts,
    http::{header, request::Parts, StatusCode},
};
use rand::RngCore;

use crate::db::User;
use crate::AppState;

pub const SESSION_COOKIE_NAME: &str = "immich_rs_session";
pub const IMMICH_COOKIE_NAME: &str = "immich_access_token";

// Tuned Argon2id parameters for Raspberry Pi 3B (low RAM: 16 MiB memory cost, 2 iterations)
fn pi_argon2() -> Argon2<'static> {
    let params = Params::new(16 * 1024, 2, 1, None).expect("valid argon2 params");
    Argon2::new(argon2::Algorithm::Argon2id, argon2::Version::V0x13, params)
}

pub fn hash_password(password: &str) -> Result<String> {
    let salt = SaltString::generate(&mut OsRng);
    let hash = pi_argon2()
        .hash_password(password.as_bytes(), &salt)
        .map_err(|e| anyhow!("password hash error: {}", e))?
        .to_string();
    Ok(hash)
}

pub fn verify_password(password: &str, hash: &str) -> bool {
    let parsed = match PasswordHash::new(hash) {
        Ok(p) => p,
        Err(_) => return false,
    };
    pi_argon2()
        .verify_password(password.as_bytes(), &parsed)
        .is_ok()
}

pub fn generate_session_token() -> String {
    let mut bytes = [0u8; 32];
    OsRng.fill_bytes(&mut bytes);
    hex::encode(bytes)
}

pub fn extract_token_from_parts(parts: &Parts) -> Option<String> {
    // 1. Authorization: Bearer <token>
    if let Some(auth_val) = parts.headers.get(header::AUTHORIZATION) {
        if let Ok(s) = auth_val.to_str() {
            if let Some(tok) = s.strip_prefix("Bearer ") {
                let tok = tok.trim();
                if !tok.is_empty() {
                    return Some(tok.to_string());
                }
            }
        }
    }

    // 2. x-api-key header (used by Immich clients/CLI)
    if let Some(key_val) = parts.headers.get("x-api-key") {
        if let Ok(s) = key_val.to_str() {
            let tok = s.trim();
            if !tok.is_empty() {
                return Some(tok.to_string());
            }
        }
    }

    // 3. Cookie: immich_rs_session=<token> or immich_access_token=<token>
    // Iterate ALL Cookie headers because HTTP/2 (RFC 9113 §8.2.3) allows browsers
    // to split cookies across multiple `cookie:` header fields.
    for cookie_val in parts.headers.get_all(header::COOKIE) {
        if let Ok(s) = cookie_val.to_str() {
            for part in s.split(';') {
                let kv = part.trim();
                if let Some(val) = kv
                    .strip_prefix(&format!("{}=", SESSION_COOKIE_NAME))
                    .or_else(|| kv.strip_prefix(&format!("{}=", IMMICH_COOKIE_NAME)))
                {
                    if !val.is_empty() {
                        return Some(val.to_string());
                    }
                }
            }
        }
    }

    None
}

pub struct AuthUser(pub User);

#[async_trait]
impl FromRequestParts<AppState> for AuthUser {
    type Rejection = (StatusCode, &'static str);

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, Self::Rejection> {
        let token = extract_token_from_parts(parts)
            .ok_or((StatusCode::UNAUTHORIZED, "Authentication required"))?;

        let user = state
            .db
            .get_user_by_session(&token)
            .map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, "Database error"))?
            .ok_or((StatusCode::UNAUTHORIZED, "Invalid or expired session"))?;

        Ok(AuthUser(user))
    }
}
