use super::oauth::OAuth;
use crate::config::{self, Google};
use anyhow::{Context, Result};
use reqwest::{Method, RequestBuilder, Response, StatusCode};
use serde::de::DeserializeOwned;
use url::Url;

#[derive(Debug, thiserror::Error)]
#[error("Google {operation} returned HTTP {status}")]
pub struct HttpError {
    pub operation: &'static str,
    pub status: StatusCode,
    pub retry_ms: Option<i64>,
}

pub fn status(error: &anyhow::Error) -> Option<StatusCode> {
    error.downcast_ref::<HttpError>().map(|error| error.status)
}

pub fn missing(error: &anyhow::Error) -> bool {
    matches!(
        status(error),
        Some(StatusCode::NOT_FOUND | StatusCode::GONE)
    )
}

#[derive(Clone)]
pub struct Client {
    http: reqwest::Client,
    oauth: OAuth,
}

impl Client {
    pub fn new(config: &Google) -> Result<Self> {
        let http = config::http_client().build()?;
        Ok(Self {
            oauth: OAuth::new(config.clone(), http.clone()),
            http,
        })
    }

    pub fn request(&self, method: Method, url: Url) -> RequestBuilder {
        self.http.request(method, url)
    }

    pub async fn json<T: DeserializeOwned>(
        &self,
        operation: &'static str,
        request: RequestBuilder,
    ) -> Result<T> {
        self.send(operation, request)
            .await?
            .json()
            .await
            .map_err(|error| error.without_url())
            .context(operation)
    }

    pub async fn send(&self, operation: &'static str, request: RequestBuilder) -> Result<Response> {
        let token = self.oauth.access_token(None).await?;
        let retry = request
            .try_clone()
            .expect("Google requests have replayable bodies");
        let mut response = request
            .bearer_auth(&token)
            .send()
            .await
            .map_err(|error| error.without_url())
            .context(operation)?;
        if response.status() == StatusCode::UNAUTHORIZED {
            let fresh = self.oauth.access_token(Some(&token)).await?;
            response = retry
                .bearer_auth(fresh)
                .send()
                .await
                .map_err(|error| error.without_url())
                .context(operation)?;
        }
        let status = response.status();
        if !status.is_success() {
            let retry_ms = response
                .headers()
                .get(reqwest::header::RETRY_AFTER)
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.parse::<i64>().ok())
                .and_then(|seconds| seconds.checked_mul(1_000));
            return Err(HttpError {
                operation,
                status,
                retry_ms,
            }
            .into());
        }
        Ok(response)
    }
}

pub fn endpoint(base: &Url, segments: &[&str]) -> Url {
    let mut url = base.clone();
    url.path_segments_mut()
        .expect("validated hierarchical endpoint")
        .pop_if_empty()
        .extend(segments.iter().copied());
    url
}
