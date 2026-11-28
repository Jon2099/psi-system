use serde_json::Value;
use sqlx::PgConnection;
use uuid::Uuid;

pub struct Command<'a> {
    pub org: Uuid,
    pub issuer: &'a str,
    pub subject: Uuid,
    pub key: &'a str,
    pub request_id: &'a str,
    pub correlation_id: Option<&'a str>,
}
#[derive(Debug)]
pub enum Error {
    Invalid,
    Denied,
    Hidden,
    WarehouseScopeUnavailable,
    Conflict,
    MemberExists,
    MemberVersion(i64),
    SubjectUnavailable,
    Version,
    State,
    Frozen,
    SerialConflict,
    InspectionQtyExceeded,
    ReturnExceeded,
    AlreadyReversed(Option<Uuid>),
    ReversalDependency(Value),
    ReportExpired,
    RateLimited,
    RecallIncomplete,
    RecallEvidenceChanged,
    Insufficient,
    ReservationMismatch,
    LotRecalled(Uuid, Uuid),
    LotExpired(Uuid, Uuid),
    Database(sqlx::Error),
}
impl Error {
    pub(crate) fn hide_denied(self) -> Self {
        match self {
            Self::Denied => Self::Hidden,
            other => other,
        }
    }
}
impl From<sqlx::Error> for Error {
    fn from(e: sqlx::Error) -> Self {
        Self::Database(e)
    }
}
pub(crate) type Result<T> = std::result::Result<T, Error>;

impl Command<'_> {
    pub(crate) async fn require_role(&self, db: &mut PgConnection, role: &str) -> Result<Uuid> {
        self.require_any_role(db, &[role]).await
    }
    pub(crate) async fn require_any_role(
        &self,
        db: &mut PgConnection,
        roles: &[&str],
    ) -> Result<Uuid> {
        sqlx::query_scalar("SELECT m.id FROM member m JOIN member_role r ON (r.org_id,r.member_id)=(m.org_id,m.id)
             WHERE m.org_id=$1 AND m.issuer=$2 AND m.subject=$3 AND m.enabled AND r.role_code=ANY($4) ORDER BY r.role_code LIMIT 1 FOR SHARE OF m,r")
            .bind(self.org).bind(self.issuer).bind(self.subject.to_string()).bind(roles).fetch_optional(db).await?.ok_or(Error::Denied)
    }
    pub(crate) async fn require_capability(
        &self,
        db: &mut PgConnection,
        capability: &str,
    ) -> Result<Uuid> {
        sqlx::query_scalar("SELECT m.id FROM member m JOIN member_capability c ON (c.org_id,c.member_id)=(m.org_id,m.id)
            WHERE m.org_id=$1 AND m.issuer=$2 AND m.subject=$3 AND m.enabled AND c.capability=$4 FOR SHARE OF m,c")
            .bind(self.org).bind(self.issuer).bind(self.subject.to_string()).bind(capability).fetch_optional(db).await?.ok_or(Error::Denied)
    }
    pub(crate) async fn authorize_warehouses(
        &self,
        db: &mut PgConnection,
        member: Uuid,
        ids: &mut Vec<Uuid>,
        require_enabled: bool,
    ) -> Result<()> {
        ids.sort();
        ids.dedup();
        let found:Vec<Uuid>=sqlx::query_scalar("SELECT w.id FROM warehouse w JOIN warehouse_grant g ON (g.org_id,g.warehouse_id)=(w.org_id,w.id)
            WHERE w.org_id=$1 AND g.member_id=$2 AND w.id=ANY($3) AND NOT w.system_managed AND (NOT $4 OR w.enabled)
            ORDER BY w.id FOR SHARE OF w,g").bind(self.org).bind(member).bind(&*ids).bind(require_enabled).fetch_all(db).await?;
        if found != *ids {
            return Err(Error::Denied);
        }
        Ok(())
    }
    pub(crate) async fn claim(
        &self,
        db: &mut PgConnection,
        member: Uuid,
        action: &str,
        target: Uuid,
        hash: &[u8],
    ) -> Result<Option<Value>> {
        let actor = member.to_string();
        let inserted=sqlx::query("INSERT INTO command_result(org_id,actor_ref,command_type,idem_key,resource_id,request_hash)
            VALUES($1,$2,$3,$4,$5,$6) ON CONFLICT (org_id,actor_ref,command_type,idem_key) DO NOTHING")
            .bind(self.org).bind(&actor).bind(action).bind(self.key).bind(target).bind(hash).execute(&mut *db).await?;
        if inserted.rows_affected() == 1 {
            return Ok(None);
        }
        let (stored, reply): (Vec<u8>, Value) = sqlx::query_as(
            "SELECT request_hash,response_body FROM command_result
            WHERE org_id=$1 AND actor_ref=$2 AND command_type=$3 AND idem_key=$4",
        )
        .bind(self.org)
        .bind(&actor)
        .bind(action)
        .bind(self.key)
        .fetch_one(db)
        .await?;
        if stored != hash {
            return Err(Error::Conflict);
        }
        Ok(Some(reply))
    }
    pub(crate) async fn save_response(
        &self,
        db: &mut PgConnection,
        member: Uuid,
        action: &str,
        status: i32,
        body: &Value,
    ) -> Result<()> {
        sqlx::query(
            "UPDATE command_result SET response_status=$5,response_body=$6
            WHERE org_id=$1 AND actor_ref=$2 AND command_type=$3 AND idem_key=$4",
        )
        .bind(self.org)
        .bind(member.to_string())
        .bind(action)
        .bind(self.key)
        .bind(status)
        .bind(body)
        .execute(&mut *db)
        .await?;
        Ok(())
    }
    pub(crate) async fn finish(
        &self,
        db: &mut PgConnection,
        member: Uuid,
        action: &str,
        id: Uuid,
        status: i32,
        body: &Value,
    ) -> Result<()> {
        self.save_response(db, member, action, status, body).await?;
        sqlx::query("INSERT INTO audit_event(org_id,id,actor_ref,actor_issuer,actor_subject,action,resource_type,resource_id,after_summary,request_id,correlation_id,occurred_at)
            VALUES($1,$2,$3,$4,$5,$6,$11,$7,$8,$9,$10,now())").bind(self.org).bind(Uuid::now_v7()).bind(member.to_string())
            .bind(self.issuer).bind(self.subject.to_string()).bind(action).bind(id).bind(body).bind(self.request_id).bind(self.correlation_id).bind(match action.split('.').next() { Some("order") if body["kind"]=="sales_order" => "sales_order", Some("order") => "purchase_order", Some("trade") => "posting",Some("alert")=>"alert",Some("trace_export")=>"trace_export",Some("report")=>"report_snapshot",Some("opening") => "opening_import",Some("unidentified_return") => "unidentified_return",Some("sales" | "reservation") => "sales_order",Some("purchase") => "purchase_order", Some("lot") => "lot", Some("recall") => "recall_case", Some("inspection") => "inspection",Some("sku")=>"sku",Some("partner")=>"partner",Some("warehouse")=>"warehouse", _ => "stock_doc" }).execute(db).await?;
        Ok(())
    }
}
