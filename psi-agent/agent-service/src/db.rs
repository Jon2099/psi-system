use crate::{
    auth::{Principal, digest},
    business::{Answer, Evidence, Input, Plan},
    error::Error,
    model::Routing,
};
use chrono::{DateTime, Utc};
use chrono_tz::Tz;
use psi_agent_framework::{
    model::{Failure, Outcome, Receipt, Usage},
    time::{AccountingPeriod, previous_accounting_period},
};
use serde::Serialize;
use serde_json::{Value, json};
use sqlx::{FromRow, PgConnection, PgPool, Row, types::Json};
use uuid::Uuid;

pub type Result<T> = std::result::Result<T, Error>;
pub const ACTIVE: [&str; 2] = ["queued", "running"];
pub const DEADLINE_SECS: i64 = 60;
pub const MAX_MODEL_ATTEMPTS: usize = 8;
const HISTORY_TOOL_BUDGET: i64 = 8;
const SUBJECT_SUBMITS_PER_MINUTE: i32 = 20;
const SUBJECT_PENDING_LIMIT: i64 = 12;
const TENANT_STREAM_LIMIT: i64 = 64;
const SUBJECT_STREAM_LIMIT: i64 = 8;
pub const CHANNEL_PURCHASE_CONTRACT: i16 = 3;
pub const CLARIFICATION_CONTRACT: i16 = 4;
pub const PAIRED_CATALOGUE_CONTRACT: i16 = 5;
pub const METRIC_SCOPE_CONTRACT: i16 = 6;
pub const TOOL_SEND_CONTRACT: i16 = 7;
pub const LOSS_DETAILS_CONTRACT: i16 = 8;
pub const PURCHASE_CANDIDATES_CONTRACT: i16 = 9;
pub const PURCHASE_PAYMENT_ENTRY_CONTRACT: i16 = 10;
pub const INVENTORY_FOLLOWUP_CONTRACT: i16 = 11;
pub const INVENTORY_GROUPING_CONTRACT: i16 = 12;
pub const HISTORY_RECALL_CONTRACT: i16 = 13;
pub const TASK_VERSION_CONTRACT: i16 = 14;
pub const CONDITION_SOURCES_CONTRACT: i16 = 15;
pub const OUTSTANDING_ITEMS_CONTRACT: i16 = 16;
pub const ANALYSIS_CONTRACT: i16 = 17;
pub const RECALL_EXPLANATION_CONTRACT: i16 = 18;
pub const BUSINESS_EXPLANATION_CONTRACT: i16 = 19;
pub const BATCH_END_CONTRACT: i16 = 20;
pub const TURN_EXECUTION_CONTRACT: i16 = 21;
pub const CURRENT_CONTRACT: i16 = TURN_EXECUTION_CONTRACT;
pub const SUPPORTED_CONTRACTS: &[i16] = &{
    let mut versions = [0; CURRENT_CONTRACT as usize];
    let mut index = 0;
    while index < versions.len() {
        versions[index] = index as i16 + 1;
        index += 1;
    }
    versions
};

#[derive(Clone, sqlx::FromRow, Serialize)]
pub struct Accepted {
    pub message_id: Uuid,
    pub run_id: Uuid,
    pub turn_seq: i64,
    pub received_at: DateTime<Utc>,
    pub status: String,
}

pub async fn check_owner(
    db: &mut PgConnection,
    user: &Principal,
    id: Uuid,
    lock: bool,
) -> Result<()> {
    let sql = if lock {
        "select id from agent_conversation where id=$1 and org_id=$2 and issuer=$3 and subject=$4 and deleted_at is null for update"
    } else {
        "select id from agent_conversation where id=$1 and org_id=$2 and issuer=$3 and subject=$4 and deleted_at is null"
    };
    let visible = sqlx::query_scalar::<_, Uuid>(sql)
        .bind(id)
        .bind(user.org)
        .bind(&user.issuer)
        .bind(user.subject)
        .fetch_optional(db)
        .await?;
    visible.ok_or(Error::Hidden)?;
    Ok(())
}

pub async fn replay(
    db: &mut PgConnection,
    id: Uuid,
    key: &str,
    hash: &[u8],
) -> Result<Option<Accepted>> {
    let row = sqlx::query_as::<_, (Vec<u8>, Uuid, Uuid, i64, DateTime<Utc>)>(
        "select k.request_hash,r.message_id,r.id,r.turn_seq,r.received_at from agent_command k
         join agent_run r on r.id=k.run_id where k.conversation_id=$1 and k.key=$2",
    )
    .bind(id)
    .bind(key)
    .fetch_optional(db)
    .await?;
    match row {
        Some((before, message_id, run_id, turn_seq, received_at)) if before == hash => {
            Ok(Some(Accepted {
                message_id,
                run_id,
                turn_seq,
                received_at,
                status: "queued".into(),
            }))
        }
        Some(_) => Err(Error::Conflict("IDEMPOTENCY_CONFLICT")),
        None => Ok(None),
    }
}

pub async fn confirm_admission(
    db: &PgPool,
    user: &Principal,
    conversation: Uuid,
    key: &str,
    hash: &[u8],
) -> Result<Option<Accepted>> {
    let mut tx = db.begin().await?;
    // Observe the receipt only after the transaction with the uncertain commit has released its lock.
    check_owner(&mut tx, user, conversation, true).await?;
    replay(&mut tx, conversation, key, hash).await
}

pub struct Admission<'a> {
    pub id: Uuid,
    pub credential_ref: Uuid,
    pub conversation: Uuid,
    pub key: &'a str,
    pub hash: &'a [u8],
    pub input: Input,
    pub received_at: DateTime<Utc>,
    pub deadline: DateTime<Utc>,
}

pub async fn available(
    db: &mut PgConnection,
    user: &Principal,
    operation: &str,
    limit: i32,
) -> Result<()> {
    let updated = sqlx::query_scalar::<_, i32>(
        "insert into agent_activity(org_id,issuer,subject,operation,bucket,used)
         values($1,$2,$3,$4,floor(extract(epoch from clock_timestamp())/60)::bigint,1)
         on conflict (org_id,issuer,subject,operation,bucket) do update set used=agent_activity.used+1
         where agent_activity.used<$5 returning used")
        .bind(user.org).bind(&user.issuer).bind(user.subject).bind(operation).bind(limit)
        .fetch_optional(db).await?;
    updated.ok_or(Error::Busy)?;
    Ok(())
}

pub async fn available_read(
    db: &PgPool,
    user: &Principal,
    operation: &str,
    tenant_limit: i32,
) -> Result<()> {
    let mut tx = db.begin().await?;
    available(&mut tx, user, operation, 35).await?;
    let used: Option<i32> = sqlx::query_scalar(
        "insert into agent_tenant_activity(org_id,operation,bucket,used)
         values($1,$2,floor(extract(epoch from clock_timestamp())/60)::bigint,1)
         on conflict (org_id,operation,bucket) do update set used=agent_tenant_activity.used+1
         where agent_tenant_activity.used<$3 returning used",
    )
    .bind(user.org)
    .bind(operation)
    .bind(tenant_limit)
    .fetch_optional(&mut *tx)
    .await?;
    used.ok_or(Error::Busy)?;
    tx.commit().await?;
    Ok(())
}

pub async fn admit(db: &PgPool, user: &Principal, item: Admission<'_>) -> Result<Accepted> {
    let mut tx = db.begin().await?;
    check_owner(&mut tx, user, item.conversation, true).await?;
    if let Some(prior) = replay(&mut tx, item.conversation, item.key, item.hash).await? {
        return Ok(prior);
    }
    let (queue_limit, timezone, week_start, calendar_revision, periods): (
        i32,
        String,
        i16,
        i64,
        Json<Vec<AccountingPeriod>>,
    ) = sqlx::query_as(
        "select queue_limit,timezone,week_start,calendar_revision,accounting_periods
            from agent_tenant where org_id=$1 for no key update",
    )
    .bind(user.org)
    .fetch_one(&mut *tx)
    .await?;
    let day = item
        .received_at
        .with_timezone(&timezone.parse::<Tz>().map_err(|_| Error::Unavailable)?)
        .date_naive();
    let previous_period = previous_accounting_period(&periods.0, day);
    available(&mut tx, user, "submit", SUBJECT_SUBMITS_PER_MINUTE).await?;
    let (queued, pending): (i64, i64) = sqlx::query_as(
        "select count(*) filter (where r.status='queued'),
                count(*) filter (where c.issuer=$2 and c.subject=$3)
         from agent_run r join agent_conversation c on c.id=r.conversation_id
         where c.org_id=$1 and c.deleted_at is null and r.status in ('queued','running')",
    )
    .bind(user.org)
    .bind(&user.issuer)
    .bind(user.subject)
    .fetch_one(&mut *tx)
    .await?;
    if queued >= i64::from(queue_limit) {
        return Err(Error::Busy);
    }
    if pending >= SUBJECT_PENDING_LIMIT {
        return Err(Error::SubjectBusy);
    }
    let turn_seq = sqlx::query_scalar(
        "update agent_conversation set next_turn=next_turn+1,
        last_activity_at=clock_timestamp() where id=$1 returning next_turn-1",
    )
    .bind(item.conversation)
    .fetch_one(&mut *tx)
    .await?;
    let message_id = Uuid::now_v7();
    sqlx::query(
        "insert into agent_run(id,conversation_id,message_id,turn_seq,grant_id,credential_ref,
        request_hash,input,received_at,deadline,timezone,week_start,calendar_revision,previous_accounting_period,contract_version,status)
        values($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,'queued')",
    )
    .bind(item.id)
    .bind(item.conversation)
    .bind(message_id)
    .bind(turn_seq)
    .bind(user.grant)
    .bind(item.credential_ref)
    .bind(item.hash)
    .bind(sqlx::types::Json(item.input))
    .bind(item.received_at)
    .bind(item.deadline)
    .bind(timezone)
    .bind(week_start)
    .bind(calendar_revision)
    .bind(previous_period.map(Json))
    .bind(CURRENT_CONTRACT)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "insert into agent_command(conversation_id,key,request_hash,run_id) values($1,$2,$3,$4)",
    )
    .bind(item.conversation)
    .bind(item.key)
    .bind(item.hash)
    .bind(item.id)
    .execute(&mut *tx)
    .await?;
    event(&mut tx, item.id, "progress", json!({"stage":"queued"})).await?;
    crate::queue::notify(&mut tx).await?;
    tx.commit().await?;
    crate::queue::publish();
    Ok(Accepted {
        message_id,
        run_id: item.id,
        turn_seq,
        received_at: item.received_at,
        status: "queued".into(),
    })
}

