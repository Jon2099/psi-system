use super::*;
use rpc::{
    token_service_server::{TokenService, TokenServiceServer},
    *,
};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use tonic::{Request, Response, transport::Server};

#[derive(Default)]
struct Issuer {
    calls: AtomicU32,
    verified_calls: AtomicU32,
    busy_replies: AtomicU32,
    ttl: AtomicU32,
    verified_unavailable: AtomicBool,
    identity_unavailable: AtomicBool,
}
#[tonic::async_trait]
impl TokenService for Issuer {
    async fn exchange(
        &self,
        _: Request<ExchangeRequest>,
    ) -> Result<Response<ExchangeResponse>, Status> {
        let sequence = self.calls.fetch_add(1, Ordering::SeqCst);
        if self
            .busy_replies
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |remaining| {
                remaining.checked_sub(1)
            })
            .is_ok()
        {
            return Err(Status::unavailable("EXCHANGE_BUSY"));
        }
        if self.identity_unavailable.load(Ordering::SeqCst) {
            return Err(Status::unavailable("IDENTITY_UNAVAILABLE"));
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
        Ok(Response::new(ExchangeResponse {
            access_token: sequence.to_string(),
            expires_in: self.ttl.load(Ordering::SeqCst),
            ..Default::default()
        }))
    }
    async fn exchange_verified(
        &self,
        req: Request<ExchangeVerifiedRequest>,
    ) -> Result<Response<ExchangeResponse>, Status> {
        self.verified_calls.fetch_add(1, Ordering::SeqCst);
        if self.verified_unavailable.load(Ordering::SeqCst) {
            return Err(Status::unimplemented("verified exchange unavailable"));
        }
        let req = req.into_inner();
        let context = req.operation.expect("operation");
        if req.admission != context.run_id {
            return Err(Status::unauthenticated("wrong admission"));
        }
        self.exchange(Request::new(req.exchange.expect("upstream")))
            .await
    }
    async fn revoke(&self, _: Request<RevokeRequest>) -> Result<Response<RevokeResponse>, Status> {
        Err(Status::unimplemented("unused"))
    }
    async fn introspect(
        &self,
        _: Request<IntrospectRequest>,
    ) -> Result<Response<IntrospectResponse>, Status> {
        Err(Status::unimplemented("unused"))
    }
    async fn authorize_organization_admin(
        &self,
        _: Request<AuthorizeOrganizationAdminRequest>,
    ) -> Result<Response<AuthorizeOrganizationAdminResponse>, Status> {
        Err(Status::unimplemented("unused"))
    }
    async fn get_verification_keys(
        &self,
        _: Request<GetVerificationKeysRequest>,
    ) -> Result<Response<GetVerificationKeysResponse>, Status> {
        Err(Status::unimplemented("unused"))
    }
}

async fn start_issuer(
    issuer: &Arc<Issuer>,
) -> (
    Channel,
    tokio::task::JoinHandle<Result<(), tonic::transport::Error>>,
) {
    let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = socket.local_addr().unwrap();
    let service = TokenServiceServer::from_arc(issuer.clone());
    let server = tokio::spawn(
        Server::builder()
            .add_service(service)
            .serve_with_incoming(tokio_stream::wrappers::TcpListenerStream::new(socket)),
    );
    let channel = Channel::from_shared(format!("http://{addr}"))
        .unwrap()
        .connect()
        .await
        .unwrap();
    (channel, server)
}

