//! Short-lived delegation tickets for callers of the two MCP hops.
//! Share one client per workload identity. The receiving service still introspects every request.
use prost::Message;
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    future::Future,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::OnceCell;
use tonic::{Code, Status, transport::Channel};
use uuid::Uuid;

mod rpc {
    #![allow(dead_code)]
    tonic::include_proto!("account.v1");
}

pub use rpc::AdmissionOperation;

#[derive(Clone, Copy, Hash, PartialEq, Eq)]
pub struct GrantContext {
    pub grant_id: Uuid,
    pub subject: Uuid,
    pub org_id: Uuid,
}

#[derive(Clone, Hash, PartialEq, Eq)]
struct Key {
    grant: GrantContext,
    upstream_digest: [u8; 32],
    admission_digest: Option<[u8; 32]>,
    audience: String,
    scopes: Vec<String>,
}

// The actor and issuer are fixed by the mTLS channel and client instance.
pub struct Ticket {
    bearer: String,
    expires_at: Instant,
}

impl Ticket {
    pub fn bearer(&self) -> &str {
        &self.bearer
    }
}

type Outcome = Result<Arc<Ticket>, Status>;
type Slot = Arc<OnceCell<Outcome>>;

#[derive(Default)]
struct Cache {
    entries: Mutex<HashMap<Key, Slot>>,
}

impl Cache {
    async fn get<F, Fut>(&self, key: Key, exchange: F) -> Outcome
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Outcome>,
    {
        let slot = {
            let mut entries = self.entries.lock().unwrap();
            if let Some(slot) = entries.get(&key)
                && let Some(Ok(ticket)) = slot.get()
                && ticket.expires_at <= Instant::now()
            {
                entries.remove(&key);
            }
            if !entries.contains_key(&key) && entries.len() >= 1024 {
                // Never evict a pending exchange that another task is awaiting.
                let victim = entries
                    .iter()
                    .filter(|(_, slot)| Arc::strong_count(slot) == 1)
                    .min_by_key(|(_, slot)| {
                        slot.get()
                            .and_then(|r| r.as_ref().ok())
                            .map(|t| t.expires_at)
                    })
                    .map(|(key, _)| key.clone());
                let Some(victim) = victim else {
                    return Err(Status::resource_exhausted("DELEGATION_BUSY"));
                };
                entries.remove(&victim);
            }
            entries.entry(key.clone()).or_default().clone()
        };
        // Cancellation releases the initializer. Another waiter can finish the exchange.
        let result = slot.get_or_init(exchange).await.clone();
        if result
            .as_ref()
            .is_ok_and(|ticket| ticket.expires_at > Instant::now())
        {
            return result;
        }
        let mut entries = self.entries.lock().unwrap();
        if entries
            .get(&key)
            .is_some_and(|current| Arc::ptr_eq(current, &slot))
        {
            entries.remove(&key);
        }
        result.and_then(|_| Err(Status::deadline_exceeded("DELEGATION_EXPIRED")))
    }

    fn discard(&self, rejected: &Arc<Ticket>) {
        self.entries.lock().unwrap().retain(
            |_, slot| !matches!(slot.get(), Some(Ok(current)) if Arc::ptr_eq(current, rejected)),
        );
    }
}

#[derive(Clone)]
pub struct DelegationClient {
    actor: &'static str,
    channel: Channel,
    cache: Arc<Cache>,
    exchanges: Arc<tokio::sync::Semaphore>,
}

impl DelegationClient {
    pub fn worker(channel: Channel) -> Self {
        Self {
            actor: "agent-worker",
            channel,
            cache: Arc::default(),
            exchanges: Arc::new(tokio::sync::Semaphore::new(2)),
        }
    }

    pub fn gateway(channel: Channel) -> Self {
        Self {
            actor: "agent-gateway",
            channel,
            cache: Arc::default(),
            exchanges: Arc::new(tokio::sync::Semaphore::new(2)),
        }
    }

    /// Supply the authenticated grant context and the exact upstream credential for this hop.
    pub async fn ticket(
        &self,
        grant: GrantContext,
        upstream: &str,
        audience: &str,
        scopes: &[String],
    ) -> Outcome {
        self.get_ticket(grant, upstream, audience, scopes, None)
            .await
    }