#[derive(Clone, sqlx::FromRow)]
pub struct Run {
    pub id: Uuid,
    pub conversation_id: Uuid,
    pub received_at: DateTime<Utc>,
    pub deadline: DateTime<Utc>,
    pub timezone: String,
    pub week_start: i16,
    pub calendar_revision: i64,
    pub previous_accounting_period: Option<Json<AccountingPeriod>>,
    pub lease_epoch: i64,
    pub contract_version: i16,
    pub input: sqlx::types::Json<Input>,
    pub request_hash: Vec<u8>,
    pub turn_seq: i64,
    pub org_id: Uuid,
    pub issuer: String,
    pub subject: Uuid,
    pub plan: Option<sqlx::types::Json<Plan>>,
    pub receipts: Value,
    pub model_route: Option<Json<Routing>>,
}

pub enum Claim {
    Acquired(Box<(Run, Uuid)>),
    Retry,
    Empty,
    TenantBusy(Uuid),
}

pub fn execution_contracts(floor: i16) -> Option<&'static [i16]> {
    (1..=CURRENT_CONTRACT)
        .contains(&floor)
        .then(|| &SUPPORTED_CONTRACTS[(floor - 1) as usize..])
}

pub async fn claim_with_route(db: &PgPool, route: &Routing, supported: &[i16]) -> Result<Claim> {
    claim_ready(db, supported, Some(route)).await
}

#[cfg(test)]
pub async fn claim(db: &PgPool) -> Result<Option<(Run, Uuid)>> {
    claim_compatible(db, SUPPORTED_CONTRACTS, None).await
}

#[cfg(test)]
async fn claim_compatible(
    db: &PgPool,
    supported: &[i16],
    route: Option<&Routing>,
) -> Result<Option<(Run, Uuid)>> {
    Ok(match claim_ready(db, supported, route).await? {
        Claim::Acquired(work) => Some(*work),
        _ => None,
    })
}

async fn claim_ready(db: &PgPool, supported: &[i16], route: Option<&Routing>) -> Result<Claim> {
    const MAX_SKIPPED_TENANTS: usize = 8;
    let mut skipped = Vec::new();
    while skipped.len() < MAX_SKIPPED_TENANTS {
        match claim_candidate(db, supported, route, &skipped).await? {
            Claim::TenantBusy(org) => skipped.push(org),
            Claim::Empty if !skipped.is_empty() => return Ok(Claim::Retry),
            result => return Ok(result),
        }
    }
    Ok(Claim::Retry)
}

async fn claim_candidate(
    db: &PgPool,
    supported: &[i16],
    route: Option<&Routing>,
    skipped: &[Uuid],
) -> Result<Claim> {
    let mut tx = db.begin().await?;
    let item: Option<(Uuid, Uuid, Uuid)> = sqlx::query_as(
        "select c.id,c.org_id,r.id from agent_run r
         join agent_conversation c on c.id=r.conversation_id
         join agent_tenant q on q.org_id=c.org_id
         where c.deleted_at is null and r.status in ('queued','running')
           and not (c.org_id=any($2))
           and not exists (select 1 from agent_run earlier where earlier.conversation_id=r.conversation_id
             and earlier.turn_seq<r.turn_seq and earlier.status in ('queued','running'))
           and (r.contract_version=any($1) or r.deadline<=clock_timestamp())
           and (r.status='running' and r.lease_until<=clock_timestamp()
           or r.status='queued' and (r.deadline<=clock_timestamp() or
            (select count(*) from agent_tenant_slot s where s.org_id=c.org_id)<q.active_limit))
         order by q.last_claim_order nulls first,r.received_at,r.id
         for update of c skip locked limit 1")
        .bind(supported).bind(skipped).fetch_optional(&mut *tx).await?;
    let Some((conversation, org, run_id)) = item else {
        return Ok(Claim::Empty);
    };
    let head = sqlx::query(
        "select r.*,c.org_id,c.issuer,c.subject,r.deadline<=clock_timestamp() as expired,
         r.status='queued' or coalesce(r.lease_until<=clock_timestamp(),false) as claimable
         from agent_run r join agent_conversation c on c.id=r.conversation_id where r.conversation_id=$1
         and r.status in ('queued','running') order by r.turn_seq limit 1 for update of r",
    )
    .bind(conversation)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(head) = head else {
        return Ok(Claim::Retry);
    };
    let id: Uuid = head.try_get("id")?;
    if id != run_id || !head.try_get::<bool, _>("claimable")? {
        return Ok(Claim::Retry);
    }
    let contract_version: i16 = head.try_get("contract_version")?;
    let compatible = supported.contains(&contract_version);
    if head.try_get("expired")? {
        let code = if compatible {
            "RUN_DEADLINE"
        } else {
            "RUN_CONTRACT_UNAVAILABLE"
        };
        if !compatible {
            tracing::warn!(run_id=%id, contract_version, "agent execution contract unavailable at deadline");
        }
        finish_sql(&mut tx, id, "failed", None, Some(code)).await?;
        tx.commit().await?;
        crate::queue::publish();
        return Ok(Claim::Retry);
    }
    if !compatible {
        return Ok(Claim::Retry);
    }
    let state: &str = head.try_get("status")?;
    let mut run = match Run::from_row(&head) {
        Ok(run) if run.receipts.is_object() => run,
        Err(sqlx::Error::ColumnDecode { .. }) | Ok(_) => {
            tracing::warn!(run_id=%id, contract_version, "agent checkpoint quarantined");
            finish_sql(&mut tx, id, "failed", None, Some("RUN_CHECKPOINT_INVALID")).await?;
            tx.commit().await?;
            crate::queue::publish();
            return Ok(Claim::Retry);
        }
        Err(error) => return Err(error.into()),
    };
    // Lock the tenant only for slot allocation and fairness accounting. The
    // candidate's slot count is a hint. This count runs under the same lock
    // as quota changes and the trigger, with a fresh statement snapshot.
    let limit: Option<i32> = sqlx::query_scalar(
        "select active_limit from agent_tenant where org_id=$1 for no key update skip locked",
    )
    .bind(org)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(limit) = limit else {
        return Ok(Claim::TenantBusy(org));
    };
    if state == "queued" {
        let full: bool =
            sqlx::query_scalar("select count(*) >= $2 from agent_tenant_slot where org_id=$1")
                .bind(org)
                .bind(i64::from(limit))
                .fetch_one(&mut *tx)
                .await?;
        if full {
            return Ok(Claim::TenantBusy(org));
        }
    }
    let claim = Uuid::new_v4();
    let claimed: Option<(i64, Option<Json<Routing>>)> = sqlx::query_as(
        "update agent_run r set status='running',lease_epoch=lease_epoch+1,claim_digest=$2,
         lease_until=least(deadline,clock_timestamp()+interval '15 seconds'),
         model_route=coalesce(model_route,$4)
         where r.id=$1 and r.contract_version=$3 and r.deadline>clock_timestamp()
         and (r.status='queued' or r.lease_until<=clock_timestamp())
         returning lease_epoch,model_route",
    )
    .bind(id)
    .bind(digest(claim.as_bytes()))
    .bind(contract_version)
    .bind(route.map(Json))
    .fetch_optional(&mut *tx)
    .await?;
    let Some((epoch, stored)) = claimed else {
        return Ok(Claim::Retry);
    };
    run.lease_epoch = epoch;
    run.model_route = stored;
    sqlx::query(
        "update agent_tenant set last_claim_order=nextval('agent_tenant_claim_order') where org_id=$1",
    )
    .bind(org)
    .execute(&mut *tx)
    .await?;
    event(&mut tx, id, "progress", json!({"stage":"planning"})).await?;
    tx.commit().await?;
    Ok(Claim::Acquired(Box::new((run, claim))))
}

pub(crate) async fn fence(db: &mut PgConnection, run: &Run) -> Result<()> {
    let row = sqlx::query_scalar::<_, Uuid>(
        "select id from agent_conversation where id=$1 and deleted_at is null for update",
    )
    .bind(run.conversation_id)
    .fetch_optional(&mut *db)
    .await?;
    row.ok_or(Error::LostLease)?;
    sqlx::query("select id from agent_run where id=$1 for update")
        .bind(run.id)
        .execute(&mut *db)
        .await?;
    let active: bool = sqlx::query_scalar(
        "select status='running' and lease_epoch=$2 and lease_until>clock_timestamp()
        and deadline>clock_timestamp() and contract_version=$3 from agent_run where id=$1",
    )
    .bind(run.id)
    .bind(run.lease_epoch)
    .bind(run.contract_version)
    .fetch_one(db)
    .await?;
    if !active {
        return Err(Error::LostLease);
    }
    Ok(())
}

pub(crate) async fn fence_history(db: &mut PgConnection, run: &Run, revision: i64) -> Result<()> {
    fence(db, run).await?;
    let current: i64 =
        sqlx::query_scalar("select history_revision from agent_conversation where id=$1")
            .bind(run.conversation_id)
            .fetch_one(db)
            .await?;
    if current != revision {
        return Err(Error::Conflict("HISTORY_CHANGED"));
    }
    Ok(())
}

pub async fn confirm_model_context(db: &PgPool, run: &Run, revision: i64) -> Result<()> {
    let mut tx = db.begin().await?;
    fence_history(&mut tx, run, revision).await?;
    tx.commit().await?;
    Ok(())
}

pub async fn renew(db: &PgPool, run: &Run) -> Result<()> {
    let mut tx = db.begin().await?;
    fence(&mut tx, run).await?;
    sqlx::query("update agent_run set lease_until=least(deadline,clock_timestamp()+interval '15 seconds') where id=$1")
        .bind(run.id).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(())
}

pub async fn expire_lease(db: &PgPool, run: &Run) -> Result<()> {
    let mut tx = db.begin().await?;
    let conversation = sqlx::query_scalar::<_, Uuid>(
        "select id from agent_conversation where id=$1 and deleted_at is null for update",
    )
    .bind(run.conversation_id)
    .fetch_optional(&mut *tx)
    .await?;
    if conversation.is_none() {
        return Ok(());
    }
    let expired = sqlx::query_scalar::<_, Uuid>(
        "select id from agent_run where id=$1 and status='running' and lease_epoch=$2
         and deadline<=clock_timestamp() for update",
    )
    .bind(run.id)
    .bind(run.lease_epoch)
    .fetch_optional(&mut *tx)
    .await?;
    if let Some(id) = expired {
        finish_sql(&mut tx, id, "failed", None, Some("RUN_DEADLINE")).await?;
        tx.commit().await?;
        crate::queue::publish();
    }
    Ok(())
}

pub async fn reserve_history(db: &PgPool, run: &Run) -> Result<bool> {
    let mut tx = db.begin().await?;
    fence(&mut tx, run).await?;
    if crate::tool_ledger::occupied(&mut tx, run).await? >= HISTORY_TOOL_BUDGET {
        return Ok(false);
    }
    let charged = sqlx::query(
        "update agent_run set history_attempts=history_attempts+1,
        tool_attempts=tool_attempts+1 where id=$1 and history_attempts<6 and tool_attempts<$2",
    )
    .bind(run.id)
    .bind(HISTORY_TOOL_BUDGET)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(charged.rows_affected() == 1)
}

#[derive(Clone, Copy, Debug)]
pub enum ModelStage {
    Intent,
    Explanation,
}

impl ModelStage {
    fn name(self) -> &'static str {
        match self {
            Self::Intent => "intent",
            Self::Explanation => "explanation",
        }
    }
}

