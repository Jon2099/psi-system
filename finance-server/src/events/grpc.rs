use super::{Envelope, acquire, deliver, release};
use crate::{
    App, directory,
    error::{Error, nonempty},
    integration, reversal,
};
use axum::http::StatusCode;
use serde_json::Value;
use std::{collections::HashSet, future::Future, net::SocketAddr};
use tonic::{Request, Response, Status, transport::ServerTlsConfig};
use uuid::Uuid;

#[derive(Clone)]
pub(super) struct Rpc {
    pub(super) app: App,
    orgs: HashSet<Uuid>,
}

#[allow(clippy::result_large_err)]
pub(crate) fn workload_identity(leaf: &[u8]) -> std::result::Result<&str, Status> {
    psi_mcp_transport::workload_uri(leaf)
        .map_err(|_| Status::unauthenticated("INVALID_CERTIFICATE"))?
        .and_then(|uri| uri.strip_prefix("spiffe://psi.local/"))
        .ok_or_else(|| Status::permission_denied("WORKLOAD_NOT_ALLOWED"))
}

pub(crate) fn require_peer<T>(
    request: &Request<T>,
    identities: &[&str],
) -> std::result::Result<(), Status> {
    let certificates = request
        .peer_certs()
        .ok_or_else(|| Status::unauthenticated("CERTIFICATE_REQUIRED"))?;
    let leaf = certificates
        .first()
        .ok_or_else(|| Status::unauthenticated("CERTIFICATE_REQUIRED"))?;
    let peer = workload_identity(leaf.as_ref())?;
    if !identities.contains(&peer) {
        return Err(Status::permission_denied("WORKLOAD_NOT_ALLOWED"));
    }
    Ok(())
}

#[cfg(test)]
mod workload_tests {
    use super::workload_identity;
    use rcgen::{CertificateParams, KeyPair, SanType};

    #[test]
    fn a_workload_certificate_identifies_exactly_one_uri() {
        let key = KeyPair::generate().unwrap();
        let mut params = CertificateParams::new(vec!["localhost".into()]).unwrap();
        let cert = params.self_signed(&key).unwrap();
        assert!(workload_identity(cert.der()).is_err());
        params.subject_alt_names.push(SanType::URI(
            "spiffe://psi.local/agent-gateway".try_into().unwrap(),
        ));
        let cert = params.self_signed(&key).unwrap();
        assert_eq!(workload_identity(cert.der()).unwrap(), "agent-gateway");
        params
            .subject_alt_names
            .push(SanType::URI("spiffe://psi.local/other".try_into().unwrap()));
        let cert = params.self_signed(&key).unwrap();
        assert!(workload_identity(cert.der()).is_err());
    }
}

impl Rpc {
    pub(super) fn check_scope(&self, org: Uuid) -> std::result::Result<(), Status> {
        if !self.orgs.contains(&org) {
            return Err(Status::permission_denied("ORG_NOT_ALLOWED"));
        }
        Ok(())
    }
}

#[allow(clippy::result_large_err)]
pub(super) fn rpc_id(id: &str) -> std::result::Result<Uuid, Status> {
    Uuid::parse_str(id)
        .ok()
        .filter(|id| !id.is_nil())
        .ok_or_else(|| Status::invalid_argument("INVALID_UUID"))
}
fn as_status(error: Error) -> Status {
    match error.status {
        StatusCode::BAD_REQUEST | StatusCode::UNPROCESSABLE_ENTITY => {
            Status::invalid_argument(error.code)
        }
        StatusCode::NOT_FOUND => Status::not_found(error.code),
        StatusCode::FORBIDDEN => Status::permission_denied(error.code),
        StatusCode::CONFLICT if error.code == "IDEMPOTENCY_CONFLICT" => {
            Status::already_exists(error.code)
        }
        StatusCode::CONFLICT => Status::failed_precondition(error.code),
        _ => Status::unavailable(error.code),
    }
}
fn hold_response(value: Value) -> Response<reversal::HoldResponse> {
    Response::new(reversal::HoldResponse {
        hold_id: value["hold_id"].as_str().unwrap_or_default().into(),
        status: value["status"].as_str().unwrap_or_default().into(),
    })
}

