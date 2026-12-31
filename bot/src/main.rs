use std::env;
use std::error::Error;
use std::process;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const DEFAULT_SITE_URL: &str = "https://divanjo.github.io/daily-gifts/";
const TELEGRAM_API: &str = "https://api.telegram.org";
// Публичные параметры Firebase — те же, что в index.html.
const FIREBASE_API_KEY: &str = "AIzaSyDpo45Pm80IUduj_V_jtboFwOBEdjXUJPE";
const FIREBASE_PROJECT: &str = "daily-gifts-6fda5";
/// Часовой пояс по умолчанию (Москва). Сайт пишет даты по местному времени.
const DEFAULT_UTC_OFFSET: i64 = 3;
/// Сколько названий игр перечислять в сообщении (у Discord лимит 2000 символов).
const MAX_LISTED: usize = 15;

/// Что сегодня уже забрано и что осталось.
struct Progress {
    total: usize,
    remaining: Vec<String>,
}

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

/// Дата "ГГГГ-ММ-ДД" для времени Unix с учётом смещения в часах.
fn date_string(unix_secs: i64, offset_hours: i64) -> String {
    let days = (unix_secs + offset_hours * 3600).div_euclid(86_400);
    // Перевод числа дней от 1970-01-01 в календарную дату.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}")
}

/// Разбирает документ Firestore (формат REST API) в прогресс за указанный день.
fn parse_progress(document: &serde_json::Value, today: &str) -> Progress {
    let list = |name: &str| {
        document["fields"][name]["arrayValue"]["values"]
            .as_array()
            .cloned()
            .unwrap_or_default()
    };
    let field = |item: &serde_json::Value, name: &str| {
        item["mapValue"]["fields"][name]["stringValue"]
            .as_str()
            .unwrap_or_default()
            .to_string()
    };
    let claimed: Vec<String> = list("claims")
        .iter()
        .filter(|claim| field(claim, "date") == today)
        .map(|claim| field(claim, "gameId"))
        .collect();
    let games = list("games");
    let remaining = games
        .iter()
        .filter(|game| !claimed.contains(&field(game, "id")))
        .map(|game| field(game, "name"))
        .collect();
    Progress {
        total: games.len(),
        remaining,
    }
}

/// Входит в аккаунт трекера и читает из Firestore список игр и отметок.
fn fetch_progress(
    client: &reqwest::blocking::Client,
    email: &str,
    password: &str,
    today: &str,
) -> Result<Progress, String> {
    let network = |err: reqwest::Error| error_chain(&err.without_url());

    let url = format!(
        "https://identitytoolkit.googleapis.com/v1/accounts:signInWithPassword?key={FIREBASE_API_KEY}"
    );
    let response = client
        .post(url.as_str())
        .json(&serde_json::json!({
            "email": email,
            "password": password,
            "returnSecureToken": true
        }))
        .send()
        .map_err(network)?;
    let status = response.status();
    let auth: serde_json::Value = response.json().map_err(network)?;
    let (Some(token), Some(uid)) = (auth["idToken"].as_str(), auth["localId"].as_str()) else {
        let reason = auth["error"]["message"].as_str().unwrap_or("неизвестно");
        return Err(format!("вход не удался: HTTP {status}, причина: {reason}"));
    };

    let url = format!(
        "https://firestore.googleapis.com/v1/projects/{FIREBASE_PROJECT}/databases/(default)/documents/users/{uid}"
    );
    let response = client
        .get(url.as_str())
        .bearer_auth(token)
        .send()
        .map_err(network)?;
    let status = response.status();
    if !status.is_success() {
        return Err(format!("не удалось прочитать данные: HTTP {status}"));
    }
    let document: serde_json::Value = response.json().map_err(network)?;
    Ok(parse_progress(&document, today))
}

