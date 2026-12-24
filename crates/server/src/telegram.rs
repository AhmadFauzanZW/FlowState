use super::*;
use reqwest::{Client, Url};
use std::time::Duration;

pub(super) const TEAM: &str = "team";
pub(super) const ADMIN: &str = "admin";
const MAX_ATTEMPTS: i32 = 8;
const API_TIMEOUT: Duration = Duration::from_secs(15);

pub(super) struct TelegramConfig {
    bot_token: String,
    team_chat: Option<String>,
    admin_chat: Option<String>,
    public_url: Option<String>,
    client: Client,
}

impl TelegramConfig {
    pub(super) fn enabled(&self, stream: &str) -> bool {
        self.chat(stream).is_some()
    }

    fn chat(&self, stream: &str) -> Option<&str> {
        match stream {
            TEAM => self.team_chat.as_deref(),
            ADMIN => self.admin_chat.as_deref(),
            _ => None,
        }
    }
}

fn env_nonempty(name: &str) -> std::result::Result<Option<String>, &'static str> {
    match std::env::var(name) {
        Ok(value) => {
            let value = value.trim();
            if value.is_empty() {
                Ok(None)
            } else {
                Ok(Some(value.to_owned()))
            }
        }
        Err(std::env::VarError::NotPresent) => Ok(None),
        Err(std::env::VarError::NotUnicode(_)) => Err("invalid Telegram configuration"),
    }
}

fn clean_identifier(value: &str, max: usize) -> bool {
    !value.is_empty()
        && value.len() <= max
        && !value.chars().any(|c| c.is_control() || c.is_whitespace())
}

pub(super) fn config_from_env() -> std::result::Result<Option<TelegramConfig>, &'static str> {
    let token = env_nonempty("TELEGRAM_BOT_TOKEN")?;
    let team = env_nonempty("TELEGRAM_TEAM_CHAT_ID")?;
    let admin = env_nonempty("TELEGRAM_ADMIN_CHAT_ID")?;
    let public = env_nonempty("FORGE_PUBLIC_URL")?;

    if token.as_deref().is_some_and(|value| !clean_identifier(value, 256)) {
        return Err("invalid TELEGRAM_BOT_TOKEN configuration");
    }
    for chat in [team.as_deref(), admin.as_deref()].into_iter().flatten() {
        if !clean_identifier(chat, 128) {
            return Err("invalid Telegram chat ID configuration");
        }
    }

    let public_url = match public {
        None => None,
        Some(raw) => {
            let url = Url::parse(&raw).map_err(|_| "invalid FORGE_PUBLIC_URL configuration")?;
            let loopback = matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"));
            if !(url.scheme() == "https" || (url.scheme() == "http" && loopback))
                || !url.username().is_empty()
                || url.password().is_some()
                || url.query().is_some()
                || url.fragment().is_some()
                || url.path() != "/"
            {
                return Err("invalid FORGE_PUBLIC_URL configuration");
            }
            Some(url.as_str().trim_end_matches('/').to_owned())
        }
    };

    let Some(bot_token) = token else {
        // A chat ID without a bot token leaves both streams disabled; treat as unconfigured.
        return Ok(None);
    };
    if team.is_none() && admin.is_none() {
        // Partial configuration disables each stream independently; nothing to run yet.
        return Ok(None);
    }

    let client = Client::builder()
        .timeout(API_TIMEOUT)
        .connect_timeout(Duration::from_secs(5))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|_| "failed to initialize Telegram HTTP client")?;

    Ok(Some(TelegramConfig { bot_token, team_chat: team, admin_chat: admin, public_url, client }))
}

pub(super) async fn enqueue<'e>(
    executor: impl sqlx::PgExecutor<'e>,
    app: &App,
    stream: &'static str,
    event: &'static str,
    payload: Value,
    dedupe_key: Option<String>,
) -> Result<()> {
    let Some(config) = app.telegram.as_ref() else { return Ok(()); };
    if !config.enabled(stream) {
        return Ok(());
    }
    if let Some(key) = dedupe_key {
        sqlx::query(
            "INSERT INTO telegram_outbox(stream,event_kind,payload,dedupe_key)
             SELECT $1,$2,$3,$4
             WHERE NOT EXISTS (
                 SELECT 1 FROM telegram_outbox
                 WHERE stream=$1 AND dedupe_key=$4 AND created_at > statement_timestamp() - interval '10 minutes'
             )",
        )
        .bind(stream)
        .bind(event)
        .bind(sqlx::types::Json(payload))
        .bind(key)
        .execute(executor)
        .await?;
    } else {
        sqlx::query("INSERT INTO telegram_outbox(stream,event_kind,payload) VALUES($1,$2,$3)")
            .bind(stream)
            .bind(event)
            .bind(sqlx::types::Json(payload))
            .execute(executor)
            .await?;
    }
    Ok(())
}

