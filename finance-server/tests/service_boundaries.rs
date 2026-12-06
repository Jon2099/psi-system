use finance_server::{
    App, account, integration, migrate, replay_outbox, router, run_grpc, run_mcp, run_worker,
    seed_simulation,
};
use rcgen::{BasicConstraints, CertificateParams, ExtendedKeyUsagePurpose, IsCa, KeyPair, SanType};
use serde_json::{Value, json};
use sqlx::postgres::PgPoolOptions;
use std::{
    collections::HashSet,
    net::{SocketAddr, TcpListener},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tonic::{
    Request, Response, Status,
    transport::{
        Certificate, Channel, ClientTlsConfig, Endpoint, Identity, Server, ServerTlsConfig,
    },
};
use uuid::Uuid;

#[derive(Clone)]
struct PsiInbox {
    first: Uuid,
    rejecting: Arc<AtomicBool>,
}

#[tonic::async_trait]
impl integration::event_inbox_server::EventInbox for PsiInbox {
    async fn deliver(
        &self,
        request: Request<integration::EventEnvelope>,
    ) -> Result<Response<integration::DeliveryReceipt>, Status> {
        let event = request.into_inner();
        if event.event_id == self.first.to_string() && self.rejecting.load(Ordering::Relaxed) {
            return Err(Status::invalid_argument("fixture rejection"));
        }
        Ok(Response::new(integration::DeliveryReceipt {
            event_id: event.event_id,
        }))
    }
}

#[tokio::test]
#[ignore = "needs disposable PostgreSQL via FINANCE_TEST_DATABASE_URL"]
async fn outbox_dead_letter_and_replay_preserve_event_order() -> anyhow::Result<()> {
    let db = PgPoolOptions::new()
        .connect(&std::env::var("FINANCE_TEST_DATABASE_URL")?)
        .await?;
    migrate(&db, true).await?;
    let seed = seed_simulation(&db).await?;
    let org: Uuid = serde_json::from_value(seed["org_id"].clone())?;
    let aggregate = Uuid::now_v7();
    let first = Uuid::now_v7();
    let second = Uuid::now_v7();
    let independent = Uuid::now_v7();
    for (id, aggregate, version, attempts) in [
        (first, aggregate, 1_i64, 15_i32),
        (second, aggregate, 2, 0),
        (independent, Uuid::now_v7(), 1, 0),
    ] {
        sqlx::query(
            "INSERT INTO finance_outbox
             (org_id,event_id,destination,aggregate_id,aggregate_version,kind,payload,attempts)
             VALUES ($1,$2,'psi',$3,$4,'FinanceEntryPosted.v1','{}',$5)",
        )
        .bind(org)
        .bind(id)
        .bind(aggregate)
        .bind(version)
        .bind(attempts)
        .execute(&db)
        .await?;
    }

    let rejecting = Arc::new(AtomicBool::new(true));
    let address = port();
    let pki = Pki::new()?;
    let (stop_psi, psi_stopped) = tokio::sync::oneshot::channel();
    let psi = tokio::spawn(
        Server::builder()
            .tls_config(pki.server(&pki.leaf("psi-server")?))?
            .add_service(integration::event_inbox_server::EventInboxServer::new(
                PsiInbox {
                    first,
                    rejecting: rejecting.clone(),
                },
            ))
            .serve_with_shutdown(address, async {
                let _ = psi_stopped.await;
            }),
    );
    ready(address).await;
    let (stop_worker, worker_stopped) = tokio::sync::oneshot::channel();
    let worker = tokio::spawn(run_worker(
        App {
            db: db.clone(),
            simulation: true,
            account: None,
            psi: Some(pki.channel(address, &pki.leaf("finance-server")?)?),
            cursor_key: [0; 32],
            organization_names: Default::default(),
        },
        async {
            let _ = worker_stopped.await;
        },
    ));
    tokio::time::timeout(Duration::from_secs(6), async {
        loop {
            let (dead, delivered): (bool, bool) = sqlx::query_as(
                "SELECT
                    EXISTS(SELECT 1 FROM finance_outbox WHERE org_id=$1 AND event_id=$2
                           AND dead_at IS NOT NULL AND attempts=16 AND lease_id IS NULL),
                    EXISTS(SELECT 1 FROM finance_outbox WHERE org_id=$1 AND event_id=$3
                           AND delivered_at IS NOT NULL)",
            )
            .bind(org)
            .bind(first)
            .bind(independent)
            .fetch_one(&db)
            .await?;
            if dead && delivered {
                return Ok::<_, sqlx::Error>(());
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await??;
    let (second_attempts,): (i32,) =
        sqlx::query_as("SELECT attempts FROM finance_outbox WHERE org_id=$1 AND event_id=$2")
            .bind(org)
            .bind(second)
            .fetch_one(&db)
            .await?;
    assert_eq!(second_attempts, 0);

    rejecting.store(false, Ordering::Relaxed);
    for _ in 0..2 {
        replay_outbox(&db, org, first, "receiver repaired").await?;
    }
    tokio::time::timeout(Duration::from_secs(6), async {
        loop {
            let ordered: bool = sqlx::query_scalar(
                "SELECT (first.delivered_at <= later.delivered_at) IS TRUE AND first.attempts=1
                        AND first.dead_at IS NULL AND first.last_error IS NULL
                 FROM finance_outbox first JOIN finance_outbox later USING (org_id)
                 WHERE first.org_id=$1 AND first.event_id=$2 AND later.event_id=$3",
            )
            .bind(org)
            .bind(first)
            .bind(second)
            .fetch_one(&db)
            .await?;
            if ordered {
                return Ok::<_, sqlx::Error>(());
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await??;
    let audits: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM finance_audit WHERE org_id=$1 AND subject_id=$2
         AND action='maintenance.outbox_replay' AND details->>'reason'='receiver repaired'",
    )
    .bind(org)
    .bind(first)
    .fetch_one(&db)
    .await?;
    assert_eq!(audits, 1);
    let _ = stop_worker.send(());
    tokio::time::timeout(Duration::from_secs(2), worker).await??;
    let _ = stop_psi.send(());
    tokio::time::timeout(Duration::from_secs(2), psi).await???;
    Ok(())
}

#[derive(Clone)]
struct Account {
    org: String,
    subject: String,
    revoked: Arc<AtomicBool>,
}

#[tonic::async_trait]
impl account::token_service_server::TokenService for Account {
    async fn introspect(
        &self,
        request: Request<account::IntrospectRequest>,
    ) -> Result<Response<account::IntrospectResponse>, Status> {
        let (audience, actor, scopes) = match request.into_inner().token.as_str() {
            "ledger-http" => ("finance-api", "", vec![]),
            "ledger-mcp" if !self.revoked.load(Ordering::Relaxed) => (
                "finance-mcp",
                "agent-gateway",
                ["finance.items.read", "finance.differences.read"]
                    .into_iter()
                    .map(str::to_owned)
                    .collect(),
            ),
            _ => return Ok(Response::new(Default::default())),
        };
        Ok(Response::new(account::IntrospectResponse {
            active: true,
            issuer: "urn:psi:finance-demo".into(),
            subject: self.subject.clone(),
            org_id: self.org.clone(),
            audience: audience.into(),
            token_type: "Bearer".into(),
            actor: actor.into(),
            scopes,
            ..Default::default()
        }))
    }
}

struct Pki {
    ca: rcgen::CertifiedIssuer<'static, KeyPair>,
}
impl Pki {
    fn new() -> anyhow::Result<Self> {
        let mut params = CertificateParams::default();
        params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        let ca = rcgen::CertifiedIssuer::self_signed(params, KeyPair::generate()?)?;
        Ok(Self { ca })
    }
    fn leaf(&self, workload: &str) -> anyhow::Result<(String, String)> {
        let mut params = CertificateParams::new(vec!["localhost".to_string()])?;
        params.subject_alt_names.push(SanType::URI(
            format!("spiffe://psi.local/{workload}").try_into()?,
        ));
        params.extended_key_usages = vec![
            ExtendedKeyUsagePurpose::ClientAuth,
            ExtendedKeyUsagePurpose::ServerAuth,
        ];
        let key = KeyPair::generate()?;
        let cert = params.signed_by(&key, &self.ca)?;
        Ok((cert.pem(), key.serialize_pem()))
    }
    fn server(&self, leaf: &(String, String)) -> ServerTlsConfig {
        ServerTlsConfig::new()
            .client_ca_root(Certificate::from_pem(self.ca.pem()))
            .identity(Identity::from_pem(&leaf.0, &leaf.1))
    }
    fn channel(&self, address: SocketAddr, leaf: &(String, String)) -> anyhow::Result<Channel> {
        Ok(Endpoint::from_shared(format!("https://{address}"))?
            .tls_config(
                ClientTlsConfig::new()
                    .domain_name("localhost")
                    .ca_certificate(Certificate::from_pem(self.ca.pem()))
                    .identity(Identity::from_pem(&leaf.0, &leaf.1)),
            )?
            .timeout(Duration::from_secs(2))
            .connect_lazy())
    }
}
fn port() -> SocketAddr {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
}
async fn ready(address: SocketAddr) {
    for _ in 0..80 {
        if tokio::net::TcpStream::connect(address).await.is_ok() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("service failed to start at {address}");
}

#[tokio::test]
#[ignore = "needs disposable PostgreSQL via FINANCE_TEST_DATABASE_URL"]
async fn grpc_and_mcp_use_workload_identity_and_live_permissions() -> anyhow::Result<()> {
    let database = std::env::var("FINANCE_TEST_DATABASE_URL")?;
    let db = PgPoolOptions::new()
        .max_connections(8)
        .connect(&database)
        .await?;
    migrate(&db, true).await?;
    let seed = seed_simulation(&db).await?;
    let org: Uuid = serde_json::from_value(seed["org_id"].clone())?;
    let member: Uuid = serde_json::from_value(seed["actors"]["viewer"]["member_id"].clone())?;
    let subject: String =
        sqlx::query_scalar("SELECT subject FROM finance_member WHERE org_id=$1 AND id=$2")
            .bind(org)
            .bind(member)
            .fetch_one(&db)
            .await?;
    let revoked = Arc::new(AtomicBool::new(false));
    let mock = Account {
        org: org.to_string(),
        subject,
        revoked: revoked.clone(),
    };
    let pki = Pki::new()?;
    let finance_leaf = pki.leaf("finance-server")?;
    let psi_leaf = pki.leaf("psi-server")?;
    let gateway_leaf = pki.leaf("agent-gateway")?;

    let account_address = port();
    let account_server = Server::builder()
        .tls_config(pki.server(&pki.leaf("account-server")?))?
        .add_service(account::token_service_server::TokenServiceServer::new(mock))
        .serve(account_address);
    let account_task = tokio::spawn(account_server);
    ready(account_address).await;
    let app = App {
        db: db.clone(),
        simulation: true,
        account: Some(pki.channel(account_address, &finance_leaf)?),
        psi: None,
        cursor_key: [37; 32],
        organization_names: Default::default(),
    };
    let worker = tokio::spawn(run_worker(app.clone(), std::future::pending()));
    let grpc_address = port();
    let grpc = tokio::spawn(run_grpc(
        app.clone(),
        grpc_address,
        pki.server(&finance_leaf),
        HashSet::from([org]),
        std::future::pending(),
    ));
    ready(grpc_address).await;
    let posting = Uuid::now_v7();
    let now = chrono::Utc::now().to_rfc3339();
    let event = integration::EventEnvelope {
        event_id: Uuid::now_v7().to_string(),
        r#type: "TradePosted.v1".into(),
        producer: "psi".into(),
        org_id: org.to_string(),
        aggregate_id: posting.to_string(),
        aggregate_version: 1,
        occurred_at: now,
        correlation_id: posting.to_string(),
        payload_json: serde_json::to_vec(&json!({
            "posting_id":posting,"doc_id":Uuid::new_v4(),"trade_type":"shipment","partner_id":Uuid::new_v4(),
            "currency":"CNY","lines":[{"line_id":Uuid::new_v4(),"order_line_id":Uuid::new_v4(),
                "amount_minor":"937","cost_minor":"7"}]
        }))?,
    };
    use finance_server::reversal::{
        TradeReceiptRequest, trade_reconciliation_service_client::TradeReconciliationServiceClient,
    };
    let probe = TradeReceiptRequest {
        org_id: org.to_string(),
        posting_id: posting.to_string(),
        aggregate_version: 1,
    };
    let mut ledger = TradeReconciliationServiceClient::new(pki.channel(grpc_address, &psi_leaf)?);
    let mut unauthorized =
        TradeReconciliationServiceClient::new(pki.channel(grpc_address, &gateway_leaf)?);
    assert_eq!(
        unauthorized
            .get_receipt(probe.clone())
            .await
            .unwrap_err()
            .code(),
        tonic::Code::PermissionDenied
    );
    let mut foreign_probe = probe.clone();
    foreign_probe.org_id = Uuid::new_v4().to_string();
    assert_eq!(
        ledger.get_receipt(foreign_probe).await.unwrap_err().code(),
        tonic::Code::PermissionDenied
    );
    let missing = ledger.get_receipt(probe.clone()).await?.into_inner();
    assert_eq!(missing.status, "missing");
    assert!(!missing.source_watermark.is_empty() && missing.receipt.is_none());
    let mut alien = integration::event_inbox_client::EventInboxClient::new(
        pki.channel(grpc_address, &gateway_leaf)?,
    );
    assert_eq!(
        alien.deliver(event.clone()).await.unwrap_err().code(),
        tonic::Code::PermissionDenied
    );
    let mut psi = integration::event_inbox_client::EventInboxClient::new(
        pki.channel(grpc_address, &psi_leaf)?,
    );
    let mut foreign = event.clone();
    foreign.org_id = Uuid::new_v4().to_string();
    assert_eq!(
        psi.deliver(foreign).await.unwrap_err().code(),
        tonic::Code::PermissionDenied
    );
    assert_eq!(
        psi.deliver(event.clone()).await?.into_inner().event_id,
        event.event_id
    );
    assert_eq!(
        psi.deliver(event.clone()).await?.into_inner().event_id,
        event.event_id
    );
    let http_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let http_address = http_listener.local_addr()?;
    let http_app = app.clone();
    let http = tokio::spawn(async move { axum::serve(http_listener, router(http_app)).await });
    let client = reqwest::Client::new();
    let open_url = format!("http://{http_address}/api/v1/open-items?posting_id={posting}");
    let mut found = false;
    for _ in 0..80 {
        let result: Value = client
            .get(&open_url)
            .bearer_auth("ledger-http")
            .header("X-Org-Id", org.to_string())
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        if result["items"]
            .as_array()
            .is_some_and(|items| items.len() == 1)
        {
            assert_eq!(result["items"][0]["original_minor"], "937");
            found = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(found, "gRPC event was not booked");

    let booked = ledger.get_receipt(probe.clone()).await?.into_inner();
    assert_eq!(booked.status, "booked");
    assert_eq!(booked.received_event_id, event.event_id);
    assert_eq!(booked.lines.len(), 1);
    assert_eq!(
        (booked.lines[0].amount_minor, booked.lines[0].cost_minor),
        (937, 7)
    );
    let original = booked.receipt.unwrap();
    let event_id: Uuid = original.event_id.parse()?;
    sqlx::query("UPDATE finance_outbox SET delivered_at=now()-interval '91 days' WHERE org_id=$1 AND event_id=$2")
        .bind(org).bind(event_id).execute(&db).await?;
    finance_server::archive_events(&db).await?;
    assert_eq!(
        ledger
            .get_receipt(probe)
            .await?
            .into_inner()
            .receipt
            .unwrap(),
        original
    );
    verify_trade_scan(
        &db,
        org,
        posting,
        pki.channel(grpc_address, &psi_leaf)?,
        pki.channel(grpc_address, &gateway_leaf)?,
    )
    .await?;
    verify_replacement_fencing(
        &db,
        org,
        pki.channel(grpc_address, &psi_leaf)?,
        event.clone(),
    )
    .await?;
    let mcp_address = port();
    let mcp = tokio::spawn(run_mcp(
        app,
        mcp_address,
        pki.ca.pem().into_bytes(),
        finance_leaf.0.into_bytes(),
        finance_leaf.1.into_bytes(),
        std::future::pending(),
    ));
    ready(mcp_address).await;
    let mcp_client = reqwest::Client::builder()
        .add_root_certificate(reqwest::Certificate::from_pem(pki.ca.pem().as_bytes())?)
        .identity(reqwest::Identity::from_pem(
            format!("{}{}", gateway_leaf.0, gateway_leaf.1).as_bytes(),
        )?)
        .build()?;
    let url = format!("https://localhost:{}/mcp", mcp_address.port());
    let send = |token: &str, body: Value| {
        mcp_client
            .post(&url)
            .bearer_auth(token)
            .header("Accept", "application/json, text/event-stream")
            .header("MCP-Protocol-Version", "2025-11-25")
            .json(&body)
            .send()
    };
    let tools = json!({"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}});
    assert_eq!(send("ledger-http", tools.clone()).await?.status(), 401);
    let list: Value = send("ledger-mcp", tools.clone())
        .await?
        .error_for_status()?
        .json()
        .await?;
    let mut names: Vec<_> = list["result"]["tools"]
        .as_array()
        .expect("tool list")
        .iter()
        .map(|tool| tool["name"].as_str().expect("tool name"))
        .collect();
    names.sort_unstable();
    assert_eq!(names, ["finance_open_items", "finance_self_organization"]);
    let membership: Value = send(
        "ledger-mcp",
        json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{
            "name":"finance_self_organization","arguments":{}
        }}),
    )
    .await?
    .error_for_status()?
    .json()
    .await?;
    assert_eq!(
        membership["result"]["structuredContent"]["data"],
        json!({"org_id":org,"active":true,"roles":["viewer"]})
    );
    let query = json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{
        "name":"finance_open_items","arguments":{"book":"customer","posting_id":posting}
    }});
    let result: Value = send("ledger-mcp", query.clone())
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(
        result["result"]["structuredContent"]["data"]["items"][0]["original_minor"], "937",
        "{result}"
    );
    for (outstanding, expected) in [(true, 1), (false, 0)] {
        let mut filtered = query.clone();
        filtered["params"]["arguments"]["outstanding"] = json!(outstanding);
        let result: Value = send("ledger-mcp", filtered)
            .await?
            .error_for_status()?
            .json()
            .await?;
        assert_eq!(
            result["result"]["structuredContent"]["data"]["items"]
                .as_array()
                .expect("filtered open items")
                .len(),
            expected
        );
    }
    let supplier = Uuid::new_v4();
    sqlx::query(
        "WITH fixture AS (
            INSERT INTO clearing_item(org_id,id,kind,partner_id,book,side,currency,amount_minor,applied_minor,held_minor)
            SELECT $1,gen_random_uuid(),'trade',$2,'supplier',CASE WHEN n=28 THEN 'debit' ELSE 'credit' END,
                'CNY',100,CASE WHEN n=27 THEN 100 ELSE 10 END,CASE WHEN n=1 THEN 90 ELSE 0 END
            FROM generate_series(1,28) n RETURNING org_id,id
        )
        INSERT INTO open_item(org_id,id,source_system,posting_id,doc_id,line_id,entry_type)
        SELECT org_id,id,'opening',id,id,id,'opening' FROM fixture",
    )
    .bind(org)
    .bind(supplier)
    .execute(&db)
    .await?;
    let mut supplier_query = query.clone();
    supplier_query["params"]["arguments"] = json!({
        "book":"supplier","direction":"credit","partner_id":supplier,"outstanding":true,"limit":25
    });
    let first_page: Value = send("ledger-mcp", supplier_query.clone())
        .await?
        .error_for_status()?
        .json()
        .await?;
    let page = &first_page["result"]["structuredContent"]["data"];
    assert_eq!(page["items"].as_array().unwrap().len(), 25);
    assert!(page["next_cursor"].is_string());

    let args = supplier_query["params"]["arguments"]
        .as_object_mut()
        .unwrap();
    args.remove("limit");
    args.insert(
        "aggregate".into(),
        json!({"operation":"sum","field":"unapplied_minor"}),
    );
    let read_supplier = |query: Value| async move {
        send("ledger-mcp", query)
            .await?
            .error_for_status()?
            .json::<Value>()
            .await
    };
    for (operation, expected) in [
        ("sum", "2340"),
        ("count", "26"),
        ("min", "90"),
        ("max", "90"),
    ] {
        supplier_query["params"]["arguments"]["aggregate"]["operation"] = json!(operation);
        let answer = read_supplier(supplier_query.clone()).await?;
        let data = &answer["result"]["structuredContent"]["data"];
        assert_eq!(data["scope"], supplier_query["params"]["arguments"]);
        assert_eq!(
            data["summary"],
            json!({"currency":"CNY","value":expected,"item_count":26})
        );
        assert_eq!(data["mode"], "realtime");
        assert!(data.get("items").is_none() && data["next_cursor"].is_null());
    }
    supplier_query["params"]["arguments"]["aggregate"]["operation"] = json!("sum");
    let mut invalid_aggregate = supplier_query.clone();
    invalid_aggregate["params"]["arguments"]["limit"] = json!(25);
    assert_eq!(
        read_supplier(invalid_aggregate).await?["error"]["message"],
        "INVALID_FILTER"
    );
    let mut empty_aggregate = supplier_query.clone();
    empty_aggregate["params"]["arguments"]["partner_id"] = json!(Uuid::new_v4());
    assert_eq!(
        read_supplier(empty_aggregate).await?["result"]["structuredContent"]["data"]["summary"],
        json!({"currency":"CNY","value":"0","item_count":0})
    );
    let snapshot = finance_server::issue_snapshot(&db, org).await?;
    supplier_query["params"]["arguments"]["as_of"] = snapshot["cutoff"].clone();
    let answer = read_supplier(supplier_query.clone()).await?;
    let data = &answer["result"]["structuredContent"]["data"];
    assert_eq!(data["scope"], supplier_query["params"]["arguments"]);
    assert_eq!(data["mode"], "historical");
    assert_eq!(data["snapshot_id"], snapshot["snapshot_id"]);
    assert_eq!(data["summary"]["value"], "2340");
    let mut historical_query = query;
    historical_query["params"]["arguments"]["as_of"] = snapshot["cutoff"].clone();
    historical_query["params"]["arguments"]["outstanding"] = json!(true);
    let historical: Value = send("ledger-mcp", historical_query.clone())
        .await?
        .error_for_status()?
        .json()
        .await?;
    let historical = &historical["result"]["structuredContent"]["data"];
    assert_eq!(historical["mode"], "historical");
    assert_eq!(historical["cutoff"], snapshot["cutoff"]);
    assert_eq!(historical["snapshot_id"], snapshot["snapshot_id"]);
    assert_eq!(historical["items"][0]["original_minor"], "937");
    assert!(historical["items"][0].get("available_minor").is_none());
    let cutoff: chrono::DateTime<chrono::Utc> = serde_json::from_value(snapshot["cutoff"].clone())?;
    historical_query["params"]["arguments"]["as_of"] =
        json!(cutoff - chrono::Duration::nanoseconds(1));
    let missing: Value = send("ledger-mcp", historical_query)
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(
        missing["error"]["message"], "HISTORY_NOT_COVERED",
        "{missing}"
    );
    revoked.store(true, Ordering::Relaxed);
    assert_eq!(send("ledger-mcp", tools).await?.status(), 401);
    for task in [
        account_task.abort_handle(),
        grpc.abort_handle(),
        worker.abort_handle(),
        http.abort_handle(),
        mcp.abort_handle(),
    ] {
        task.abort();
    }
    Ok(())
}

async fn verify_trade_scan(
    db: &sqlx::PgPool,
    org: Uuid,
    posting: Uuid,
    psi_peer: Channel,
    foreign_peer: Channel,
) -> anyhow::Result<()> {
    use finance_server::reversal::trade_reconciliation_service_client::TradeReconciliationServiceClient as Client;
    use trade_scan::ListPostingsRequest;

    // Put two historical observations in a separate interval of this disposable database.
    // Only the booking time falls in the window for the genuine, archived posting.
    let before = "2003-01-02T00:00:00Z";
    let after = "2003-01-03T00:00:00Z";
    let mut tx = db.begin().await?;
    sqlx::query(
        "UPDATE clearing_item c SET booked_at='2003-01-02 01:00Z' FROM open_item o
        WHERE (o.org_id,o.id)=(c.org_id,c.id) AND o.org_id=$1 AND o.posting_id=$2",
    )
    .bind(org)
    .bind(posting)
    .execute(&mut *tx)
    .await?;
    let pending = Uuid::from_u128(u128::MAX);
    sqlx::query("WITH fixture AS (
            SELECT jsonb_set(envelope,'{payload,posting_id}',to_jsonb($4::uuid))
                   || jsonb_build_object('event_id',$3::uuid,'aggregate_id',$4::uuid) AS body
            FROM finance_inbox WHERE org_id=$1 AND aggregate_id=$2 AND producer='psi')
        INSERT INTO finance_inbox(producer,event_id,org_id,aggregate_id,aggregate_version,envelope,
            envelope_digest,received_at,next_attempt_at)
        SELECT 'psi',$3,$1,$4,1,body,sha256(convert_to(body::text,'UTF8')),'2003-01-02 02:00Z','infinity' FROM fixture")
        .bind(org).bind(posting).bind(Uuid::now_v7()).bind(pending).execute(&mut *tx).await?;
    tx.commit().await?;
    let q = ListPostingsRequest {
        org_id: org.to_string(),
        window_start: before.into(),
        window_end: after.into(),
        page_size: 1,
        ..Default::default()
    };
    assert_eq!(
        Client::new(foreign_peer)
            .list_postings(q.clone())
            .await
            .unwrap_err()
            .code(),
        tonic::Code::PermissionDenied
    );
    let mut client = Client::new(psi_peer.clone());
    let foreign = ListPostingsRequest {
        org_id: Uuid::new_v4().to_string(),
        ..q.clone()
    };
    assert_eq!(
        client.list_postings(foreign).await.unwrap_err().code(),
        tonic::Code::PermissionDenied
    );
    let first = client.list_postings(q.clone()).await?.into_inner();
    assert!(!first.next_cursor.is_empty());
    let row = &first.postings[0];
    assert_eq!(row.posting_id, posting.to_string());
    assert_eq!(row.status, "booked");
    assert_eq!(
        (
            row.line_count,
            row.lines[0].amount_minor,
            row.total_minor.as_str()
        ),
        (1, 937, "937")
    );
    assert!(row.receipt_payload_json.is_some() && row.submitted_payload_json.is_some());
    // The historical pending row changes and another (zero amount) ledger item arrives.
    sqlx::query(
        "UPDATE finance_inbox SET status='dead',dead_reason='fixture',dead_at=now()
        WHERE org_id=$1 AND aggregate_id=$2",
    )
    .bind(org)
    .bind(pending)
    .execute(db)
    .await?;
    let orphan = Uuid::new_v4();
    let entry = Uuid::now_v7();
    let mut tx = db.begin().await?;
    sqlx::query("INSERT INTO clearing_item(org_id,id,kind,partner_id,book,side,currency,amount_minor,booked_at)
        SELECT c.org_id,$3,'trade',c.partner_id,c.book,c.side,c.currency,0,'2003-01-02 03:00Z'
        FROM open_item o JOIN clearing_item c USING(org_id,id) WHERE o.org_id=$1 AND o.posting_id=$2")
        .bind(org).bind(posting).bind(entry).execute(&mut *tx).await?;
    sqlx::query(
        "INSERT INTO open_item(org_id,id,source_system,posting_id,doc_id,line_id,entry_type)
        VALUES($1,$2,'psi',$3,$4,$5,'shipment')",
    )
    .bind(org)
    .bind(entry)
    .bind(orphan)
    .bind(Uuid::now_v7())
    .bind(Uuid::now_v7())
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let next = ListPostingsRequest {
        watermark: first.watermark.clone(),
        cursor: first.next_cursor,
        ..q.clone()
    };
    let mut client = Client::new(psi_peer);
    let last = client.list_postings(next.clone()).await?.into_inner();
    assert_eq!(first.read_at, last.read_at);
    assert_eq!(first.source_watermark, last.source_watermark);
    assert!(last.next_cursor.is_empty());
    assert_eq!(last.postings[0].posting_id, pending.to_string());
    assert_eq!(last.postings[0].status, "pending");
    assert_eq!(client.list_postings(next.clone()).await?.into_inner(), last);
    let wrong_window = ListPostingsRequest {
        window_end: "2003-01-04T00:00:00Z".into(),
        ..next.clone()
    };
    assert_eq!(
        client.list_postings(wrong_window).await.unwrap_err().code(),
        tonic::Code::FailedPrecondition
    );
    let live = client
        .list_postings(ListPostingsRequest {
            page_size: 20,
            ..q.clone()
        })
        .await?
        .into_inner();
    assert_eq!(live.postings.len(), 3);
    let orphan_row = live
        .postings
        .iter()
        .find(|row| row.posting_id == orphan.to_string())
        .unwrap();
    assert_eq!(orphan_row.status, "orphan_entries");
    assert_eq!(orphan_row.aggregate_version, None);
    assert_eq!(orphan_row.lines[0].amount_minor, 0);
    assert!(live.postings.iter().any(|row| row.status == "dead"));
    let mixed = ListPostingsRequest {
        watermark: live.watermark,
        ..next.clone()
    };
    assert_eq!(
        client.list_postings(mixed).await.unwrap_err().code(),
        tonic::Code::InvalidArgument
    );
    sqlx::query("UPDATE trade_scan_snapshot SET expires_at=now() WHERE id=$1")
        .bind(first.watermark.parse::<Uuid>()?)
        .execute(db)
        .await?;
    assert_eq!(
        client.list_postings(next).await.unwrap_err().code(),
        tonic::Code::FailedPrecondition
    );
    Ok(())
}

async fn verify_replacement_fencing(
    db: &sqlx::PgPool,
    org: Uuid,
    peer: Channel,
    mut event: integration::EventEnvelope,
) -> anyhow::Result<()> {
    use finance_server::reversal::{
        TradeReceiptRequest, trade_reconciliation_service_client::TradeReconciliationServiceClient,
    };
    use integration::event_inbox_client::EventInboxClient;
    let mut inbox = EventInboxClient::new(peer.clone());
    let mut ledger = TradeReconciliationServiceClient::new(peer);
    let mut base: Value = serde_json::from_slice(&event.payload_json)?;
    let orig = Uuid::now_v7();
    base["posting_id"] = json!(orig);
    base["lines"][0]["line_id"] = json!(Uuid::now_v7());
    event.aggregate_id = orig.to_string();
    event.event_id = Uuid::now_v7().to_string();
    let mut invalid = base.clone();
    invalid["entry_type"] = json!("incorrect");
    event.payload_json = serde_json::to_vec(&invalid)?;
    inbox.deliver(event.clone()).await?;
    let lookup = TradeReceiptRequest {
        org_id: org.to_string(),
        posting_id: orig.to_string(),
        aggregate_version: 1,
    };
    let proof = tokio::time::timeout(Duration::from_secs(6), async {
        loop {
            let proof = ledger
                .get_receipt(lookup.clone())
                .await
                .unwrap()
                .into_inner();
            if proof.status == "rejected" {
                break proof;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await?;
    assert!(proof.current_rejection_without_entries);
    let rejection = proof.receipt.unwrap().event_id;
    let mut retry = event.clone();
    retry.aggregate_version = 2;
    retry.event_id = Uuid::now_v7().to_string();
    base["rejected_event_id"] = json!(rejection);
    retry.payload_json = serde_json::to_vec(&base)?;
    let new_id = Uuid::now_v7();
    let mut new = event.clone();
    new.aggregate_id = new_id.to_string();
    new.event_id = Uuid::now_v7().to_string();
    base.as_object_mut().unwrap().remove("rejected_event_id");
    base["posting_id"] = json!(new_id);
    base["supersedes_posting_id"] = json!(orig);
    base["supersedes_version"] = json!(1);
    base["supersedes_rejection_id"] = json!(Uuid::now_v7());
    base["lines"][0]["line_id"] = json!(Uuid::now_v7());
    new.payload_json = serde_json::to_vec(&base)?;
    assert!(inbox.deliver(new.clone()).await.is_err());
    base["supersedes_rejection_id"] = json!(rejection);
    new.payload_json = serde_json::to_vec(&base)?;
    let mut other = inbox.clone();
    let (a, b) = tokio::join!(inbox.deliver(retry.clone()), other.deliver(new.clone()));
    assert_ne!(a.is_ok(), b.is_ok());
    let accepted = if a.is_ok() { retry } else { new };
    assert_eq!(
        inbox.deliver(accepted.clone()).await?.into_inner().event_id,
        accepted.event_id
    );
    assert_eq!(
        inbox.deliver(event.clone()).await?.into_inner().event_id,
        event.event_id
    );
    assert!(
        !ledger
            .get_receipt(lookup)
            .await?
            .into_inner()
            .current_rejection_without_entries
    );
    let winner = accepted.aggregate_id.parse::<Uuid>()?;
    tokio::time::timeout(Duration::from_secs(6), async {
        loop {
            let count: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM open_item WHERE org_id=$1 AND posting_id=$2",
            )
            .bind(org)
            .bind(winner)
            .fetch_one(db)
            .await
            .unwrap();
            if count == 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await?;
    let inbox_count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM finance_inbox WHERE org_id=$1 AND aggregate_id=ANY($2)",
    )
    .bind(org)
    .bind(&[orig, new_id][..])
    .fetch_one(db)
    .await?;
    assert_eq!(inbox_count, 2);
    Ok(())
}
