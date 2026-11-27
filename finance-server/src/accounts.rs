use crate::{
    audit,
    auth::{Actor, advisory},
    error::{Error, Result, check_version, minor, nonempty, parse},
    missing,
};
use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

#[derive(Deserialize)]
pub struct Version {
    pub expected_version: i64,
}

#[derive(Deserialize)]
struct Bank {
    kind: String,
    currency: String,
    account_name: String,
    account_no_token: Option<String>,
    bank_name: Option<String>,
    opened_on: NaiveDate,
}
pub async fn bank_open(conn: &mut PgConnection, actor: &Actor, body: Value) -> Result<Value> {
    let req: Bank = parse(body)?;
    if !matches!(req.kind.as_str(), "bank" | "cash") || req.currency != "CNY" {
        return Err(Error::invalid("INVALID_ACCOUNT"));
    }
    let token = req
        .account_no_token
        .as_deref()
        .map(|v| nonempty(v, 256))
        .transpose()?;
    if req.kind == "bank" && token.is_none() {
        return Err(Error::invalid("ACCOUNT_TOKEN_REQUIRED"));
    }
    let id = Uuid::now_v7();
    sqlx::query("INSERT INTO bank_account
        (org_id,id,kind,currency,account_name,account_no_token,bank_name,opened_on) VALUES ($1,$2,$3,'CNY',$4,$5,$6,$7)")
        .bind(actor.org).bind(id).bind(req.kind).bind(nonempty(&req.account_name,200)?)
        .bind(token).bind(req.bank_name).bind(req.opened_on).execute(conn).await?;
    Ok(json!({"bank_account_id":id,"version":1,"opened_on":req.opened_on}))
}

#[derive(Deserialize)]
struct Close {
    expected_version: i64,
    closed_on: NaiveDate,
}

pub async fn bank_close(
    conn: &mut PgConnection,
    actor: &Actor,
    id: Uuid,
    body: Value,
) -> Result<Value> {
    let req: Close = parse(body)?;
    let (version,opened,closed): (i64, NaiveDate, Option<NaiveDate>) = missing(sqlx::query_as(
        "SELECT version,opened_on,closed_on FROM bank_account WHERE org_id=$1 AND id=$2 FOR UPDATE",
    ).bind(actor.org).bind(id).fetch_optional(&mut *conn).await?)?;
    check_version(version, req.expected_version)?;
    if closed.is_some() {
        return Err(Error::conflict("BANK_ACCOUNT_CLOSED"));
    }
    if req.closed_on < opened {
        return Err(Error::invalid("INVALID_CLOSING_DATE"));
    }
    let latest: Option<NaiveDate> = sqlx::query_scalar(
        "SELECT max(day) FROM (
            SELECT bank_business_date AS day FROM settlement WHERE org_id=$1 AND bank_account_id=$2
            UNION ALL SELECT bank_business_date FROM bank_flow WHERE org_id=$1 AND bank_account_id=$2
            UNION ALL SELECT as_of FROM bank_opening_balance WHERE org_id=$1 AND bank_account_id=$2 AND status='posted'
        ) AS usages",
    )
    .bind(actor.org)
    .bind(id)
    .fetch_one(&mut *conn)
    .await?;
    if latest.is_some_and(|day| day > req.closed_on) {
        return Err(Error::conflict("BANK_ACCOUNT_IN_USE"));
    }
    sqlx::query("UPDATE bank_account SET closed_on=$3,closed_by=$4,version=version+1 WHERE org_id=$1 AND id=$2")
        .bind(actor.org).bind(id).bind(req.closed_on).bind(actor.id).execute(conn).await?;
    Ok(
        json!({"bank_account_id":id,"closed_on":req.closed_on,"closed_by":actor.id,"version":version+1}),
    )
}

