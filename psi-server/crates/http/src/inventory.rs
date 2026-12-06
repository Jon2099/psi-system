use super::{App, Error, Page, access::catalog_reader, page_response, page_start, selected_org};
use axum::{
    Extension, Json,
    extract::{Query, State, rejection::QueryRejection},
    http::HeaderMap,
};
use chrono::NaiveDate;
use psi_grpc::User;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::sync::Arc;
use uuid::Uuid;

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Resource {
    Balances,
    Entries,
    Expiring,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Filters {
    warehouse_id: Option<Uuid>,
    sku_id: Option<Uuid>,
    lot_id: Option<Uuid>,
    serial_id: Option<Uuid>,
    bucket_id: Option<Uuid>,
    customer_id: Option<Uuid>,
    sales_order_id: Option<Uuid>,
    supplier_id: Option<Uuid>,
    purchase_order_id: Option<Uuid>,
    quality: Option<String>,
    cutoff: Option<NaiveDate>,
    limit: Option<i64>,
    cursor: Option<String>,
}
#[derive(sqlx::FromRow, Serialize)]
struct Row {
    id: Uuid,
    #[serde(flatten)]
    item: Value,
}
pub(super) async fn list(
    State(app): State<App>,
    Extension(resource): Extension<Resource>,
    Extension(user): Extension<Arc<User>>,
    headers: HeaderMap,
    query: Result<Query<Filters>, QueryRejection>,
) -> Result<Json<Value>, Error> {
    let org = selected_org(&headers, &user)?;
    let f = query.map_err(|_| Error::Invalid)?.0;
    let sources = [
        f.customer_id,
        f.sales_order_id,
        f.supplier_id,
        f.purchase_order_id,
    ];
    let by_source = sources.iter().any(Option::is_some);
    if (by_source && resource != Resource::Entries)
        || (f.lot_id.is_some() && f.serial_id.is_some())
        || (resource == Resource::Expiring && f.serial_id.is_some())
        || f.quality
            .as_deref()
            .is_some_and(|q| !matches!(q, "qualified" | "pending" | "quarantined"))
    {
        return Err(Error::Invalid);
    }
    let mut binding = json!([
        "inventory",
        resource,
        f.warehouse_id,
        f.sku_id,
        f.lot_id,
        f.serial_id,
        f.bucket_id,
        f.quality,
        f.cutoff
    ]);
    if by_source {
        binding = json!([binding, sources]);
    }
    let (limit, after, scope) = page_start(
        &app,
        &user,
        &binding.to_string(),
        Some(org),
        Page {
            limit: f.limit,
            cursor: f.cursor,
        },
    )?;
    let (mut tx, member) = catalog_reader(&app, &user, org, false).await?;
    let sql = if resource == Resource::Entries {
        include_str!("../sql/entries.sql")
    } else {
        include_str!("../sql/balances.sql")
    };
    let query = sqlx::query_as::<_, Row>(sql)
        .bind(org)
        .bind(member)
        .bind(f.warehouse_id)
        .bind(f.sku_id)
        .bind(f.lot_id)
        .bind(f.serial_id)
        .bind(f.bucket_id)
        .bind(f.quality)
        .bind(f.cutoff)
        .bind(after)
        .bind(limit + 1);
    let query = if resource == Resource::Entries {
        query
            .bind(f.customer_id)
            .bind(f.sales_order_id)
            .bind(f.supplier_id)
            .bind(f.purchase_order_id)
    } else {
        query.bind(resource == Resource::Expiring)
    };
    let rows = query.fetch_all(&mut *tx).await?;
    tx.commit().await?;
    Ok(page_response(&app, rows, limit, scope, |r| r.id))
}
