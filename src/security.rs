//! Anti-fraud and privacy guards.
//!
//! * `X-Twilio-Signature` validation for webhooks and the WebSocket upgrade.
//! * Short-lived session tickets that bind a WebSocket to the call that
//!   fetched our TwiML (so a leaked `wss://` URL is useless on its own).
//! * Phone numbers are never stored: callers are identified by a keyed hash.
//! * Per-caller daily call caps, a global concurrency cap and a caller
//!   prefix allow-list (toll fraud / traffic pumping protection).

use base64::{Engine, engine::general_purpose::STANDARD as B64};
use hmac::{Hmac, KeyInit, Mac};
use sha1::Sha1;
use sha2::Sha256;
use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::{SystemTime, UNIX_EPOCH},
};

type HmacSha1 = Hmac<Sha1>;
type HmacSha256 = Hmac<Sha256>;

/// Compute Twilio's request signature: base64(HMAC-SHA1(auth_token, url + sorted(key+value))).
pub fn twilio_signature(auth_token: &str, url: &str, params: &[(String, String)]) -> String {
    let mut sorted: Vec<&(String, String)> = params.iter().collect();
    sorted.sort();
    let mut data = String::from(url);
    for (k, v) in sorted {
        data.push_str(k);
        data.push_str(v);
    }
    let mut mac =
        HmacSha1::new_from_slice(auth_token.as_bytes()).expect("HMAC accepts any key length");
    mac.update(data.as_bytes());
    B64.encode(mac.finalize().into_bytes())
}

/// Constant-time validation of an `X-Twilio-Signature` header.
pub fn validate_twilio_signature(
    auth_token: &str,
    url: &str,
    params: &[(String, String)],
    signature: &str,
) -> bool {
    let Ok(expected) = B64.decode(signature.trim()) else {
        return false;
    };
    let mut sorted: Vec<&(String, String)> = params.iter().collect();
    sorted.sort();
    let mut data = String::from(url);
    for (k, v) in sorted {
        data.push_str(k);
        data.push_str(v);
    }
    let mut mac =
        HmacSha1::new_from_slice(auth_token.as_bytes()).expect("HMAC accepts any key length");
    mac.update(data.as_bytes());
    mac.verify_slice(&expected).is_ok()
}

fn hmac256_hex(secret: &str, data: &str) -> String {
    let mut mac =
        HmacSha256::new_from_slice(secret.as_bytes()).expect("HMAC accepts any key length");
    mac.update(data.as_bytes());
    hex::encode(mac.finalize().into_bytes())
}

/// Pseudonymous, stable caller id. The raw phone number never touches disk or logs.
pub fn caller_id(secret: &str, phone: &str) -> String {
    let normalized: String = phone
        .chars()
        .filter(|c| c.is_ascii_digit() || *c == '+')
        .collect();
    hmac256_hex(secret, &format!("caller:{normalized}"))[..24].to_string()
}

pub fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

/// A ticket `expiry.sig` bound to a CallSid, passed to the WebSocket as a
/// `<Parameter>` and checked against the `setup` message.
pub fn issue_ticket(secret: &str, call_sid: &str, ttl_secs: u64) -> String {
    let expiry = now_secs() + ttl_secs;
    let sig = hmac256_hex(secret, &format!("ticket:{call_sid}:{expiry}"));
    format!("{expiry}.{}", &sig[..32])
}

