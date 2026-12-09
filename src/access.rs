use crate::{
    auth::{self, Actor},
    config::{self, AccessEndpoints, Config},
    db::{self, Db},
    error::{Error, Result},
};
use anyhow::{Context, anyhow, bail, ensure};
use axum::{
    Json,
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use ring::{
    rand::{SecureRandom, SystemRandom},
    signature::{RSA_PKCS1_2048_8192_SHA256, RsaPublicKeyComponents},
};
use rusqlite::{OptionalExtension, params};
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};
use tokio::sync::RwLock;

const FLOW_TTL_MS: i64 = 10 * 60 * 1000;
const MAX_PENDING_FLOWS: usize = 128;
const JWKS_TTL_MS: i64 = 60 * 60 * 1000;
const JWKS_MIN_REFRESH_MS: i64 = 15 * 1000;
const CLOCK_SKEW_MS: i64 = 30 * 1000;
const ERROR_CSP: &str = "default-src 'none'; style-src 'unsafe-inline'; base-uri 'none'; frame-ancestors 'none'; form-action 'none'";

#[derive(Clone)]
pub struct Service {
    inner: Arc<Inner>,
}

struct Inner {
    db: Db,
    config: Arc<Config>,
    endpoints: Option<AccessEndpoints>,
    client: reqwest::Client,
    rng: SystemRandom,
    pending: Mutex<HashMap<String, PendingFlow>>,
    jwks: RwLock<JwksCache>,
}

struct PendingFlow {
    state_hash: String,
    verifier: String,
    nonce: String,
    expires_at_ms: i64,
}

#[derive(Default)]
struct JwksCache {
    keys: Vec<JwkKey>,
    fetched_at_ms: i64,
}

#[derive(Clone)]
struct JwkKey {
    kid: Option<String>,
    n: Vec<u8>,
    e: Vec<u8>,
}

#[derive(Clone, Debug)]
pub struct SessionInfo {
    pub email: String,
    pub expires_at_ms: i64,
}

#[derive(Deserialize, Default)]
pub struct LoginQuery {
    pub prompt: Option<String>,
}

#[derive(Deserialize, Default)]
pub struct CallbackQuery {
    pub code: Option<String>,
    pub state: Option<String>,
    pub error: Option<String>,
    pub error_description: Option<String>,
}

#[derive(Deserialize)]
struct TokenResponse {
    id_token: Option<String>,
}

#[derive(Deserialize)]
struct JwtHeader {
    alg: String,
    kid: Option<String>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Audience {
    Single(String),
    Multiple(Vec<String>),
}

impl Audience {
    fn contains(&self, expected: &str) -> bool {
        match self {
            Self::Single(value) => value == expected,
            Self::Multiple(values) => values.iter().any(|value| value == expected),
        }
    }
}

#[derive(Deserialize)]
struct IdTokenClaims {
    iss: String,
    aud: Audience,
    sub: String,
    exp: i64,
    #[serde(default)]
    nbf: Option<i64>,
    #[serde(default)]
    nonce: Option<String>,
    #[serde(default)]
    email: Option<String>,
}

#[derive(Deserialize)]
struct JwksDocument {
    keys: Vec<RawJwk>,
}

#[derive(Deserialize)]
struct RawJwk {
    kty: String,
    #[serde(default)]
    kid: Option<String>,
    #[serde(default)]
    alg: Option<String>,
    #[serde(rename = "use", default)]
    key_use: Option<String>,
    #[serde(default)]
    n: Option<String>,
    #[serde(default)]
    e: Option<String>,
}

impl Service {
    pub fn new(db: Db, config: Arc<Config>) -> anyhow::Result<Self> {
        let endpoints = if config.access.enabled {
            Some(config.access.endpoints()?)
        } else {
            None
        };
        let client = config::http_client()
            .build()
            .context("build Access OIDC HTTP client")?;
        Ok(Self {
            inner: Arc::new(Inner {
                db,
                config,
                endpoints,
                client,
                rng: SystemRandom::new(),
                pending: Mutex::new(HashMap::new()),
                jwks: RwLock::new(JwksCache::default()),
            }),
        })
    }