pub async fn attempted_models(db: &PgPool, run: &Run, stage: ModelStage) -> Result<Vec<String>> {
    Ok(
        sqlx::query_scalar("select target from agent_model_attempt where run_id=$1 and stage=$2")
            .bind(run.id)
            .bind(stage.name())
            .fetch_all(db)
            .await?,
    )
}

pub struct ModelReservation<'a> {
    pub input_tokens: i32,
    pub output_tokens: i32,
    pub request_bytes: Option<i32>,
    pub prompt_fingerprint: Option<&'a str>,
}

pub async fn reserve_model(
    db: &PgPool,
    run: &Run,
    stage: ModelStage,
    alias: &str,
    history_revision: i64,
    reservation: ModelReservation<'_>,
) -> Result<bool> {
    let mut tx = db.begin().await?;
    fence_history(&mut tx, run, history_revision).await?;
    let bucket = sqlx::query_scalar::<_, i64>(
        "insert into agent_model_attempt(run_id,stage,target,reserved_input_tokens,reserved_output_tokens,request_bytes,prompt_fingerprint)
         values($1,$2,$3,$4,$5,$6,$7) on conflict do nothing
         returning floor(extract(epoch from started_at)/60)::bigint",
    )
    .bind(run.id)
    .bind(stage.name())
    .bind(alias)
    .bind(reservation.input_tokens)
    .bind(reservation.output_tokens)
    .bind(reservation.request_bytes)
    .bind(reservation.prompt_fingerprint)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|error| {
        if error.as_database_error().and_then(|db| db.code()).as_deref() == Some("P7501") {
            Error::SubjectModelBudget
        } else {
            error.into()
        }
    })?;
    let Some(bucket) = bucket else {
        return Ok(false);
    };
    let charged = sqlx::query(match stage {
        ModelStage::Intent => {
            "update agent_run set model_attempts=model_attempts+1,
            prompt_fingerprint=coalesce(prompt_fingerprint,$3)
            where id=$1 and model_attempts<$2
              and model_attempts-explanation_attempts<(model_route->>'attempts')::integer"
        }
        ModelStage::Explanation => {
            "update agent_run set model_attempts=model_attempts+1,
            prompt_fingerprint=coalesce(prompt_fingerprint,$3),
            explanation_attempts=explanation_attempts+1
            where id=$1 and model_attempts<$2
              and explanation_attempts<(model_route->>'attempts')::integer"
        }
    })
    .bind(run.id)
    .bind(MAX_MODEL_ATTEMPTS as i32)
    .bind(reservation.prompt_fingerprint)
    .execute(&mut *tx)
    .await?;
    if charged.rows_affected() != 1 {
        return Err(Error::Budget);
    }
    let charged = sqlx::query_scalar::<_, i32>(
        "insert into agent_activity(org_id,issuer,subject,operation,bucket,used)
         values($1,$2,$3,'model',$4,1)
         on conflict (org_id,issuer,subject,operation,bucket) do update set used=agent_activity.used+1
         where agent_activity.used<30 returning used",
    )
    .bind(run.org_id)
    .bind(&run.issuer)
    .bind(run.subject)
    .bind(bucket)
    .fetch_optional(&mut *tx)
    .await?;
    charged.ok_or(Error::Budget)?;
    tx.commit().await?;
    Ok(true)
}

pub async fn record_model_outcome(
    db: &PgPool,
    run: &Run,
    stage: ModelStage,
    alias: &str,
    receipt: Receipt,
) -> Result<()> {
    let (outcome, usage) = match receipt.outcome {
        Outcome::Completed => ("completed", receipt.usage),
        Outcome::NotSent => ("temporary", Usage::ZERO),
        Outcome::Failed(Failure::Temporary) => ("temporary", receipt.usage),
        Outcome::Failed(Failure::Throttled(_)) => ("throttled", receipt.usage),
        Outcome::Failed(Failure::Configuration) => ("configuration", receipt.usage),
        Outcome::Failed(Failure::Rejected | Failure::IncompatibleRequest) => {
            ("rejected", receipt.usage)
        }
        Outcome::Failed(Failure::Output) => ("invalid_output", receipt.usage),
        Outcome::Timeout => ("timeout", receipt.usage),
    };
    let mut tx = db.begin().await?;
    fence(&mut tx, run).await?;
    let bucket = sqlx::query_scalar::<_, i64>(
        "update agent_model_attempt set outcome=$3,prompt_tokens=$4,completion_tokens=$5
         where run_id=$1 and target=$2 and stage=$6 and outcome is null
         returning floor(extract(epoch from started_at)/60)::bigint",
    )
    .bind(run.id)
    .bind(alias)
    .bind(outcome)
    .bind(usage.input)
    .bind(usage.output)
    .bind(stage.name())
    .fetch_optional(&mut *tx)
    .await?;
    if let Some(bucket) = bucket.filter(|_| receipt.outcome == Outcome::NotSent) {
        sqlx::query(match stage {
            ModelStage::Intent => {
                "update agent_run set model_attempts=model_attempts-1 where id=$1"
            }
            ModelStage::Explanation => {
                "update agent_run set model_attempts=model_attempts-1,
                explanation_attempts=explanation_attempts-1 where id=$1"
            }
        })
        .bind(run.id)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "update agent_activity set used=used-1
             where org_id=$1 and issuer=$2 and subject=$3 and operation='model' and bucket=$4 and used>0",
        )
        .bind(run.org_id)
        .bind(&run.issuer)
        .bind(run.subject)
        .bind(bucket)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(())
}

pub async fn save_plan(db: &PgPool, run: &Run, plan: &Plan) -> Result<()> {
    let mut tx = db.begin().await?;
    fence(&mut tx, run).await?;
    write_plan(&mut tx, run, plan).await?;
    tx.commit().await?;
    Ok(())
}

pub(crate) async fn write_plan(db: &mut PgConnection, run: &Run, plan: &Plan) -> Result<()> {
    let legacy;
    let plan = if run.contract_version < CONDITION_SOURCES_CONTRACT
        && !plan.condition_sources.is_empty()
    {
        legacy = {
            let mut plan = plan.clone();
            plan.condition_sources.clear();
            plan
        };
        &legacy
    } else {
        plan
    };
    sqlx::query("update agent_run set plan=$2 where id=$1")
        .bind(run.id)
        .bind(sqlx::types::Json(plan))
        .execute(db)
        .await?;
    Ok(())
}