pub fn verify_ticket(secret: &str, call_sid: &str, ticket: &str) -> bool {
    let Some((expiry, sig)) = ticket.split_once('.') else {
        return false;
    };
    let Ok(exp) = expiry.parse::<u64>() else {
        return false;
    };
    if exp < now_secs() {
        return false;
    }
    let expected = hmac256_hex(secret, &format!("ticket:{call_sid}:{exp}"));
    // constant-time compare
    let a = &expected.as_bytes()[..32];
    let b = sig.as_bytes();
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

pub fn prefix_allowed(allowed: &[String], from: &str) -> bool {
    // Browser / client calls (client:alice) are allowed; anonymous PSTN calls
    // ("anonymous", empty) are rejected when an allow-list is configured.
    if allowed.is_empty() || from.starts_with("client:") {
        return true;
    }
    allowed.iter().any(|p| from.starts_with(p.as_str()))
}

#[derive(Debug, PartialEq, Eq)]
pub enum Admission {
    Allowed,
    TooManyCallsToday,
    LineBusy,
    PrefixBlocked,
}

/// Admission control for new calls.
#[derive(Clone)]
pub struct Gatekeeper {
    inner: Arc<Mutex<HashMap<String, (u64, u32)>>>, // caller -> (day, count)
    active: Arc<AtomicUsize>,
    max_per_day: u32,
    max_concurrent: usize,
    allowed_prefixes: Vec<String>,
}

/// RAII guard that frees a concurrency slot when the call ends.
pub struct CallSlot(Arc<AtomicUsize>);
impl Drop for CallSlot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Gatekeeper {
    pub fn new(max_per_day: u32, max_concurrent: usize, allowed_prefixes: Vec<String>) -> Self {
        Self {
            inner: Default::default(),
            active: Default::default(),
            max_per_day,
            max_concurrent,
            allowed_prefixes,
        }
    }

    /// Checked when Twilio asks for TwiML (before any paid resources are used).
    pub fn admit_call(&self, caller: &str, from: &str) -> Admission {
        if !prefix_allowed(&self.allowed_prefixes, from) {
            return Admission::PrefixBlocked;
        }
        if self.active.load(Ordering::SeqCst) >= self.max_concurrent {
            return Admission::LineBusy;
        }
        let day = now_secs() / 86_400;
        let mut map = self.inner.lock().unwrap();
        let entry = map.entry(caller.to_string()).or_insert((day, 0));
        if entry.0 != day {
            *entry = (day, 0);
        }
        if entry.1 >= self.max_per_day {
            return Admission::TooManyCallsToday;
        }
        entry.1 += 1;
        Admission::Allowed
    }

    /// Reserve a live-session slot (WebSocket). `None` when the line is full.
    pub fn open_slot(&self) -> Option<CallSlot> {
        let prev = self.active.fetch_add(1, Ordering::SeqCst);
        if prev >= self.max_concurrent {
            self.active.fetch_sub(1, Ordering::SeqCst);
            return None;
        }
        Some(CallSlot(self.active.clone()))
    }

    pub fn active_calls(&self) -> usize {
        self.active.load(Ordering::SeqCst)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(k: &str, v: &str) -> (String, String) {
        (k.to_string(), v.to_string())
    }

    #[test]
    fn signature_matches_independent_reference() {
        // Twilio's documented example vector (also reproduced independently with Python hmac/hashlib)
        // for https://www.twilio.com/docs/usage/security#validating-requests
        let params = vec![
            p("CallSid", "CA1234567890ABCDE"),
            p("Caller", "+12349013030"),
            p("Digits", "1234"),
            p("From", "+12349013030"),
            p("To", "+18005551212"),
        ];
        let sig = twilio_signature(
            "12345",
            "https://mycompany.com/myapp.php?foo=1&bar=2",
            &params,
        );
        assert_eq!(sig, "0/KCTR6DLpKmkAf8muzZqo1nDgQ=");
        assert!(validate_twilio_signature(
            "12345",
            "https://mycompany.com/myapp.php?foo=1&bar=2",
            &params,
            &sig
        ));
    }

    #[test]
    fn signature_rejects_tampering() {
        let params = vec![p("From", "+12349013030")];
        let sig = twilio_signature("tok", "https://a.test/twiml", &params);
        assert!(!validate_twilio_signature(
            "tok",
            "https://a.test/twiml",
            &[p("From", "+19999999999")],
            &sig
        ));
        assert!(!validate_twilio_signature(
            "other",
            "https://a.test/twiml",
            &params,
            &sig
        ));
        assert!(!validate_twilio_signature(
            "tok",
            "https://evil.test/twiml",
            &params,
            &sig
        ));
        assert!(!validate_twilio_signature(
            "tok",
            "https://a.test/twiml",
            &params,
            "not base64!"
        ));
    }

    #[test]
    fn caller_id_is_stable_and_opaque() {
        let a = caller_id("s", "+1 (555) 123-4567");
        let b = caller_id("s", "+15551234567");
        assert_eq!(a, b);
        assert!(!a.contains("555"));
        assert_ne!(a, caller_id("other-secret", "+15551234567"));
    }

    #[test]
    fn tickets_bind_to_call() {
        let t = issue_ticket("s", "CA1", 60);
        assert!(verify_ticket("s", "CA1", &t));
        assert!(!verify_ticket("s", "CA2", &t));
        assert!(!verify_ticket("x", "CA1", &t));
        assert!(!verify_ticket("s", "CA1", "1.abc"));
        assert!(!verify_ticket("s", "CA1", "garbage"));
    }

    #[test]
    fn gatekeeper_caps() {
        let g = Gatekeeper::new(2, 1, vec!["+1".into(), "+39".into()]);
        assert_eq!(g.admit_call("a", "+15550001111"), Admission::Allowed);
        assert_eq!(g.admit_call("a", "+15550001111"), Admission::Allowed);
        assert_eq!(
            g.admit_call("a", "+15550001111"),
            Admission::TooManyCallsToday
        );
        assert_eq!(g.admit_call("b", "+882123"), Admission::PrefixBlocked);
        assert_eq!(g.admit_call("c", "client:judge"), Admission::Allowed);
        let slot = g.open_slot().expect("first slot");
        assert!(g.open_slot().is_none());
        assert_eq!(g.admit_call("d", "+39333"), Admission::LineBusy);
        drop(slot);
        assert_eq!(g.active_calls(), 0);
        assert!(g.open_slot().is_some());
    }
}
