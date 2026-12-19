//! Sample replies, shaped as Enable Banking sends them, and the token it
//! wants. The key is made here, for the test only.

use rsa::pkcs1v15::{Signature, VerifyingKey};
use rsa::pkcs8::{EncodePrivateKey, LineEnding};
use rsa::sha2::Sha256;
use rsa::signature::Verifier;
use rsa::{RsaPrivateKey, pkcs1::EncodeRsaPrivateKey};
use serde_json::{Value, json};
use sprite_connector_bank_enablebanking::*;

fn decode(part: &str) -> Vec<u8> {
    use base64::Engine;
    base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(part).unwrap()
}

#[test]
fn the_token_names_the_application_and_is_signed_with_its_key() {
    let key = RsaPrivateKey::new(&mut rand::thread_rng(), 2048).unwrap();
    for pem in [
        key.to_pkcs8_pem(LineEnding::LF).unwrap().to_string(),
        key.to_pkcs1_pem(LineEnding::LF).unwrap().to_string(),
    ] {
        let made = token(" an-app-id ", &format!("\n{pem}\n"), 1_800_000_000).unwrap();
        let parts: Vec<&str> = made.split('.').collect();
        assert_eq!(parts.len(), 3);
        let head: Value = serde_json::from_slice(&decode(parts[0])).unwrap();
        assert_eq!(head, json!({ "typ": "JWT", "alg": "RS256", "kid": "an-app-id" }));
        let body: Value = serde_json::from_slice(&decode(parts[1])).unwrap();
        assert_eq!(
            body,
            json!({ "iss": "enablebanking.com", "aud": "api.enablebanking.com", "iat": 1_800_000_000i64, "exp": 1_800_003_600i64 })
        );
        let signature = Signature::try_from(decode(parts[2]).as_slice()).unwrap();
        VerifyingKey::<Sha256>::new(key.to_public_key())
            .verify(format!("{}.{}", parts[0], parts[1]).as_bytes(), &signature)
            .unwrap();
    }
    assert!(token("an-app-id", "not a key", 0).unwrap_err().contains("PEM"));
}

fn account() -> Account {
    Account {
        uid: "acc-1".into(),
        label: "Current".into(),
    }
}

#[test]
fn connections_are_read_as_kept() {
    let kept = json!([
        { "bank": "A Bank", "session_id": "s1", "valid_until": "2030-01-01T10:00:00+00:00", "accounts": [
            { "uid": "acc-1", "name": "Current", "iban": "NL00BANK0000000001" },
            { "uid": "acc-2", "name": "", "iban": "NL00BANK0000000002" },
            { "name": "no id" },
        ] },
        { "bank": "B Bank" },
    ]);
    let all = read_sessions(&kept.to_string()).unwrap();
    assert_eq!(all.len(), 2);
    assert_eq!((all[0].bank.as_str(), all[0].valid_until.as_str()), ("A Bank", "2030-01-01"));
    assert_eq!(
        all[0].accounts,
        [
            account(),
            Account {
                uid: "acc-2".into(),
                label: "NL00BANK0000000002".into()
            }
        ]
    );
    assert!(all[1].accounts.is_empty());
    assert!(read_sessions("  ").unwrap().is_empty());
    assert!(read_sessions("{").is_err());
}

#[test]
fn transactions_get_a_sign_a_counterparty_and_a_lasting_id() {
    let page = json!({ "transactions": [
        { "entry_reference": "ref-1", "booking_date": "2026-11-03", "status": "BOOK", "credit_debit_indicator": "DBIT",
          "transaction_amount": { "amount": "12.50", "currency": "EUR" },
          "creditor": { "name": "Greengrocer" }, "debtor": { "name": "Me" }, "remittance_information": ["Card", "payment"] },
        { "transaction_id": "tx-2", "value_date": "2026-11-04", "credit_debit_indicator": "CRDT",
          "transaction_amount": { "amount": "2000.00", "currency": "EUR" }, "debtor": { "name": "Work" } },
        { "status": "PDNG", "credit_debit_indicator": "DBIT", "transaction_amount": { "amount": 3.1 }, "remittance_information": ["Baker on the corner"] },
    ] });
    let all = read_transactions(&page, &account(), "2026-11-01");
    assert_eq!(all.len(), 3);
    assert_eq!(
        (
            all[0].id.as_str(),
            all[0].day.as_str(),
            all[0].amount,
            all[0].counterparty.as_str(),
            all[0].description.as_str(),
            all[0].pending
        ),
        ("acc-1:ref-1", "2026-11-03", -12.5, "Greengrocer", "Card payment", false)
    );
    assert_eq!(
        (all[1].id.as_str(), all[1].amount, all[1].counterparty.as_str(), all[1].pending),
        ("acc-1:tx-2", 2000.0, "Work", false)
    );
    // No reference, no day: known by what it says, on the day asked from.
    assert_eq!(all[2].id, "acc-1:2026-11-01|-3.1||Baker on the corner");
    assert!(all[2].pending);
    assert_eq!(all[2].currency, "EUR");

    let (title, text, fields) = transaction_item(&all[0], "A Bank", &account());
    assert_eq!(title, "Greengrocer: -12.50 EUR");
    assert_eq!(text, "Greengrocer Card payment A Bank Current");
    assert_eq!(fields["amount"], json!(-12.5));
    assert_eq!(fields["day"], "2026-11-03");
    assert_eq!(transaction_item(&all[2], "A Bank", &account()).0, "Baker on the corner: -3.10 EUR");
    assert_eq!(noon("2026-11-03"), 1_793_707_200);
    assert!(read_transactions(&json!({}), &account(), "2026-11-01").is_empty());
}

#[test]
fn the_balance_that_can_be_spent_is_taken() {
    let answer = json!({ "balances": [
        { "balance_type": "CLBD", "balance_amount": { "amount": "90.00", "currency": "EUR" } },
        { "balance_type": "ITAV", "balance_amount": { "amount": "75.25", "currency": "EUR" } },
    ] });
    assert_eq!(read_balance(&answer), Some((75.25, "EUR".to_string())));
    assert_eq!(read_balance(&json!({ "balances": [] })), None);
}

#[test]
fn the_banks_are_asked_from_a_few_days_back_and_only_so_often() {
    assert_eq!(day_of(1_793_707_200), "2026-11-03");
    assert_eq!(ask_from(None, "2026-11-03", 90), "2026-08-05");
    assert_eq!(ask_from(Some("2026-11-02"), "2026-11-03", 90), "2026-10-30");
    // Never later than yesterday.
    assert_eq!(ask_from(Some("2026-11-20"), "2026-11-03", 90), "2026-11-02");

    let mut reads = Value::Null;
    assert_eq!(reads_left(&reads, "2026-11-03", "transactions"), 4);
    for _ in 0..4 {
        reads = count_read(&reads, "2026-11-03", "transactions");
    }
    assert_eq!(reads_left(&reads, "2026-11-03", "transactions"), 0);
    assert_eq!(reads_left(&reads, "2026-11-03", "balances"), 4);
    // A new day starts over.
    assert_eq!(reads_left(&reads, "2026-11-04", "transactions"), 4);
    assert_eq!(count_read(&reads, "2026-11-04", "balances"), json!({ "day": "2026-11-04", "balances": 1 }));
}

#[test]
fn the_banks_are_asked_three_times_a_day() {
    assert_eq!(look_of(4, 5), None);
    assert_eq!(
        (look_of(5, 5), look_of(10, 5), look_of(11, 5), look_of(17, 5), look_of(23, 5)),
        (Some(0), Some(0), Some(1), Some(2), Some(2))
    );
}
