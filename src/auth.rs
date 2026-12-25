use crate::error::{Error, Result};
use axum::http::{HeaderMap, header::AUTHORIZATION};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

#[derive(Clone, Default)]
pub struct Tokens {
    pub human: Option<String>,
    pub agent: Option<String>,
    pub ics: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Actor {
    Human,
    Agent,
}

impl Actor {
    pub fn name(self) -> &'static str {
        match self {
            Self::Human => "me",
            Self::Agent => "agent",
        }
    }

    pub fn source(self) -> &'static str {
        match self {
            Self::Human => "manual",
            Self::Agent => "agent",
        }
    }

    pub fn human(self) -> Result<()> {
        (self == Self::Human).then_some(()).ok_or(Error::Forbidden)
    }
}

pub fn digest_bytes(value: &str) -> [u8; 32] {
    Sha256::digest(value.as_bytes()).into()
}

pub fn hash(value: &str) -> String {
    let digest = digest_bytes(value);
    let mut out = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

pub fn constant_time_str_eq(left: &str, right: &str) -> bool {
    let left_digest = digest_bytes(left);
    let right_digest = digest_bytes(right);
    let digest_eq = left_digest.ct_eq(&right_digest);
    let len_eq = (left.len() as u64).ct_eq(&(right.len() as u64));
    bool::from(digest_eq & len_eq)
}

pub fn matches_hash(expected: &str, value: &str) -> bool {
    let actual_hex = hash(value);
    let mut expected_buf = [0u8; 64];
    let copy_len = expected.len().min(64);
    for (dst, &src) in expected_buf[..copy_len]
        .iter_mut()
        .zip(&expected.as_bytes()[..copy_len])
    {
        *dst = src.to_ascii_lowercase();
    }
    let len_ok = (expected.len() as u64).ct_eq(&64u64);
    let bytes_ok = expected_buf.ct_eq(actual_hex.as_bytes());
    bool::from(len_ok & bytes_ok)
}

fn slot_choice(expected: Option<&str>, actual_digest: &[u8; 32]) -> subtle::Choice {
    const DUMMY_SLOT: &str = "aumn-cal-unconfigured-token-slot-constant";
    let configured = subtle::Choice::from(u8::from(expected.is_some()));
    let target_digest = digest_bytes(expected.unwrap_or(DUMMY_SLOT));
    configured & target_digest.ct_eq(actual_digest)
}

fn matches(expected: Option<&str>, actual: &str) -> bool {
    let actual_digest = digest_bytes(actual);
    bool::from(slot_choice(expected, &actual_digest))
}

impl Tokens {
    pub fn from_env() -> Self {
        let var = |name| std::env::var(name).ok().filter(|value| !value.is_empty());
        Self {
            human: var("AUMN_CAL_HUMAN_TOKEN"),
            agent: var("AUMN_CAL_AGENT_TOKEN"),
            ics: var("AUMN_CAL_ICS_TOKEN"),
        }
    }

    pub fn validate(&self) -> anyhow::Result<()> {
        let mut distinct = std::collections::BTreeSet::new();
        for token in [&self.human, &self.agent, &self.ics].into_iter().flatten() {
            anyhow::ensure!(
                !token.is_empty()
                    && token
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"-._~+/=".contains(&b)),
                "scope tokens must be valid Bearer credentials"
            );
            anyhow::ensure!(distinct.insert(token), "scope tokens must be distinct");
        }
        if let Some(token) = &self.ics {
            anyhow::ensure!(
                !token.contains('/'),
                "ICS token must fit in one URL path segment"
            );
        }
        Ok(())
    }

    pub fn authenticate(&self, headers: &HeaderMap) -> Result<Actor> {
        let header_str = headers
            .get(AUTHORIZATION)
            .and_then(|value| value.to_str().ok())
            .map(str::trim)
            .ok_or(Error::Unauthorized)?;
        let (scheme, rest) = header_str.split_once(' ').ok_or(Error::Unauthorized)?;
        let token = rest.trim();
        if !scheme.eq_ignore_ascii_case("Bearer") || token.is_empty() || token.contains(' ') {
            return Err(Error::Unauthorized);
        }
        // Unconditionally evaluate every token slot to avoid leaking configured scopes or order.
        let actual_digest = digest_bytes(token);
        let is_human = slot_choice(self.human.as_deref(), &actual_digest);
        let is_agent = slot_choice(self.agent.as_deref(), &actual_digest);
        let is_ics = slot_choice(self.ics.as_deref(), &actual_digest);

        if bool::from(is_human) {
            return Ok(Actor::Human);
        }
        if bool::from(is_agent) {
            return Ok(Actor::Agent);
        }
        if bool::from(is_ics) {
            return Err(Error::Forbidden);
        }
        Err(Error::Unauthorized)
    }

    pub fn feed(&self, token: &str) -> Result<()> {
        matches(self.ics.as_deref(), token)
            .then_some(())
            .ok_or(Error::NotFound("feed"))
    }
}