    pub fn is_oidc_enabled(&self) -> bool {
        self.inner.endpoints.is_some()
    }

    pub fn is_web_enabled(&self) -> bool {
        self.inner.endpoints.is_some() || self.inner.config.access.local_dev
    }

    fn random_token(&self) -> Result<String> {
        let mut bytes = [0u8; 32];
        self.inner
            .rng
            .fill(&mut bytes)
            .map_err(|_| Error::Internal(anyhow!("CSPRNG failed")))?;
        Ok(URL_SAFE_NO_PAD.encode(bytes))
    }

    pub fn check_csrf(&self, method: &Method, headers: &HeaderMap) -> Result<()> {
        if matches!(*method, Method::GET | Method::HEAD) {
            return Ok(());
        }
        let requested = headers
            .get("x-cal-request")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v == "1");
        if !requested {
            return Err(Error::Forbidden);
        }
        if let Some(site) = headers.get("sec-fetch-site").and_then(|v| v.to_str().ok())
            && !matches!(site, "same-origin" | "none")
        {
            return Err(Error::Forbidden);
        }
        if let Some(origin) = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok())
            && let Some(ep) = &self.inner.endpoints
            && origin != ep.origin
        {
            return Err(Error::Forbidden);
        }
        Ok(())
    }

    pub async fn verify_session(&self, headers: &HeaderMap) -> Result<Option<SessionInfo>> {
        let now = db::now_ms();
        if self.inner.config.access.local_dev {
            return Ok(Some(SessionInfo {
                email: "local@localhost".into(),
                expires_at_ms: now + 86_400_000,
            }));
        }
        let Some(ep) = &self.inner.endpoints else {
            return Ok(None);
        };
        let Some(raw_token) = cookie_value(headers, session_cookie_name(ep.secure_cookie)) else {
            return Ok(None);
        };
        let token_hash = auth::hash(&raw_token);
        let row: Option<(String, i64)> = self
            .inner
            .db
            .run(move |db| {
                db.read(|conn| {
                    Ok(conn
                        .prepare_cached(
                            "SELECT email, expires_at_ms FROM web_sessions
                             WHERE token_hash = ?1 AND expires_at_ms > ?2",
                        )?
                        .query_row(params![token_hash, now], |row| {
                            Ok((row.get(0)?, row.get(1)?))
                        })
                        .optional()?)
                })
            })
            .await?;
        let Some((email, expires_at_ms)) = row else {
            return Ok(None);
        };
        if !self.inner.config.access.allows_email(&email) {
            return Ok(None);
        }
        Ok(Some(SessionInfo {
            email,
            expires_at_ms,
        }))
    }

    pub async fn authenticate_request(
        &self,
        method: &Method,
        headers: &HeaderMap,
    ) -> Result<Actor> {
        let Some(_) = self.verify_session(headers).await? else {
            return Err(Error::Unauthorized);
        };
        self.check_csrf(method, headers)?;
        Ok(Actor::Human)
    }

    pub async fn session_status(&self, headers: &HeaderMap) -> Result<Response> {
        let Some(session) = self.verify_session(headers).await? else {
            return Err(Error::Unauthorized);
        };
        Ok(Json(json!({
            "authenticated": true,
            "email": session.email,
            "expires_at_ms": session.expires_at_ms,
        }))
        .into_response())
    }

    pub fn start_login(&self, query: LoginQuery) -> Result<Response> {
        let Some(ep) = &self.inner.endpoints else {
            return Err(Error::NotFound("endpoint"));
        };
        let flow_token = self.random_token()?;
        let state = self.random_token()?;
        let verifier = self.random_token()?;
        let nonce = self.random_token()?;
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        let now = db::now_ms();
        {
            let mut pending = self
                .inner
                .pending
                .lock()
                .map_err(|_| Error::Internal(anyhow!("OIDC flow mutex poisoned")))?;
            pending.retain(|_, flow| flow.expires_at_ms > now);
            if pending.len() >= MAX_PENDING_FLOWS
                && let Some(oldest) = pending
                    .iter()
                    .min_by_key(|(_, flow)| flow.expires_at_ms)
                    .map(|(k, _)| k.clone())
            {
                pending.remove(&oldest);
            }
            pending.insert(
                auth::hash(&flow_token),
                PendingFlow {
                    state_hash: auth::hash(&state),
                    verifier,
                    nonce: nonce.clone(),
                    expires_at_ms: now + FLOW_TTL_MS,
                },
            );
        }
        let mut authorize = ep.authorization_url.clone();
        {
            let mut pairs = authorize.query_pairs_mut();
            pairs.extend_pairs([
                ("client_id", ep.client_id.as_str()),
                ("redirect_uri", ep.redirect_uri.as_str()),
                ("response_type", "code"),
                ("scope", "openid email profile"),
                ("state", state.as_str()),
                ("nonce", nonce.as_str()),
                ("code_challenge", challenge.as_str()),
                ("code_challenge_method", "S256"),
            ]);
            if query.prompt.as_deref() == Some("login") {
                pairs.append_pair("prompt", "login");
            }
        }
        let mut response = Response::new(axum::body::Body::empty());
        *response.status_mut() = StatusCode::FOUND;
        let headers = response.headers_mut();
        headers.insert(
            header::LOCATION,
            HeaderValue::from_str(authorize.as_str())
                .map_err(|e| Error::Internal(e.into()))?,
        );
        headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        headers.append(
            header::SET_COOKIE,
            build_cookie(
                oidc_cookie_name(ep.secure_cookie),
                &flow_token,
                (FLOW_TTL_MS / 1000) as u64,
                ep.secure_cookie,
            )?,
        );
        Ok(response)
    }

    pub async fn callback(&self, headers: &HeaderMap, query: CallbackQuery) -> Result<Response> {
        let Some(ep) = &self.inner.endpoints else {
            return Err(Error::NotFound("endpoint"));
        };
        if query.error.is_some() {
            return clear_oidc_and_render_error(
                ep.secure_cookie,
                StatusCode::UNAUTHORIZED,
                "Cloudflare Access 授权未完成",
                "登录流程已取消或未通过策略验证，请使用授权邮箱重新登录。",
            );
        }
        let (Some(code), Some(state)) = (
            query.code.filter(|v| !v.is_empty()),
            query.state.filter(|v| !v.is_empty()),
        ) else {
            return clear_oidc_and_render_error(
                ep.secure_cookie,
                StatusCode::BAD_REQUEST,
                "登录回调参数缺失",
                "缺少授权码或状态参数，请重新发起登录。",
            );
        };
        let Some(flow_token) = cookie_value(headers, oidc_cookie_name(ep.secure_cookie)) else {
            return clear_oidc_and_render_error(
                ep.secure_cookie,
                StatusCode::UNAUTHORIZED,
                "登录请求已过期",
                "未找到匹配的本地登录状态 Cookie，请重新发起登录。",
            );
        };
        let flow = {
            let mut pending = self
                .inner
                .pending
                .lock()
                .map_err(|_| Error::Internal(anyhow!("OIDC flow mutex poisoned")))?;
            pending.remove(&auth::hash(&flow_token))
        };
        let now = db::now_ms();
        let Some(flow) = flow.filter(|f| f.expires_at_ms >= now) else {
            return clear_oidc_and_render_error(
                ep.secure_cookie,
                StatusCode::UNAUTHORIZED,
                "登录会话已超时",
                "本次登录引导已超过 10 分钟或已被使用，请重新登录。",
            );
        };
        if !auth::matches_hash(&flow.state_hash, &state) {
            return clear_oidc_and_render_error(
                ep.secure_cookie,
                StatusCode::UNAUTHORIZED,
                "登录状态校验失败",
                "State 参数与当前浏览器会话不一致，已拒绝此次回调。",
            );
        }

        let id_token = match self.exchange_code(ep, &code, &flow.verifier).await {
            Ok(token) => token,
            Err(error) => {
                tracing::warn!(%error, "Access OIDC token exchange failed");
                return clear_oidc_and_render_error(
                    ep.secure_cookie,
                    StatusCode::UNAUTHORIZED,
                    "无法验证 Cloudflare Access 凭据",
                    "授权码兑换失败或已失效，请重新登录。",
                );
            }
        };

        let claims = match self.verify_id_token(ep, &id_token, &flow.nonce).await {
            Ok(claims) => claims,
            Err(error) => {
                tracing::warn!(%error, "Access OIDC ID token verification failed");
                return clear_oidc_and_render_error(
                    ep.secure_cookie,
                    StatusCode::UNAUTHORIZED,
                    "身份令牌校验未通过",
                    "Cloudflare Access 返回的令牌签名或声明无效，请重新登录。",
                );
            }
        };

        let email = claims
            .email
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .unwrap_or("");
        if !self.inner.config.access.allows_email(email) {
            tracing::warn!("rejected unauthorized Access email");
            return clear_oidc_and_render_error(
                ep.secure_cookie,
                StatusCode::FORBIDDEN,
                "当前邮箱未获授权",
                "该账号不在 Cal 允许访问的邮箱列表中。",
            );
        }

        let session_token = self.random_token()?;
        let token_hash = auth::hash(&session_token);
        let email_owned = email.to_ascii_lowercase();
        let sub = claims.sub.trim().to_owned();
        let created_at_ms = db::now_ms();
        let expires_at_ms = created_at_ms + (ep.session_ttl_secs as i64) * 1000;
        self.inner
            .db
            .run(move |db| {
                db.write(|tx| {
                    tx.execute(
                        "DELETE FROM web_sessions WHERE expires_at_ms <= ?1",
                        [created_at_ms],
                    )?;
                    tx.execute(
                        "INSERT INTO web_sessions (token_hash, email, sub, created_at_ms, expires_at_ms, last_seen_ms)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?4)",
                        params![token_hash, email_owned, sub, created_at_ms, expires_at_ms],
                    )?;
                    Ok(())
                })
            })
            .await?;

        let mut response = Response::new(axum::body::Body::empty());
        *response.status_mut() = StatusCode::FOUND;
        let resp_headers = response.headers_mut();
        resp_headers.insert(header::LOCATION, HeaderValue::from_static("/"));
        resp_headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        resp_headers.append(
            header::SET_COOKIE,
            build_cookie(
                session_cookie_name(ep.secure_cookie),
                &session_token,
                ep.session_ttl_secs,
                ep.secure_cookie,
            )?,
        );
        resp_headers.append(
            header::SET_COOKIE,
            build_cookie(oidc_cookie_name(ep.secure_cookie), "", 0, ep.secure_cookie)?,
        );
        resp_headers.append(
            header::SET_COOKIE,
            build_cookie(reauth_cookie_name(ep.secure_cookie), "", 0, ep.secure_cookie)?,
        );
        Ok(response)
    }

    pub async fn logout(&self, headers: &HeaderMap) -> Result<Response> {
        if !self.is_web_enabled() {
            return Err(Error::NotFound("endpoint"));
        }
        self.check_csrf(&Method::POST, headers)?;
        let Some(ep) = &self.inner.endpoints else {
            return Ok(Json(json!({
                "ok": true,
                "relogin_url": null,
                "cf_logout_url": null,
            }))
            .into_response());
        };
        if let Some(raw_token) = cookie_value(headers, session_cookie_name(ep.secure_cookie)) {
            let token_hash = auth::hash(&raw_token);
            self.inner
                .db
                .run(move |db| {
                    db.write(|tx| {
                        tx.execute(
                            "DELETE FROM web_sessions WHERE token_hash = ?1",
                            [token_hash],
                        )?;
                        Ok(())
                    })
                })
                .await?;
        }
        let body = Json(json!({
            "ok": true,
            "relogin_url": "/auth/login?prompt=login",
            "cf_logout_url": ep.logout_url.as_ref().map(url::Url::as_str),
        }));
        let mut response = body.into_response();
        let resp_headers = response.headers_mut();
        resp_headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        resp_headers.append(
            header::SET_COOKIE,
            build_cookie(
                session_cookie_name(ep.secure_cookie),
                "",
                0,
                ep.secure_cookie,
            )?,
        );
        resp_headers.append(
            header::SET_COOKIE,
            build_cookie(oidc_cookie_name(ep.secure_cookie), "", 0, ep.secure_cookie)?,
        );
        resp_headers.append(
            header::SET_COOKIE,
            build_cookie(
                reauth_cookie_name(ep.secure_cookie),
                "1",
                ep.session_ttl_secs,
                ep.secure_cookie,
            )?,
        );
        Ok(response)
    }

    async fn exchange_code(
        &self,
        ep: &AccessEndpoints,
        code: &str,
        verifier: &str,
    ) -> anyhow::Result<String> {
        let reply = self
            .inner
            .client
            .post(ep.token_url.clone())
            .form(&[
                ("grant_type", "authorization_code"),
                ("client_id", ep.client_id.as_str()),
                ("client_secret", ep.client_secret.as_str()),
                ("code", code),
                ("code_verifier", verifier),
                ("redirect_uri", ep.redirect_uri.as_str()),
            ])
            .send()
            .await
            .map_err(|e| e.without_url())
            .context("request Access OIDC token")?;
        ensure!(
            reply.status().is_success(),
            "Access OIDC token endpoint returned HTTP {}",
            reply.status()
        );
        let body: TokenResponse = reply
            .json()
            .await
            .map_err(|e| e.without_url())
            .context("decode Access OIDC token reply")?;
        body.id_token
            .filter(|v| !v.is_empty())
            .context("Access OIDC reply missing id_token")
    }

    async fn verify_id_token(
        &self,
        ep: &AccessEndpoints,
        id_token: &str,
        expected_nonce: &str,
    ) -> anyhow::Result<IdTokenClaims> {
        let mut parts = id_token.split('.');
        let (Some(header_b64), Some(payload_b64), Some(sig_b64), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            bail!("malformed JWT structure");
        };
        let header_bytes = URL_SAFE_NO_PAD
            .decode(header_b64)
            .context("decode JWT header")?;
        let header: JwtHeader =
            serde_json::from_slice(&header_bytes).context("parse JWT header")?;
        ensure!(header.alg == "RS256", "unsupported JWT alg {}", header.alg);
        let signature = URL_SAFE_NO_PAD
            .decode(sig_b64)
            .context("decode JWT signature")?;
        let signing_input = format!("{header_b64}.{payload_b64}");

        let keys = self.signing_keys(ep, header.kid.as_deref()).await?;
        let verified = keys.iter().any(|key| {
            RsaPublicKeyComponents {
                n: key.n.as_slice(),
                e: key.e.as_slice(),
            }
            .verify(
                &RSA_PKCS1_2048_8192_SHA256,
                signing_input.as_bytes(),
                &signature,
            )
            .is_ok()
        });
        ensure!(verified, "JWT signature verification failed");

        let payload_bytes = URL_SAFE_NO_PAD
            .decode(payload_b64)
            .context("decode JWT payload")?;
        let claims: IdTokenClaims =
            serde_json::from_slice(&payload_bytes).context("parse JWT claims")?;
        ensure!(claims.iss == ep.issuer, "JWT issuer mismatch");
        ensure!(claims.aud.contains(&ep.client_id), "JWT audience mismatch");
        ensure!(!claims.sub.trim().is_empty(), "JWT subject is empty");

        let now = db::now_ms();
        let exp_ms = claims.exp.saturating_mul(1000);
        ensure!(exp_ms.saturating_add(CLOCK_SKEW_MS) > now, "JWT has expired");
        if let Some(nbf) = claims.nbf {
            let nbf_ms = nbf.saturating_mul(1000);
            ensure!(
                nbf_ms.saturating_sub(CLOCK_SKEW_MS) <= now,
                "JWT is not yet valid"
            );
        }
        let Some(nonce) = claims.nonce.as_deref() else {
            bail!("JWT missing nonce claim");
        };
        ensure!(
            auth::matches_hash(&auth::hash(expected_nonce), nonce),
            "JWT nonce mismatch"
        );
        Ok(claims)
    }

    async fn signing_keys(
        &self,
        ep: &AccessEndpoints,
        wanted_kid: Option<&str>,
    ) -> anyhow::Result<Vec<JwkKey>> {
        let now = db::now_ms();
        {
            let cache = self.inner.jwks.read().await;
            if !cache.keys.is_empty() && now - cache.fetched_at_ms < JWKS_TTL_MS {
                let matched = match wanted_kid {
                    Some(kid) => cache
                        .keys
                        .iter()
                        .filter(|k| k.kid.as_deref() == Some(kid))
                        .cloned()
                        .collect::<Vec<_>>(),
                    None => cache.keys.clone(),
                };
                if !matched.is_empty() || now - cache.fetched_at_ms < JWKS_MIN_REFRESH_MS {
                    ensure!(!matched.is_empty(), "no matching JWK found for kid");
                    return Ok(matched);
                }
            }
        }
        let mut cache = self.inner.jwks.write().await;
        if !cache.keys.is_empty() && now - cache.fetched_at_ms < JWKS_MIN_REFRESH_MS {
            let matched = filter_keys(&cache.keys, wanted_kid);
            ensure!(!matched.is_empty(), "no matching JWK found for kid");
            return Ok(matched);
        }
        let reply = self
            .inner
            .client
            .get(ep.jwks_url.clone())
            .send()
            .await
            .map_err(|e| e.without_url())
            .context("fetch Access OIDC JWKS")?;
        ensure!(
            reply.status().is_success(),
            "Access OIDC JWKS returned HTTP {}",
            reply.status()
        );
        let doc: JwksDocument = reply
            .json()
            .await
            .map_err(|e| e.without_url())
            .context("decode Access OIDC JWKS")?;
        let mut parsed = Vec::new();
        for raw in doc.keys {
            if raw.kty != "RSA" {
                continue;
            }
            if raw.key_use.as_deref().is_some_and(|u| u != "sig") {
                continue;
            }
            if raw.alg.as_deref().is_some_and(|a| a != "RS256") {
                continue;
            }
            let (Some(n_b64), Some(e_b64)) = (raw.n, raw.e) else {
                continue;
            };
            let (Ok(n), Ok(e)) = (URL_SAFE_NO_PAD.decode(n_b64), URL_SAFE_NO_PAD.decode(e_b64))
            else {
                continue;
            };
            let n = trim_leading_zeros(&n);
            let e = trim_leading_zeros(&e);
            if n.len() >= 256 && !e.is_empty() {
                parsed.push(JwkKey {
                    kid: raw.kid,
                    n,
                    e,
                });
            }
        }
        ensure!(!parsed.is_empty(), "Access OIDC JWKS contained no usable RSA keys");
        cache.keys = parsed;
        cache.fetched_at_ms = now;
        let matched = filter_keys(&cache.keys, wanted_kid);
        ensure!(!matched.is_empty(), "no matching JWK found for kid");
        Ok(matched)
    }
}

