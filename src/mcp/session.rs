//! Trusted local launchers know the host thread and a fresh key published
//! alongside the endpoint. HTTP callers get no signing key. They can supply a
//! private random 32-byte key instead, in a separate namespace.
use base64::{engine::general_purpose::STANDARD, Engine};
use hmac::{Hmac, Mac};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::borrow::Cow;

use super::agent::Identity;

pub(super) const OUTDATED: &str = "This Tachyon MCP bridge is outdated. Ask the user to restart this session's browser MCP server (or start a new session), then call tabs to recover your pages. Restarting Tachyon alone does not update the bridge.";
pub(super) const RECONNECT: &str =
    "Invalid session proof. Reconnect with the current Tachyon bridge in the original thread.";
pub(super) const REQUIRED: &str =
    "Use the current Tachyon bridge or send a private 32-byte base64 key in _meta.tachyon/sessionKey.";

pub(super) fn identity(
    meta: &Value,
    args: &Value,
    key: &[u8; 32],
) -> Result<Option<Identity>, &'static str> {
    Ok(verify(meta, args, key)?.map(|id| {
        Identity::new(
            &id,
            meta["tachyon/agent"].as_str().unwrap_or("Agent"),
            args["label"].as_str().unwrap_or(""),
        )
    }))
}

/// No identity at all is allowed for legacy calls on personal pages. A caller
/// presenting any identity must prove it, even for an old tool or alias.
fn verify<'a>(
    meta: &'a Value,
    args: &Value,
    key: &[u8; 32],
) -> Result<Option<Cow<'a, str>>, &'static str> {
    if let Some(secret) = meta.get("tachyon/sessionKey") {
        if meta.get("tachyon/sessionProof").is_some() {
            return Err(RECONNECT);
        }
        let secret = decode(secret)?;
        let digest = Sha256::digest(secret);
        let mut id = format!("http-{digest:x}");
        id.truncate(37);
        if meta.get("tachyon/session").is_some_and(|s| s != &id)
            || args.get("session").is_some_and(|s| s != &id)
        {
            return Err(RECONNECT);
        }
        return Ok(Some(Cow::Owned(id)));
    }
    if meta.get("tachyon/session").is_none()
        && meta.get("tachyon/sessionProof").is_none()
        && args.get("session").is_none()
    {
        return Ok(None);
    }
    let id = meta["tachyon/session"].as_str().ok_or(RECONNECT)?;
    if id.len() != 24
        || !id.bytes().all(|b| b.is_ascii_hexdigit())
        || args.get("session").is_some_and(|s| s != id)
    {
        return Err(RECONNECT);
    }
    let signature = decode(meta.get("tachyon/sessionProof").ok_or(OUTDATED)?)?;
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("fixed key");
    mac.update(id.as_bytes());
    mac.verify_slice(&signature).map_err(|_| RECONNECT)?;
    Ok(Some(Cow::Borrowed(id)))
}

fn decode(value: &Value) -> Result<[u8; 32], &'static str> {
    let encoded = value.as_str().ok_or(RECONNECT)?;
    let mut bytes = [0; 32];
    if encoded.len() != 44 || STANDARD.decode_slice(encoded, &mut bytes) != Ok(bytes.len()) {
        return Err(RECONNECT);
    }
    Ok(bytes)
}