#[tokio::test]
async fn reuse_on_the_wire_and_isolate_the_parent_and_permissions() {
    let issuer = Arc::new(Issuer::default());
    issuer.ttl.store(120, Ordering::SeqCst);
    let (channel, server) = start_issuer(&issuer).await;
    let gateway = DelegationClient::gateway(channel.clone());
    let grant = GrantContext {
        grant_id: Uuid::now_v7(),
        subject: Uuid::now_v7(),
        org_id: Uuid::now_v7(),
    };
    let scopes: Vec<String> = vec!["inventory.read".into(), "order.read".into()];
    let reversed = vec![scopes[1].clone(), scopes[0].clone()];
    let mut jobs = tokio::task::JoinSet::new();
    for i in 0..24 {
        let client = gateway.clone();
        let scopes = if i % 2 == 0 {
            scopes.clone()
        } else {
            reversed.clone()
        };
        jobs.spawn(async move {
            client
                .ticket(grant, "parent", "psi-mcp", &scopes)
                .await
                .unwrap()
        });
    }
    while let Some(ticket) = jobs.join_next().await {
        assert_eq!(ticket.unwrap().bearer(), "0");
    }
    let first = gateway
        .ticket(grant, "parent", "psi-mcp", &scopes)
        .await
        .unwrap();
    assert_eq!(issuer.calls.load(Ordering::SeqCst), 1);
    for (context, upstream, audience, requested) in [
        (grant, "other-parent", "psi-mcp", scopes.as_slice()),
        (grant, "parent", "finance-mcp", &scopes),
        (grant, "parent", "psi-mcp", &scopes[..1]),
        (
            GrantContext {
                org_id: Uuid::now_v7(),
                ..grant
            },
            "parent",
            "psi-mcp",
            &scopes,
        ),
        (
            GrantContext {
                subject: Uuid::now_v7(),
                ..grant
            },
            "parent",
            "psi-mcp",
            &scopes,
        ),
        (
            GrantContext {
                grant_id: Uuid::now_v7(),
                ..grant
            },
            "parent",
            "psi-mcp",
            &scopes,
        ),
    ] {
        assert_ne!(
            gateway
                .ticket(context, upstream, audience, requested)
                .await
                .unwrap()
                .bearer(),
            first.bearer()
        );
    }
    gateway.discard(&first);
    // A ticket that expired in transit cannot be cached. The next request can retry.
    issuer.ttl.store(0, Ordering::SeqCst);
    assert!(
        matches!(gateway.ticket(grant,"parent","psi-mcp",&scopes).await, Err(e) if e.code()==tonic::Code::DeadlineExceeded)
    );
    issuer.ttl.store(1, Ordering::SeqCst);
    let newer = gateway
        .ticket(grant, "parent", "psi-mcp", &scopes)
        .await
        .unwrap();
    gateway.discard(&first);
    assert_eq!(
        gateway
            .ticket(grant, "parent", "psi-mcp", &scopes)
            .await
            .unwrap()
            .bearer(),
        newer.bearer()
    );
    tokio::time::sleep(Duration::from_millis(1010)).await;
    assert_ne!(
        gateway
            .ticket(grant, "parent", "psi-mcp", &scopes)
            .await
            .unwrap()
            .bearer(),
        newer.bearer()
    );
    let worker = DelegationClient::worker(channel);
    let operation = AdmissionOperation {
        run_id: "first".into(),
        ..Default::default()
    };
    let first = worker
        .verified_ticket(grant, "bound", &scopes, "first", &operation)
        .await
        .unwrap();
    assert_eq!(
        worker
            .verified_ticket(grant, "bound", &scopes, "first", &operation)
            .await
            .unwrap()
            .bearer(),
        first.bearer()
    );
    let other = AdmissionOperation {
        run_id: "other".into(),
        ..operation
    };
    assert!(
        worker
            .verified_ticket(grant, "bound", &scopes, "first", &other)
            .await
            .is_err()
    );
    assert_ne!(
        worker
            .verified_ticket(grant, "bound", &scopes, "other", &other)
            .await
            .unwrap()
            .bearer(),
        first.bearer()
    );
    issuer.verified_unavailable.store(true, Ordering::SeqCst);
    let legacy = AdmissionOperation {
        run_id: "legacy-replica".into(),
        ..other
    };
    let calls = issuer.calls.load(Ordering::SeqCst);
    assert!(matches!(
        worker.verified_ticket(grant, "bound", &scopes, "legacy-replica", &legacy).await,
        Err(error) if error.code() == tonic::Code::Unimplemented
    ));
    assert_eq!(issuer.calls.load(Ordering::SeqCst), calls);
    let _busy = worker.exchanges.acquire_many(2).await.unwrap();
    let calls = issuer.calls.load(Ordering::SeqCst);
    assert!(
        matches!(worker.ticket(grant,"root","agent-mcp",&scopes).await, Err(e) if e.code()==tonic::Code::Unavailable)
    );
    assert_eq!(issuer.calls.load(Ordering::SeqCst), calls);
    server.abort();
}

#[tokio::test]
async fn retries_only_one_typed_capacity_rejection() {
    let issuer = Arc::new(Issuer::default());
    issuer.ttl.store(120, Ordering::SeqCst);
    let (channel, server) = start_issuer(&issuer).await;
    let worker = DelegationClient::worker(channel.clone());
    let gateway = DelegationClient::gateway(channel);
    let grant = GrantContext {
        grant_id: Uuid::now_v7(),
        subject: Uuid::now_v7(),
        org_id: Uuid::now_v7(),
    };
    let scopes = vec!["inventory.read".into()];
    let op = AdmissionOperation {
        run_id: "first".into(),
        ..Default::default()
    };

    issuer.busy_replies.store(1, Ordering::SeqCst);
    let ticket = worker
        .verified_ticket(grant, "bound", &scopes, "first", &op)
        .await
        .unwrap();
    assert_eq!(ticket.bearer(), "1");
    assert_eq!(issuer.calls.load(Ordering::SeqCst), 2);
    assert_eq!(issuer.verified_calls.load(Ordering::SeqCst), 2);
    assert_eq!(
        worker
            .verified_ticket(grant, "bound", &scopes, "first", &op)
            .await
            .unwrap()
            .bearer(),
        "1"
    );
    assert_eq!(issuer.calls.load(Ordering::SeqCst), 2);

    issuer.busy_replies.store(3, Ordering::SeqCst);
    let result = gateway.ticket(grant, "parent", "psi-mcp", &scopes).await;
    assert!(
        matches!(result, Err(e) if e.code() == Code::Unavailable && e.message() == "EXCHANGE_BUSY")
    );
    assert_eq!(issuer.calls.load(Ordering::SeqCst), 4);
    assert_eq!(issuer.busy_replies.load(Ordering::SeqCst), 1);

    issuer.busy_replies.store(0, Ordering::SeqCst);
    issuer.identity_unavailable.store(true, Ordering::SeqCst);
    let result = gateway.ticket(grant, "parent", "psi-mcp", &scopes).await;
    assert!(
        matches!(result, Err(e) if e.code() == Code::Unavailable && e.message() == "IDENTITY_UNAVAILABLE")
    );
    assert_eq!(issuer.calls.load(Ordering::SeqCst), 5);
    issuer.identity_unavailable.store(false, Ordering::SeqCst);
    assert!(
        gateway
            .ticket(grant, "parent", "psi-mcp", &scopes)
            .await
            .is_ok()
    );
    assert_eq!(issuer.calls.load(Ordering::SeqCst), 6);
    server.abort();
}