fn filter_keys(keys: &[JwkKey], wanted_kid: Option<&str>) -> Vec<JwkKey> {
    match wanted_kid {
        Some(kid) => keys
            .iter()
            .filter(|k| k.kid.as_deref() == Some(kid))
            .cloned()
            .collect(),
        None => keys.to_vec(),
    }
}

fn trim_leading_zeros(bytes: &[u8]) -> Vec<u8> {
    let start = bytes.iter().position(|&b| b != 0).unwrap_or(bytes.len());
    bytes[start..].to_vec()
}

pub fn session_cookie_name(secure: bool) -> &'static str {
    if secure {
        "__Host-aumn_cal_session"
    } else {
        "aumn_cal_session"
    }
}

pub fn oidc_cookie_name(secure: bool) -> &'static str {
    if secure {
        "__Host-aumn_cal_oidc"
    } else {
        "aumn_cal_oidc"
    }
}

pub fn reauth_cookie_name(secure: bool) -> &'static str {
    if secure {
        "__Host-aumn_cal_reauth"
    } else {
        "aumn_cal_reauth"
    }
}

impl Service {
    pub fn login_redirect_path(&self, headers: &HeaderMap) -> &'static str {
        let needs_prompt = self
            .inner
            .endpoints
            .as_ref()
            .and_then(|ep| cookie_value(headers, reauth_cookie_name(ep.secure_cookie)))
            .is_some();
        if needs_prompt {
            "/auth/login?prompt=login"
        } else {
            "/auth/login"
        }
    }
}

