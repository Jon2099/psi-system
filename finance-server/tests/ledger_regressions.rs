//! Regression tests for ledger fixes found in the test-case review.
//!
//! Run against a disposable database:
//! `FINANCE_TEST_DATABASE_URL=... cargo test --test ledger_regressions -- --ignored`

use finance_server::{App, migrate, router, seed_simulation};
use serde_json::{Value, json};
use sqlx::postgres::PgPoolOptions;
use tokio::net::TcpListener;

struct Session {
    base: String,
    token: String,
    org: String,
    http: reqwest::Client,
}

impl Session {
    async fn call(&self, method: &str, path: &str, body: Value) -> (u16, Value) {
        let request = self
            .http
            .request(method.parse().unwrap(), format!("{}{}", self.base, path))
            .bearer_auth(&self.token)
            .header("X-Org-Id", &self.org)
            .header("Idempotency-Key", uuid::Uuid::new_v4().to_string())
            .json(&body);
        let response = request.send().await.unwrap();
        let status = response.status().as_u16();
        let value = response.json().await.unwrap_or(Value::Null);
        (status, value)
    }
}

async fn setup() -> Session {
    let database = std::env::var("FINANCE_TEST_DATABASE_URL").expect("FINANCE_TEST_DATABASE_URL");
    let db = PgPoolOptions::new()
        .max_connections(4)
        .connect(&database)
        .await
        .unwrap();
    migrate(&db, true).await.unwrap();
    let seed = seed_simulation(&db).await.unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let app = App {
        db,
        simulation: true,
        account: None,
        psi: None,
        cursor_key: [9; 32],
        organization_names: Default::default(),
    };
    tokio::spawn(async move {
        axum::serve(listener, router(app)).await.unwrap();
    });
    Session {
        base: format!("http://{address}/api/v1"),
        token: seed["actors"]["operator"]["token"].as_str().unwrap().into(),
        org: seed["org_id"].as_str().unwrap().into(),
        http: reqwest::Client::new(),
    }
}

#[tokio::test]
#[ignore = "needs disposable PostgreSQL via FINANCE_TEST_DATABASE_URL"]
async fn closed_account_rejects_new_settlements_but_allows_replay() {
    let session = setup().await;
    let (status, bank) = session
        .call(
            "POST",
            "/bank-accounts",
            json!({"kind":"bank","currency":"CNY","account_name":"fixture bank",
                   "account_no_token":uuid::Uuid::new_v4().to_string(),"opened_on":"2020-01-01"}),
        )
        .await;
    assert_eq!(status, 201, "{bank}");
    let account = bank["bank_account_id"].as_str().unwrap();

    let settlement = json!({"source":"bank","bank_account_id":account,"bank_reference":uuid::Uuid::new_v4().to_string(),
        "bank_business_date":"2023-01-01","partner_id":uuid::Uuid::new_v4(),"book":"customer","direction":"in",
        "currency":"CNY","amount_minor":"100","counterparty_name":"fixture payer",
        "counterparty_last_four":"0420","evidence_ref":"fixture:slip"});
    let (status, body) = session
        .call("POST", "/settlements", settlement.clone())
        .await;
    assert_eq!(status, 201, "{body}");

    let mut changed = settlement.clone();
    changed["amount_minor"] = json!("101");
    let (status, conflict) = session.call("POST", "/settlements", changed).await;
    assert_eq!(status, 409, "{conflict}");
    assert_eq!(conflict["code"], "BANK_FLOW_CONFLICT");
    assert_eq!(conflict["details"]["settlement_id"], body["settlement_id"]);
    let (status, original) = session
        .call(
            "GET",
            &format!("/settlements/{}", body["settlement_id"].as_str().unwrap()),
            Value::Null,
        )
        .await;
    assert_eq!(status, 200, "{original}");
    assert_eq!(original["amount_minor"], "100");

    let (status, closed) = session
        .call(
            "POST",
            &format!("/bank-accounts/{account}/close"),
            json!({"expected_version":1,"closed_on":"2024-01-01"}),
        )
        .await;
    assert_eq!(status, 200, "{closed}");

    // A brand-new voucher dated before the closing day is still a new registration and
    // must not be accepted on a closed account.
    let (status, body) = session
        .call(
            "POST",
            "/settlements",
            json!({"source":"bank","bank_account_id":account,"bank_reference":uuid::Uuid::new_v4().to_string(),
                "bank_business_date":"2022-01-01","partner_id":uuid::Uuid::new_v4(),"book":"customer","direction":"in",
                "currency":"CNY","amount_minor":"200","counterparty_name":"fixture payer",
                "counterparty_last_four":"0420","evidence_ref":"fixture:slip-2"}),
        )
        .await;
    assert_eq!(status, 409, "{body}");
    assert_eq!(body["code"], "BANK_ACCOUNT_CLOSED");

    // Idempotent replay of the voucher registered before closing still returns its receipt.
    let (status, replay) = session.call("POST", "/settlements", settlement).await;
    assert_eq!(status, 201, "{replay}");
    assert_eq!(replay["status"], "draft");
}

