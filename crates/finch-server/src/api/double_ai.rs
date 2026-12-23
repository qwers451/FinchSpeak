//! One OpenAI-compatible provider per server. Only the admin API accepts credentials.
//! The encrypted credential is bound to its exact endpoint. Redirects are never followed.
use axum::{Json, extract::State, http::header, response::IntoResponse};
use reqwest::{Url, redirect::Policy};
use ring::{aead, hmac, rand::{SecureRandom, SystemRandom}};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::SqlitePool;
use std::{sync::OnceLock, time::Duration};
use tokio::sync::Semaphore;
use crate::{error::ServerError, music::queue::now_ms, permissions::{Permission, require}};
use super::auth::{ArcSharedState, AuthUser};

pub(crate) struct Provider {
    pool: SqlitePool,
    key: aead::LessSafeKey,
    slots: Semaphore,
}

#[derive(sqlx::FromRow)]
struct Config {
    endpoint: String,
    model: String,
    secret: Vec<u8>,
    daily_limit: i64,
}

#[derive(Deserialize)]
pub(crate) struct Request {
    action: String,
    #[serde(default)]
    endpoint: String,
    #[serde(default)]
    model: String,
    #[serde(default)]
    key: String,
    #[serde(default)]
    limit: i64,
}

fn bad(msg: &str) -> ServerError { ServerError::BadRequest(msg.into()) }
fn day() -> i64 { (now_ms() / 86_400_000) as i64 }

fn endpoint(input: &str) -> Result<String, ServerError> {
    let base = input.trim().trim_end_matches('/');
    let url = Url::parse(base).map_err(|_| bad("Invalid API address"))?;
    let local = matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
    if base.len() > 400 || url.host().is_none() || url.password().is_some() || !url.username().is_empty()
        || url.query().is_some() || url.fragment().is_some() || (url.scheme() != "https" && !(local && url.scheme() == "http")) {
        return Err(bad("Use HTTPS or a local API address"));
    }
    Ok(url.as_str().trim_end_matches('/').trim_end_matches("/chat/completions").to_string())
}

// Native roots are only added to requests for GigaChat's exact HTTPS origin.
// Keep the existing WebPKI trust policy for every other provider. Redirects
// remain disabled even when an operator explicitly opts out of verification.
fn is_gigachat_origin(endpoint: &str) -> bool {
    Url::parse(endpoint).is_ok_and(|url| {
        url.scheme() == "https"
            && url.host_str() == Some("api.giga.chat")
            && url.port_or_known_default() == Some(443)
            && url.username().is_empty()
            && url.password().is_none()
    })
}

fn gigachat_roots() -> &'static [reqwest::Certificate] {
    static ROOTS: OnceLock<Vec<reqwest::Certificate>> = OnceLock::new();
    ROOTS.get_or_init(|| {
        let native = rustls_native_certs::load_native_certs();
        if !native.errors.is_empty() {
            tracing::warn!("Some native CA certificates could not be loaded for GigaChat");
        }
        let mut validated = rustls::RootCertStore::empty();
        native.certs.into_iter().filter_map(|der| {
            if validated.add(der.clone()).is_err() {
                return None;
            }
            reqwest::Certificate::from_der(der.as_ref()).ok()
        }).collect()
    })
}

// Deliberately restricted to the exact GigaChat origin, never enabled by default.
fn gigachat_insecure_tls(endpoint: &str, opt_in: bool) -> bool {
    opt_in && is_gigachat_origin(endpoint)
}

fn provider_client(endpoint: &str) -> Result<reqwest::Client, ServerError> {
    let mut builder = reqwest::Client::builder()
        .redirect(Policy::none())
        .timeout(Duration::from_secs(10));
    let opt_in = matches!(std::env::var("FINCH_GIGACHAT_INSECURE_TLS").as_deref(), Ok("1"));
    if gigachat_insecure_tls(endpoint, opt_in) {
        // Explicit operator opt-in. TLS still encrypts the connection, but
        // an active network attacker could impersonate the provider.
        static WARNED: std::sync::Once = std::sync::Once::new();
        WARNED.call_once(|| {
            tracing::warn!("GigaChat TLS certificate verification disabled by operator; API tokens and game text may be exposed to an active network attacker");
        });
        builder = builder.danger_accept_invalid_certs(true);
    } else if is_gigachat_origin(endpoint) {
        // System roots (or the operator's SSL_CERT_FILE/SSL_CERT_DIR) can
        // include the official Russian CA. WebPKI roots remain available.
        for cert in gigachat_roots() {
            builder = builder.add_root_certificate(cert.clone());
        }
    }
    builder.build().map_err(|_| bad("AI unavailable"))
}

