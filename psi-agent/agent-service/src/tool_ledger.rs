use crate::{
    auth::digest,
    business::{Call, Tool},
    db::{self, Result, Run},
    error::Error,
};
pub use psi_agent_framework::Position;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{PgConnection, PgPool, QueryBuilder};
use std::collections::BTreeSet;

pub const LIMIT: i64 = 12;
pub const LOOKUP: i16 = 0;
pub const BUSINESS: i16 = 1;

pub enum Start {
    Send,
    Receipt(Value),
    ResumePage(PageCheckpoint),
}

#[derive(Deserialize, Serialize)]
pub struct PageCheckpoint {
    next_cursor: String,
    page_digest: Vec<u8>,
}

impl PageCheckpoint {
    fn capture(result: &Value) -> Option<Self> {
        let data = result.get("data")?.as_object()?;
        let next_cursor = data.get("next_cursor")?.as_str()?.to_owned();
        let mut page = data.clone();
        page.remove("next_cursor");
        page.remove("read_at");
        Some(Self {
            next_cursor,
            page_digest: digest(
                serde_json::to_vec(&(&result["coverage"], page))
                    .expect("serializable finance page"),
            ),
        })
    }

    pub fn reuse_cursor(self, result: &mut Value) -> Result<()> {
        if Self::capture(result).is_none_or(|fresh| fresh.page_digest != self.page_digest) {
            return Err(Error::Conflict("TOOL_PLAN_CHANGED"));
        }
        // Reissuing a signed cursor changes its expiry even when the page is identical.
        result["data"]["next_cursor"] = json!(self.next_cursor);
        Ok(())
    }
}

pub fn identity(call: &Call) -> Vec<u8> {
    digest(serde_json::to_vec(call).expect("serializable tool call"))
}

pub async fn occupied(db: &mut PgConnection, run: &Run) -> Result<i64> {
    Ok(sqlx::query_scalar(
        "select tool_attempts+(select count(*) from agent_tool_call
         where run_id=$1 and attempts=0) from agent_run where id=$1",
    )
    .bind(run.id)
    .fetch_one(db)
    .await?)
}

pub async fn reserve_batch(db: &PgPool, run: &Run, step: i16, calls: &[Call]) -> Result<()> {
    let plan_digest = digest(serde_json::to_vec(calls).expect("serializable tool batch"));
    let mut tx = db.begin().await?;
    db::fence(&mut tx, run).await?;
    let previous = sqlx::query_scalar::<_, Vec<u8>>(
        "select plan_digest from agent_tool_batch where run_id=$1 and step_no=$2",
    )
    .bind(run.id)
    .bind(step)
    .fetch_optional(&mut *tx)
    .await?;
    // A changed continuation must conflict even when it also exceeds the budget.
    if previous.as_ref().is_some_and(|saved| saved != &plan_digest) {
        return Err(Error::Conflict("TOOL_PLAN_CHANGED"));
    }
    let last_step = if calls.is_empty() { LIMIT + 1 } else { LIMIT };
    if calls.len() > LIMIT as usize || !(0..=last_step as i16).contains(&step) {
        return Err(Error::Budget);
    }
    let mut unique = BTreeSet::new();
    let mut entries = Vec::with_capacity(calls.len());
    for (index, call) in calls.iter().enumerate() {
        call.tool.validate(&call.args)?;
        let identity = identity(call);
        if !unique.insert(identity.clone()) {
            return Err(Error::Conflict("TOOL_PLAN_CHANGED"));
        }
        let legacy = if run.contract_version == 1
            && step == BUSINESS
            && call.tool == Tool::InventoryPeriodSummary
        {
            run.receipts
                .get(index.to_string())
                .filter(|item| item.is_object())
        } else {
            None
        };
        entries.push((index as i16, identity, legacy));
    }
    if previous.is_some() || calls.is_empty() && run.contract_version < db::BATCH_END_CONTRACT {
        return Ok(());
    }
    let pending = entries
        .iter()
        .filter(|(_, _, receipt)| receipt.is_none())
        .count() as i64;
    if !calls.is_empty() && occupied(&mut tx, run).await? + pending > LIMIT {
        return Err(Error::Budget);
    }
    sqlx::query("insert into agent_tool_batch(run_id,step_no,plan_digest) values($1,$2,$3)")
        .bind(run.id)
        .bind(step)
        .bind(plan_digest)
        .execute(&mut *tx)
        .await?;
    if calls.is_empty() {
        tx.commit().await?;
        return Ok(());
    }
    let mut insert = QueryBuilder::new(
        "insert into agent_tool_call
        (run_id,step_no,position,request_digest,attempts,last_epoch,result_digest,snapshot) ",
    );
    insert.push_values(entries, |mut row, (index, request, saved)| {
        row.push_bind(run.id)
            .push_bind(step)
            .push_bind(index)
            .push_bind(request)
            .push_bind(i16::from(saved.is_some()))
            .push_bind(saved.map(|_| (run.lease_epoch - 1).max(0)))
            .push_bind(saved.map(|value| digest(value.to_string())))
            .push_bind(saved);
    });
    insert.build().execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(())
}

