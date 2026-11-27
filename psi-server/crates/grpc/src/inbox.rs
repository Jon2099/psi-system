mod postings;
mod registry;
use crate::integration::{
    DeliveryReceipt, EventEnvelope,
    event_inbox_server::{EventInbox, EventInboxServer},
};
use anyhow::Result;
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use sqlx::PgPool;
use std::{collections::HashSet, future::Future, net::SocketAddr};
use tonic::{
    Request, Response, Status,
    transport::{Certificate, Identity, Server, ServerTlsConfig},
};
use uuid::Uuid;

#[derive(Clone)]
struct Inbox {
    db: PgPool,
    orgs: HashSet<Uuid>,
}

#[allow(clippy::result_large_err)]
fn id(s: &str) -> Result<Uuid, Status> {
    Uuid::parse_str(s)
        .ok()
        .filter(|id| !id.is_nil())
        .ok_or_else(|| Status::invalid_argument("INVALID_ID"))
}
fn unavailable(_: sqlx::Error) -> Status {
    Status::unavailable("INBOX_UNAVAILABLE")
}

#[allow(clippy::result_large_err)]
fn workload_peer<T>(req: &Request<T>, expected: &str) -> Result<(), Status> {
    let certs = req
        .peer_certs()
        .ok_or_else(|| Status::unauthenticated("CERT_REQUIRED"))?;
    let leaf = certs
        .first()
        .ok_or_else(|| Status::unauthenticated("CERT_REQUIRED"))?;
    if !crate::workload_identity_matches(leaf, expected) {
        return Err(Status::permission_denied("WORKLOAD_NOT_ALLOWED"));
    }
    Ok(())
}

#[tonic::async_trait]
impl EventInbox for Inbox {
    async fn deliver(
        &self,
        req: Request<EventEnvelope>,
    ) -> Result<Response<DeliveryReceipt>, Status> {
        workload_peer(&req, "spiffe://psi.local/finance-server")?;
        let req = req.into_inner();
        let org = id(&req.org_id)?;
        if !self.orgs.contains(&org) || req.producer != "finance" {
            return Err(Status::permission_denied("SOURCE_NOT_ALLOWED"));
        }
        Ok(Response::new(
            accept_finance_receipt(&self.db, org, req).await?,
        ))
    }
}