#[derive(Serialize, Deserialize)]
struct Snapshot {
    partner_id: Uuid,
    kind: String,
    account_name: String,
    account_no_token: String,
    bank_name: Option<String>,
    branch_name: Option<String>,
    currency: String,
}
impl Snapshot {
    fn validated(self) -> Result<Value> {
        if self.partner_id.is_nil()
            || self.currency != "CNY"
            || !matches!(self.kind.as_str(), "bank" | "alipay" | "wechat")
            || (self.kind != "bank" && (self.bank_name.is_some() || self.branch_name.is_some()))
        {
            return Err(Error::invalid("INVALID_ACCOUNT"));
        }
        nonempty(&self.account_name, 200)?;
        nonempty(&self.account_no_token, 256)?;
        if self.kind == "bank" {
            nonempty(self.bank_name.as_deref().unwrap_or_default(), 200)?;
        }
        Ok(json!(self))
    }
}

#[derive(Deserialize)]
struct Change {
    payee_id: Option<Uuid>,
    expected_payee_version: Option<i64>,
    change_kind: String,
    new_snapshot: Option<Snapshot>,
    evidence_ref: String,
    reason: String,
}
pub async fn change_request(conn: &mut PgConnection, actor: &Actor, body: Value) -> Result<Value> {
    let req: Change = parse(body)?;
    let reason = nonempty(&req.reason, 500)?;
    let evidence = nonempty(&req.evidence_ref, 500)?;
    let snapshot = req.new_snapshot.map(Snapshot::validated).transpose()?;
    match req.change_kind.as_str() {
        "create"
            if req.payee_id.is_none()
                && req.expected_payee_version.is_none()
                && snapshot.is_some() => {}
        "update" | "disable" if req.payee_id.is_some() && req.expected_payee_version.is_some() => {
            let row: (i64, Uuid) = missing(
                sqlx::query_as(
                    "SELECT version,partner_id FROM payee_account WHERE org_id=$1 AND id=$2",
                )
                .bind(actor.org)
                .bind(req.payee_id)
                .fetch_optional(&mut *conn)
                .await?,
            )?;
            check_version(row.0, req.expected_payee_version.unwrap())?;
            if req.change_kind == "update"
                && !snapshot
                    .as_ref()
                    .is_some_and(|s| s["partner_id"] == json!(row.1))
            {
                return Err(Error::invalid("ACCOUNT_PARTNER_MISMATCH"));
            }
        }
        _ => return Err(Error::invalid("INVALID_ACCOUNT_CHANGE")),
    }
    let id = Uuid::now_v7();
    sqlx::query("INSERT INTO payee_account_change
        (org_id,id,payee_id,expected_payee_version,change_kind,new_snapshot,evidence_ref,reason,requested_by)
        VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9)")
        .bind(actor.org).bind(id).bind(req.payee_id).bind(req.expected_payee_version).bind(req.change_kind)
        .bind(snapshot).bind(evidence).bind(reason).bind(actor.id).execute(conn).await?;
    Ok(
        json!({"change_id":id,"payee_id":req.payee_id,"status":"pending","expected_payee_version":req.expected_payee_version}),
    )
}

#[derive(sqlx::FromRow)]
struct ChangeRow {
    payee_id: Option<Uuid>,
    expected_payee_version: Option<i64>,
    change_kind: String,
    new_snapshot: Option<Value>,
    requested_by: Uuid,
    status: String,
}
#[derive(Deserialize)]
pub struct Reason {
    #[serde(alias = "reject_reason")]
    pub reason: String,
}

