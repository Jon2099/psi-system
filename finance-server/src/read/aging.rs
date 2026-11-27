use super::*;

pub(crate) async fn aging(
    app: &App,
    conn: &mut PgConnection,
    actor: &Actor,
    mut params: Params,
) -> Result<Value> {
    actor.require(READERS)?;
    let cutoff: Option<DateTime<Utc>> = take(&mut params, "as_of")?;
    let limit = limit(&mut params)?;
    let cursor = params.remove("cursor");
    let partner: Option<Uuid> = take(&mut params, "partner_id")?;
    let book = params.remove("book");
    let currency = params.remove("currency");
    let direction = params.remove("direction");
    for (key, value) in [
        ("book", &book),
        ("currency", &currency),
        ("direction", &direction),
    ] {
        if let Some(value) = value {
            Resource::Open.field(key, value)?;
        }
    }
    if !params.is_empty() {
        return Err(Error::bad("INVALID_FILTER"));
    }

    let (read_at, day): (DateTime<Utc>, NaiveDate) = sqlx::query_as(
        "SELECT transaction_timestamp(),(coalesce($1::timestamptz-interval '1 microsecond',transaction_timestamp()) AT TIME ZONE 'Asia/Shanghai')::date")
        .bind(cutoff).fetch_one(&mut *conn).await?;
    let snapshot: Option<Uuid> = if let Some(at) = cutoff {
        if at > read_at {
            return Err(Error::invalid("INVALID_CUTOFF"));
        }
        Some(
            sqlx::query_scalar(
                "SELECT snapshot_id FROM finance_snapshot WHERE org_id=$1 AND cutoff=$2",
            )
            .bind(actor.org)
            .bind(at)
            .fetch_optional(&mut *conn)
            .await?
            .ok_or_else(|| Error::invalid("HISTORY_NOT_COVERED"))?,
        )
    } else {
        None
    };
    let scope = json!([
        "aging", actor.org, actor.id, partner, book, currency, direction, day, cutoff, snapshot
    ]);
    let after: Option<String> = decode(app, &scope, cursor)?;
    let mut rows: Vec<(String, Value)> = sqlx::query_as(include_str!("aging.sql"))
        .bind(actor.org)
        .bind(snapshot)
        .bind(partner)
        .bind(book)
        .bind(currency)
        .bind(direction)
        .bind(day)
        .bind(after)
        .bind(limit + 1)
        .fetch_all(conn)
        .await?;
    let more = rows.len() > limit as usize;
    rows.truncate(limit as usize);
    let next = rows
        .last()
        .filter(|_| more)
        .map(|(key, _)| encode(app, scope, key.clone()));
    let mut result = json!({"items": rows.into_iter().map(|(_,row)|row).collect::<Vec<_>>(), "next_cursor":next,
        "mode": if snapshot.is_some(){"historical"}else{"realtime"}, "report_date":day, "timezone":"Asia/Shanghai","read_at":read_at});
    if let Some(id) = snapshot {
        result["cutoff"] = json!(cutoff);
        result["snapshot_id"] = json!(id);
    }
    Ok(result)
}
