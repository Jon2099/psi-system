use super::{Inbox, id, workload_peer};
use crate::reversal::trade_reconciliation_service_server::TradeReconciliationService;
use tonic::{Request, Response, Status};
use trade_scan::{ListPostingsRequest, PostingLookup, PostingObservation, PostingPage, Window};

#[tonic::async_trait]
impl TradeReconciliationService for Inbox {
    async fn get_posting(
        &self,
        req: Request<PostingLookup>,
    ) -> Result<Response<PostingObservation>, Status> {
        workload_peer(&req, "spiffe://psi.local/finance-server")?;
        let q = req.into_inner();
        let org = id(&q.org_id)?;
        if !self.orgs.contains(&org) {
            return Err(Status::permission_denied("SOURCE_NOT_ALLOWED"));
        }
        let posting = id(&q.posting_id)?;
        if q.aggregate_version < 1 {
            return Err(Status::invalid_argument("INVALID_EVENT_VERSION"));
        }
        Ok(Response::new(trade_scan::observe(&self.db,org,posting,q.aggregate_version,
            "SELECT statement_timestamp(),pg_current_snapshot()::text,psi_trade_observation($1,$2,$3)").await?))
    }

    async fn list_postings(
        &self,
        req: Request<ListPostingsRequest>,
    ) -> Result<Response<PostingPage>, Status> {
        workload_peer(&req, "spiffe://psi.local/finance-server")?;
        let q = req.into_inner();
        let org = id(&q.org_id)?;
        if !self.orgs.contains(&org) {
            return Err(Status::permission_denied("SOURCE_NOT_ALLOWED"));
        }
        let page = trade_scan::list(
            &self.db,
            org,
            q,
            Window::BusinessDays,
            include_str!("postings.sql"),
        )
        .await?;
        Ok(Response::new(page))
    }
}