pub async fn change_review(
    conn: &mut PgConnection,
    actor: &Actor,
    id: Uuid,
    body: Value,
    approve: bool,
) -> Result<Value> {
    let row: ChangeRow = missing(
        sqlx::query_as("SELECT * FROM payee_account_change WHERE org_id=$1 AND id=$2 FOR UPDATE")
            .bind(actor.org)
            .bind(id)
            .fetch_optional(&mut *conn)
            .await?,
    )?;
    if row.requested_by == actor.id {
        return Err(Error::forbidden());
    }
    if row.status != "pending" {
        return Err(Error::conflict("STATE_CONFLICT"));
    }
    if !approve {
        let req: Reason = parse(body)?;
        sqlx::query(
            "UPDATE payee_account_change SET status='rejected',reviewed_by=$3,
            reviewed_at=clock_timestamp(),reject_reason=$4 WHERE org_id=$1 AND id=$2",
        )
        .bind(actor.org)
        .bind(id)
        .bind(actor.id)
        .bind(nonempty(&req.reason, 500)?)
        .execute(conn)
        .await?;
        return Ok(json!({"change_id":id,"status":"rejected"}));
    }
    let payee = row.payee_id.unwrap_or_else(Uuid::now_v7);
    let mut version = 1;
    if let Some(expected) = row.expected_payee_version {
        let (current, prior): (i64, Value) = missing(
            sqlx::query_as(
                "SELECT version,snapshot FROM payee_account WHERE org_id=$1 AND id=$2 FOR UPDATE",
            )
            .bind(actor.org)
            .bind(payee)
            .fetch_optional(&mut *conn)
            .await?,
        )?;
        check_version(current, expected)?;
        version = current + 1;
        let disable = row.change_kind == "disable";
        let snapshot = row
            .new_snapshot
            .as_ref()
            .filter(|_| !disable)
            .unwrap_or(&prior);
        check_duplicate(conn, actor, payee, snapshot).await?;
        sqlx::query(
            "UPDATE payee_account SET snapshot=$3, status=$4, changed_by=$5, version=$6,
            verified_at=NULL, verified_by=NULL, cooling_until=clock_timestamp()+interval '24 hours'
            WHERE org_id=$1 AND id=$2 AND version=$7",
        )
        .bind(actor.org)
        .bind(payee)
        .bind(snapshot)
        .bind(if disable { "disabled" } else { "pending" })
        .bind(row.requested_by)
        .bind(version)
        .bind(expected)
        .execute(&mut *conn)
        .await?;
    } else {
        let snapshot = row
            .new_snapshot
            .as_ref()
            .ok_or_else(|| Error::invalid("INVALID_ACCOUNT_CHANGE"))?;
        let partner: Uuid = parse(snapshot["partner_id"].clone())?;
        check_duplicate(conn, actor, payee, snapshot).await?;
        sqlx::query("INSERT INTO payee_account (org_id,id,partner_id,status,snapshot,changed_by,cooling_until)
            VALUES ($1,$2,$3,'pending',$4,$5,clock_timestamp()+interval '24 hours')")
            .bind(actor.org).bind(payee).bind(partner).bind(snapshot).bind(row.requested_by).execute(&mut *conn).await?;
    }
    sqlx::query(
        "UPDATE payee_account_change SET payee_id=$3,status='applied',reviewed_by=$4,
        reviewed_at=clock_timestamp(),applied_version=$5 WHERE org_id=$1 AND id=$2",
    )
    .bind(actor.org)
    .bind(id)
    .bind(payee)
    .bind(actor.id)
    .bind(version)
    .execute(conn)
    .await?;
    Ok(json!({"change_id":id,"payee_id":payee,"status":"applied","applied_version":version}))
}

async fn check_duplicate(
    conn: &mut PgConnection,
    actor: &Actor,
    id: Uuid,
    snapshot: &Value,
) -> Result<()> {
    let token = snapshot["account_no_token"]
        .as_str()
        .ok_or_else(|| Error::invalid("INVALID_ACCOUNT"))?;
    advisory(conn, &format!("payee-token:{}:{token}", actor.org)).await?;
    let duplicates: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM payee_account
        WHERE org_id=$1 AND id<>$2 AND snapshot->>'account_no_token'=$3 AND status<>'disabled'",
    )
    .bind(actor.org)
    .bind(id)
    .bind(token)
    .fetch_all(&mut *conn)
    .await?;
    if !duplicates.is_empty() {
        audit(
            conn,
            actor.org,
            Some(actor.id),
            "payee.duplicate_token_review",
            Some(id),
            json!({"accounts":duplicates}),
        )
        .await?;
    }
    Ok(())
}

