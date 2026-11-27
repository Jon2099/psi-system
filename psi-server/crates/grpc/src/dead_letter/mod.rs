mod replay;
use crate::ops::{
    DeadLetter, DeadLetterCursor, DeadLetterKey, DiscardDeadLetterRequest, ListDeadLettersRequest,
    ListDeadLettersResponse, ReplayDeadLetterRequest, ReplayDeadLetterResponse,
    dead_letter_service_server::{DeadLetterService, DeadLetterServiceServer},
};
use anyhow::{Result, ensure};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use sqlx::{FromRow, PgPool};
use std::{
    collections::{HashMap, HashSet},
    future::Future,
    net::SocketAddr,
};
use tonic::{
    Request, Response, Status,
    transport::{Certificate, Identity, Server, ServerTlsConfig},
};
use uuid::Uuid;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Grant {
    org_ids: HashSet<Uuid>,
    replay: bool,
}

#[derive(Clone)]
struct Service {
    db: PgPool,
    grants: std::sync::Arc<HashMap<String, Grant>>,
}

pub struct Listener {
    pub address: SocketAddr,
    pub ca: Vec<u8>,
    pub cert: Vec<u8>,
    pub key: Vec<u8>,
    pub grants_json: Vec<u8>,
}

impl Listener {
    pub async fn serve(
        self,
        db: PgPool,
        clock: psi_clock::Clock,
        shutdown: impl Future<Output = ()>,
    ) -> Result<()> {
        let grants: HashMap<String, Grant> = serde_json::from_slice(&self.grants_json)?;
        for (identity, grant) in &grants {
            ensure!(
                identity
                    .strip_prefix("spiffe://psi.local/ops/")
                    .is_some_and(|name| !name.is_empty())
                    && !grant.org_ids.is_empty()
                    && !grant.org_ids.contains(&Uuid::nil()),
                "invalid operations grant"
            );
        }
        let tls = ServerTlsConfig::new()
            .identity(Identity::from_pem(self.cert, self.key))
            .client_ca_root(Certificate::from_pem(self.ca));
        Server::builder()
            .tls_config(tls)?
            .layer(tonic::service::interceptor::InterceptorLayer::new(
                crate::clock_interceptor(clock),
            ))
            .add_service(
                DeadLetterServiceServer::new(Service {
                    db,
                    grants: grants.into(),
                })
                .max_decoding_message_size(16 * 1024),
            )
            .serve_with_shutdown(self.address, shutdown)
            .await?;
        Ok(())
    }
}

#[allow(clippy::result_large_err)]
fn id(value: &str) -> Result<Uuid, Status> {
    Uuid::parse_str(value)
        .ok()
        .filter(|u| !u.is_nil())
        .ok_or_else(|| Status::invalid_argument("INVALID_ID"))
}

#[allow(clippy::result_large_err)]
fn instant(value: &str) -> Result<DateTime<Utc>, Status> {
    value
        .parse()
        .map_err(|_| Status::invalid_argument("INVALID_TIME"))
}

#[allow(clippy::result_large_err)]
fn locator(direction: &str, peer: &str) -> Result<(), Status> {
    if matches!(direction, "inbox" | "outbox") && peer == "finance" {
        Ok(())
    } else {
        Err(Status::invalid_argument("INVALID_QUEUE"))
    }
}

fn database_error(_: sqlx::Error) -> Status {
    Status::unavailable("DEAD_LETTER_STORE_UNAVAILABLE")
}

impl Service {
    #[allow(clippy::result_large_err)]
    fn authorize<T>(&self, req: &Request<T>, org: Uuid, mutate: bool) -> Result<&str, Status> {
        let certs = req
            .peer_certs()
            .ok_or_else(|| Status::unauthenticated("CERT_REQUIRED"))?;
        let leaf = certs
            .first()
            .ok_or_else(|| Status::unauthenticated("CERT_REQUIRED"))?;
        self.grants
            .iter()
            .find(|(uri, grant)| {
                grant.org_ids.contains(&org)
                    && (!mutate || grant.replay)
                    && crate::workload_identity_matches(leaf, uri)
            })
            .map(|(uri, _)| uri.as_str())
            .ok_or_else(|| Status::permission_denied("OPERATIONS_SCOPE_DENIED"))
    }
}

