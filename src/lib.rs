//! Bank accounts through Enable Banking, a licensed account-information
//! service: booked transactions and balances, read-only. This half signs
//! requests and reads what the service answers; it is plain Rust and is
//! tested natively. Replies are read leniently: a missing field is left
//! out, not an error.

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::{DateTime, Days, NaiveDate};
use rsa::RsaPrivateKey;
use rsa::pkcs1::DecodeRsaPrivateKey;
use rsa::pkcs1v15::SigningKey;
use rsa::pkcs8::DecodePrivateKey;
use rsa::sha2::Sha256;
use rsa::signature::{SignatureEncoding, Signer};
use serde_json::{Value, json};

#[cfg(target_arch = "wasm32")]
mod plugin;

/// Banks may allow only this many reads a day, of each kind, while the
/// person is not there to approve.
pub const READS_A_DAY: u64 = 4;
/// How often a day the plugin looks by itself: one read of the four is
/// left for the person's own "refresh".
pub const LOOKS_A_DAY: i64 = 3;
/// How far apart those looks are, in hours.
pub const LOOK_GAP_HOURS: i64 = 6;

/// Which of the day's looks an hour (UTC) belongs to, with the first at
/// `first_hour`; none before it.
pub fn look_of(hour: i64, first_hour: i64) -> Option<i64> {
    (hour >= first_hour).then(|| ((hour - first_hour) / LOOK_GAP_HOURS).min(LOOKS_A_DAY - 1))
}

/// Each look asks again for the last few days: a payment the bank had
/// only reserved is booked a day or two later, under the earlier day.
pub const LOOK_BACK_DAYS: u64 = 3;

/// The token Enable Banking wants with every request: who asks (the
/// application's id), signed with the application's key, good for an hour.
pub fn token(app_id: &str, key_pem: &str, now: i64) -> Result<String, String> {
    let pem = key_pem.trim();
    let key = RsaPrivateKey::from_pkcs8_pem(pem)
        .or_else(|_| RsaPrivateKey::from_pkcs1_pem(pem))
        .map_err(|_| "the application key is not a private key in PEM form: paste the whole .pem file".to_string())?;
    let part = |v: Value| URL_SAFE_NO_PAD.encode(v.to_string());
    let head = part(json!({ "typ": "JWT", "alg": "RS256", "kid": app_id.trim() }));
    let body = part(json!({ "iss": "enablebanking.com", "aud": "api.enablebanking.com", "iat": now, "exp": now + 3600 }));
    let signed = format!("{head}.{body}");
    let signature = SigningKey::<Sha256>::new(key).sign(signed.as_bytes());
    Ok(format!("{signed}.{}", URL_SAFE_NO_PAD.encode(signature.to_bytes())))
}

/// An account the person let be read.
#[derive(Debug, Clone, PartialEq)]
pub struct Account {
    pub uid: String,
    /// What to call it: its name, or its IBAN.
    pub label: String,
}

/// One bank the person connected, and until when that lasts.
#[derive(Debug, Clone, PartialEq)]
pub struct Session {
    pub bank: String,
    pub valid_until: String,
    pub accounts: Vec<Account>,
}

/// The person's bank connections, as they are kept: a list of
/// `{bank, valid_until, accounts: [{uid, name, iban}]}`.
pub fn read_sessions(kept: &str) -> Result<Vec<Session>, String> {
    if kept.trim().is_empty() {
        return Ok(Vec::new());
    }
    let all: Value = serde_json::from_str(kept).map_err(|_| "the bank connections are not readable".to_string())?;
    let mut out = Vec::new();
    for s in all.as_array().ok_or("the bank connections are not a list")? {
        let accounts = s["accounts"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|a| {
                let uid = a["uid"].as_str().filter(|u| !u.is_empty())?;
                let label = [&a["name"], &a["iban"]].iter().find_map(|v| v.as_str().filter(|t| !t.is_empty())).unwrap_or("");
                Some(Account {
                    uid: uid.to_string(),
                    label: label.to_string(),
                })
            })
            .collect();
        out.push(Session {
            bank: s["bank"].as_str().unwrap_or("").to_string(),
            valid_until: s["valid_until"].as_str().unwrap_or("").chars().take(10).collect(),
            accounts,
        });
    }
    Ok(out)
}

/// A transaction as the box keeps it.
#[derive(Debug, Clone, PartialEq)]
pub struct Transaction {
    /// The account's id and the bank's own reference: the same payment
    /// asked for again is the same transaction.
    pub id: String,
    pub day: String,
    /// Negative for money out.
    pub amount: f64,
    pub currency: String,
    pub counterparty: String,
    pub description: String,
    /// Reserved, not booked yet: its reference and amount may still change.
    pub pending: bool,
}

fn cut(text: &str, most: usize) -> String {
    text.chars().take(most).collect()
}