#[derive(Deserialize)]
struct Verify {
    expected_version: i64,
    evidence_ref: String,
}

pub async fn verify(
    conn: &mut PgConnection,
    actor: &Actor,
    id: Uuid,
    body: Value,
) -> Result<Value> {
    let req: Verify = parse(body)?;
    let evidence = nonempty(&req.evidence_ref, 500)?;
    let (version,status,changed): (i64,String,Uuid) = missing(sqlx::query_as(
        "SELECT version,status,changed_by FROM payee_account WHERE org_id=$1 AND id=$2 FOR UPDATE",
    ).bind(actor.org).bind(id).fetch_optional(&mut *conn).await?)?;
    check_version(version, req.expected_version)?;
    if actor.id == changed {
        return Err(Error::forbidden());
    }
    if status != "pending" {
        return Err(Error::conflict("STATE_CONFLICT"));
    }
    let cooling: DateTime<Utc> = sqlx::query_scalar("UPDATE payee_account SET status='verified',verified_by=$3,
        verified_at=now(),cooling_until=now()+interval '24 hours',version=version+1 WHERE org_id=$1 AND id=$2 RETURNING cooling_until")
        .bind(actor.org).bind(id).bind(actor.id).fetch_one(&mut *conn).await?;
    audit(
        conn,
        actor.org,
        Some(actor.id),
        "payee.verify",
        Some(id),
        json!({"evidence_ref":evidence}),
    )
    .await?;
    Ok(
        json!({"payee_account_id":id,"status":"verified","version":version+1,"cooling_until":cooling}),
    )
}

pub async fn ready_payee(
    conn: &mut PgConnection,
    org: Uuid,
    id: Uuid,
    partner: Uuid,
    version: i64,
) -> Result<Value> {
    let snapshot: Option<Value> = sqlx::query_scalar(
        "SELECT snapshot || jsonb_build_object('payee_account_id',id,'payee_version',version,
            'verified_at',verified_at,'cooling_until',cooling_until)
         FROM payee_account WHERE org_id=$1 AND id=$2 AND partner_id=$3 AND version=$4
           AND status='verified' AND cooling_until<=clock_timestamp() FOR SHARE",
    )
    .bind(org)
    .bind(id)
    .bind(partner)
    .bind(version)
    .fetch_optional(conn)
    .await?;
    snapshot.ok_or_else(|| Error::conflict("PAYEE_NOT_READY"))
}

#[derive(Deserialize)]
struct BankOpening {
    bank_account_id: Uuid,
    as_of: NaiveDate,
    currency: String,
    amount_minor: String,
    evidence_ref: String,
}

pub async fn bank_opening_create(
    conn: &mut PgConnection,
    actor: &Actor,
    body: Value,
) -> Result<Value> {
    let req: BankOpening = parse(body)?;
    if req.currency != "CNY" {
        return Err(Error::invalid("INVALID_CURRENCY"));
    }
    let evidence = nonempty(&req.evidence_ref, 500)?;
    // A reversal must be representable in the same signed minor-unit column.
    let amount = minor(&req.amount_minor, -i64::MAX)?;
    let (kind, open, close): (String, NaiveDate, Option<NaiveDate>) = missing(
        sqlx::query_as(
            "SELECT kind,opened_on,closed_on FROM bank_account WHERE org_id=$1 AND id=$2 FOR SHARE",
        )
        .bind(actor.org)
        .bind(req.bank_account_id)
        .fetch_optional(&mut *conn)
        .await?,
    )?;
    if req.as_of < open || close.is_some_and(|v| req.as_of > v) {
        return Err(Error::invalid("INVALID_BUSINESS_DATE"));
    }
    if kind == "cash" && amount < 0 {
        return Err(Error::invalid("INVALID_AMOUNT"));
    }
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO bank_opening_balance
        (org_id,id,bank_account_id,account_kind,as_of,currency,amount_minor,evidence_ref,requested_by)
        VALUES ($1,$2,$3,$4,$5,'CNY',$6,$7,$8)",
    )
    .bind(actor.org)
    .bind(id)
    .bind(req.bank_account_id)
    .bind(&kind)
    .bind(req.as_of)
    .bind(amount)
    .bind(evidence)
    .bind(actor.id)
    .execute(conn)
    .await?;
    Ok(json!({"opening_balance_id":id,"status":"draft","version":1}))
}