#[derive(FromRow)]
struct Row {
    event_id: Uuid,
    aggregate_id: Uuid,
    aggregate_version: i64,
    event_type: String,
    failed_at: DateTime<Utc>,
    attempts: i32,
    status: String,
    error_code: String,
}

#[tonic::async_trait]
impl DeadLetterService for Service {
    async fn list(
        &self,
        req: Request<ListDeadLettersRequest>,
    ) -> Result<Response<ListDeadLettersResponse>, Status> {
        let r = req.get_ref();
        let org = id(&r.org_id)?;
        self.authorize(&req, org, false)?;
        let peer = if r.peer.is_empty() {
            "finance"
        } else {
            &r.peer
        };
        locator(&r.direction, peer)?;
        let status = if r.status.is_empty() {
            "pending"
        } else {
            &r.status
        };
        if !matches!(status, "pending" | "replayed" | "discarded" | "archived")
            || (r.direction == "inbox" && status != "pending")
        {
            return Err(Status::invalid_argument("INVALID_STATUS"));
        }
        let limit = match r.limit {
            0 => 50,
            1..=100 => i64::from(r.limit),
            _ => return Err(Status::invalid_argument("INVALID_LIMIT")),
        };
        let from = (!r.from.is_empty()).then(|| instant(&r.from)).transpose()?;
        let until = (!r.until.is_empty())
            .then(|| instant(&r.until))
            .transpose()?;
        if from.zip(until).is_some_and(|(a, b)| a >= b) {
            return Err(Status::invalid_argument("INVALID_WINDOW"));
        }
        let (cursor_time, cursor_id) = if let Some(c) = &r.cursor {
            (Some(instant(&c.failed_at)?), Some(id(&c.event_id)?))
        } else {
            (None, None)
        };
        let mut rows: Vec<Row> = sqlx::query_as(include_str!("list.sql"))
            .bind(org)
            .bind(&r.direction)
            .bind(peer)
            .bind(status)
            .bind(&r.event_type)
            .bind(from)
            .bind(until)
            .bind(cursor_time)
            .bind(cursor_id)
            .bind(limit + 1)
            .fetch_all(&self.db)
            .await
            .map_err(database_error)?;
        let next_cursor = if rows.len() as i64 > limit {
            rows.truncate(limit as usize);
            rows.last().map(|row| DeadLetterCursor {
                failed_at: row.failed_at.to_rfc3339(),
                event_id: row.event_id.to_string(),
            })
        } else {
            None
        };
        let items = rows
            .into_iter()
            .map(|row| DeadLetter {
                key: Some(DeadLetterKey {
                    org_id: org.to_string(),
                    event_id: row.event_id.to_string(),
                    direction: r.direction.clone(),
                    peer: peer.into(),
                }),
                aggregate_id: row.aggregate_id.to_string(),
                aggregate_version: row.aggregate_version,
                event_type: row.event_type,
                failed_at: row.failed_at.to_rfc3339(),
                attempts: row.attempts,
                status: row.status,
                error_code: row.error_code,
            })
            .collect();
        Ok(Response::new(ListDeadLettersResponse {
            items,
            next_cursor,
        }))
    }

    async fn replay(
        &self,
        req: Request<ReplayDeadLetterRequest>,
    ) -> Result<Response<ReplayDeadLetterResponse>, Status> {
        let r = req.get_ref();
        let key = r
            .key
            .as_ref()
            .ok_or_else(|| Status::invalid_argument("KEY_REQUIRED"))?;
        let org = id(&key.org_id)?;
        let actor = self.authorize(&req, org, true)?;
        Ok(Response::new(
            replay::apply(&self.db, actor, org, key, r).await?,
        ))
    }

    async fn discard(
        &self,
        req: Request<DiscardDeadLetterRequest>,
    ) -> Result<Response<ReplayDeadLetterResponse>, Status> {
        let key = req
            .get_ref()
            .key
            .as_ref()
            .ok_or_else(|| Status::invalid_argument("KEY_REQUIRED"))?;
        self.authorize(&req, id(&key.org_id)?, true)?;
        locator(&key.direction, &key.peer)?;
        id(&key.event_id)?;
        // All current finance deliveries and receipts occupy a required ordered sequence.
        Err(Status::failed_precondition(
            "REQUIRED_SEQUENCE_CANNOT_BE_DISCARDED",
        ))
    }
}