fn cookie_value(headers: &HeaderMap, name: &str) -> Option<String> {
    for value in headers.get_all(header::COOKIE) {
        let Ok(raw) = value.to_str() else {
            continue;
        };
        for part in raw.split(';') {
            let Some((k, v)) = part.trim().split_once('=') else {
                continue;
            };
            let v = v.trim();
            if k.trim() == name
                && !v.is_empty()
                && v.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
            {
                return Some(v.to_owned());
            }
        }
    }
    None
}

fn build_cookie(
    name: &str,
    value: &str,
    max_age_secs: u64,
    secure: bool,
) -> Result<HeaderValue> {
    let text = format!(
        "{name}={value}; Path=/; Max-Age={max_age_secs}; HttpOnly; SameSite=Lax{}",
        if secure { "; Secure" } else { "" }
    );
    HeaderValue::from_str(&text).map_err(|e| Error::Internal(e.into()))
}

fn clear_oidc_and_render_error(
    secure: bool,
    status: StatusCode,
    title: &str,
    detail: &str,
) -> Result<Response> {
    let html = format!(
        r#"<!doctype html><html lang="zh-CN"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><title>{title} · Cal</title><style>body{{margin:0;min-height:100vh;display:grid;place-items:center;padding:24px;background:#f5f1e9;color:#23211d;font:14px/1.5 -apple-system,BlinkMacSystemFont,"PingFang SC",sans-serif}}.card{{max-width:360px;width:100%;padding:28px 26px;border:1px solid #e7e0d3;border-radius:20px;background:#fffdf9;box-shadow:0 12px 36px #3a2f1f1a;text-align:center}}h1{{margin:0 0 8px;font-size:20px}}p{{margin:0 0 20px;color:#8b8478;font-size:13px}}a{{display:inline-block;padding:10px 18px;border-radius:9px;background:#c0462f;color:#fff;font-weight:600;text-decoration:none}}a:hover{{background:#a63a26}}</style></head><body><main class="card"><h1>{title}</h1><p>{detail}</p><a href="/auth/login?prompt=login">使用 Cloudflare Access 重新登录</a></main></body></html>"#
    );
    let mut response = Response::new(axum::body::Body::from(html));
    *response.status_mut() = status;
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(ERROR_CSP),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.append(
        header::SET_COOKIE,
        build_cookie(oidc_cookie_name(secure), "", 0, secure)?,
    );
    Ok(response)
}