impl Provider {
    pub(crate) fn new(pool: SqlitePool, secret: &str) -> Self {
        let material = hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, secret.as_bytes()), b"finchspeak/double/provider/v1");
        let key = aead::UnboundKey::new(&aead::AES_256_GCM, material.as_ref()).expect("32-byte key");
        Self { pool, key: aead::LessSafeKey::new(key), slots: Semaphore::new(12) }
    }

    fn seal(&self, text: &str, host: &str) -> Result<Vec<u8>, ServerError> {
        let mut nonce = [0; 12];
        SystemRandom::new().fill(&mut nonce).map_err(|_| bad("Key unavailable"))?;
        let mut buf = text.as_bytes().to_vec();
        self.key.seal_in_place_append_tag(aead::Nonce::assume_unique_for_key(nonce),
            aead::Aad::from(host.as_bytes()), &mut buf).map_err(|_| bad("Key unavailable"))?;
        buf.extend_from_slice(&nonce);
        Ok(buf)
    }

    fn open(&self, cfg: &Config) -> Result<String, ServerError> {
        let mut bytes = cfg.secret.clone();
        let n = bytes.len().checked_sub(12).ok_or_else(|| bad("Re-enter the API key"))?;
        let nonce = aead::Nonce::try_assume_unique_for_key(&bytes[n..]).map_err(|_| bad("Re-enter the API key"))?;
        let key = self.key.open_in_place(nonce, aead::Aad::from(cfg.endpoint.as_bytes()), &mut bytes[..n])
            .map_err(|_| bad("Re-enter the API key"))?;
        String::from_utf8(key.to_vec()).map_err(|_| bad("Re-enter the API key"))
    }

    async fn config(&self) -> Result<Option<Config>, ServerError> {
        Ok(sqlx::query_as("SELECT * FROM double_provider WHERE id=1").fetch_optional(&self.pool).await?)
    }

    pub(crate) async fn available(&self) -> Result<(), ServerError> {
        let cfg = self.config().await?.ok_or_else(|| bad("Ask an administrator to connect the AI provider"))?;
        if self.used().await? >= cfg.daily_limit { return Err(bad("Daily AI limit reached")); }
        Ok(())
    }

    async fn used(&self) -> Result<i64, ServerError> {
        Ok(sqlx::query_scalar("SELECT calls FROM double_usage WHERE day=?")
            .bind(day()).fetch_optional(&self.pool).await?.unwrap_or(0))
    }

    // A single atomic reservation across concurrent games, previews and connection tests.
    async fn reserve(&self, limit: i64) -> Result<(), ServerError> {
        let rows = sqlx::query("INSERT INTO double_usage(day,calls) VALUES(?,1)
            ON CONFLICT(day) DO UPDATE SET calls=calls+1 WHERE calls < ?")
            .bind(day()).bind(limit).execute(&self.pool).await?.rows_affected();
        if rows == 0 { return Err(bad("Daily AI limit reached")); }
        Ok(())
    }

    pub(crate) async fn answer(&self, messages: Value) -> Result<String, ServerError> {
        let config = self.config().await?.ok_or_else(|| bad("AI unavailable"))?;
        self.request(&config, messages).await
    }

    async fn request(&self, cfg: &Config, messages: Value) -> Result<String, ServerError> {
        let _permit = self.slots.try_acquire().map_err(|_| bad("AI busy"))?;
        let key = self.open(cfg)?;
        let client = provider_client(&cfg.endpoint)?;
        self.reserve(cfg.daily_limit).await?;
        let mut builder = client.post(format!("{}/chat/completions", cfg.endpoint));
        if !key.is_empty() { builder = builder.bearer_auth(&key); }
        let mut res = builder.json(&json!({"model": cfg.model, "messages": messages, "max_tokens": 100, "stream": false}))
            .send().await.map_err(|_| bad("AI provider unreachable"))?;
        if !res.status().is_success() { return Err(bad("AI provider rejected request")); }
        let mut data = Vec::new();
        while let Some(chunk) = res.chunk().await.map_err(|_| bad("AI response error"))? {
            if data.len() + chunk.len() > 65536 { return Err(bad("AI response too large")); }
            data.extend_from_slice(&chunk);
        }
        let json: Value = serde_json::from_slice(&data).map_err(|_| bad("AI response error"))?;
        let answer = json["choices"][0]["message"]["content"].as_str().unwrap_or_default().trim();
        if answer.is_empty() || (!key.is_empty() && answer.contains(&key)) { return Err(bad("AI response error")); }
        Ok(answer.chars().take(160).collect())
    }
}

