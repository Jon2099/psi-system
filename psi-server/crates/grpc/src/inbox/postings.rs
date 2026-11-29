use super::{Inbox, id, workload_peer};
use crate::reversal::{
    PostingPartner, PostingPartners, ResolvePostingPartnersRequest,
    trade_reconciliation_service_server::TradeReconciliationService,
};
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

    async fn resolve_posting_partners(
        &self,
        req: Request<ResolvePostingPartnersRequest>,
    ) -> Result<Response<PostingPartners>, Status> {
        workload_peer(&req, "spiffe://psi.local/finance-server")?;
        let query = req.into_inner();
        let org = id(&query.org_id)?;
        if !self.orgs.contains(&org) {
            return Err(Status::permission_denied("SOURCE_NOT_ALLOWED"));
        }
        if !(1..=200).contains(&query.posting_ids.len()) {
            return Err(Status::invalid_argument("INVALID_POSTING_IDS"));
        }
        let postings = query
            .posting_ids
            .iter()
            .map(|value| id(value))
            .collect::<Result<Vec<_>, _>>()?;
        let rows: Vec<(uuid::Uuid, uuid::Uuid, String, String)> = sqlx::query_as(
            "SELECT t.posting_id,p.id,p.name,d.doc_no FROM trade_posting t
             JOIN partner p ON (p.org_id,p.id)=(t.org_id,t.partner_id)
             JOIN stock_doc d ON (d.org_id,d.id)=(t.org_id,t.doc_id)
             WHERE t.org_id=$1 AND t.posting_id=ANY($2)",
        )
        .bind(org)
        .bind(postings)
        .fetch_all(&self.db)
        .await
        .map_err(|_| Status::unavailable("POSTING_PARTNERS_UNAVAILABLE"))?;
        Ok(Response::new(PostingPartners {
            items: rows
                .into_iter()
                .map(|(posting, partner, partner_name, doc_no)| PostingPartner {
                    posting_id: posting.to_string(),
                    partner_id: partner.to_string(),
                    partner_name,
                    doc_no,
                })
                .collect(),
        }))
    }
}