/// The transactions on one page of an account's list. `day_from` stands
/// in for a transaction that carries no day.
pub fn read_transactions(page: &Value, account: &Account, day_from: &str) -> Vec<Transaction> {
    let mut out = Vec::new();
    for t in page["transactions"].as_array().into_iter().flatten() {
        let amount = &t["transaction_amount"];
        let mut value = amount["amount"]
            .as_str()
            .and_then(|a| a.trim().parse::<f64>().ok())
            .or_else(|| amount["amount"].as_f64())
            .unwrap_or(0.0);
        if t["credit_debit_indicator"] == "DBIT" {
            value = -value.abs();
        }
        let who = if value < 0.0 { &t["creditor"] } else { &t["debtor"] };
        let counterparty = who["name"].as_str().unwrap_or("").to_string();
        let description = t["remittance_information"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join(" ");
        let day = ["booking_date", "value_date", "transaction_date"]
            .iter()
            .find_map(|k| t[*k].as_str().filter(|d| !d.is_empty()))
            .unwrap_or(day_from)
            .to_string();
        let reference = ["entry_reference", "transaction_id"]
            .iter()
            .find_map(|k| t[*k].as_str().filter(|r| !r.is_empty()).map(str::to_string))
            .unwrap_or_else(|| {
                // Written as the older Sprite wrote it (a whole amount as 3.0),
                // so a transaction it brought in is the same one here.
                let amount = if value.fract() == 0.0 { format!("{value:.1}") } else { value.to_string() };
                format!("{day}|{amount}|{counterparty}|{}", cut(&description, 40))
            });
        out.push(Transaction {
            id: format!("{}:{reference}", account.uid),
            day,
            amount: value,
            currency: amount["currency"].as_str().unwrap_or("EUR").to_string(),
            counterparty,
            description: cut(&description, 120),
            pending: t["status"].as_str().is_some_and(|s| s != "BOOK"),
        });
    }
    out
}

/// Noon on a day, in seconds since 1970: a transaction has a day, not a time.
pub fn noon(day: &str) -> u64 {
    NaiveDate::parse_from_str(day, "%Y-%m-%d")
        .ok()
        .and_then(|d| d.and_hms_opt(12, 0, 0))
        .and_then(|t| u64::try_from(t.and_utc().timestamp()).ok())
        .unwrap_or(0)
}

/// What a transaction is called in a list, what a search finds it by,
/// and its fields.
pub fn transaction_item(t: &Transaction, bank: &str, account: &Account) -> (String, String, Value) {
    let who = if !t.counterparty.is_empty() {
        t.counterparty.clone()
    } else if !t.description.is_empty() {
        cut(&t.description, 40)
    } else {
        "Unknown".to_string()
    };
    let title = format!("{who}: {:.2} {}", t.amount, t.currency);
    let text = format!("{} {} {bank} {}", t.counterparty, t.description, account.label);
    let fields = json!({
        "day": t.day, "amount": t.amount, "currency": t.currency, "counterparty": t.counterparty,
        "description": t.description, "bank": bank, "account": account.label,
    });
    (title, text.trim().to_string(), fields)
}

/// An account's balance from the bank's answer: the one that says what
/// can be spent, if the bank gives several.
pub fn read_balance(answer: &Value) -> Option<(f64, String)> {
    let rank = |kind: &str| ["ITAV", "CLAV", "XPCD", "ITBD", "CLBD"].iter().position(|k| *k == kind).unwrap_or(9);
    let mut all: Vec<&Value> = answer["balances"].as_array().into_iter().flatten().collect();
    all.sort_by_key(|b| rank(b["balance_type"].as_str().unwrap_or("")));
    let amount = &all.first()?["balance_amount"];
    let value = amount["amount"]
        .as_str()
        .and_then(|a| a.trim().parse::<f64>().ok())
        .or_else(|| amount["amount"].as_f64())?;
    Some((value, amount["currency"].as_str().unwrap_or("EUR").to_string()))
}

/// The day, in UTC, of a moment given in seconds since 1970.
pub fn day_of(now: i64) -> String {
    DateTime::from_timestamp(now, 0).map(|t| t.date_naive().to_string()).unwrap_or_default()
}

/// A day some days before another.
pub fn days_before(day: &str, days: u64) -> String {
    NaiveDate::parse_from_str(day, "%Y-%m-%d")
        .ok()
        .and_then(|d| d.checked_sub_days(Days::new(days)))
        .map(|d| d.to_string())
        .unwrap_or_else(|| day.to_string())
}

/// From which day to ask the banks: a few days before the day the list
/// is complete up to, or some days back the first time.
pub fn ask_from(covered_until: Option<&str>, today: &str, first_days: u64) -> String {
    match covered_until.filter(|d| !d.is_empty()) {
        Some(day) => days_before(day, LOOK_BACK_DAYS).min(days_before(today, 1)),
        None => days_before(today, first_days),
    }
}

/// How many reads of a kind were made on a day, as kept: `{day, transactions, balances}`.
pub fn reads_left(kept: &Value, today: &str, kind: &str) -> u64 {
    if kept["day"] != today {
        return READS_A_DAY;
    }
    READS_A_DAY.saturating_sub(kept[kind].as_u64().unwrap_or(0))
}

/// Count one read of a kind on a day.
pub fn count_read(kept: &Value, today: &str, kind: &str) -> Value {
    let mut out = if kept["day"] == today { kept.clone() } else { json!({ "day": today }) };
    out[kind] = json!(out[kind].as_u64().unwrap_or(0) + 1);
    out
}