pub(crate) async fn admin(auth: AuthUser, State(state): State<ArcSharedState>, Json(req): Json<Request>)
    -> Result<impl IntoResponse, ServerError>
{
    require(&auth, Permission::ManageServer)?;
    state.sessions.allow_action(auth.user_id, "double_config", 20, Duration::from_secs(60)).map_err(ServerError::TooManyRequests)?;
    let provider = state.sessions.doubles.get().ok_or_else(|| bad("AI unavailable"))?;
    let mut cfg = provider.config().await?;
    match req.action.as_str() {
        "status" => {}
        "clear" => {
            sqlx::query("DELETE FROM double_provider").execute(&state.pool).await?;
            cfg = None;
        }
        "save" | "test" => {
            let endpoint = endpoint(&req.endpoint)?;
            let model = req.model.trim().to_string();
            if model.is_empty() || model.len() > 160 || req.key.len() > 4096 || !(1..=100_000).contains(&req.limit) {
                return Err(bad("Check the model and daily limit"));
            }
            let secret = if req.key.is_empty() && cfg.as_ref().is_some_and(|c| c.endpoint == endpoint) {
                cfg.as_ref().unwrap().secret.clone()
            } else {
                if req.key.trim().is_empty() && !endpoint.starts_with("http://") { return Err(bad("Re-enter the API key")); }
                provider.seal(req.key.trim(), &endpoint)?
            };
            let candidate = Config { model, endpoint, secret, daily_limit: req.limit };
            if req.action == "test" {
                provider.request(&candidate, json!([{"role":"user","content":"Reply with OK."}])).await?;
            } else {
                sqlx::query("INSERT OR REPLACE INTO double_provider (id,endpoint,model,secret,daily_limit) VALUES(1,?,?,?,?)")
                    .bind(&candidate.endpoint).bind(&candidate.model).bind(&candidate.secret).bind(candidate.daily_limit)
                    .execute(&state.pool).await?;
                cfg = Some(candidate);
            }
        }
        _ => return Err(bad("Invalid action")),
    }
    let data = json!({"configured":cfg.is_some(), "used":provider.used().await?,
        "limit":cfg.as_ref().map_or(500, |c| c.daily_limit),
        "endpoint":cfg.as_ref().map(|c| &c.endpoint), "model":cfg.as_ref().map(|c| &c.model)});
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(data)))
}

#[cfg(test)]
mod tls_tests {
    use super::{gigachat_insecure_tls, is_gigachat_origin};

    #[test]
    fn native_roots_are_scoped_to_exact_gigachat_https_origin() {
        for url in [
            "https://api.giga.chat/v1",
            "https://api.giga.chat:443/api/v1",
        ] {
            assert!(is_gigachat_origin(url), "{url}");
            assert!(!gigachat_insecure_tls(url, false), "{url}");
            assert!(gigachat_insecure_tls(url, true), "{url}");
        }
        for url in [
            "http://api.giga.chat/v1",
            "https://api.giga.chat:9443/v1",
            "https://api.giga.chat.evil.example/v1",
            "https://evil.example/api.giga.chat/v1",
            "https://api.giga.chat@evil.example/v1",
            "https://user@api.giga.chat/v1",
            "https://api.openai.com/v1",
            "https://openrouter.ai/api/v1",
            "http://localhost:11434/v1",
        ] {
            assert!(!is_gigachat_origin(url), "{url}");
            assert!(!gigachat_insecure_tls(url, true), "{url}");
        }
    }
}
