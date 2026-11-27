use super::*;
use axum::{
    Json, Router,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    routing::post,
};
use hyper_util::{
    rt::{TokioExecutor, TokioIo},
    server::conn::auto::Builder,
    service::TowerToHyperService,
};
use rcgen::{BasicConstraints, CertificateParams, IsCa, KeyPair};
use serde_json::json;
use std::{
    fs,
    sync::{Arc, Mutex},
};
use tokio_rustls::{
    TlsAcceptor,
    rustls::{ServerConfig, pki_types::PrivatePkcs8KeyDer},
};

#[derive(Clone, Debug, PartialEq)]
struct Call {
    path: String,
    key: String,
    body: Value,
}
#[derive(Default)]
struct Receiver {
    calls: Mutex<Vec<Call>>,
    first_arrived: tokio::sync::Notify,
    release_first: tokio::sync::Notify,
}
type Calls = Arc<Receiver>;
async fn receive(
    State(calls): State<Calls>,
    Path(path): Path<String>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    if headers["Authorization"] != "Bearer fixture" {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let prior = {
        let mut seen = calls.calls.lock().unwrap();
        let prior = seen.iter().any(|r| r.path == path);
        seen.push(Call {
            path: path.clone(),
            key: headers["Idempotency-Key"].to_str().unwrap().to_owned(),
            body,
        });
        prior
    };
    if path == "fenced" && !prior {
        calls.first_arrived.notify_one();
        calls.release_first.notified().await;
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    match path.as_str() {
        "hook" if !prior => {
            return (StatusCode::SERVICE_UNAVAILABLE, [("Retry-After", "60")]).into_response();
        }
        "unsafe" => StatusCode::INTERNAL_SERVER_ERROR,
        _ => StatusCode::ACCEPTED,
    }
    .into_response()
}

async fn receiver(calls: Calls, ca_path: &std::path::Path) -> anyhow::Result<String> {
    let mut params = CertificateParams::default();
    params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let ca = rcgen::CertifiedIssuer::self_signed(params, KeyPair::generate()?)?;
    fs::write(ca_path, ca.pem())?;
    let key = KeyPair::generate()?;
    let cert = CertificateParams::new(vec!["127.0.0.1".into()])?.signed_by(&key, &ca)?;
    let tls = ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(
            vec![cert.der().clone()],
            PrivatePkcs8KeyDer::from(key.serialize_der()).into(),
        )?;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let tls = TlsAcceptor::from(Arc::new(tls));
    let app = Router::new()
        .route("/{target}", post(receive))
        .with_state(calls);
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let tls = tls.clone();
            let svc = TowerToHyperService::new(app.clone());
            tokio::spawn(async move {
                if let Ok(stream) = tls.accept(stream).await {
                    let _ = Builder::new(TokioExecutor::new())
                        .serve_connection(TokioIo::new(stream), svc)
                        .await;
                }
            });
        }
    });
    Ok(format!("https://{address}"))
}