/// Текст напоминания. None — всё забрано, писать не нужно.
/// Если прогресс неизвестен, отправляется общее напоминание.
fn build_message(progress: Option<&Progress>, site_url: &str) -> Option<String> {
    let Some(progress) = progress else {
        return Some(format!(
            "🎁 Daily Gifts — пора забирать ежедневные награды!\n\n\
             Загляни в трекер и отметь, что уже забрал сегодня:\n{site_url}"
        ));
    };
    let left = progress.remaining.len();
    if left == 0 {
        return None;
    }

    let title = if left == progress.total {
        "пора забирать ежедневные награды!"
    } else {
        "забери оставшиеся награды!"
    };
    let mut list: String = progress
        .remaining
        .iter()
        .take(MAX_LISTED)
        .map(|name| format!("\n• {name}"))
        .collect();
    if left > MAX_LISTED {
        list.push_str(&format!("\n…и ещё {}", left - MAX_LISTED));
    }
    Some(format!(
        "🎁 Daily Gifts — {title}\n\nОсталось наград: {left} из {}{list}\n\n{site_url}",
        progress.total
    ))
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

    let offset = read_env("UTC_OFFSET_HOURS")
        .and_then(|value| value.parse::<i64>().ok())
        .unwrap_or(DEFAULT_UTC_OFFSET);
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs() as i64)
        .unwrap_or_default();
    let today = date_string(now, offset);

    let email = read_env("FIREBASE_EMAIL");
    let password = read_env("FIREBASE_PASSWORD");
    let progress = match (&email, &password) {
        (Some(email), Some(password)) => {
            match fetch_progress(&client, email, password, &today) {
                Ok(progress) => Some(progress),
                Err(err) => {
                    eprintln!("[Firebase] {err}");
                    had_error = true;
                    None
                }
            }
        }
        _ => {
            eprintln!("[CONFIG] Нужны FIREBASE_EMAIL и FIREBASE_PASSWORD, отправляю общее напоминание.");
            had_error = true;
            None
        }
    };

    let Some(message) = build_message(progress.as_ref(), &site_url) else {
        println!("[DONE] За {today} всё забрано, уведомление не нужно.");
        return;
    };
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

#[cfg(test)]
mod tests {
    use super::*;

    fn map(pairs: &[(&str, &str)]) -> serde_json::Value {
        let fields: serde_json::Map<String, serde_json::Value> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), serde_json::json!({ "stringValue": v })))
            .collect();
        serde_json::json!({ "mapValue": { "fields": fields } })
    }

    fn document(claims: Vec<serde_json::Value>) -> serde_json::Value {
        let games = vec![
            map(&[("id", "1"), ("name", "A")]),
            map(&[("id", "2"), ("name", "B")]),
        ];
        serde_json::json!({ "fields": {
            "games": { "arrayValue": { "values": games } },
            "claims": { "arrayValue": { "values": claims } }
        } })
    }

    #[test]
    fn dates() {
        assert_eq!(date_string(0, 0), "1970-01-01");
        // 2026-12-31 21:30 UTC — в Москве уже 2027 год.
        assert_eq!(date_string(1_798_752_600, 0), "2026-12-31");
        assert_eq!(date_string(1_798_752_600, 3), "2027-01-01");
    }

    #[test]
    fn partial_and_full() {
        let claim = |id| map(&[("gameId", id), ("date", "2026-12-31")]);

        let partial = parse_progress(&document(vec![claim("1")]), "2026-12-31");
        let text = build_message(Some(&partial), "url").unwrap();
        assert!(text.contains("Осталось наград: 1 из 2"));
        assert!(text.contains("• B") && !text.contains("• A"));

        let all = parse_progress(&document(vec![claim("1"), claim("2")]), "2026-12-31");
        assert!(build_message(Some(&all), "url").is_none());

        let next_day = parse_progress(&document(vec![claim("1")]), "2027-01-01");
        assert_eq!(next_day.remaining.len(), 2);
    }
}