// Both mTLS delivery and authenticated receipt recovery use this idempotent inbox.
pub async fn accept_finance_receipt(
    db: &PgPool,
    org: Uuid,
    req: EventEnvelope,
) -> Result<DeliveryReceipt, Status> {
    if req.producer != "finance" || id(&req.org_id)? != org {
        return Err(Status::permission_denied("SOURCE_NOT_ALLOWED"));
    }
    let event = id(&req.event_id)?;
    let aggregate = id(&req.aggregate_id)?;
    let version = req.aggregate_version;
    let at: DateTime<Utc> = req
        .occurred_at
        .parse()
        .map_err(|_| Status::invalid_argument("INVALID_TIME"))?;
    if version < 1
        || req.correlation_id.trim().is_empty()
        || req.correlation_id.len() > 128
        || !matches!(
            req.r#type.as_str(),
            "FinanceEntryPosted.v1" | "FinanceEntryRejected.v1"
        )
    {
        return Err(Status::invalid_argument("INVALID_ENVELOPE"));
    }
    let payload: Value = serde_json::from_slice(&req.payload_json)
        .map_err(|_| Status::invalid_argument("INVALID_PAYLOAD"))?;
    if !payload.is_object() {
        return Err(Status::invalid_argument("INVALID_PAYLOAD"));
    }
    let summary = json!({"event_id":event,"org_id":org,"type":req.r#type,"aggregate_id":aggregate,"aggregate_version":version,"occurred_at":at,"correlation_id":req.correlation_id});
    let mut envelope = summary.clone();
    envelope["payload"] = payload.clone();
    let mut tx = db.begin().await.map_err(unavailable)?;
    let digest: Vec<u8> = sqlx::query_scalar("SELECT sha256(convert_to($1::jsonb::text,'UTF8'))")
        .bind(envelope)
        .fetch_one(&mut *tx)
        .await
        .map_err(unavailable)?;
    let inserted=sqlx::query("INSERT INTO consumer_inbox(org_id,producer,event_id,event_type,aggregate_id,aggregate_version,occurred_at,correlation_id,payload,envelope_hash)
            VALUES($1,'finance',$2,$3,$4,$5,$6,$7,$8,$9) ON CONFLICT DO NOTHING").bind(org).bind(event).bind(&req.r#type).bind(aggregate).bind(version).bind(at)
            .bind(&req.correlation_id).bind(payload).bind(&digest).execute(&mut *tx).await.map_err(unavailable)?;
    if inserted.rows_affected() == 0 {
        let (existing,prev):(Uuid,Vec<u8>)=sqlx::query_as("SELECT event_id,envelope_hash FROM consumer_inbox WHERE producer='finance'
                AND (event_id=$1 OR (org_id=$2 AND aggregate_id=$3 AND aggregate_version=$4)) ORDER BY (event_id=$1) DESC LIMIT 1")
                .bind(event).bind(org).bind(aggregate).bind(version).fetch_one(&mut *tx).await.map_err(unavailable)?;
        if existing != event || digest != prev {
            sqlx::query("INSERT INTO inbox_conflict(producer,event_id,incoming_event_id,envelope_hash,evidence_ref,envelope_summary)
                    VALUES('finance',$1,$2,$3,'sha256:'||encode($3,'hex'),$4) ON CONFLICT DO NOTHING")
                    .bind(existing).bind(event).bind(digest).bind(summary).execute(&mut *tx).await.map_err(unavailable)?;
            tx.commit().await.map_err(unavailable)?;
            return Err(Status::already_exists("EVENT_CONFLICT"));
        }
    }
    tx.commit().await.map_err(unavailable)?;
    Ok(DeliveryReceipt {
        event_id: event.to_string(),
    })
}

#[tonic::async_trait]
impl crate::reversal::reversal_status_service_server::ReversalStatusService for Inbox {
    async fn get(
        &self,
        req: Request<crate::reversal::ReversalStatusRequest>,
    ) -> Result<Response<crate::reversal::ReversalStatus>, Status> {
        workload_peer(&req, "spiffe://psi.local/finance-server")?;
        let query = req.into_inner();
        let org = id(&query.org_id)?;
        if !self.orgs.contains(&org) {
            return Err(Status::permission_denied("SOURCE_NOT_ALLOWED"));
        }
        let request = id(&query.request_id)?;
        let evidence: Option<ReversalEvidence> =
            sqlx::query_as(include_str!("reversal_status.sql"))
                .bind(org)
                .bind(request)
                .fetch_optional(&self.db)
                .await
                .map_err(|_| Status::unavailable("REVERSAL_STATUS_UNAVAILABLE"))?;
        let record = evidence.ok_or_else(|| Status::not_found("REVERSAL_NOT_FOUND"))?;
        Ok(Response::new(record.into_status(org, request)?))
    }
}
#[derive(sqlx::FromRow)]
struct ReversalEvidence {
    hold_id: Option<Uuid>,
    state: String,
    originals: Vec<Uuid>,
    requested: Vec<Uuid>,
}

impl ReversalEvidence {
    #[allow(clippy::result_large_err)]
    fn into_status(
        self,
        org: Uuid,
        request: Uuid,
    ) -> Result<crate::reversal::ReversalStatus, Status> {
        use sha2::{Digest, Sha256};
        if self.originals.is_empty() || self.requested != self.originals {
            return Err(Status::failed_precondition("REVERSAL_SOURCE_MISMATCH"));
        }
        // Finance hashes a compact JSON array of UUIDs sorted by their binary value.
        let bytes = serde_json::to_vec(&self.originals).expect("UUIDs are serializable");
        Ok(crate::reversal::ReversalStatus {
            org_id: org.to_string(),
            request_id: request.to_string(),
            hold_id: self.hold_id.map(|id| id.to_string()).unwrap_or_default(),
            source_hash: Sha256::digest(bytes).to_vec(),
            status: self.state,
        })
    }
}

#[tonic::async_trait]
impl crate::directory::member_scope_service_server::MemberScopeService for Inbox {
    async fn validate_target_ref(
        &self,
        req: Request<crate::directory::ValidateTargetRefRequest>,
    ) -> Result<Response<crate::directory::ValidateTargetRefResponse>, Status> {
        use crate::directory::ValidateTargetRefResponse;
        use sha2::{Digest, Sha256};
        workload_peer(&req, "spiffe://psi.local/account-server")?;
        let r = req.into_inner();
        let hidden = || Response::new(ValidateTargetRefResponse::default());
        if r.audience != "account-mcp"
            || !r.target_ref.starts_with("psi-server:")
            || r.target_ref.len() > 128
        {
            return Ok(hidden());
        }
        let Ok(org) = id(&r.org_id) else {
            return Ok(hidden());
        };
        let visible: Option<(String, String)> = sqlx::query_as(include_str!("directory_ref.sql"))
            .bind(Sha256::digest(r.target_ref.as_bytes()).as_slice())
            .bind(org)
            .bind(r.caller_issuer)
            .bind(r.caller_subject)
            .fetch_optional(&self.db)
            .await
            .map_err(|_| Status::unavailable("DIRECTORY_UNAVAILABLE"))?;
        Ok(match visible {
            Some((issuer, subject)) => Response::new(ValidateTargetRefResponse {
                visible: true,
                issuer,
                subject,
            }),
            None => hidden(),
        })
    }
}

pub struct Listener {
    pub address: SocketAddr,
    pub ca: Vec<u8>,
    pub cert: Vec<u8>,
    pub key: Vec<u8>,
    pub organizations: HashSet<Uuid>,
}
impl Listener {
    pub async fn serve(
        self,
        db: PgPool,
        clock: psi_clock::Clock,
        shutdown: impl Future<Output = ()>,
    ) -> Result<()> {
        let tls = ServerTlsConfig::new()
            .identity(Identity::from_pem(self.cert, self.key))
            .client_ca_root(Certificate::from_pem(self.ca));
        let service = Inbox {
            db,
            orgs: self.organizations,
        };
        Server::builder()
            .tls_config(tls)?
            .layer(tonic::service::interceptor::InterceptorLayer::new(crate::clock_interceptor(clock)))
            .add_service(
                crate::directory::member_scope_service_server::MemberScopeServiceServer::new(
                    service.clone(),
                ),
            )
            .add_service(crate::reversal::trade_reconciliation_service_server::TradeReconciliationServiceServer::new(service.clone()))
            .add_service(crate::reversal::trade_event_registry_service_server::TradeEventRegistryServiceServer::new(service.clone()))
            .add_service(EventInboxServer::new(service.clone()))
            .add_service(
                crate::reversal::reversal_status_service_server::ReversalStatusServiceServer::new(
                    service,
                ),
            )
            .serve_with_shutdown(self.address, shutdown)
            .await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reversal_status_matches_finance_fingerprint_and_rejects_incomplete_evidence() {
        let org = Uuid::from_u128(15);
        let request = Uuid::from_u128(42);
        let lines = vec![Uuid::from_u128(2), Uuid::from_u128(10)];
        let evidence = |originals, requested| ReversalEvidence {
            hold_id: None,
            state: "acquiring".into(),
            originals,
            requested,
        };
        let status = evidence(lines.clone(), lines.clone())
            .into_status(org, request)
            .unwrap();
        assert_eq!(status.org_id, org.to_string());
        assert_eq!(status.request_id, request.to_string());
        assert_eq!(status.status, "acquiring");
        assert!(status.hold_id.is_empty());
        assert_eq!(
            status.source_hash,
            [
                252, 98, 150, 121, 214, 168, 151, 156, 98, 233, 43, 128, 73, 85, 114, 7, 255, 86,
                122, 109, 174, 198, 189, 145, 190, 90, 222, 42, 203, 138, 196, 215
            ]
        );
        for (originals, requested) in [
            (vec![], vec![]),
            (lines.clone(), vec![lines[0]]),
            (lines.clone(), vec![lines[0], lines[0]]),
        ] {
            let err = evidence(originals, requested)
                .into_status(org, request)
                .unwrap_err();
            assert_eq!(err.code(), tonic::Code::FailedPrecondition);
        }
    }
}
