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

pub fn hash(value: &str) -> String {
    format!("{:x}", Sha256::digest(value.as_bytes()))
}

pub fn matches_hash(expected: &str, value: &str) -> bool {
    bool::from(expected.as_bytes().ct_eq(hash(value).as_bytes()))
}

fn matches(expected: Option<&str>, actual: &str) -> bool {
    expected.is_some_and(|expected| matches_hash(&hash(expected), actual))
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
        let (scheme, token) = headers
            .get(AUTHORIZATION)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.split_once(' '))
            .ok_or(Error::Unauthorized)?;
        if !scheme.eq_ignore_ascii_case("Bearer") {
            return Err(Error::Unauthorized);
        }
        if matches(self.human.as_deref(), token) {
            return Ok(Actor::Human);
        }
        if matches(self.agent.as_deref(), token) {
            return Ok(Actor::Agent);
        }
        if matches(self.ics.as_deref(), token) {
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
