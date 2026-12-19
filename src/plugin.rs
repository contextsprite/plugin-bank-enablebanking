wit_bindgen::generate!({ path: "wit", world: "connector" });

use serde_json::{Value, json};
use sprite::host::log::{self, Level};
use sprite::host::{http, items, secrets, state};

use crate::{Account, Session, ask_from, count_read, day_of, noon, read_balance, read_sessions, read_transactions, reads_left, token, transaction_item};

struct Connector;

export!(Connector);

const BASE: &str = "https://api.enablebanking.com";
/// The banks are asked three times a day: at this hour (UTC), and six and
/// twelve hours after it.
const DAILY_HOUR: i64 = 5;
/// How often the plugin looks whether the day's read is due.
const LOOK_EVERY_MS: u64 = 30 * 60_000;

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn encode(text: &str) -> String {
    let mut out = String::new();
    for b in text.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

fn setting(name: &str) -> String {
    secrets::get(name).map(|v| v.trim().to_string()).unwrap_or_default()
}

fn number(name: &str, default: u64) -> u64 {
    setting(name).parse().unwrap_or(default)
}

fn kept(key: &str) -> Value {
    state::get(key).and_then(|v| serde_json::from_str(&v).ok()).unwrap_or(Value::Null)
}

fn sessions() -> Result<Vec<Session>, String> {
    read_sessions(&setting("sessions"))
}

/// Ask Enable Banking. `account` says the request is about an account:
/// being refused there means the bank's permission is gone.
async fn get(path: &str, params: &[(&str, String)], account: bool) -> Result<Value, String> {
    let (app_id, key) = (setting("app_id"), setting("private_key"));
    if app_id.is_empty() || key.is_empty() {
        return Err("the Enable Banking application id or key is missing".into());
    }
    // Tests point this at a stand-in; the box still allows only granted hosts.
    let base = Some(setting("base_url")).filter(|u| !u.is_empty()).unwrap_or(BASE.into());
    let query = params.iter().map(|(k, v)| format!("{k}={}", encode(v))).collect::<Vec<_>>().join("&");
    let answer = http::fetch(http::Request {
        method: "GET".into(),
        url: if query.is_empty() {
            format!("{base}{path}")
        } else {
            format!("{base}{path}?{query}")
        },
        headers: vec![
            ("authorization".into(), format!("Bearer {}", token(&app_id, &key, now())?)),
            ("accept".into(), "application/json".into()),
        ],
        body: None,
    })
    .await?;
    let body: Value = serde_json::from_slice(&answer.body).unwrap_or(Value::Null);
    match answer.status {
        200 | 201 => Ok(body),
        401 | 403 if account => Err("the bank's permission has run out or was taken back; the bank has to be connected again".into()),
        401 | 403 => Err("Enable Banking did not accept the application id and key".into()),
        429 => Err("the bank says it was asked too often today".into()),
        other => Err(match body["message"].as_str() {
            Some(said) => format!("Enable Banking answered {other}: {said}"),
            None => format!("Enable Banking answered {other}"),
        }),
    }
}

/// Bring in one account's booked transactions from a day on. Returns how
/// many, and the payments the bank has only reserved so far.
async fn account_transactions(bank: &str, account: &Account, from: &str) -> Result<(usize, Vec<items::Item>), String> {
    let mut all = Vec::new();
    let mut next: Option<String> = None;
    for _ in 0..50 {
        let mut params = vec![("date_from", from.to_string())];
        if let Some(key) = &next {
            params.push(("continuation_key", key.clone()));
        }
        let page = get(&format!("/accounts/{}/transactions", account.uid), &params, true).await?;
        all.extend(read_transactions(&page, account, from));
        next = page["continuation_key"].as_str().filter(|k| !k.is_empty()).map(str::to_string);
        if next.is_none() {
            break;
        }
    }
    // A reserved payment is not a transaction yet: its reference and
    // amount may change, and kept as one it would be counted twice once the
    // bank books it. It is brought in as a kind of its own, which holds
    // what is reserved now and nothing else.
    let item = |t: &crate::Transaction| {
        let (title, text, fields) = transaction_item(t, bank, account);
        items::Item {
            id: t.id.clone(),
            at: noon(&t.day),
            title,
            text,
            json: fields.to_string(),
        }
    };
    let booked: Vec<items::Item> = all.iter().filter(|t| !t.pending).map(item).collect();
    let reserved: Vec<items::Item> = all.iter().filter(|t| t.pending).map(item).collect();
    let count = booked.len();
    for part in booked.chunks(200) {
        items::put("transaction".to_string(), part.to_vec()).await?;
    }
    Ok((count, reserved))
}

/// Ask every bank for transactions and, if a read is left, balances.
/// One account failing does not stop the others. Returns what came of it.
async fn read_banks(today: &str) -> Result<Value, String> {
    let sessions = sessions()?;
    if sessions.iter().all(|s| s.accounts.is_empty()) {
        return Err("no bank is connected yet".into());
    }
    let mut reads = kept("reads");
    if reads_left(&reads, today, "transactions") == 0 {
        return Err("the banks were already asked as often as they allow today".into());
    }
    let covered = state::get("covered_until");
    let from = ask_from(covered.as_deref(), today, number("first_days", 90).clamp(1, 730));
    reads = count_read(&reads, today, "transactions");
    state::set("reads", &reads.to_string());

    let (mut count, mut accounts, mut errors) = (0, 0, Vec::new());
    let mut reserved: Vec<items::Item> = Vec::new();
    for session in &sessions {
        for account in &session.accounts {
            match account_transactions(&session.bank, account, &from).await {
                Ok((n, held)) => {
                    count += n;
                    accounts += 1;
                    reserved.extend(held);
                }
                Err(e) => errors.push(format!("{} {}: {e}", session.bank, account.label)),
            }
        }
    }
    if accounts == 0 {
        return Err(errors.into_iter().next().unwrap_or_else(|| "no account could be read".into()));
    }
    // Yesterday is complete once every account answered.
    if errors.is_empty() {
        state::set("covered_until", &crate::days_before(today, 1));
    }
    // What is reserved now. One that was booked or let go since the last
    // look goes away, but only when every account answered: an account
    // that did not answer keeps what it had.
    let held = reserved.len();
    let ids: Vec<String> = reserved.iter().map(|r| r.id.clone()).collect();
    for part in reserved.chunks(200) {
        items::put("reserved_transaction".to_string(), part.to_vec()).await?;
    }
    if errors.is_empty() {
        items::keep("reserved_transaction".to_string(), ids).await?;
    }

    let mut balances = 0;
    if reads_left(&reads, today, "balances") > 0 {
        reads = count_read(&reads, today, "balances");
        state::set("reads", &reads.to_string());
        let mut out = Vec::new();
        for session in &sessions {
            for account in &session.accounts {
                let answer = match get(&format!("/accounts/{}/balances", account.uid), &[], true).await {
                    Ok(answer) => answer,
                    Err(e) => {
                        errors.push(format!("{} {}: {e}", session.bank, account.label));
                        continue;
                    }
                };
                let Some((amount, currency)) = read_balance(&answer) else { continue };
                let fields = json!({
                    "bank": session.bank, "account": account.label, "amount": amount, "currency": currency,
                    "day": today, "access_until": session.valid_until,
                });
                out.push(items::Item {
                    id: account.uid.clone(),
                    at: now().max(0) as u64,
                    title: format!("{} {}: {amount:.2} {currency}", session.bank, account.label),
                    text: format!("{} {}", session.bank, account.label),
                    json: fields.to_string(),
                });
            }
        }
        balances = out.len();
        if !out.is_empty() {
            items::put("balance".to_string(), out).await?;
        }
    }
    for error in &errors {
        log::write(Level::Warn, error);
    }
    log::write(
        Level::Info,
        &format!("{count} booked transactions since {from} and {held} reserved from {accounts} accounts, {balances} balances"),
    );
    Ok(json!({ "transactions": count, "reserved": held, "since": from, "accounts": accounts, "balances": balances, "problems": errors }))
}

fn status(today: &str) -> Result<Value, String> {
    let reads = kept("reads");
    let banks: Vec<Value> = sessions()?
        .iter()
        .map(|s| json!({ "bank": s.bank, "accounts": s.accounts.len(), "lasts_until": s.valid_until }))
        .collect();
    Ok(json!({
        "banks": banks,
        "complete_up_to": state::get("covered_until"),
        "last_asked": state::get("asked_on"),
        "reads_left_today": { "transactions": reads_left(&reads, today, "transactions"), "balances": reads_left(&reads, today, "balances") },
    }))
}

impl Guest for Connector {
    /// Three times a day, from the early morning on, ask the banks for what
    /// is new: reserved payments show up the day they are made.
    async fn run() -> Result<(), String> {
        // Tests set these to look sooner and to stop after a few looks.
        let rounds = number("rounds", 0);
        let wait_ms = number("look_ms", LOOK_EVERY_MS);
        let mut round = 0;
        loop {
            let at = now();
            let today = day_of(at);
            let look = crate::look_of((at % 86_400) / 3600, number("daily_hour", DAILY_HOUR as u64) as i64).map(|n| format!("{today}#{n}"));
            let due = look.as_ref().is_some_and(|look| state::get("asked_look").as_ref() != Some(look))
                // The person's own refreshes may have used the day's reads up.
                && reads_left(&kept("reads"), &today, "transactions") > 0;
            if let (true, Some(look)) = (due, look) {
                // Marked first: a bank that refuses is not asked again every half hour.
                state::set("asked_look", &look);
                state::set("asked_on", &today);
                read_banks(&today).await?;
            }
            round += 1;
            if rounds != 0 && round >= rounds {
                return Ok(());
            }
            wasip3::clocks::monotonic_clock::wait_for(wait_ms * 1_000_000).await;
        }
    }

    async fn act(name: String, _input: String) -> Result<String, String> {
        let today = day_of(now());
        let out = match name.as_str() {
            // Asked for by the box when the person connects: are the id and
            // key good, and can the connections be read?
            "check" => {
                let banks = sessions()?;
                // Only being refused says the id or key is wrong; any
                // other answer came from a service that knew the application.
                match get("/application", &[], false).await {
                    Err(e) if e.contains("did not accept") || e.contains("missing") || e.contains("not a private key") => return Err(e),
                    Err(e) if !e.starts_with("Enable Banking answered") => return Err(e),
                    _ => {}
                }
                json!({ "banks": banks.len(), "accounts": banks.iter().map(|s| s.accounts.len()).sum::<usize>() })
            }
            "refresh" => {
                state::set("asked_on", &today);
                read_banks(&today).await?
            }
            "status" => status(&today)?,
            other => return Err(format!("Bank accounts has no action called {other}")),
        };
        Ok(out.to_string())
    }
}