pub async fn event(db: &mut PgConnection, id: Uuid, kind: &str, data: Value) -> Result<()> {
    sqlx::query(
        "with allocated as (update agent_run set next_event_seq=next_event_seq+1
        where id=$1 returning next_event_seq-1 as seq)
        insert into agent_event(run_id,seq,kind,payload) select $1,seq,$2,$3 from allocated",
    )
    .bind(id)
    .bind(kind)
    .bind(data)
    .execute(db)
    .await?;
    Ok(())
}

async fn finish_sql(
    db: &mut PgConnection,
    id: Uuid,
    status: &str,
    answer: Option<&Answer>,
    error: Option<&str>,
) -> Result<()> {
    sqlx::query(
        "update agent_run set status=$2,answer=$3,error_code=$4,finished_at=clock_timestamp(),
        claim_digest=null,lease_until=null where id=$1",
    )
    .bind(id)
    .bind(status)
    .bind(answer.map(sqlx::types::Json))
    .bind(error)
    .execute(&mut *db)
    .await?;
    let event_name = match status {
        "failed" => "failed",
        "cancelled" => "cancelled",
        _ => "answer_ready",
    };
    event(
        &mut *db,
        id,
        event_name,
        json!({"status":status,"error_code":error}),
    )
    .await?;
    crate::queue::notify(db).await?;
    Ok(())
}

pub async fn finish(
    db: &PgPool,
    run: &Run,
    status: &str,
    answer: Option<&Answer>,
    error: Option<&str>,
    evidence: &[Evidence],
) -> Result<()> {
    finish_checked(db, run, status, answer, error, evidence, || Ok(())).await
}

pub async fn finish_checked(
    db: &PgPool,
    run: &Run,
    status: &str,
    answer: Option<&Answer>,
    error: Option<&str>,
    evidence: &[Evidence],
    before_commit: impl FnOnce() -> Result<()>,
) -> Result<()> {
    let mut tx = db.begin().await?;
    fence(&mut tx, run).await?;
    for item in evidence {
        sqlx::query("insert into agent_evidence(id,run_id,descriptor) values($1,$2,$3)")
            .bind(item.id)
            .bind(run.id)
            .bind(sqlx::types::Json(item))
            .execute(&mut *tx)
            .await?;
    }
    finish_sql(&mut tx, run.id, status, answer, error).await?;
    before_commit()?;
    tx.commit().await?;
    crate::queue::publish();
    Ok(())
}

pub async fn cancel(db: &mut PgConnection, id: Uuid) -> Result<String> {
    let state: String = sqlx::query_scalar("select status from agent_run where id=$1 for update")
        .bind(id)
        .fetch_one(&mut *db)
        .await?;
    if ACTIVE.contains(&state.as_str()) {
        finish_sql(db, id, "cancelled", None, None).await?;
        return Ok("cancelled".into());
    }
    Ok(state)
}

pub struct StreamLease {
    id: Uuid,
    db: PgPool,
}

impl StreamLease {
    pub async fn acquire(db: &PgPool, user: &Principal) -> Result<Self> {
        let mut tx = db.begin().await?;
        let key = format!("agent-sse:{}", user.org);
        sqlx::query("select pg_advisory_xact_lock(hashtextextended($1,0))")
            .bind(key)
            .execute(&mut *tx)
            .await?;
        let (company, person): (i64, i64) = sqlx::query_as(
            "select count(*),
            count(*) filter (where issuer=$2 and subject=$3) from agent_stream_lease
            where org_id=$1 and expires_at>clock_timestamp()",
        )
        .bind(user.org)
        .bind(&user.issuer)
        .bind(user.subject)
        .fetch_one(&mut *tx)
        .await?;
        if company >= TENANT_STREAM_LIMIT || person >= SUBJECT_STREAM_LIMIT {
            return Err(Error::Busy);
        }
        let id = Uuid::new_v4();
        sqlx::query(
            "insert into agent_stream_lease(id,org_id,issuer,subject,expires_at)
            values($1,$2,$3,$4,least(to_timestamp($5),clock_timestamp()+interval '33 seconds'))",
        )
        .bind(id)
        .bind(user.org)
        .bind(&user.issuer)
        .bind(user.subject)
        .bind(user.exp as f64)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(Self { id, db: db.clone() })
    }
}

impl Drop for StreamLease {
    fn drop(&mut self) {
        let (id, db) = (self.id, self.db.clone());
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move {
                let _ = sqlx::query("delete from agent_stream_lease where id=$1")
                    .bind(id)
                    .execute(&db)
                    .await;
            });
        }
    }
}