#[derive(Deserialize)]
struct BankOpeningAction {
    expected_version: i64,
    reason: Option<String>,
}

pub async fn bank_opening_transition(
    conn: &mut PgConnection,
    actor: &Actor,
    id: Uuid,
    body: Value,
    action: &str,
) -> Result<Value> {
    let req: BankOpeningAction = parse(body)?;
    let (account, status, version, requested): (Uuid,String,i64,Uuid) = missing(sqlx::query_as(
        "SELECT bank_account_id,status,version,requested_by FROM bank_opening_balance WHERE org_id=$1 AND id=$2 FOR UPDATE",
    ).bind(actor.org).bind(id).fetch_optional(&mut *conn).await?)?;
    check_version(version, req.expected_version)?;
    let mut reversal_id = None;
    let mut reversal_reason = None;
    let status = match (action, status.as_str()) {
        ("approve", "draft") => {
            if requested == actor.id {
                return Err(Error::forbidden());
            }
            "approved"
        }
        ("post", "approved") => {
            advisory(conn, &format!("bank-opening:{}:{account}", actor.org)).await?;
            let exists: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM bank_opening_balance
                WHERE org_id=$1 AND bank_account_id=$2 AND status='posted' AND reversal_of IS NULL)")
                .bind(actor.org).bind(account).fetch_one(&mut *conn).await?;
            if exists {
                return Err(Error::conflict("OPENING_BALANCE_ALREADY_POSTED"));
            }
            "posted"
        }
        ("reverse", "posted") => {
            if requested == actor.id {
                return Err(Error::forbidden());
            }
            let reason = nonempty(req.reason.as_deref().unwrap_or_default(), 500)?;
            let new_id = Uuid::now_v7();
            let result = sqlx::query("INSERT INTO bank_opening_balance
                (org_id,id,bank_account_id,account_kind,as_of,currency,amount_minor,evidence_ref,requested_by,approved_by,approved_at,status,reversal_of)
                SELECT org_id,$3,bank_account_id,account_kind,as_of,currency,-amount_minor,evidence_ref,requested_by,$4,clock_timestamp(),'posted',id
                FROM bank_opening_balance WHERE org_id=$1 AND id=$2 AND reversal_of IS NULL")
                .bind(actor.org).bind(id).bind(new_id).bind(actor.id).execute(&mut *conn).await?;
            if result.rows_affected() != 1 {
                return Err(Error::conflict("STATE_CONFLICT"));
            }
            reversal_reason = Some(reason);
            reversal_id = Some(new_id);
            "reversed"
        }
        _ => return Err(Error::conflict("STATE_CONFLICT")),
    };
    sqlx::query(
        "UPDATE bank_opening_balance SET status=$3,version=version+1,
            reversal_reason=$4,reversed_at=CASE WHEN $3='reversed' THEN clock_timestamp() END,
            approved_by=coalesce($5,approved_by),
            approved_at=CASE WHEN $5::uuid IS NOT NULL THEN clock_timestamp() ELSE approved_at END
        WHERE org_id=$1 AND id=$2",
    )
    .bind(actor.org)
    .bind(id)
    .bind(status)
    .bind(reversal_reason)
    .bind((status == "approved").then_some(actor.id))
    .execute(conn)
    .await?;
    Ok(
        json!({"opening_balance_id":id,"status":status,"version":version+1,"reversal_ref":reversal_id}),
    )
}
