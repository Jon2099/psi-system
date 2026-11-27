use super::{Inbox, id, workload_peer};
use crate::reversal::{
    VerifyTradeEventRequest, VerifyTradeEventResponse,
    trade_event_registry_service_server::TradeEventRegistryService,
};
use tonic::{Request, Response, Status};

#[tonic::async_trait]
impl TradeEventRegistryService for Inbox {
    async fn verify(
        &self,
        req: Request<VerifyTradeEventRequest>,
    ) -> Result<Response<VerifyTradeEventResponse>, Status> {
        workload_peer(&req, "spiffe://psi.local/finance-server")?;
        let input = req.into_inner();
        let org = id(&input.org_id)?;
        if !self.orgs.contains(&org) {
            return Err(Status::permission_denied("SOURCE_NOT_ALLOWED"));
        }
        if input.aggregate_version < 2 {
            return Err(Status::invalid_argument("INVALID_EVENT_VERSION"));
        }
        let posting = id(&input.posting_id)?;
        let event = id(&input.event_id)?;
        let envelope: serde_json::Value = serde_json::from_slice(&input.envelope_json)
            .map_err(|_| Status::invalid_argument("INVALID_ENVELOPE"))?;
        let registered=sqlx::query_scalar("SELECT EXISTS(SELECT FROM outbox WHERE org_id=$1 AND aggregate_id=$2
            AND aggregate_version=$3 AND event_id=$4 AND destination='finance' AND event_type='TradePosted.v1'
            AND envelope_hash=sha256(convert_to($5::jsonb::text,'UTF8')))")
            .bind(org).bind(posting).bind(input.aggregate_version).bind(event).bind(envelope).fetch_one(&self.db).await
            .map_err(|_|Status::unavailable("EVENT_REGISTRY_UNAVAILABLE"))?;
        Ok(Response::new(VerifyTradeEventResponse { registered }))
    }
}