/// Best-effort enqueue for paths that must never fail the caller's request.
pub(super) async fn try_enqueue(
    app: &App,
    stream: &'static str,
    event: &'static str,
    payload: Value,
    dedupe_key: Option<String>,
) {
    if enqueue(&app.db, app, stream, event, payload, dedupe_key).await.is_err() {
        eprintln!("{}", json!({"event":"telegram_enqueue_failed","event_kind":event}));
    }
}

fn clean_field(value: &str, max: usize) -> String {
    value
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>()
        .trim()
        .chars()
        .take(max)
        .collect()
}

fn text(payload: &Value, key: &str, max: usize) -> String {
    payload
        .get(key)
        .and_then(Value::as_str)
        .map(|value| clean_field(value, max))
        .unwrap_or_default()
}

fn number(payload: &Value, key: &str) -> String {
    payload
        .get(key)
        .and_then(Value::as_i64)
        .map(|value| value.to_string())
        .unwrap_or_else(|| "?".to_owned())
}

fn render(config: &TelegramConfig, event: &str, payload: &Value) -> Option<String> {
    let actor = text(payload, "actor", 80);
    let repo = text(payload, "repo", 140);
    let mut line = match event {
        "push" => format!(
            "Push ke {repo} ({}) oleh @{actor}",
            text(payload, "branch", 128)
        ),
        "pr_opened" => format!(
            "Pull request #{} dibuka di {repo} oleh @{actor}: \"{}\" ({} → {})",
            number(payload, "number"),
            text(payload, "title", 256),
            text(payload, "source", 128),
            text(payload, "target", 128)
        ),
        "pr_merged" => format!(
            "Pull request #{} digabung ke {} di {repo} oleh @{actor}: \"{}\"",
            number(payload, "number"),
            text(payload, "target", 128),
            text(payload, "title", 256)
        ),
        "pr_approval" => format!(
            "Approval untuk PR #{} di {repo} ditambahkan oleh @{actor}: \"{}\"",
            number(payload, "number"),
            text(payload, "title", 256)
        ),
        "merge_blocked" => {
            let raw_reason = text(payload, "reason", 40);
            let reason = match raw_reason.as_str() {
                "conflict" => "konflik",
                "missing_approval" => "approval belum cukup",
                other => other,
            };
            format!(
                "Merge PR #{} (\"{}\") di {repo} tertahan: {reason}",
                number(payload, "number"),
                text(payload, "title", 256)
            )
        }
        "repo_created" => format!("Repository {repo} dibuat oleh @{actor}"),
        "collaborator_invited" => format!(
            "@{actor} mengundang @{} sebagai {} di {repo}",
            text(payload, "username", 80),
            text(payload, "role", 20)
        ),
        "collaborator_accepted" => {
            format!("@{actor} menerima undangan kolaborator di {repo}")
        }
        "collaborator_revoked" => format!(
            "@{actor} mencabut kolaborator @{} dari {repo}",
            text(payload, "username", 80)
        ),
        "account_invite_created" => format!(
            "@{actor} membuat undangan akun untuk @{}",
            text(payload, "username", 80)
        ),
        "account_invite_redeemed" => {
            format!("Akun @{} diaktifkan lewat undangan", text(payload, "username", 80))
        }
        "self_registered" => {
            format!("Akun baru @{} mendaftar sendiri", text(payload, "username", 80))
        }
        "token_created" => {
            let scopes = payload
                .get("scopes")
                .and_then(Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .filter_map(Value::as_str)
                        .map(|scope| clean_field(scope, 32))
                        .collect::<Vec<_>>()
                        .join(", ")
                })
                .unwrap_or_default();
            format!(
                "@{actor} membuat token CLI \"{}\" ({scopes})",
                text(payload, "name", 80)
            )
        }
        "token_revoked" => format!(
            "@{actor} mencabut token CLI \"{}\"",
            text(payload, "name", 80)
        ),
        _ => return None,
    };
    if line.trim().is_empty() {
        return None;
    }
    if let Some(url) = &config.public_url {
        line.push('\n');
        line.push_str(url);
    }
    Some(line)
}

async fn mark_failed(app: &App, id: i64, attempts: i32, stream: &str, reason: &str) {
    let _ = sqlx::query(
        "UPDATE telegram_outbox SET failed_at=statement_timestamp(), last_error=$2 WHERE id=$1",
    )
    .bind(id)
    .bind(reason)
    .execute(&app.db)
    .await;
    eprintln!(
        "{}",
        json!({"event":"telegram_send_failed","outbox_id":id,"stream":stream,"attempts":attempts,"reason":reason})
    );
}

