use crate::{
    command::{Error, Result},
    members,
};
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

pub struct View {
    pub detail: Value,
    warehouse_ids: Vec<String>,
    cost: bool,
    partners: bool,
    org: Uuid,
    batch: Uuid,
}
impl View {
    pub async fn load(
        db: &mut PgConnection,
        org: Uuid,
        batch: Uuid,
        issuer: &str,
        subject: Uuid,
    ) -> Result<Self> {
        let m = members::actor(db, org, issuer, subject, false).await?;
        let has = |cap: &str| m.direct_capabilities.iter().any(|c| c == cap);
        if !has("opening.read") && !has("opening.import") {
            return Err(Error::Denied);
        }
        let warehouses: Vec<_> = m.warehouse_ids.iter().map(ToString::to_string).collect();
        let detail:Option<Value>=sqlx::query_scalar("SELECT jsonb_strip_nulls(jsonb_build_object('import_id',i.id,'kind',i.kind,'business_date',i.business_date,
            'version',i.version,'status',i.status,'coverage',CASE WHEN a.n=i.total_rows THEN 'full' ELSE 'partial' END,'total_rows',a.n,'error_rows',a.errors,
            'requested_by',i.requested_by,'approved_by',i.approved_by,'posted_at',i.posted_at,'posting_id',i.posting_id,'stock_doc_id',i.stock_doc_id,
            'reversal_ref',i.reversal_ref,'total_minor',CASE WHEN $4 AND a.n=i.total_rows THEN i.total_minor::text END,
            'error_code',CASE WHEN a.n=i.total_rows THEN i.validation_error END,
            'source_ref',CASE WHEN a.n=i.total_rows THEN i.source_ref END))
            FROM opening_import i CROSS JOIN LATERAL (SELECT count(*) AS n,count(*) FILTER(WHERE r.status='invalid') AS errors FROM opening_import_row r
                WHERE r.org_id=i.org_id AND r.import_id=i.id AND r.payload->>'warehouse_id'=ANY($3)) a
            WHERE i.org_id=$1 AND i.id=$2 AND a.n>0 AND ($5 OR i.requested_by=$6)")
            .bind(org).bind(batch).bind(&warehouses).bind(m.cost_access).bind(has("opening.read")).bind(m.member_id).fetch_optional(&mut *db).await?;
        Ok(Self {
            detail: detail.ok_or(Error::Hidden)?,
            warehouse_ids: warehouses,
            cost: m.cost_access,
            partners: m.roles.iter().any(|r| r != "enterprise_admin") || has("catalog.manage"),
            org,
            batch,
        })
    }
    pub async fn rows(
        &self,
        db: &mut PgConnection,
        after: Option<Uuid>,
        limit: i64,
    ) -> Result<Vec<(Uuid, Value)>> {
        let rows:Vec<(Uuid,Value)>=sqlx::query_as("SELECT r.id,jsonb_strip_nulls(jsonb_build_object('row_no',r.row_no,'status',r.status,'version',r.version,
            'error_code',r.error_code,'error_detail',r.error_detail,'target_id',l.id,'payload',
            r.payload - CASE WHEN $4 THEN ARRAY[]::text[] ELSE ARRAY['input_value_minor','zero_value_reason'] END
            - CASE WHEN $5 THEN ARRAY[]::text[] ELSE ARRAY['supplier_id','producer_id'] END))
            FROM opening_import_row r LEFT JOIN stock_doc_line l ON (l.org_id,l.opening_row_id)=(r.org_id,r.id)
            WHERE r.org_id=$1 AND r.import_id=$2 AND r.payload->>'warehouse_id'=ANY($3)
            AND ($6::uuid IS NULL OR r.id>$6) ORDER BY r.id LIMIT $7").bind(self.org).bind(self.batch).bind(&self.warehouse_ids)
            .bind(self.cost).bind(self.partners).bind(after).bind(limit).fetch_all(db).await?;
        Ok(rows
            .into_iter()
            .map(|(id, mut value)| {
                value["row_id"] = json!(id);
                (id, value)
            })
            .collect())
    }
}