    /// First-hop exchange after the API verified a proof for this specific operation.
    pub async fn verified_ticket(
        &self,
        grant: GrantContext,
        upstream: &str,
        scopes: &[String],
        receipt: &str,
        operation: &AdmissionOperation,
    ) -> Outcome {
        if self.actor != "agent-worker" || receipt.is_empty() || receipt.len() > 8192 {
            return Err(Status::invalid_argument("INVALID_VERIFIED_EXCHANGE"));
        }
        self.get_ticket(
            grant,
            upstream,
            "agent-mcp",
            scopes,
            Some((receipt, operation)),
        )
        .await
    }

    async fn get_ticket(
        &self,
        grant: GrantContext,
        upstream: &str,
        audience: &str,
        scopes: &[String],
        admission: Option<(&str, &AdmissionOperation)>,
    ) -> Outcome {
        if upstream.is_empty() || upstream.len() > 8192 || scopes.is_empty() || scopes.len() > 32 {
            return Err(Status::invalid_argument("INVALID_EXCHANGE_PARAMETERS"));
        }
        let mut scopes = scopes.to_vec();
        scopes.sort_unstable();
        if scopes.windows(2).any(|pair| pair[0] == pair[1]) {
            return Err(Status::invalid_argument("DUPLICATE_SCOPE"));
        }
        let key = Key {
            grant,
            admission_digest: admission.map(|(receipt, op)| {
                let mut hash = Sha256::new();
                hash.update(Sha256::digest(receipt.as_bytes()));
                hash.update(op.encode_to_vec());
                hash.finalize().into()
            }),
            upstream_digest: Sha256::digest(upstream.as_bytes()).into(),
            audience: audience.to_owned(),
            scopes: scopes.clone(),
        };
        self.cache
            .get(key, || async {
                let _permit =
                    tokio::time::timeout(Duration::from_millis(500), self.exchanges.acquire())
                        .await
                        .map_err(|_| Status::unavailable("EXCHANGE_BUSY"))?
                        .map_err(|_| Status::unavailable("EXCHANGE_BUSY"))?;
                let start = Instant::now();
                let exchange = rpc::ExchangeRequest {
                    client_id: self.actor.into(),
                    subject_token: upstream.into(),
                    audience: audience.into(),
                    scopes,
                };
                let timeout = Duration::from_secs(5);
                let send = || {
                    let mut client =
                        rpc::token_service_client::TokenServiceClient::new(self.channel.clone());
                    let exchange = exchange.clone();
                    async move {
                        let remaining = timeout.saturating_sub(start.elapsed());
                        if let Some((receipt, op)) = admission {
                            let mut request = tonic::Request::new(rpc::ExchangeVerifiedRequest {
                                exchange: Some(exchange),
                                admission: receipt.into(),
                                operation: Some(op.clone()),
                            });
                            request.set_timeout(remaining);
                            client.exchange_verified(request).await
                        } else {
                            let mut request = tonic::Request::new(exchange);
                            request.set_timeout(remaining);
                            client.exchange(request).await
                        }
                    }
                };
                let response = tokio::time::timeout(timeout, async {
                    match send().await {
                        // The issuer returns this before it claims a connection or signs a ticket.
                        Err(status)
                            if status.code() == Code::Unavailable
                                && status.message() == "EXCHANGE_BUSY" =>
                        {
                            tokio::time::sleep(Duration::from_millis(100)).await;
                            send().await
                        }
                        result => result,
                    }
                })
                .await
                .map_err(|_| Status::deadline_exceeded("EXCHANGE_TIMEOUT"))??
                .into_inner();
                // Account for time already spent in transit, even if the response arrives late.
                let expires_at =
                    start + Duration::from_secs(u64::from(response.expires_in.min(120)));
                Ok(Arc::new(Ticket {
                    bearer: response.access_token,
                    expires_at,
                }))
            })
            .await
    }

    /// After an invalid-ticket response, evict only the credential that was rejected.
    pub fn discard(&self, rejected: &Arc<Ticket>) {
        self.cache.discard(rejected);
    }
}

#[cfg(test)]
mod tests;