pub async fn start(db: &PgPool, run: &Run, at: Position, call: &Call) -> Result<Start> {
    let mut tx = db.begin().await?;
    db::fence(&mut tx, run).await?;
    let (request, attempts, last_epoch, snapshot): (Vec<u8>, i16, Option<i64>, Option<Value>) =
        sqlx::query_as(
            "select request_digest,attempts,last_epoch,snapshot from agent_tool_call
         where run_id=$1 and step_no=$2 and position=$3",
        )
        .bind(run.id)
        .bind(at.step)
        .bind(at.index as i16)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(Error::Conflict("TOOL_PLAN_CHANGED"))?;
    if request != identity(call) {
        return Err(Error::Conflict("TOOL_PLAN_CHANGED"));
    }
    let checkpoint = match snapshot {
        Some(snapshot) if call.tool.has_finance_pages() => Some(
            serde_json::from_value(snapshot).map_err(|_| Error::Conflict("TOOL_PLAN_CHANGED"))?,
        ),
        Some(snapshot) => return Ok(Start::Receipt(snapshot)),
        None => None,
    };
    if attempts >= 2 || last_epoch.is_some_and(|epoch| epoch >= run.lease_epoch) {
        return Err(Error::Budget);
    }
    // A first send consumes its own reserved slot. A later lease needs a spare slot to retry.
    if occupied(&mut tx, run).await? + i64::from(attempts != 0) > LIMIT {
        return Err(Error::Budget);
    }
    tx.commit().await?;
    Ok(checkpoint.map_or(Start::Send, Start::ResumePage))
}

pub async fn extra(db: &PgPool, run: &Run, call: &Call) -> Result<()> {
    let mut tx = db.begin().await?;
    db::fence(&mut tx, run).await?;
    if occupied(&mut tx, run).await? >= LIMIT {
        return Err(Error::Budget);
    }
    charge_send(&mut tx, run, call).await?;
    tx.commit().await?;
    Ok(())
}

pub async fn send(db: &PgPool, run: &Run, at: Position, call: &Call, retry: bool) -> Result<()> {
    let mut tx = db.begin().await?;
    db::fence(&mut tx, run).await?;
    let count = sqlx::query(
        "update agent_tool_call set attempts=attempts+1,last_epoch=$4
         where run_id=$1 and step_no=$2 and position=$3 and request_digest=$5
         and (snapshot is null or $6)
         and (case when $7 then attempts=1 and last_epoch=$4
                   else attempts<2 and (last_epoch is null or last_epoch<$4) end)",
    )
    .bind(run.id)
    .bind(at.step)
    .bind(at.index as i16)
    .bind(run.lease_epoch)
    .bind(identity(call))
    .bind(call.tool.has_finance_pages())
    .bind(retry)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    // Updating an unused call releases its reserved slot. Repeats must have room of their own.
    if count != 1 || occupied(&mut tx, run).await? >= LIMIT {
        return Err(Error::Budget);
    }
    charge_send(&mut tx, run, call).await?;
    tx.commit().await?;
    Ok(())
}