#[tonic::async_trait]
impl integration::event_inbox_server::EventInbox for Rpc {
    async fn deliver(
        &self,
        request: Request<integration::EventEnvelope>,
    ) -> std::result::Result<Response<integration::DeliveryReceipt>, Status> {
        require_peer(&request, &["psi-server"])?;
        let req = request.into_inner();
        let org = rpc_id(&req.org_id)?;
        self.check_scope(org)?;
        if req.producer != "psi" {
            return Err(Status::permission_denied("PRODUCER_NOT_ALLOWED"));
        }
        let env = Envelope {
            event_id: rpc_id(&req.event_id)?,
            kind: req.r#type,
            org_id: org,
            aggregate_id: rpc_id(&req.aggregate_id)?,
            aggregate_version: req.aggregate_version,
            occurred_at: req
                .occurred_at
                .parse()
                .map_err(|_| Status::invalid_argument("INVALID_OCCURRED_AT"))?,
            correlation_id: req.correlation_id,
            payload: serde_json::from_slice(&req.payload_json)
                .map_err(|_| Status::invalid_argument("INVALID_PAYLOAD"))?,
        };
        let mut tx = self.app.db.begin().await.map_err(|e| as_status(e.into()))?;
        let accepted = deliver(&mut tx, &env).await.map_err(as_status)?;
        tx.commit().await.map_err(|e| as_status(e.into()))?;
        if !accepted {
            return Err(Status::already_exists("EVENT_CONFLICT"));
        }
        Ok(Response::new(integration::DeliveryReceipt {
            event_id: env.event_id.to_string(),
        }))
    }
}
#[tonic::async_trait]
impl reversal::reversal_hold_service_server::ReversalHoldService for Rpc {
    async fn acquire(
        &self,
        request: Request<reversal::AcquireRequest>,
    ) -> std::result::Result<Response<reversal::HoldResponse>, Status> {
        require_peer(&request, &["psi-server"])?;
        let req = request.into_inner();
        let org = rpc_id(&req.org_id)?;
        self.check_scope(org)?;
        let request = rpc_id(&req.request_id)?;
        let mut lines = Vec::with_capacity(req.original_line_ids.len());
        for id in req.original_line_ids {
            lines.push(rpc_id(&id)?);
        }
        let mut tx = self.app.db.begin().await.map_err(|e| as_status(e.into()))?;
        let result = acquire(&mut tx, org, request, &lines)
            .await
            .map_err(as_status)?;
        tx.commit().await.map_err(|e| as_status(e.into()))?;
        Ok(hold_response(result))
    }
    async fn release(
        &self,
        request: Request<reversal::ReleaseRequest>,
    ) -> std::result::Result<Response<reversal::HoldResponse>, Status> {
        require_peer(&request, &["psi-server"])?;
        let req = request.into_inner();
        let org = rpc_id(&req.org_id)?;
        self.check_scope(org)?;
        let reason = nonempty(&req.reason, 500).map_err(as_status)?;
        release(
            &self.app,
            org,
            rpc_id(&req.request_id)?,
            rpc_id(&req.hold_id)?,
            reason,
            false,
        )
        .await
        .map(hold_response)
        .map_err(as_status)
    }
}
#[tonic::async_trait]
impl directory::member_scope_service_server::MemberScopeService for Rpc {
    async fn validate_target_ref(
        &self,
        request: Request<directory::ValidateTargetRefRequest>,
    ) -> std::result::Result<Response<directory::ValidateTargetRefResponse>, Status> {
        require_peer(&request, &["account-server"])?;
        let response = crate::membership::validate_ref(&self.app, request.into_inner())
            .await
            .map_err(as_status)?;
        Ok(Response::new(response))
    }
}

pub async fn run_grpc(
    app: App,
    address: SocketAddr,
    tls: ServerTlsConfig,
    orgs: HashSet<Uuid>,
    shutdown: impl Future<Output = ()>,
) -> anyhow::Result<()> {
    let rpc = Rpc { app, orgs };
    tonic::transport::Server::builder()
        .tls_config(tls)?
        .add_service(integration::event_inbox_server::EventInboxServer::new(
            rpc.clone(),
        ))
        .add_service(
            reversal::reversal_hold_service_server::ReversalHoldServiceServer::new(rpc.clone()),
        )
        .add_service(
            reversal::trade_reconciliation_service_server::TradeReconciliationServiceServer::new(
                rpc.clone(),
            ),
        )
        .add_service(directory::member_scope_service_server::MemberScopeServiceServer::new(rpc))
        .serve_with_shutdown(address, shutdown)
        .await?;
    Ok(())
}
