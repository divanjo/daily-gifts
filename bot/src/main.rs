use std::env;
use std::error::Error;
use std::process;
use std::time::Duration;

const DEFAULT_SITE_URL: &str = "https://divanjo.github.io/daily-gifts/";
const TELEGRAM_API: &str = "https://api.telegram.org";

/// Читает переменную окружения. Если она не задана, пуста или содержит
/// недопустимые символы — явно пишет об этом в лог (stderr).
fn read_env(name: &str) -> Option<String> {
    match env::var(name) {
        Ok(value) => {
            let trimmed = value.trim();
            if trimmed.is_empty() {
                eprintln!("[CONFIG] {name}: переменная задана, но пуста");
                None
            } else {
                Some(trimmed.to_string())
            }
        }
        Err(env::VarError::NotPresent) => {
            eprintln!("[CONFIG] {name}: переменная не задана (секрет не подтянулся)");
            None
        }
        Err(env::VarError::NotUnicode(_)) => {
            eprintln!("[CONFIG] {name}: значение содержит недопустимые символы");
            None
        }
    }
}

/// Печатает цепочку ошибок (включая причины), не раскрывая URL с токеном.
fn error_chain(err: &dyn Error) -> String {
    let mut text = err.to_string();
    let mut source = err.source();
    while let Some(cause) = source {
        text.push_str(": ");
        text.push_str(&cause.to_string());
        source = cause.source();
    }
    text
}

fn build_message(site_url: &str) -> String {
    format!(
        "🎁 Daily Gifts — пора забирать ежедневные награды!\n\n\
         Загляни в трекер и отметь, что уже забрал сегодня:\n{site_url}"
    )
}

/// Отправляет сообщение в Telegram через Bot API.
/// При ошибке выводит HTTP-статус и тело ответа.
fn send_telegram(
    client: &reqwest::blocking::Client,
    token: &str,
    chat_id: &str,
    text: &str,
) -> bool {
    let url = format!("{TELEGRAM_API}/bot{token}/sendMessage");
    let payload = serde_json::json!({
        "chat_id": chat_id,
        "text": text,
        "disable_web_page_preview": true
    });

    let response = match client.post(url.as_str()).json(&payload).send() {
        Ok(response) => response,
        Err(err) => {
            let safe = err.without_url();
            eprintln!("[Telegram] Ошибка сети: {}", error_chain(&safe));
            return false;
        }
    };

    let status = response.status();
    let body = match response.text() {
        Ok(body) => body,
        Err(err) => {
            let safe = err.without_url();
            eprintln!(
                "[Telegram] HTTP {status}, но тело ответа прочитать не удалось: {}",
                error_chain(&safe)
            );
            return false;
        }
    };

    // Telegram может вернуть HTTP 200 с {"ok": false, ...}.
    let api_ok = serde_json::from_str::<serde_json::Value>(&body)
        .ok()
        .and_then(|value| value.get("ok").and_then(|ok| ok.as_bool()))
        .unwrap_or(false);

    if status.is_success() && api_ok {
        println!("[Telegram] Сообщение отправлено (HTTP {status}).");
        true
    } else {
        eprintln!(
            "[Telegram] Не удалось отправить сообщение: HTTP {status}, тело ответа: {body}"
        );
        false
    }
}

/// Отправляет сообщение в Discord через webhook.
/// При ошибке выводит HTTP-статус и тело ответа.
fn send_discord(client: &reqwest::blocking::Client, webhook_url: &str, text: &str) -> bool {
    let payload = serde_json::json!({
        "content": text,
        "allowed_mentions": { "parse": [] }
    });

    let response = match client.post(webhook_url).json(&payload).send() {
        Ok(response) => response,
        Err(err) => {
            let safe = err.without_url();
            eprintln!("[Discord] Ошибка сети: {}", error_chain(&safe));
            return false;
        }
    };

    let status = response.status();
    let body = match response.text() {
        Ok(body) => body,
        Err(err) => {
            let safe = err.without_url();
            eprintln!(
                "[Discord] HTTP {status}, но тело ответа прочитать не удалось: {}",
                error_chain(&safe)
            );
            return false;
        }
    };

    if status.is_success() {
        println!("[Discord] Сообщение отправлено (HTTP {status}).");
        true
    } else {
        eprintln!(
            "[Discord] Не удалось отправить сообщение: HTTP {status}, тело ответа: {body}"
        );
        false
    }
}

fn main() {
    let tg_token = read_env("TG_BOT_TOKEN");
    let tg_chat_id = read_env("TG_CHAT_ID");
    let discord_webhook = read_env("DISCORD_WEBHOOK_URL");
    let site_url = match read_env("SITE_URL") {
        Some(url) => url,
        None => {
            eprintln!("[CONFIG] SITE_URL не задан — использую значение по умолчанию: {DEFAULT_SITE_URL}");
            DEFAULT_SITE_URL.to_string()
        }
    };

    let mut had_error = false;

    let telegram_ready = match (&tg_token, &tg_chat_id) {
        (Some(_), Some(_)) => true,
        _ => {
            eprintln!(
                "[CONFIG] Telegram пропущен: нужны обе переменные TG_BOT_TOKEN и TG_CHAT_ID."
            );
            had_error = true;
            false
        }
    };

    if discord_webhook.is_none() {
        eprintln!("[CONFIG] Discord пропущен: нужна переменная DISCORD_WEBHOOK_URL.");
        had_error = true;
    }

    let client = match reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(30))
        .user_agent("daily-gifts-bot/0.1")
        .build()
    {
        Ok(client) => client,
        Err(err) => {
            eprintln!("[HTTP] Не удалось создать клиент: {}", error_chain(&err));
            process::exit(1);
        }
    };

    let message = build_message(&site_url);
    let mut attempted = 0u32;
    let mut succeeded = 0u32;

    if telegram_ready {
        attempted += 1;
        let token = tg_token.as_deref().unwrap_or_default();
        let chat_id = tg_chat_id.as_deref().unwrap_or_default();
        if send_telegram(&client, token, chat_id, &message) {
            succeeded += 1;
        } else {
            had_error = true;
        }
    }

    if let Some(webhook) = discord_webhook.as_deref() {
        attempted += 1;
        if send_discord(&client, webhook, &message) {
            succeeded += 1;
        } else {
            had_error = true;
        }
    }

    if attempted == 0 {
        eprintln!(
            "[ERROR] Ни один канал не настроен. Проверьте секреты TG_BOT_TOKEN, TG_CHAT_ID и DISCORD_WEBHOOK_URL в настройках репозитория."
        );
        process::exit(1);
    }

    println!("[DONE] Успешно отправлено каналов: {succeeded} из {attempted}.");
    if had_error {
        eprintln!(
            "[DONE] Есть ошибки: часть каналов не настроена или отправка не удалась. Подробности выше."
        );
        process::exit(1);
    }
}