async fn charge_send(db: &mut PgConnection, run: &Run, call: &Call) -> Result<()> {
    sqlx::query("update agent_run set tool_attempts=tool_attempts+1 where id=$1")
        .bind(run.id)
        .execute(&mut *db)
        .await?;
    db::event(
        db,
        run.id,
        "tool_status",
        json!({"source":call.tool.source()}),
    )
    .await
}

pub async fn record(
    db: &PgPool,
    run: &Run,
    at: Position,
    call: &Call,
    data: &Value,
    snapshot_allowed: bool,
) -> Result<()> {
    let page = (snapshot_allowed && call.tool.has_finance_pages())
        .then(|| PageCheckpoint::capture(data))
        .flatten()
        .map(|page| json!(page));
    let inventory = snapshot_allowed && call.tool == Tool::InventoryPeriodSummary;
    let snapshot = if inventory { Some(data) } else { page.as_ref() };
    let mut tx = db.begin().await?;
    db::fence(&mut tx, run).await?;
    let written = sqlx::query(
        "update agent_tool_call set result_digest=$6,snapshot=$7
        where run_id=$1 and step_no=$2 and position=$3 and last_epoch=$4 and request_digest=$5",
    )
    .bind(run.id)
    .bind(at.step)
    .bind(at.index as i16)
    .bind(run.lease_epoch)
    .bind(identity(call))
    .bind(digest(data.to_string()))
    .bind(snapshot)
    .execute(&mut *tx)
    .await?;
    if written.rows_affected() != 1 {
        return Err(Error::Conflict("TOOL_PLAN_CHANGED"));
    }
    if run.contract_version == 1 && at.step == BUSINESS && inventory {
        sqlx::query("update agent_run set receipts=receipts||jsonb_build_object($2::text,$3::jsonb) where id=$1")
            .bind(run.id).bind(at.index.to_string()).bind(data).execute(&mut *tx).await?;
    }
    tx.commit().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finance_cursor_reuse_requires_the_same_source_page() {
        let initial = json!({"coverage":"complete","data":{
            "items":[{"amount_minor":"72"}],"read_at":"original","next_cursor":"original",
            "snapshot_id":"snapshot","mode":"historical"
        }});
        let mut reopened = initial.clone();
        reopened["data"]["read_at"] = json!("later");
        reopened["data"]["next_cursor"] = json!("reissued");
        PageCheckpoint::capture(&initial)
            .unwrap()
            .reuse_cursor(&mut reopened)
            .unwrap();
        assert_eq!(reopened["data"]["next_cursor"], "original");
        assert_eq!(reopened["data"]["read_at"], "later");

        reopened["data"]["items"][0]["amount_minor"] = json!("80");
        assert!(matches!(
            PageCheckpoint::capture(&initial)
                .unwrap()
                .reuse_cursor(&mut reopened),
            Err(Error::Conflict("TOOL_PLAN_CHANGED"))
        ));
    }
    use uuid::Uuid;

    async fn queued(pool: &PgPool, used: i32) -> Run {
        queued_with_contract(pool, used, db::CURRENT_CONTRACT).await
    }

    async fn queued_with_contract(pool: &PgPool, used: i32, contract: i16) -> Run {
        let org = Uuid::new_v4();
        let conversation = Uuid::new_v4();
        let run = Uuid::new_v4();
        sqlx::query("insert into agent_tenant(org_id) values($1)")
            .bind(org)
            .execute(pool)
            .await
            .unwrap();
        sqlx::query(
            "insert into agent_conversation(id,org_id,issuer,subject) values($1,$2,'fixture',$3)",
        )
        .bind(conversation)
        .bind(org)
        .bind(Uuid::new_v4())
        .execute(pool)
        .await
        .unwrap();
        sqlx::query("insert into agent_run(id,conversation_id,message_id,turn_seq,grant_id,credential_ref,
            request_hash,input,received_at,deadline,timezone,week_start,calendar_revision,contract_version,status,tool_attempts)
            values($1,$2,$3,1,$4,$5,'test','{\"text\":\"核对库存\"}',clock_timestamp(),
            clock_timestamp()+interval '60 seconds','Asia/Shanghai',0,1,$6,'queued',$7)")
            .bind(run).bind(conversation).bind(Uuid::new_v4()).bind(Uuid::new_v4()).bind(Uuid::new_v4())
            .bind(contract).bind(used).execute(pool).await.unwrap();
        db::claim(pool).await.unwrap().unwrap().0
    }

    fn inventory() -> Call {
        Call {
            tool: Tool::InventoryPeriodSummary,
            args: json!({"start":"2026-11-16T00:00:00Z","end":"2026-11-23T00:00:00Z","timezone":"Asia/Shanghai"}),
        }
    }

    fn order() -> Call {
        Call {
            tool: Tool::OrderFulfillment,
            args: json!({"order_kind":"purchase","order_id":Uuid::new_v4()}),
        }
    }

    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires an isolated local PostgreSQL instance with database creation enabled"]
    async fn worker_writes_waiting_before_expiry_lose_the_lease(pool: PgPool) {
        use crate::business::{self, Answer, Calendar};
        use sqlx::Connection;
        use std::time::Duration;

        let run = queued(&pool, 2).await;
        let calls = [inventory()];
        let at = Position {
            step: BUSINESS,
            index: 0,
        };
        reserve_batch(&pool, &run, BUSINESS, &calls).await.unwrap();
        assert!(matches!(
            start(&pool, &run, at, &calls[0]).await.unwrap(),
            Start::Send
        ));
        send(&pool, &run, at, &calls[0], false).await.unwrap();
        let plan = business::plan(
            &run.input,
            None,
            None,
            Calendar {
                received_at: run.received_at,
                timezone: chrono_tz::Asia::Shanghai,
                week: chrono::Weekday::Mon,
                turn: run.turn_seq,
                revision: run.calendar_revision,
                previous_accounting_period: None,
            },
            None,
        );
        let answer = Answer::render(vec![], &[], vec![]);
        let receipt = json!({"evidence_ref": Uuid::new_v4()});
        let mut observer = PgConnection::connect_with(&pool.connect_options())
            .await
            .unwrap();
        sqlx::query(
            "update agent_run set lease_until=clock_timestamp()+interval '4 seconds' where id=$1",
        )
        .bind(run.id)
        .execute(&pool)
        .await
        .unwrap();
        let mut blocker_connection = PgConnection::connect_with(&pool.connect_options())
            .await
            .unwrap();
        let mut blocker = blocker_connection.begin().await.unwrap();
        sqlx::query("select id from agent_run where id=$1 for update")
            .bind(run.id)
            .execute(&mut *blocker)
            .await
            .unwrap();

        let expired_writes = async {
            tokio::join!(
                db::renew(&pool, &run),
                db::save_plan(&pool, &run, &plan),
                send(&pool, &run, at, &calls[0], true),
                record(&pool, &run, at, &calls[0], &receipt, true),
                db::finish(&pool, &run, "completed", Some(&answer), None, &[]),
            )
        };
        let release_after_expiry = async {
            tokio::time::timeout(Duration::from_secs(3), async {
                loop {
                    let waiting: i64 = sqlx::query_scalar(
                        "select count(*) from pg_stat_activity
                       where datname=current_database() and wait_event_type='Lock'
                         and cardinality(pg_blocking_pids(pid))>0",
                    )
                    .fetch_one(&mut observer)
                    .await
                    .unwrap();
                    if waiting == 5 {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .expect("all five old writes must wait in PostgreSQL");
            let valid: bool = sqlx::query_scalar(
                "select lease_until > clock_timestamp() from agent_run where id=$1",
            )
            .bind(run.id)
            .fetch_one(&mut observer)
            .await
            .unwrap();
            assert!(valid, "the old writers entered before expiry");
            sqlx::query("select pg_sleep(greatest(0,extract(epoch from lease_until-clock_timestamp())) + 0.02)
                        from agent_run where id=$1")
                .bind(run.id).execute(&mut observer).await.unwrap();
            blocker.commit().await.unwrap();
        };
        let ((renewal, checkpoint, retry, tool_result, delivery), _) =
            tokio::join!(expired_writes, release_after_expiry);
        for operation in [renewal, checkpoint, retry, tool_result, delivery] {
            assert!(matches!(operation, Err(Error::LostLease)), "{operation:?}");
        }
        let state: Value = sqlx::query_scalar("select jsonb_build_array(status, plan, answer, tool_attempts, next_event_seq,
            lease_until <= clock_timestamp(), (select result_digest is not null from agent_tool_call where run_id=$1))
            from agent_run where id=$1")
            .bind(run.id).fetch_one(&pool).await.unwrap();
        assert_eq!(state, json!(["running", null, null, 3, 3, true, false]));

        let (successor, _) = db::claim(&pool).await.unwrap().unwrap();
        assert_eq!(
            (successor.id, successor.lease_epoch),
            (run.id, run.lease_epoch + 1)
        );
        reserve_batch(&pool, &successor, BUSINESS, &calls)
            .await
            .unwrap();
        assert!(matches!(
            start(&pool, &successor, at, &calls[0]).await.unwrap(),
            Start::Send
        ));
        send(&pool, &successor, at, &calls[0], false).await.unwrap();
        record(&pool, &successor, at, &calls[0], &receipt, true)
            .await
            .unwrap();
        db::save_plan(&pool, &successor, &plan).await.unwrap();
        db::finish(&pool, &successor, "completed", Some(&answer), None, &[])
            .await
            .unwrap();
        assert!(matches!(
            db::finish(&pool, &successor, "completed", Some(&answer), None, &[]).await,
            Err(Error::LostLease)
        ));
        let delivered: (i32, i64) = sqlx::query_as("select tool_attempts,
            (select count(*) from agent_event where run_id=$1 and kind='answer_ready') from agent_run where id=$1")
            .bind(run.id).fetch_one(&pool).await.unwrap();
        assert_eq!(delivered, (4, 1));
    }

    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires an isolated local PostgreSQL instance with database creation enabled"]
    async fn credential_retry_charges_the_same_call_and_cannot_take_another_reserved_slot(
        pool: PgPool,
    ) {
        let call = inventory();
        let at = Position {
            step: BUSINESS,
            index: 0,
        };
        let constrained = queued(&pool, 10).await;
        let other_call = order();
        reserve_batch(
            &pool,
            &constrained,
            BUSINESS,
            &[call.clone(), other_call.clone()],
        )
        .await
        .unwrap();
        assert!(matches!(
            start(&pool, &constrained, at, &call).await.unwrap(),
            Start::Send
        ));
        send(&pool, &constrained, at, &call, false).await.unwrap();
        assert!(matches!(
            send(&pool, &constrained, at, &call, true).await,
            Err(Error::Budget)
        ));
        let other = Position {
            step: BUSINESS,
            index: 1,
        };
        assert!(matches!(
            start(&pool, &constrained, other, &other_call)
                .await
                .unwrap(),
            Start::Send
        ));
        send(&pool, &constrained, other, &other_call, false)
            .await
            .unwrap();

        let run = queued(&pool, 0).await;
        reserve_batch(&pool, &run, BUSINESS, std::slice::from_ref(&call))
            .await
            .unwrap();
        assert!(matches!(
            start(&pool, &run, at, &call).await.unwrap(),
            Start::Send
        ));
        assert!(matches!(
            start(&pool, &run, at, &call).await.unwrap(),
            Start::Send
        ));
        let before_send: (i16, i32) = sqlx::query_as("select c.attempts,r.tool_attempts from agent_tool_call c join agent_run r on r.id=c.run_id where r.id=$1")
            .bind(run.id).fetch_one(&pool).await.unwrap();
        assert_eq!(before_send, (0, 0));
        send(&pool, &run, at, &call, false).await.unwrap();
        send(&pool, &run, at, &call, true).await.unwrap();
        assert!(matches!(
            send(&pool, &run, at, &call, true).await,
            Err(Error::Budget)
        ));
        let counts: (i16, i32) = sqlx::query_as("select c.attempts,r.tool_attempts from agent_tool_call c join agent_run r on r.id=c.run_id where r.id=$1")
            .bind(run.id).fetch_one(&pool).await.unwrap();
        assert_eq!(counts, (2, 2));
    }

    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires an isolated local PostgreSQL instance with database creation enabled"]
    async fn batches_reserve_atomically_and_reuse_receipts_across_leases(pool: PgPool) {
        let constrained = queued(&pool, 11).await;
        let calls = [inventory(), order(), order()];
        assert!(matches!(
            reserve_batch(&pool, &constrained, BUSINESS, &calls).await,
            Err(Error::Budget)
        ));
        let counts: (i32, i64, i64) = sqlx::query_as("select tool_attempts,
            (select count(*) from agent_tool_batch where run_id=$1),
            (select count(*) from agent_event where run_id=$1 and kind='tool_status') from agent_run where id=$1")
            .bind(constrained.id).fetch_one(&pool).await.unwrap();
        assert_eq!(counts, (11, 0, 0));

        let run = queued(&pool, 0).await;
        let mut malformed = order();
        malformed.args["unexpected"] = json!(true);
        assert!(matches!(
            reserve_batch(&pool, &run, BUSINESS, &[inventory(), malformed]).await,
            Err(Error::Invalid)
        ));
        assert!(matches!(
            reserve_batch(&pool, &run, BUSINESS, &[inventory(), inventory()]).await,
            Err(Error::Conflict("TOOL_PLAN_CHANGED"))
        ));
        let calls = [inventory(), order()];
        reserve_batch(&pool, &run, BUSINESS, &calls).await.unwrap();
        reserve_batch(&pool, &run, BUSINESS, &calls).await.unwrap();
        reserve_batch(&pool, &run, BUSINESS + 1, &[]).await.unwrap();
        assert!(matches!(
            reserve_batch(&pool, &run, BUSINESS, &[]).await,
            Err(Error::Conflict("TOOL_PLAN_CHANGED"))
        ));
        assert!(matches!(
            reserve_batch(&pool, &run, BUSINESS, &[inventory(), order()]).await,
            Err(Error::Conflict("TOOL_PLAN_CHANGED"))
        ));
        let at = Position {
            step: BUSINESS,
            index: 0,
        };
        let unknown = Position {
            step: BUSINESS,
            index: 1,
        };
        let saved = json!({"evidence_ref":Uuid::new_v4()});
        assert!(matches!(
            start(&pool, &run, at, &calls[0]).await.unwrap(),
            Start::Send
        ));
        send(&pool, &run, at, &calls[0], false).await.unwrap();
        record(&pool, &run, at, &calls[0], &saved, true)
            .await
            .unwrap();
        assert!(matches!(
            start(&pool, &run, unknown, &calls[1]).await.unwrap(),
            Start::Send
        ));
        send(&pool, &run, unknown, &calls[1], false).await.unwrap();

        sqlx::query(
            "update agent_run set lease_until=clock_timestamp()-interval '1 second' where id=$1",
        )
        .bind(run.id)
        .execute(&pool)
        .await
        .unwrap();
        let (successor, _) = db::claim(&pool).await.unwrap().unwrap();
        assert_eq!(
            (successor.id, successor.lease_epoch),
            (run.id, run.lease_epoch + 1)
        );
        assert!(matches!(
            record(&pool, &run, at, &calls[0], &saved, true).await,
            Err(Error::LostLease)
        ));
        reserve_batch(&pool, &successor, BUSINESS, &calls)
            .await
            .unwrap();
        reserve_batch(&pool, &successor, BUSINESS + 1, &[])
            .await
            .unwrap();
        assert!(matches!(
            reserve_batch(&pool, &successor, BUSINESS + 1, &[order()]).await,
            Err(Error::Conflict("TOOL_PLAN_CHANGED"))
        ));
        assert!(
            matches!(start(&pool,&successor,at,&calls[0]).await.unwrap(),Start::Receipt(value) if value==saved)
        );
        let verification = Call {
            tool: Tool::InventoryEvidencePage,
            args: json!({"evidence_ref":saved["evidence_ref"],"limit":1}),
        };
        extra(&pool, &successor, &verification).await.unwrap();
        assert!(matches!(
            start(&pool, &successor, unknown, &calls[1]).await.unwrap(),
            Start::Send
        ));
        send(&pool, &successor, unknown, &calls[1], false)
            .await
            .unwrap();
        assert!(matches!(
            start(&pool, &successor, unknown, &calls[1]).await,
            Err(Error::Budget)
        ));
        let counts: (i32, i64, i64) = sqlx::query_as("select tool_attempts,
            (select count(*) from agent_tool_batch where run_id=$1),
            (select count(*) from agent_event where run_id=$1 and kind='tool_status') from agent_run where id=$1")
            .bind(run.id).fetch_one(&pool).await.unwrap();
        assert_eq!(counts, (4, 2, 4));
    }

    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires an isolated local PostgreSQL instance with database creation enabled"]
    async fn exhausted_budget_allows_only_an_empty_end_marker_after_the_last_step(pool: PgPool) {
        let run = queued(&pool, 0).await;
        let end = LIMIT as i16 + 1;
        for step in BUSINESS..end {
            let call = order();
            let at = Position { step, index: 0 };
            reserve_batch(&pool, &run, step, std::slice::from_ref(&call))
                .await
                .unwrap();
            send(&pool, &run, at, &call, false).await.unwrap();
            record(&pool, &run, at, &call, &json!({}), false)
                .await
                .unwrap();
        }
        let calls = [order()];
        assert!(matches!(
            reserve_batch(&pool, &run, end, &calls).await,
            Err(Error::Budget)
        ));
        reserve_batch(&pool, &run, end, &[]).await.unwrap();
        reserve_batch(&pool, &run, end, &[]).await.unwrap();
        assert!(matches!(
            reserve_batch(&pool, &run, end, &calls).await,
            Err(Error::Conflict("TOOL_PLAN_CHANGED"))
        ));
        assert!(matches!(
            reserve_batch(&pool, &run, end + 1, &[]).await,
            Err(Error::Budget)
        ));
        let counts: (i32, i64, i64, i64) = sqlx::query_as("select tool_attempts,
            (select count(*) from agent_tool_batch where run_id=$1),
            (select count(*) from agent_tool_call where run_id=$1),
            (select count(*) from agent_event where run_id=$1 and kind='tool_status') from agent_run where id=$1")
            .bind(run.id).fetch_one(&pool).await.unwrap();
        assert_eq!(counts, (LIMIT as i32, LIMIT + 1, LIMIT, LIMIT));
    }

    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires an isolated local PostgreSQL instance with database creation enabled"]
    async fn older_runs_keep_their_original_end_of_plan_contract(pool: PgPool) {
        let run = queued_with_contract(&pool, 0, db::BATCH_END_CONTRACT - 1).await;
        reserve_batch(&pool, &run, BUSINESS, &[]).await.unwrap();
        reserve_batch(&pool, &run, BUSINESS, &[order()])
            .await
            .unwrap();
        assert!(matches!(
            reserve_batch(&pool, &run, BUSINESS, &[]).await,
            Err(Error::Conflict("TOOL_PLAN_CHANGED"))
        ));
    }
}