pub async fn maintenance(db: &PgPool) -> Result<()> {
    const BATCH_LIMIT: i64 = 250;
    let statements = [
        ("stream_leases", "delete from agent_stream_lease where id in
         (select id from agent_stream_lease where expires_at<=clock_timestamp() limit $1)"),
        ("proof_replay", "delete from agent_proof_replay where (jkt,jti_digest) in
         (select jkt,jti_digest from agent_proof_replay where expires_at<=clock_timestamp() limit $1)"),
        ("subject_activity", "delete from agent_activity where (org_id,issuer,subject,operation,bucket) in
         (select org_id,issuer,subject,operation,bucket from agent_activity where updated_at<clock_timestamp()-interval '1 day' limit $1)"),
        ("tenant_activity", "delete from agent_tenant_activity where (org_id,operation,bucket) in
         (select org_id,operation,bucket from agent_tenant_activity
          where bucket<floor(extract(epoch from clock_timestamp())/60)-1440 limit $1)"),
        ("subject_model_usage", "delete from agent_subject_model_usage where (org_id,issuer,subject,day_utc) in
         (select org_id,issuer,subject,day_utc from agent_subject_model_usage
          where day_utc<(clock_timestamp() at time zone 'UTC')::date-90 limit $1)"),
        ("events", "delete from agent_event where (run_id,seq) in
         (select run_id,seq from agent_event where created_at<statement_timestamp()-interval '7 days'
          order by created_at,run_id,seq limit $1 for update skip locked)"),
        ("commands", "delete from agent_command where (conversation_id,key) in
         (select k.conversation_id,k.key from agent_command k join agent_run r on r.id=k.run_id
          where r.received_at<clock_timestamp()-interval '30 days' limit $1)"),
        ("run_receipts", "update agent_run set receipts='{}' where id in
         (select id from agent_run where finished_at<clock_timestamp()-interval '90 days' and receipts<>'{}' limit $1)"),
        ("tool_batches", "delete from agent_tool_batch where (run_id,step_no) in
         (select b.run_id,b.step_no from agent_tool_batch b join agent_run r on r.id=b.run_id
          where r.finished_at<clock_timestamp()-interval '90 days' limit $1)"),
        ("model_attempts", "delete from agent_model_attempt where (run_id,stage,target) in
         (select a.run_id,a.stage,a.target from agent_model_attempt a join agent_run r on r.id=a.run_id
          where a.started_at<clock_timestamp()-interval '90 days'
            and r.finished_at<clock_timestamp()-interval '90 days' limit $1)"),
        ("conversations", "delete from agent_conversation where id in (select id from agent_conversation
         where deleted_at<clock_timestamp()-interval '30 days' limit $1)"),
    ];
    for (operation, statement) in statements {
        let affected = sqlx::query(statement)
            .bind(BATCH_LIMIT)
            .execute(db)
            .await?
            .rows_affected();
        if affected == BATCH_LIMIT as u64 {
            tracing::warn!(operation, affected, "agent maintenance batch filled");
        } else if affected > 0 {
            tracing::debug!(operation, affected, "agent maintenance batch processed");
        }
        tokio::task::yield_now().await;
    }
    Ok(())
}

#[cfg(test)]
mod contract_tests {
    async fn reserve_model(
        db: &PgPool,
        run: &Run,
        stage: ModelStage,
        alias: &str,
        history_revision: i64,
        tokens: (i32, i32),
    ) -> Result<bool> {
        super::reserve_model(
            db,
            run,
            stage,
            alias,
            history_revision,
            ModelReservation {
                input_tokens: tokens.0,
                output_tokens: tokens.1,
                request_bytes: None,
                prompt_fingerprint: None,
            },
        )
        .await
    }

    use super::*;

    async fn conversation(db: &PgPool, org: Uuid) -> Uuid {
        let id = Uuid::new_v4();
        sqlx::query(
            "insert into agent_conversation(id,issuer,subject,org_id) values($1,'fixture',$2,$3)",
        )
        .bind(id)
        .bind(Uuid::new_v4())
        .bind(org)
        .execute(db)
        .await
        .unwrap();
        id
    }

    async fn queued(
        db: &PgPool,
        conversation: Uuid,
        turn: i64,
        version: i16,
        plan: Option<Value>,
    ) -> Uuid {
        let id = Uuid::new_v4();
        sqlx::query("insert into agent_run(id,conversation_id,message_id,turn_seq,grant_id,credential_ref,
            request_hash,input,received_at,deadline,timezone,week_start,calendar_revision,contract_version,plan,status)
            values($1,$2,$3,$4,$5,$6,'test','{\"text\":\"上周库存\"}',clock_timestamp(),
            clock_timestamp()+interval '60 seconds','Asia/Shanghai',0,1,$7,$8,'queued')")
            .bind(id).bind(conversation).bind(Uuid::new_v4()).bind(turn).bind(Uuid::new_v4())
            .bind(Uuid::new_v4()).bind(version).bind(plan).execute(db).await.unwrap();
        id
    }

    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires an isolated local PostgreSQL instance with database creation enabled"]
    async fn execution_window_and_model_fingerprints_keep_existing_state(db: PgPool) {
        let org = Uuid::now_v7();
        sqlx::query("insert into agent_tenant(org_id,subject_model_daily_tokens) values($1,100)")
            .bind(org)
            .execute(&db)
            .await
            .unwrap();
        let archived = conversation(&db, org).await;
        let live = conversation(&db, org).await;
        let old = queued(&db, archived, 1, CURRENT_CONTRACT - 2, None).await;
        let id = queued(&db, live, 1, CURRENT_CONTRACT, None).await;
        let contracts = execution_contracts(CURRENT_CONTRACT - 1).unwrap();
        assert_eq!(contracts, &[CURRENT_CONTRACT - 1, CURRENT_CONTRACT]);
        assert!(SUPPORTED_CONTRACTS.contains(&(CURRENT_CONTRACT - 2)));
        let (run, _) = claim_compatible(&db, contracts, None)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(run.id, id);
        sqlx::query("update agent_run set model_route=$2 where id=$1")
            .bind(id)
            .bind(Json(json!({"attempts":4})))
            .execute(&db)
            .await
            .unwrap();
        let (first, second) = ("a".repeat(64), "b".repeat(64));
        let reservation = |fingerprint| ModelReservation {
            input_tokens: 30,
            output_tokens: 20,
            request_bytes: Some(115),
            prompt_fingerprint: Some(fingerprint),
        };
        for (alias, fingerprint) in [("first", first.as_str()), ("second", second.as_str())] {
            assert!(
                super::reserve_model(
                    &db,
                    &run,
                    ModelStage::Intent,
                    alias,
                    0,
                    reservation(fingerprint)
                )
                .await
                .unwrap()
            );
        }
        assert!(matches!(
            super::reserve_model(
                &db,
                &run,
                ModelStage::Intent,
                "extra",
                0,
                reservation(second.as_str())
            )
            .await,
            Err(Error::SubjectModelBudget)
        ));
        let bytes_and_fingerprint: Vec<(i32,String)> = sqlx::query_as(
            "select request_bytes,prompt_fingerprint from agent_model_attempt where run_id=$1 order by target")
            .bind(id).fetch_all(&db).await.unwrap();
        assert_eq!(
            bytes_and_fingerprint,
            vec![(115, first.clone()), (115, second)]
        );
        let stored: Option<String> =
            sqlx::query_scalar("select prompt_fingerprint from agent_run where id=$1")
                .bind(id)
                .fetch_one(&db)
                .await
                .unwrap();
        assert_eq!(stored, Some(first));
        let untouched: (String, Option<String>) =
            sqlx::query_as("select status,prompt_fingerprint from agent_run where id=$1")
                .bind(old)
                .fetch_one(&db)
                .await
                .unwrap();
        assert_eq!(untouched, ("queued".into(), None));
    }

    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires an isolated local PostgreSQL instance with database creation enabled"]
    async fn model_context_requires_the_current_history_and_lease(db: PgPool) {
        let org = Uuid::new_v4();
        sqlx::query("insert into agent_tenant(org_id) values($1)")
            .bind(org)
            .execute(&db)
            .await
            .unwrap();
        let room = conversation(&db, org).await;
        let id = queued(&db, room, 1, CURRENT_CONTRACT, None).await;
        let (original, _) = claim(&db).await.unwrap().unwrap();
        let revision: i64 =
            sqlx::query_scalar("select history_revision from agent_conversation where id=$1")
                .bind(room)
                .fetch_one(&db)
                .await
                .unwrap();
        confirm_model_context(&db, &original, revision)
            .await
            .unwrap();

        sqlx::query(
            "update agent_conversation set history_revision=history_revision+1 where id=$1",
        )
        .bind(room)
        .execute(&db)
        .await
        .unwrap();
        assert!(matches!(
            confirm_model_context(&db, &original, revision).await,
            Err(Error::Conflict("HISTORY_CHANGED"))
        ));
        confirm_model_context(&db, &original, revision + 1)
            .await
            .unwrap();

        sqlx::query(
            "update agent_run set lease_until=clock_timestamp()-interval '1 second' where id=$1",
        )
        .bind(id)
        .execute(&db)
        .await
        .unwrap();
        let (successor, _) = claim(&db).await.unwrap().unwrap();
        assert_eq!(successor.id, id);
        assert!(matches!(
            confirm_model_context(&db, &original, revision + 1).await,
            Err(Error::LostLease)
        ));
        confirm_model_context(&db, &successor, revision + 1)
            .await
            .unwrap();
    }

    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires an isolated local PostgreSQL instance with database creation enabled"]
    async fn event_cleanup_skips_locked_rows_and_keeps_current_events(db: PgPool) {
        let org = Uuid::new_v4();
        sqlx::query("insert into agent_tenant(org_id) values($1)")
            .bind(org)
            .execute(&db)
            .await
            .unwrap();
        let room = conversation(&db, org).await;
        let run = queued(&db, room, 1, CURRENT_CONTRACT, None).await;
        sqlx::query(
            "insert into agent_event(run_id,seq,kind,payload,created_at) values
         ($1,1,'progress','{}',clock_timestamp()-interval '9 days'),
         ($1,2,'progress','{}',clock_timestamp()-interval '8 days'),
         ($1,3,'progress','{}',clock_timestamp())",
        )
        .bind(run)
        .execute(&db)
        .await
        .unwrap();
        let mut blocker = db.begin().await.unwrap();
        sqlx::query("select seq from agent_event where run_id=$1 and seq=1 for update")
            .bind(run)
            .execute(&mut *blocker)
            .await
            .unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(1), maintenance(&db))
            .await
            .unwrap()
            .unwrap();
        let remaining = || {
            sqlx::query_scalar::<_, i64>("select seq from agent_event where run_id=$1 order by seq")
                .bind(run)
                .fetch_all(&db)
        };
        assert_eq!(remaining().await.unwrap(), [1, 3]);
        blocker.commit().await.unwrap();
        maintenance(&db).await.unwrap();
        assert_eq!(remaining().await.unwrap(), [3]);
    }

    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires an isolated local PostgreSQL instance with database creation enabled"]
    async fn admission_confirmation_waits_for_the_original_transaction(db: PgPool) {
        use std::time::Duration;

        let org = Uuid::new_v4();
        sqlx::query("insert into agent_tenant(org_id) values($1)")
            .bind(org)
            .execute(&db)
            .await
            .unwrap();
        let room = conversation(&db, org).await;
        let subject = sqlx::query_scalar("select subject from agent_conversation where id=$1")
            .bind(room)
            .fetch_one(&db)
            .await
            .unwrap();
        let user = Principal {
            issuer: "fixture".into(),
            subject,
            org,
            sid: Uuid::new_v4(),
            grant: Uuid::new_v4(),
            client: "fixture".into(),
            exp: i64::MAX,
            scopes: Vec::new(),
            jkt: None,
            token: String::new(),
        };
        let run = queued(&db, room, 1, CURRENT_CONTRACT, None).await;
        for (key, commit) in [("committed", true), ("rolled-back", false)] {
            let mut original = db.begin().await.unwrap();
            check_owner(&mut original, &user, room, true).await.unwrap();
            sqlx::query(
                "insert into agent_command(conversation_id,key,request_hash,run_id)
                 values($1,$2,$3,$4)",
            )
            .bind(room)
            .bind(key)
            .bind(b"test".as_slice())
            .bind(run)
            .execute(&mut *original)
            .await
            .unwrap();

            let confirmation = confirm_admission(&db, &user, room, key, b"test");
            tokio::pin!(confirmation);
            assert!(
                tokio::time::timeout(Duration::from_millis(50), &mut confirmation)
                    .await
                    .is_err()
            );
            if commit {
                original.commit().await.unwrap();
            } else {
                original.rollback().await.unwrap();
            }
            let accepted = confirmation.await.unwrap();
            assert_eq!(
                accepted.map(|receipt| receipt.run_id),
                commit.then_some(run)
            );
        }
    }

    fn delivery_evidence() -> Evidence {
        Evidence {
            id: Uuid::new_v4(),
            call: crate::business::Call {
                tool: crate::business::Tool::AccountSelfStatus,
                args: json!({}),
            },
            read_at: Utc::now(),
            source_watermark: None,
            snapshot: None,
            window: None,
            cutoff: None,
            period_role: None,
            warehouses: vec![],
            warehouse_scope: None,
            warehouse_labels: Vec::new(),
            consistency: None,
            has_more_finance_rows: None,
            target: None,
        }
    }

    async fn delivery_state(db: &PgPool, run: Uuid) -> Value {
        sqlx::query_scalar(
            "select jsonb_build_object('status', status, 'answer', answer, 'finished_at', finished_at,
             'lease_until', lease_until, 'claim_digest', claim_digest, 'next_seq', next_event_seq,
             'evidence', (select count(*) from agent_evidence where run_id=$1),
             'slots', (select count(*) from agent_tenant_slot where run_id=$1),
             'events', (select jsonb_agg(kind order by seq) from agent_event where run_id=$1))
             from agent_run where id=$1",
        )
        .bind(run)
        .fetch_one(db)
        .await
        .unwrap()
    }

    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires an isolated local PostgreSQL instance with database creation enabled"]
    async fn claim_commit_failure_rolls_back_slot_and_planning_event(db: PgPool) {
        let org = Uuid::new_v4();
        sqlx::query("insert into agent_tenant(org_id) values($1)")
            .bind(org)
            .execute(&db)
            .await
            .unwrap();
        let room = conversation(&db, org).await;
        let id = queued(&db, room, 1, CURRENT_CONTRACT, None).await;
        let before = delivery_state(&db, id).await;
        assert_eq!(before["slots"], 0);

        sqlx::query(
            "create function reject_claim_commit() returns trigger language plpgsql as $$
             begin
               if exists(select 1 from agent_tenant_slot where run_id=new.run_id) then
                 raise exception 'claim rollback after allocating tenant slot';
               end if;
               return new;
             end; $$",
        )
        .execute(&db)
        .await
        .unwrap();
        sqlx::query(
            "create constraint trigger reject_claim_commit after insert on agent_event
             deferrable initially deferred for each row
             when (new.kind='progress' and new.payload->>'stage'='planning')
             execute function reject_claim_commit()",
        )
        .execute(&db)
        .await
        .unwrap();

        assert!(matches!(claim(&db).await, Err(Error::Unavailable)));
        assert_eq!(delivery_state(&db, id).await, before);

        sqlx::query("drop trigger reject_claim_commit on agent_event")
            .execute(&db)
            .await
            .unwrap();
        let (run, _) = claim(&db).await.unwrap().unwrap();
        assert_eq!((run.id, run.lease_epoch), (id, 1));
        let after = delivery_state(&db, id).await;
        assert_eq!(after["status"], "running");
        assert_eq!(after["slots"], 1);
        assert_eq!(after["events"], json!(["progress"]));
    }

    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires an isolated local PostgreSQL instance with database creation enabled"]
    async fn delivery_rolls_back_after_evidence_terminal_update_and_event_insert(db: PgPool) {
        let org = Uuid::new_v4();
        sqlx::query("insert into agent_tenant(org_id) values($1)")
            .bind(org)
            .execute(&db)
            .await
            .unwrap();
        let room = conversation(&db, org).await;
        let id = queued(&db, room, 1, CURRENT_CONTRACT, None).await;
        let (run, _) = claim(&db).await.unwrap().unwrap();
        assert_eq!(run.id, id);
        let before = delivery_state(&db, id).await;
        assert_eq!(before["slots"], 1);
        let evidence = [delivery_evidence()];
        let answer = Answer::render(vec![], &evidence, vec![]);

        assert!(matches!(
            finish_checked(
                &db,
                &run,
                "completed",
                Some(&answer),
                None,
                &evidence,
                || { Err(Error::PolicyUnavailable) }
            )
            .await,
            Err(Error::PolicyUnavailable)
        ));
        assert_eq!(delivery_state(&db, id).await, before);

        sqlx::query(
            "create function reject_delivery() returns trigger language plpgsql as $$
                     begin raise exception 'delivery rollback at %', tg_table_name; end; $$",
        )
        .execute(&db)
        .await
        .unwrap();
        for (table, operation, condition) in [
            ("agent_evidence", "insert", "true"),
            (
                "agent_run",
                "update",
                "new.status = 'completed' and old.status <> new.status",
            ),
            ("agent_event", "insert", "new.kind = 'answer_ready'"),
        ] {
            sqlx::query(&format!(
                "create trigger z_reject_delivery after {operation} on {table}
                 for each row when ({condition}) execute function reject_delivery()"
            ))
            .execute(&db)
            .await
            .unwrap();
            assert!(
                matches!(
                    finish(&db, &run, "completed", Some(&answer), None, &evidence).await,
                    Err(Error::Unavailable)
                ),
                "{table}"
            );
            assert_eq!(delivery_state(&db, id).await, before, "{table}");
            sqlx::query(&format!("drop trigger z_reject_delivery on {table}"))
                .execute(&db)
                .await
                .unwrap();
        }

        finish(&db, &run, "completed", Some(&answer), None, &evidence)
            .await
            .unwrap();
        let after = delivery_state(&db, id).await;
        assert_eq!(after["status"], "completed");
        assert_eq!(after["answer"], serde_json::to_value(answer).unwrap());
        assert_eq!(after["evidence"], 1);
        assert_eq!(after["slots"], 0);
        assert_eq!(after["events"], json!(["progress", "answer_ready"]));
        assert_eq!(after["next_seq"], 3);
    }

    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires an isolated local PostgreSQL instance with database creation enabled"]
    async fn cancellation_competes_with_delivery_without_affecting_an_earlier_turn(db: PgPool) {
        let org = Uuid::new_v4();
        sqlx::query("insert into agent_tenant(org_id) values($1)")
            .bind(org)
            .execute(&db)
            .await
            .unwrap();
        let room = conversation(&db, org).await;
        let first = queued(&db, room, 1, CURRENT_CONTRACT, None).await;
        let second = queued(&db, room, 2, CURRENT_CONTRACT, None).await;
        let (run, _) = claim(&db).await.unwrap().unwrap();
        assert_eq!(run.id, first);
        let before = delivery_state(&db, first).await;
        let cancel_in_room = |id| {
            let db = &db;
            async move {
                let mut tx = db.begin().await.unwrap();
                sqlx::query("select id from agent_conversation where id=$1 for update")
                    .bind(room)
                    .execute(&mut *tx)
                    .await
                    .unwrap();
                let status = cancel(&mut tx, id).await.unwrap();
                tx.commit().await.unwrap();
                status
            }
        };
        assert_eq!(cancel_in_room(second).await, "cancelled");
        assert_eq!(delivery_state(&db, first).await, before);
        let cancelled = delivery_state(&db, second).await;
        assert_eq!(cancelled["status"], "cancelled");
        assert_eq!(cancelled["events"], json!(["cancelled"]));
        assert_eq!(cancelled["evidence"], 0);

        let evidence = [delivery_evidence()];
        let answer = Answer::render(vec![], &evidence, vec![]);
        let (delivery, cancellation) = tokio::join!(
            finish(&db, &run, "completed", Some(&answer), None, &evidence),
            cancel_in_room(first),
        );
        let after = delivery_state(&db, first).await;
        assert_eq!(after["status"], cancellation);
        assert_eq!(after["slots"], 0);
        assert_eq!(after["next_seq"], 3);
        match delivery {
            Ok(()) => {
                assert_eq!(cancellation, "completed");
                assert_eq!(after["answer"], serde_json::to_value(answer).unwrap());
                assert_eq!(after["evidence"], 1);
                assert_eq!(after["events"], json!(["progress", "answer_ready"]));
            }
            Err(Error::LostLease) => {
                assert_eq!(cancellation, "cancelled");
                assert!(after["answer"].is_null());
                assert_eq!(after["evidence"], 0);
                assert_eq!(after["events"], json!(["progress", "cancelled"]));
            }
            Err(error) => panic!("unexpected delivery error: {error:?}"),
        }
    }

    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires an isolated local PostgreSQL instance with database creation enabled"]
    async fn model_budget_reserves_across_runs_and_reconciles_known_usage(db: PgPool) {
        let org = Uuid::new_v4();
        sqlx::query("insert into agent_tenant(org_id) values($1)")
            .bind(org)
            .execute(&db)
            .await
            .unwrap();
        let first = conversation(&db, org).await;
        let second = conversation(&db, org).await;
        let neighbor = conversation(&db, org).await;
        sqlx::query(
            "update agent_conversation set subject=(select subject from agent_conversation where id=$1) where id=$2",
        )
        .bind(first)
        .bind(second)
        .execute(&db)
        .await
        .unwrap();
        for room in [first, second, neighbor] {
            queued(&db, room, 1, CURRENT_CONTRACT, None).await;
        }
        let a = claim(&db).await.unwrap().unwrap().0;
        let b = claim(&db).await.unwrap().unwrap().0;
        let other = claim(&db).await.unwrap().unwrap().0;
        assert_eq!(a.subject, b.subject);
        assert_ne!(a.subject, other.subject);
        sqlx::query("update agent_run set model_route='{\"attempts\":4}'")
            .execute(&db)
            .await
            .unwrap();
        let tokens = (690_000, 80);
        let (one, two) = tokio::join!(
            reserve_model(&db, &a, ModelStage::Intent, "model", 0, tokens),
            reserve_model(&db, &b, ModelStage::Intent, "model", 0, tokens),
        );
        let (winner, waiting) = match (one, two) {
            (Ok(true), Err(Error::SubjectModelBudget)) => (&a, &b),
            (Err(Error::SubjectModelBudget), Ok(true)) => (&b, &a),
            other => panic!("unexpected reservation {other:?}"),
        };
        assert!(
            !reserve_model(&db, winner, ModelStage::Intent, "model", 0, tokens)
                .await
                .unwrap()
        );
        let charged = |subject| {
            sqlx::query_scalar::<_, i64>(
                "select tokens from agent_subject_model_usage where subject=$1",
            )
            .bind(subject)
            .fetch_one(&db)
        };
        assert_eq!(charged(a.subject).await.unwrap(), 690_080);
        assert!(
            reserve_model(&db, &other, ModelStage::Intent, "model", 0, tokens)
                .await
                .unwrap()
        );
        record_model_outcome(
            &db,
            &other,
            ModelStage::Intent,
            "model",
            Receipt {
                outcome: Outcome::Failed(Failure::Output),
                usage: Usage {
                    input: Some(143),
                    output: Some(80),
                },
            },
        )
        .await
        .unwrap();
        assert_eq!(charged(other.subject).await.unwrap(), 223);
        assert!(
            reserve_model(
                &db,
                &other,
                ModelStage::Intent,
                "rejected-model",
                0,
                (300, 80)
            )
            .await
            .unwrap()
        );
        record_model_outcome(
            &db,
            &other,
            ModelStage::Intent,
            "rejected-model",
            Receipt {
                outcome: Outcome::Failed(Failure::Rejected),
                usage: Usage::default(),
            },
        )
        .await
        .unwrap();
        let record: (String, Option<i32>, Option<i32>) = sqlx::query_as(
            "select outcome,prompt_tokens,completion_tokens from agent_model_attempt where run_id=$1 and target='rejected-model'",
        )
        .bind(other.id)
        .fetch_one(&db)
        .await
        .unwrap();
        assert_eq!(record, ("rejected".into(), None, None));
        assert_eq!(charged(other.subject).await.unwrap(), 603);
        record_model_outcome(
            &db,
            winner,
            ModelStage::Intent,
            "model",
            Receipt {
                outcome: Outcome::Completed,
                usage: Usage {
                    input: Some(100),
                    output: None,
                },
            },
        )
        .await
        .unwrap();
        assert_eq!(charged(a.subject).await.unwrap(), 180);
        assert!(
            reserve_model(&db, waiting, ModelStage::Intent, "model", 0, tokens)
                .await
                .unwrap()
        );
        record_model_outcome(
            &db,
            waiting,
            ModelStage::Intent,
            "model",
            Receipt {
                outcome: Outcome::Timeout,
                usage: Usage::default(),
            },
        )
        .await
        .unwrap();
        assert_eq!(charged(a.subject).await.unwrap(), 690_260);

        sqlx::query("delete from agent_conversation where id=$1")
            .bind(winner.conversation_id)
            .execute(&db)
            .await
            .unwrap();
        assert_eq!(charged(a.subject).await.unwrap(), 690_260);
        assert!(matches!(
            reserve_model(&db, waiting, ModelStage::Intent, "backup", 0, tokens).await,
            Err(Error::SubjectModelBudget)
        ));
    }

    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires an isolated PostgreSQL instance with database creation enabled"]
    async fn worker_keeps_running_while_renewal_waits_for_its_lock(db: PgPool) {
        let org = Uuid::new_v4();
        sqlx::query("insert into agent_tenant(org_id) values($1)")
            .bind(org)
            .execute(&db)
            .await
            .unwrap();
        let room = conversation(&db, org).await;
        queued(&db, room, 1, CURRENT_CONTRACT, None).await;
        let (run, _) = claim(&db).await.unwrap().unwrap();
        let mut finished = false;
        let work = async {
            let mut tx = db.begin().await.unwrap();
            fence(&mut tx, &run).await.unwrap();
            let holder: i32 = sqlx::query_scalar("select pg_backend_pid()")
                .fetch_one(&mut *tx)
                .await
                .unwrap();
            loop {
                let renewal_is_waiting: bool = sqlx::query_scalar(
                    "select exists(select 1 from pg_stat_activity
                     where datname=current_database() and $1=any(pg_blocking_pids(pid)))",
                )
                .bind(holder)
                .fetch_one(&db)
                .await
                .unwrap();
                if renewal_is_waiting {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
            tx.commit().await.unwrap();
            finished = true;
        };
        tokio::time::timeout(
            std::time::Duration::from_secs(9),
            crate::worker::run_with_lease(&db, &run, work),
        )
        .await
        .expect("a renewal blocked on the work must not prevent the work from committing");
        assert!(finished);
    }

    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires an isolated PostgreSQL instance with database creation enabled"]
    async fn model_route_is_pinned_when_the_run_is_claimed_and_survives_takeover(db: PgPool) {
        let org = Uuid::new_v4();
        sqlx::query("insert into agent_tenant(org_id) values($1)")
            .bind(org)
            .execute(&db)
            .await
            .unwrap();
        let room = conversation(&db, org).await;
        let id = queued(&db, room, 1, CURRENT_CONTRACT, None).await;
        let next = queued(&db, room, 2, CURRENT_CONTRACT, None).await;
        let original = json!({
            "revision":1, "order":["main", "backup"], "attempts":2,
            "step_timeout_ms":20_000, "attempt_timeout_ms":8_000, "max_inflight":4,
            "destinations":{"main":"old-main", "backup":"same-backup"},
        });
        let mut revised = original.clone();
        revised["revision"] = json!(2);
        revised["destinations"]["main"] = json!("new-main");
        let original = serde_json::from_value::<Routing>(original).unwrap();
        let revised = serde_json::from_value::<Routing>(revised).unwrap();

        let (run, _) = claim_compatible(&db, SUPPORTED_CONTRACTS, Some(&original))
            .await
            .unwrap()
            .unwrap();
        assert_eq!((run.id, run.lease_epoch), (id, 1));
        assert!(run.model_route.as_deref() == Some(&original));
        sqlx::query("update agent_run set lease_until=clock_timestamp() where id=$1")
            .bind(id)
            .execute(&db)
            .await
            .unwrap();
        let (taken, _) = claim_compatible(&db, SUPPORTED_CONTRACTS, Some(&revised))
            .await
            .unwrap()
            .unwrap();
        assert_eq!((taken.id, taken.lease_epoch), (id, 2));
        assert!(taken.model_route.as_deref() == Some(&original));

        finish(&db, &taken, "completed", None, None, &[])
            .await
            .unwrap();
        let (run, _) = claim_compatible(&db, SUPPORTED_CONTRACTS, Some(&revised))
            .await
            .unwrap()
            .unwrap();
        assert_eq!((run.id, run.lease_epoch), (next, 1));
        assert!(run.model_route.as_deref() == Some(&revised));
    }

    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires an isolated PostgreSQL instance with database creation enabled"]
    async fn unsent_model_reservation_releases_budget_for_fallback(db: PgPool) {
        let org = Uuid::new_v4();
        sqlx::query("insert into agent_tenant(org_id) values($1)")
            .bind(org)
            .execute(&db)
            .await
            .unwrap();
        let room = conversation(&db, org).await;
        queued(&db, room, 1, CURRENT_CONTRACT, None).await;
        let run = claim(&db).await.unwrap().unwrap().0;
        sqlx::query("update agent_run set model_route='{\"attempts\":1}' where id=$1")
            .bind(run.id)
            .execute(&db)
            .await
            .unwrap();

        let tokens = (100, 80);
        let unsent = Receipt {
            outcome: Outcome::NotSent,
            usage: Usage::ZERO,
        };
        assert!(
            reserve_model(&db, &run, ModelStage::Intent, "main", 0, tokens)
                .await
                .unwrap()
        );
        assert!(matches!(
            reserve_model(&db, &run, ModelStage::Intent, "backup", 0, tokens).await,
            Err(Error::Budget)
        ));
        record_model_outcome(&db, &run, ModelStage::Intent, "main", unsent)
            .await
            .unwrap();
        assert!(
            !reserve_model(&db, &run, ModelStage::Intent, "main", 0, tokens)
                .await
                .unwrap()
        );
        assert!(
            reserve_model(&db, &run, ModelStage::Intent, "backup", 0, tokens)
                .await
                .unwrap()
        );
        record_model_outcome(&db, &run, ModelStage::Intent, "main", unsent)
            .await
            .unwrap();
        assert!(matches!(
            reserve_model(&db, &run, ModelStage::Intent, "third", 0, tokens).await,
            Err(Error::Budget)
        ));
        let counts: (i32, i64, i64) = sqlx::query_as(
            "select model_attempts,
             (select sum(used) from agent_activity where org_id=$2 and operation='model'),
             (select sum(tokens)::bigint from agent_subject_model_usage where org_id=$2)
             from agent_run where id=$1",
        )
        .bind(run.id)
        .bind(org)
        .fetch_one(&db)
        .await
        .unwrap();
        assert_eq!(counts, (1, 1, 180));
        let recorded: (i32, i32) = sqlx::query_as(
            "select prompt_tokens,completion_tokens from agent_model_attempt
             where run_id=$1 and target='main' and outcome='temporary'",
        )
        .bind(run.id)
        .fetch_one(&db)
        .await
        .unwrap();
        assert_eq!(recorded, (0, 0));

        assert!(
            reserve_model(&db, &run, ModelStage::Explanation, "backup", 0, tokens)
                .await
                .unwrap()
        );
        assert!(matches!(
            reserve_model(&db, &run, ModelStage::Explanation, "third", 0, tokens).await,
            Err(Error::Budget)
        ));
        record_model_outcome(&db, &run, ModelStage::Explanation, "backup", unsent)
            .await
            .unwrap();
        assert!(
            reserve_model(&db, &run, ModelStage::Explanation, "third", 0, tokens)
                .await
                .unwrap()
        );
        let completed = Receipt {
            outcome: Outcome::Completed,
            usage: Usage {
                input: Some(85),
                output: Some(45),
            },
        };
        record_model_outcome(&db, &run, ModelStage::Explanation, "third", completed)
            .await
            .unwrap();
        assert_eq!(
            attempted_models(&db, &run, ModelStage::Explanation)
                .await
                .unwrap()
                .into_iter()
                .collect::<std::collections::BTreeSet<_>>(),
            ["backup".into(), "third".into()].into()
        );
        let outcome = sqlx::query_scalar::<_, Option<String>>(
            "select outcome from agent_model_attempt where run_id=$1 and stage='intent' and target='backup'",
        ).bind(run.id).fetch_one(&db).await.unwrap();
        assert_eq!(outcome, None);
        let counts: (i32, i32, i64) = sqlx::query_as(
            "select model_attempts,explanation_attempts,
             (select sum(tokens)::bigint from agent_subject_model_usage where org_id=$2)
             from agent_run where id=$1",
        )
        .bind(run.id)
        .bind(org)
        .fetch_one(&db)
        .await
        .unwrap();
        assert_eq!(counts, (2, 1, 310));

        sqlx::query(
            "update agent_run set model_attempts=$2,explanation_attempts=3,
            model_route=jsonb_set(model_route,'{attempts}',to_jsonb($3::integer)) where id=$1",
        )
        .bind(run.id)
        .bind(MAX_MODEL_ATTEMPTS as i32 - 1)
        .bind(MAX_MODEL_ATTEMPTS as i32)
        .execute(&db)
        .await
        .unwrap();
        assert!(
            reserve_model(&db, &run, ModelStage::Explanation, "last", 0, tokens)
                .await
                .unwrap()
        );
        for stage in [ModelStage::Intent, ModelStage::Explanation] {
            assert!(matches!(
                reserve_model(&db, &run, stage, "over-limit", 0, tokens).await,
                Err(Error::Budget)
            ));
            assert!(
                !attempted_models(&db, &run, stage)
                    .await
                    .unwrap()
                    .iter()
                    .any(|target| target == "over-limit")
            );
        }
    }

    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires an isolated local PostgreSQL instance with database creation enabled"]
    async fn read_rates_share_tenant_scope_without_mixing_operations(db: PgPool) {
        let org = Uuid::new_v4();
        sqlx::query("insert into agent_tenant(org_id) values($1)")
            .bind(org)
            .execute(&db)
            .await
            .unwrap();
        let mut user = Principal {
            issuer: "fixture".into(),
            subject: Uuid::new_v4(),
            org,
            sid: Uuid::new_v4(),
            grant: Uuid::new_v4(),
            client: "fixture".into(),
            exp: i64::MAX,
            scopes: Vec::new(),
            jkt: None,
            token: String::new(),
        };
        available_read(&db, &user, "stream", 2).await.unwrap();
        user.subject = Uuid::new_v4();
        available_read(&db, &user, "stream", 2).await.unwrap();
        user.subject = Uuid::new_v4();
        assert!(matches!(
            available_read(&db, &user, "stream", 2).await,
            Err(Error::Busy)
        ));
        let refused: i64 =
            sqlx::query_scalar("select count(*) from agent_activity where subject=$1")
                .bind(user.subject)
                .fetch_one(&db)
                .await
                .unwrap();
        assert_eq!(refused, 0);
        available_read(&db, &user, "evidence", 2).await.unwrap();
    }

    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires an isolated local PostgreSQL instance with database creation enabled"]
    async fn claims_rotate_between_eligible_tenants_and_skip_locked_quotas(db: PgPool) {
        let first = Uuid::new_v4();
        let second = Uuid::new_v4();
        sqlx::query("insert into agent_tenant(org_id) values($1),($2)")
            .bind(first)
            .bind(second)
            .execute(&db)
            .await
            .unwrap();
        let mut first_runs = Vec::new();
        let mut second_runs = Vec::new();
        for _ in 0..4 {
            let conversation = conversation(&db, first).await;
            first_runs.push(queued(&db, conversation, 1, CURRENT_CONTRACT, None).await);
        }
        for _ in 0..3 {
            let conversation = conversation(&db, second).await;
            second_runs.push(queued(&db, conversation, 1, CURRENT_CONTRACT, None).await);
        }

        assert_eq!(claim(&db).await.unwrap().unwrap().0.id, first_runs[0]);
        assert_eq!(claim(&db).await.unwrap().unwrap().0.id, second_runs[0]);
        assert_eq!(claim(&db).await.unwrap().unwrap().0.id, first_runs[1]);

        let mut quota_change = db.begin().await.unwrap();
        sqlx::query("select org_id from agent_tenant where org_id=$1 for no key update")
            .bind(second)
            .execute(&mut *quota_change)
            .await
            .unwrap();
        assert_eq!(claim(&db).await.unwrap().unwrap().0.id, first_runs[2]);
        quota_change.rollback().await.unwrap();
        assert_eq!(claim(&db).await.unwrap().unwrap().0.id, second_runs[1]);
    }

    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires an isolated local PostgreSQL instance with database creation enabled"]
    async fn blocked_run_leaves_same_tenant_claimable_and_deadline_releases_slot(db: PgPool) {
        let org = Uuid::new_v4();
        sqlx::query("insert into agent_tenant(org_id) values($1)")
            .bind(org)
            .execute(&db)
            .await
            .unwrap();
        let first = conversation(&db, org).await;
        let second = conversation(&db, org).await;
        let blocked = queued(&db, first, 1, CURRENT_CONTRACT, None).await;
        let ready = queued(&db, second, 1, CURRENT_CONTRACT, None).await;
        let mut holder = db.begin().await.unwrap();
        let holder_pid: i32 =
            sqlx::query_scalar("select pg_backend_pid() from agent_run where id=$1 for update")
                .bind(blocked)
                .fetch_one(&mut *holder)
                .await
                .unwrap();
        let other_db = db.clone();
        let waiting = tokio::spawn(async move { claim(&other_db).await.unwrap().unwrap().0 });
        tokio::time::timeout(std::time::Duration::from_secs(3), async {
            while !sqlx::query_scalar::<_, bool>("select exists(select 1 from pg_stat_activity where datname=current_database() and $1=any(pg_blocking_pids(pid)))")
                .bind(holder_pid).fetch_one(&db).await.unwrap() {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        }).await.expect("first claim must be waiting for the run lock");
        let (mut run, _) = claim(&db).await.unwrap().unwrap();
        assert_eq!(run.id, ready);
        holder.commit().await.unwrap();
        assert_eq!(waiting.await.unwrap().id, blocked);

        sqlx::query(
            "update agent_run set deadline=clock_timestamp()-interval '1 second' where id=$1",
        )
        .bind(ready)
        .execute(&db)
        .await
        .unwrap();
        run.lease_epoch -= 1;
        expire_lease(&db, &run).await.unwrap();
        assert_eq!(delivery_state(&db, ready).await["status"], "running");
        run.lease_epoch += 1;
        expire_lease(&db, &run).await.unwrap();
        assert_eq!(delivery_state(&db, ready).await["slots"], 0);
        let code: String = sqlx::query_scalar("select error_code from agent_run where id=$1")
            .bind(ready)
            .fetch_one(&db)
            .await
            .unwrap();
        assert_eq!(code, "RUN_DEADLINE");
    }

    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires an isolated local PostgreSQL instance with database creation enabled"]
    async fn mixed_contracts_skip_incompatible_heads_and_quarantine_corrupt_checkpoints(
        db: PgPool,
    ) {
        let org = Uuid::new_v4();
        sqlx::query("insert into agent_tenant(org_id) values($1)")
            .bind(org)
            .execute(&db)
            .await
            .unwrap();
        let first = conversation(&db, org).await;
        let second = conversation(&db, org).await;
        let next_contract = CURRENT_CONTRACT + 1;
        let future = queued(&db, first, 1, next_contract, None).await;
        let follower = queued(&db, first, 2, CURRENT_CONTRACT, None).await;
        let independent = queued(&db, second, 1, CURRENT_CONTRACT, None).await;
        let (work, _) = claim(&db).await.unwrap().unwrap();
        assert_eq!(work.id, independent);
        assert!(claim(&db).await.unwrap().is_none());
        let (work, _) = claim_compatible(&db, &[next_contract], None)
            .await
            .unwrap()
            .unwrap();
        assert_eq!((work.id, work.lease_epoch), (future, 1));
        sqlx::query(
            "update agent_run set lease_until=clock_timestamp()-interval '1 second' where id=$1",
        )
        .bind(future)
        .execute(&db)
        .await
        .unwrap();
        assert!(claim(&db).await.unwrap().is_none());
        let (taken, _) = claim_compatible(&db, &[next_contract], None)
            .await
            .unwrap()
            .unwrap();
        assert_eq!((taken.id, taken.lease_epoch), (future, 2));
        finish(&db, &taken, "completed", None, None, &[])
            .await
            .unwrap();
        assert_eq!(claim(&db).await.unwrap().unwrap().0.id, follower);

        let corrupt_group = conversation(&db, org).await;
        let bad = json!({"intent":"unknown_tool_format"});
        let corrupt = queued(&db, corrupt_group, 1, CURRENT_CONTRACT, Some(bad.clone())).await;
        let after_corrupt = queued(&db, corrupt_group, 2, CURRENT_CONTRACT, None).await;
        assert!(claim(&db).await.unwrap().is_none());
        assert_eq!(claim(&db).await.unwrap().unwrap().0.id, after_corrupt);
        let (epoch, status, code, kept, events): (i64, String, String, Value, i64) = sqlx::query_as(
            "select lease_epoch,status,error_code,plan,(select count(*) from agent_event e where e.run_id=r.id and e.kind='failed')
             from agent_run r where id=$1")
            .bind(corrupt).fetch_one(&db).await.unwrap();
        assert_eq!(
            (epoch, status.as_str(), code.as_str(), kept, events),
            (0, "failed", "RUN_CHECKPOINT_INVALID", bad, 1)
        );

        let unavailable_group = conversation(&db, org).await;
        let expired = queued(&db, unavailable_group, 1, next_contract, None).await;
        sqlx::query(
            "update agent_run set deadline=clock_timestamp()-interval '1 second' where id=$1",
        )
        .bind(expired)
        .execute(&db)
        .await
        .unwrap();
        assert!(claim(&db).await.unwrap().is_none());
        let (epoch, code): (i64, String) =
            sqlx::query_as("select lease_epoch,error_code from agent_run where id=$1")
                .bind(expired)
                .fetch_one(&db)
                .await
                .unwrap();
        assert_eq!((epoch, code.as_str()), (0, "RUN_CONTRACT_UNAVAILABLE"));
    }
}