async fn record_failure(app: &App, id: i64, stream: &str, attempt: i32, reason: &str) {
    if attempt >= MAX_ATTEMPTS {
        mark_failed(app, id, attempt, stream, reason).await;
        return;
    }
    let delay = (30i32.saturating_mul(1i32 << (attempt - 1).clamp(0, 7))).min(3600) as f64;
    let _ = sqlx::query(
        "UPDATE telegram_outbox SET last_error=$2, next_attempt_at=statement_timestamp()+make_interval(secs => $3::double precision) WHERE id=$1",
    )
    .bind(id)
    .bind(reason)
    .bind(delay)
    .execute(&app.db)
    .await;
    eprintln!(
        "{}",
        json!({"event":"telegram_retry_scheduled","outbox_id":id,"stream":stream,"attempts":attempt,"reason":reason})
    );
}

async fn process_one(app: &App, config: &TelegramConfig) -> Result<bool> {
    let claimed: Option<(i64, String, String, Value, i32)> = {
        let mut tx = app.db.begin().await?;
        let row = sqlx::query_as(
            "SELECT id,stream,event_kind,payload,attempts FROM telegram_outbox
             WHERE failed_at IS NULL AND next_attempt_at <= statement_timestamp()
             ORDER BY id LIMIT 1 FOR UPDATE SKIP LOCKED",
        )
        .fetch_optional(&mut *tx)
        .await?;
        if let Some((id, _, _, _, _)) = &row {
            sqlx::query(
                "UPDATE telegram_outbox SET attempts=attempts+1, next_attempt_at=statement_timestamp()+interval '5 minutes' WHERE id=$1",
            )
            .bind(id)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        row
    };
    let Some((id, stream, event, payload, previous_attempts)) = claimed else {
        return Ok(false);
    };
    let attempt = previous_attempts + 1;

    let Some(chat) = config.chat(&stream) else {
        mark_failed(app, id, attempt, &stream, "stream_disabled").await;
        return Ok(true);
    };
    let Some(message) = render(config, &event, &payload) else {
        mark_failed(app, id, attempt, &stream, "unknown_event").await;
        return Ok(true);
    };

    let url = format!("https://api.telegram.org/bot{}/sendMessage", config.bot_token);
    let response = config
        .client
        .post(url)
        .json(&json!({"chat_id": chat, "text": message, "disable_web_page_preview": true}))
        .send()
        .await;

    match response {
        Ok(response) if response.status().is_success() => {
            sqlx::query("DELETE FROM telegram_outbox WHERE id=$1")
                .bind(id)
                .execute(&app.db)
                .await?;
        }
        Ok(response) if response.status().as_u16() == 429 => {
            let retry_after = response
                .json::<Value>()
                .await
                .ok()
                .and_then(|body| body["parameters"]["retry_after"].as_u64())
                .unwrap_or(5)
                .clamp(1, 3600) as f64;
            let _ = sqlx::query(
                "UPDATE telegram_outbox SET last_error='http_429', next_attempt_at=statement_timestamp()+make_interval(secs => $2::double precision) WHERE id=$1",
            )
            .bind(id)
            .bind(retry_after)
            .execute(&app.db)
            .await;
            eprintln!(
                "{}",
                json!({"event":"telegram_rate_limited","outbox_id":id,"stream":stream,"retry_after":retry_after})
            );
        }
        Ok(response) => {
            record_failure(app, id, &stream, attempt, &format!("http_{}", response.status().as_u16()))
                .await;
        }
        Err(_) => {
            // reqwest errors embed the request URL (which contains the bot token); never log them.
            record_failure(app, id, &stream, attempt, "network").await;
        }
    }
    Ok(true)
}

pub(super) fn spawn_worker(app: App) {
    let Some(config) = app.telegram.as_ref().cloned() else {
        return;
    };
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(Duration::from_secs(2));
        let mut ticks: u32 = 0;
        loop {
            ticker.tick().await;
            ticks = ticks.wrapping_add(1);
            for _ in 0..8 {
                match process_one(&app, &config).await {
                    Ok(true) => {}
                    Ok(false) => break,
                    Err(_) => {
                        eprintln!("{}", json!({"event":"telegram_worker_error"}));
                        break;
                    }
                }
            }
            if ticks % 30 == 0 {
                let _ = sqlx::query(
                    "DELETE FROM telegram_outbox WHERE failed_at IS NOT NULL AND failed_at < statement_timestamp() - interval '7 days'",
                )
                .execute(&app.db)
                .await;
            }
        }
    });
}