#[tokio::test]
#[ignore = "needs disposable PostgreSQL via FINANCE_TEST_DATABASE_URL"]
async fn opening_balance_sign_follows_account_kind() {
    let session = setup().await;
    let mut created = Vec::new();
    for (kind, name) in [("bank", "fixture bank"), ("cash", "fixture cash")] {
        let (status, account) = session
            .call(
                "POST",
                "/bank-accounts",
                json!({"kind":kind,"currency":"CNY","account_name":name,
                       "account_no_token":(kind == "bank").then(|| uuid::Uuid::new_v4().to_string()),
                       "opened_on":"2020-01-01"}),
            )
            .await;
        assert_eq!(status, 201, "{account}");
        created.push((
            kind,
            account["bank_account_id"].as_str().unwrap().to_string(),
        ));
    }
    for (kind, account) in created {
        let (status, body) = session
            .call(
                "POST",
                "/bank-opening-balances",
                json!({"bank_account_id":account,"as_of":"2020-06-01","currency":"CNY",
                       "amount_minor":"-100","evidence_ref":"fixture:statement"}),
            )
            .await;
        if kind == "bank" {
            assert_eq!(status, 201, "{body}");
        } else {
            assert_eq!(status, 422, "{body}");
        }
    }
}

#[tokio::test]
#[ignore = "needs disposable PostgreSQL via FINANCE_TEST_DATABASE_URL"]
async fn aging_keeps_undated_and_held_open_items_and_uses_exclusive_midnight() {
    let session = setup().await;
    let db = PgPoolOptions::new()
        .connect(&std::env::var("FINANCE_TEST_DATABASE_URL").unwrap())
        .await
        .unwrap();
    let org: uuid::Uuid = session.org.parse().unwrap();
    let partner = uuid::Uuid::new_v4();
    for (due, applied, held) in [
        (None, 200_i64, 800_i64),
        (Some("2000-01-01"), 300, 0),
        (Some("2000-01-01"), 1000, 0),
    ] {
        let id = uuid::Uuid::new_v4();
        sqlx::query("INSERT INTO clearing_item(org_id,id,kind,partner_id,book,side,currency,amount_minor,applied_minor,held_minor)
            VALUES($1,$2,'trade',$3,'supplier','credit','CNY',1000,$4,$5)").bind(org).bind(id).bind(partner).bind(applied).bind(held).execute(&db).await.unwrap();
        sqlx::query("INSERT INTO open_item(org_id,id,source_system,posting_id,doc_id,line_id,entry_type,due_on)
            VALUES($1,$2,'opening',$2,$2,$2,'opening',$3::text::date)").bind(org).bind(id).bind(due).execute(&db).await.unwrap();
    }
    let path = format!("/reports/aging?partner_id={partner}&book=supplier");
    let (status, first) = session
        .call("GET", &format!("{path}&limit=1"), Value::Null)
        .await;
    assert_eq!(status, 200, "{first}");
    assert_eq!(first["items"][0]["unapplied_minor"], "700");
    assert_eq!(first["items"][0]["item_count"], 1);
    let cursor = first["next_cursor"].as_str().unwrap();
    let (_, second) = session
        .call("GET", &format!("{path}&cursor={cursor}"), Value::Null)
        .await;
    let undated = &second["items"][0];
    assert_eq!(undated["due_status"], "undated");
    assert!(undated["overdue_days"].is_null());
    assert_eq!(undated["unapplied_minor"], "800");
    let (status, _) = session
        .call(
            "GET",
            &format!("{path}&direction=debit&cursor={cursor}"),
            Value::Null,
        )
        .await;
    assert_eq!(status, 400);
    let (_, evidence) = session
        .call(
            "GET",
            &format!(
                "/open-items?partner_id={partner}&direction=credit&due_on=undated&outstanding=true"
            ),
            Value::Null,
        )
        .await;
    assert_eq!(evidence["items"].as_array().unwrap().len(), 1);
    assert_eq!(evidence["items"][0]["available_minor"], "0");
    let history = uuid::Uuid::new_v4();
    sqlx::query("INSERT INTO finance_snapshot(org_id,snapshot_id,cutoff,items,allocations)
        SELECT $1,$2,'2000-01-03 00:00:00+08',jsonb_agg(data),'[]' FROM finance_open_read WHERE org_id=$1").bind(org).bind(history).execute(&db).await.unwrap();
    let (_, old) = session
        .call(
            "GET",
            &format!("{path}&as_of=2000-01-02T16:00:00Z"),
            Value::Null,
        )
        .await;
    assert_eq!(old["snapshot_id"], json!(history));
    assert_eq!(old["report_date"], "2000-01-02");
    assert_eq!(old["items"][0]["overdue_days"], 1);
}