async fn seed(db: &PgPool) -> sqlx::Result<()> {
    sqlx::raw_sql(include_str!(
        "../../../application/tests/purchase_fixture.sql"
    ))
    .execute(db)
    .await?;
    sqlx::raw_sql("INSERT INTO member_role SELECT org_id,id,'warehouse_operator' FROM member;
        UPDATE sku SET tracking_mode='lot',expiry_required=true,warning_days=2;
        INSERT INTO stock_control SELECT w.org_id,w.id,s.id FROM warehouse w JOIN sku s USING(org_id);
        INSERT INTO lot(org_id,id,sku_id,internal_no,tracking_mode,label_snapshot,first_received_at,expires_on)
            SELECT org_id,'00000000-0000-0000-0000-000000000007',id,'milk1','lot','{}',now(),(now() AT TIME ZONE 'Asia/Shanghai')::date FROM sku;
        INSERT INTO stock_balance(org_id,id,warehouse_id,sku_id,lot_id,quality,on_hand)
            SELECT w.org_id,gen_random_uuid(),w.id,l.sku_id,l.id,'qualified',2 FROM warehouse w JOIN lot l USING(org_id);")
        .execute(db).await?;
    Ok(())
}

#[sqlx::test(migrations = "../../migrations")]
async fn https_targets_retry_independently_and_uncertain_leases_require_evidence(
    db: PgPool,
) -> anyhow::Result<()> {
    let files = tempfile::tempdir()?;
    let ca = files.path().join("ca.pem");
    let calls = Calls::default();
    let base = receiver(calls.clone(), &ca).await?;
    let mut targets = Vec::new();
    for (name, channel, key, window) in [
        ("mail", "email", "operator", 0),
        ("hook", "webhook", "operator", 300),
        ("unsafe", "webhook", "ops", 0),
    ] {
        let mut t = json!({"org_id":Uuid::from_u128(1),"member_id":Uuid::from_u128(2),"target_ref":key,
            "channel":channel,"endpoint":format!("{base}/{name}"),"idempotency_window_seconds":window,"bearer_token":"fixture"});
        if name == "mail" {
            t["to"] = json!("operator@example.test");
            t["from"] = json!("psi@example.test");
        }
        targets.push(t);
    }
    let path = files.path().join("channels.json");
    fs::write(
        &path,
        serde_json::to_vec(&json!({"targets":targets,"ca_file":ca}))?,
    )?;
    let sender = Dispatcher::load(&path)?;
    let clock = psi_clock::Clock::default();
    seed(&db).await?;
    assert!(crate::expiry::scan_next(&db, Some(&sender)).await?);
    let (mail, web) = tokio::join!(
        sender.deliver_next(&db, Channel::Email, &clock),
        sender.deliver_next(&db, Channel::Webhook, &clock)
    );
    // Two channel claimers may contend briefly on the same alert row.
    if !mail? {
        assert!(sender.deliver_next(&db, Channel::Email, &clock).await?);
    }
    web?;
    while sender.deliver_next(&db, Channel::Webhook, &clock).await? {}
    assert!(sqlx::query_scalar::<_,bool>("SELECT next_attempt_at>now()+interval '50 seconds' FROM alert_delivery WHERE status='failed'")
        .fetch_one(&db).await?);
    sqlx::query("UPDATE stock_balance SET on_hand=1")
        .execute(&db)
        .await?;
    sqlx::query("UPDATE job_schedule SET next_run_at=now() WHERE job_name='expiry_scan'")
        .execute(&db)
        .await?;
    assert!(crate::expiry::scan_next(&db, Some(&sender)).await?);
    sqlx::query("UPDATE alert_delivery SET next_attempt_at=now() WHERE status='failed'")
        .execute(&db)
        .await?;
    assert!(sender.deliver_next(&db, Channel::Webhook, &clock).await?);
    let states: Vec<(String,String,String,i32)> = sqlx::query_as("SELECT channel,target_ref,status,attempts FROM alert_delivery WHERE channel<>'in_app' ORDER BY channel,target_ref").fetch_all(&db).await?;
    assert_eq!(
        states,
        vec![
            ("email".into(), "operator".into(), "sent".into(), 1),
            ("webhook".into(), "operator".into(), "sent".into(), 2),
            ("webhook".into(), "ops".into(), "review".into(), 1)
        ]
    );
    {
        let calls = calls.calls.lock().unwrap();
        let hooks: Vec<_> = calls.iter().filter(|c| c.path == "hook").collect();
        assert_eq!(hooks.len(), 2);
        assert_eq!(hooks[0], hooks[1]);
        assert_eq!(hooks[0].body["payload"]["on_hand"], "2.000000");
        let mail = calls.iter().find(|c| c.path == "mail").unwrap();
        assert_eq!(mail.body["to"], json!(["operator@example.test"]));
        assert!(mail.body["text"].as_str().unwrap().contains("2.000000"));
    }
    // A process died after claiming. Both an unprotected and an expired protected attempt are ambiguous.
    sqlx::query("UPDATE alert_delivery SET status='sending',sent_at=NULL,lease_until=now()-interval '1 minute',
        first_attempt_at=now()-interval '10 minutes',attempt_id=gen_random_uuid(),next_attempt_at=now() WHERE channel='webhook'").execute(&db).await?;
    for _ in 0..2 {
        assert!(sender.deliver_next(&db, Channel::Webhook, &clock).await?);
    }
    let reviewed: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM alert_delivery WHERE status='review' AND uncertain",
    )
    .fetch_one(&db)
    .await?;
    assert_eq!(reviewed, 2);
    sqlx::query("DELETE FROM warehouse_grant")
        .execute(&db)
        .await?;
    sqlx::query("UPDATE alert_delivery SET status='pending',uncertain=false WHERE channel='email'")
        .execute(&db)
        .await?;
    sqlx::query("UPDATE alert_delivery SET next_attempt_at=now() WHERE channel='email'")
        .execute(&db)
        .await?;
    assert!(sender.deliver_next(&db, Channel::Email, &clock).await?);
    assert_eq!(
        sqlx::query_scalar::<_, String>("SELECT status FROM alert_delivery WHERE channel='email'")
            .fetch_one(&db)
            .await?,
        "stopped"
    );
    assert_eq!(calls.calls.lock().unwrap().len(), 4);
    Ok(())
}

#[sqlx::test(migrations = "../../migrations")]
async fn a_late_network_failure_cannot_overwrite_the_new_workers_receipt(
    db: PgPool,
) -> anyhow::Result<()> {
    seed(&db).await?;
    let files = tempfile::tempdir()?;
    let ca = files.path().join("ca.pem");
    let calls = Calls::default();
    let base = receiver(calls.clone(), &ca).await?;
    let path = files.path().join("channels.json");
    fs::write(
        &path,
        serde_json::to_vec(&json!({"ca_file":ca,"targets":[{
        "org_id":Uuid::from_u128(1),"member_id":Uuid::from_u128(2),"target_ref":"duty","channel":"webhook",
        "endpoint":format!("{base}/fenced"),"bearer_token":"fixture","idempotency_window_seconds":300}]}))?,
    )?;
    let sender = Dispatcher::load(&path)?;
    let clock = psi_clock::Clock::default();
    assert!(crate::expiry::scan_next(&db, Some(&sender)).await?);
    let takeover = async {
        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            calls.first_arrived.notified(),
        )
        .await?;
        assert!(!sender.deliver_next(&db, Channel::Webhook, &clock).await?);
        sqlx::query(
            "UPDATE alert_delivery SET lease_until=clock_timestamp() WHERE channel='webhook'",
        )
        .execute(&db)
        .await?;
        assert!(sender.deliver_next(&db, Channel::Webhook, &clock).await?);
        calls.release_first.notify_one();
        Ok::<_, anyhow::Error>(())
    };
    let (initial, latest) =
        tokio::join!(sender.deliver_next(&db, Channel::Webhook, &clock), takeover);
    latest?;
    assert!(initial?);
    let result: (String, i32, bool) = sqlx::query_as(
        "SELECT status,attempts,uncertain FROM alert_delivery WHERE channel='webhook'",
    )
    .fetch_one(&db)
    .await?;
    assert_eq!(result, ("sent".into(), 2, false));
    let seen = calls.calls.lock().unwrap();
    assert_eq!(seen.len(), 2);
    assert_eq!(seen[0], seen[1]);
    Ok(())
}
