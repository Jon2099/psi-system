mod alert;
mod catalog;
mod count;
mod cursor;
mod inspection;
mod inventory;
mod loss;
mod lot;
pub mod mcp;
mod members;
mod opening;
mod platform;
mod purchase;
mod recall;
mod receipt;
mod report;
mod returns;
mod reversal;
mod sales;
mod shipment;
mod trace_export;
mod trade;
mod transfer;

use axum::{
    Extension, Json, Router,
    extract::{Path, Query, Request, State, rejection::QueryRejection},
    http::{HeaderMap, HeaderValue, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use chrono::Utc;
use psi_grpc::{Accounts, AuthError, User};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{FromRow, PgPool, Postgres, Transaction};
use std::sync::Arc;
use uuid::Uuid;

#[derive(Clone)]
struct App {
    db: PgPool,
    accounts: Accounts,
    cursor_key: Arc<[u8]>,
    clock: psi_clock::Clock,
    trace_storage: Option<psi_application::trace_export::storage::Store>,
}

impl App {
    fn new(
        db: PgPool,
        accounts: Accounts,
        cursor_key: Vec<u8>,
        clock: psi_clock::Clock,
    ) -> anyhow::Result<Self> {
        anyhow::ensure!(
            cursor_key.len() >= 32,
            "cursor key must contain at least 32 bytes"
        );
        Ok(App {
            db,
            accounts,
            cursor_key: cursor_key.into(),
            clock,
            trace_storage: psi_application::trace_export::storage::load()?,
        })
    }
}

pub fn router(db: PgPool, accounts: Accounts, cursor_key: Vec<u8>) -> anyhow::Result<Router> {
    router_with_metrics(
        db,
        accounts,
        cursor_key,
        psi_observability::HttpMetrics::default(),
        psi_clock::Clock::default(),
    )
}
pub fn router_with_metrics(
    db: PgPool,
    accounts: Accounts,
    cursor_key: Vec<u8>,
    metrics: psi_observability::HttpMetrics,
    clock: psi_clock::Clock,
) -> anyhow::Result<Router> {
    let app = App::new(db, accounts, cursor_key, clock)?;
    let catalog = |resource, mode| {
        Router::new()
            .route("/", get(catalog::list).post(catalog::create))
            .route("/{id}", get(catalog::detail))
            .layer(Extension(resource))
            .layer(Extension(mode))
    };
    let return_routes = |kind| {
        Router::new()
            .route("/", get(receipt::list).post(returns::create))
            .route("/{id}", get(receipt::detail))
            .route("/{id}/post", post(returns::post))
            .layer(Extension(receipt::Kind::Return(kind)))
            .layer(Extension(kind))
    };
    use psi_application::count::Action as Count;
    let count_step = |action| post(count::transition).layer(Extension(action));
    use psi_application::loss::Action as Loss;
    let loss_step = |action| post(loss::transition).layer(Extension(action));
    use psi_application::order::{Action as OrderAction, Kind as Order};
    let order_step = |kind, action| post(purchase::change).layer(Extension((kind, action)));
    use psi_application::transfer::Action as Transfer;
    let transfer_step = |a| post(transfer::settle).layer(Extension(a));
    use psi_application::report::Kind as Report;
    let report_routes = |kind, create| {
        Router::new()
            .route("/", create)
            .route("/{id}", get(report::detail))
            .route("/{id}/evidence", get(report::evidence))
            .layer(Extension(kind))
    };
    use psi_application::reversal::Action as Reversal;
    let reversal_step = |action| post(reversal::transition).layer(Extension(action));
    use psi_application::alert::Action as Alert;
    let private = Router::new()
        .route(
            "/alerts",
            get(alert::list).layer(Extension(alert::Feed::Alerts)),
        )
        .route(
            "/notifications",
            get(alert::list).layer(Extension(alert::Feed::Inbox)),
        )
        .route(
            "/alerts/{id}/ack",
            post(alert::change).layer(Extension(Alert::Ack)),
        )
        .route(
            "/alerts/{id}/resolve",
            post(alert::change).layer(Extension(Alert::Resolve)),
        )
        .route("/trade-postings/{id}", get(trade::detail))
        .route("/trade-postings/{id}/retry", post(trade::retry))
        .route("/reversals", post(reversal::create))
        .route("/reversals/{id}", get(reversal::detail))
        .route("/reversals/{id}/submit", reversal_step(Reversal::Submit))
        .route("/reversals/{id}/reject", reversal_step(Reversal::Reject))
        .route("/reversals/{id}/approve", reversal_step(Reversal::Approve))
        .route("/reversals/{id}/cancel", reversal_step(Reversal::Cancel))
        .route("/reversals/{id}/post", reversal_step(Reversal::Post))
        .nest(
            "/reports/inventory-period",
            report_routes(Report::Inventory, post(report::create)),
        )
        .nest(
            "/reports/sales-contribution",
            report_routes(Report::Sales, post(report::sales)),
        )
        .route(
            "/transfers",
            get(receipt::list)
                .post(transfer::create)
                .layer(Extension(receipt::Kind::Transfer)),
        )
        .route(
            "/transfers/{id}",
            get(receipt::detail).layer(Extension(receipt::Kind::Transfer)),
        )
        .route(
            "/transfers/{id}/dispatch",
            post(transfer::change)
                .layer(Extension(psi_application::transfer::DraftAction::Dispatch)),
        )
        .route(
            "/transfers/{id}/cancel",
            post(transfer::change).layer(Extension(psi_application::transfer::DraftAction::Cancel)),
        )
        .route("/transfers/{id}/receive", transfer_step(Transfer::Receive))
        .route(
            "/transfers/{id}/send-back",
            transfer_step(Transfer::SendBack),
        )
        .route("/transfers/{id}/losses", transfer_step(Transfer::Loss))
        .route(
            "/purchase-orders/{id}/cancel",
            order_step(Order::Purchase, OrderAction::Cancel),
        )
        .route(
            "/purchase-orders/{id}/close-remainder",
            order_step(Order::Purchase, OrderAction::CloseRemainder),
        )
        .route(
            "/purchase-orders/{id}/reopen",
            order_step(Order::Purchase, OrderAction::Reopen),
        )
        .route(
            "/sales-orders/{id}/cancel",
            order_step(Order::Sales, OrderAction::Cancel),
        )
        .route(
            "/sales-orders/{id}/close-remainder",
            order_step(Order::Sales, OrderAction::CloseRemainder),
        )
        .route(
            "/sales-orders/{id}/reopen",
            order_step(Order::Sales, OrderAction::Reopen),
        )
        .route(
            "/counts",
            get(receipt::list)
                .post(count::create)
                .layer(Extension(receipt::Kind::Count)),
        )
        .route(
            "/counts/{id}",
            get(receipt::detail).layer(Extension(receipt::Kind::Count)),
        )
        .route("/counts/{id}/results", axum::routing::put(count::record))
        .route("/counts/{id}/discoveries", post(count::discover))
        .route("/counts/{id}/freeze", count_step(Count::Freeze))
        .route("/counts/{id}/submit", count_step(Count::Submit))
        .route("/counts/{id}/approve", count_step(Count::Approve))
        .route("/counts/{id}/reject", count_step(Count::Reject))
        .route(
            "/counts/{id}/withdraw-approval",
            count_step(Count::Withdraw),
        )
        .route("/counts/{id}/post", count_step(Count::Post))
        .route("/counts/{id}/confirm", count_step(Count::Confirm))
        .route("/counts/{id}/cancel", count_step(Count::Cancel))
        .route(
            "/losses",
            get(receipt::list)
                .post(loss::create)
                .layer(Extension(receipt::Kind::Loss)),
        )
        .route(
            "/losses/{id}",
            get(receipt::detail)
                .put(loss::edit)
                .layer(Extension(receipt::Kind::Loss)),
        )
        .route("/losses/{id}/submit", loss_step(Loss::Submit))
        .route("/losses/{id}/approve", loss_step(Loss::Approve))
        .route("/losses/{id}/reject", loss_step(Loss::Reject))
        .route(
            "/losses/{id}/withdraw-approval",
            loss_step(Loss::WithdrawApproval),
        )
        .route("/losses/{id}/cancel", loss_step(Loss::Cancel))
        .route("/losses/{id}/post", loss_step(Loss::Post))
        .route("/unidentified-returns", post(returns::register))
        .route("/unidentified-returns/{id}", get(returns::custody_detail))
        .route("/unidentified-returns/{id}/claim", post(returns::claim))
        .nest(
            "/sales-returns",
            return_routes(psi_application::returns::Kind::Sales),
        )
        .nest(
            "/purchase-returns",
            return_routes(psi_application::returns::Kind::Purchase),
        )
        .nest(
            "/skus",
            catalog(catalog::Resource::Skus, catalog::Mode::Business),
        )
        .nest(
            "/partners",
            catalog(catalog::Resource::Partners, catalog::Mode::Business),
        )
        .nest(
            "/catalog/skus",
            catalog::management(catalog::Resource::Skus),
        )
        .nest(
            "/catalog/partners",
            catalog::management(catalog::Resource::Partners),
        )
        .nest(
            "/catalog/warehouses",
            catalog::management(catalog::Resource::Warehouses),
        )
        .route(
            "/skus/{id}/tracking-policy",
            axum::routing::put(catalog::tracking),
        )
        .route("/opening-imports", post(opening::create))
        .route("/opening-imports/{id}", get(opening::detail))
        .route("/opening-imports/{id}/rows", get(opening::rows))
        .route(
            "/opening-imports/{id}/validate",
            post(opening::transition).layer(Extension(psi_application::opening::Action::Validate)),
        )
        .route(
            "/opening-imports/{id}/approve",
            post(opening::transition).layer(Extension(psi_application::opening::Action::Approve)),
        )
        .route(
            "/opening-imports/{id}/post",
            post(opening::transition).layer(Extension(psi_application::opening::Action::Post)),
        )
        .route(
            "/opening-imports/{id}/cancel",
            post(opening::transition).layer(Extension(psi_application::opening::Action::Cancel)),
        )
        .route("/me/organizations", get(organizations))
        .route("/me/access", get(members::access))
        .route("/members", get(members::list).post(members::create))
        .route("/members/grant-options", get(members::options))
        .route("/members/{id}", get(members::detail))
        .route(
            "/members/{id}/roles",
            axum::routing::put(members::change_roles),
        )
        .route(
            "/members/{id}/warehouse-grants",
            axum::routing::put(members::change_warehouses),
        )
        .route(
            "/members/{id}/status",
            axum::routing::put(members::change_flag).layer(Extension(members::Flag::Status)),
        )
        .route(
            "/members/{id}/cost-access",
            axum::routing::put(members::change_flag).layer(Extension(members::Flag::Cost)),
        )
        .route(
            "/purchase-orders",
            get(purchase::list)
                .layer(Extension(purchase::OrderKind::Purchase))
                .post(purchase::create),
        )
        .route(
            "/purchase-orders/{id}",
            get(purchase::detail).layer(Extension(purchase::OrderKind::Purchase)),
        )
        .route("/purchase-orders/{id}/confirm", post(purchase::confirm))
        .route(
            "/sales-orders",
            get(purchase::list)
                .layer(Extension(purchase::OrderKind::Sales))
                .post(sales::create),
        )
        .route(
            "/sales-orders/{id}",
            get(purchase::detail).layer(Extension(purchase::OrderKind::Sales)),
        )
        .route("/sales-orders/{id}/confirm", post(sales::confirm))
        .route("/sales-orders/{id}/reserve", post(sales::reserve))
        .route("/reservations/{id}/release", post(sales::release))
        .route("/reservations/{id}/reallocate", post(sales::reallocate))
        .route(
            "/receipts",
            get(receipt::list)
                .layer(Extension(receipt::Kind::Receipt))
                .post(receipt::create),
        )
        .route(
            "/receipts/{id}",
            get(receipt::detail).layer(Extension(receipt::Kind::Receipt)),
        )
        .route(
            "/shipments",
            get(receipt::list)
                .layer(Extension(receipt::Kind::Shipment))
                .post(shipment::create),
        )
        .route(
            "/shipments/{id}",
            get(receipt::detail).layer(Extension(receipt::Kind::Shipment)),
        )
        .route("/shipments/{id}/post", post(shipment::post))
        .route("/receipts/{id}/post", post(receipt::post))
        .route(
            "/inspections",
            get(inspection::list).post(inspection::create),
        )
        .route(
            "/inspections/{id}",
            get(inspection::detail).put(inspection::edit),
        )
        .route(
            "/inspections/{id}/approve",
            post(inspection::transition)
                .layer(Extension(psi_application::inspection::Action::Approve)),
        )
        .route(
            "/inspections/{id}/post",
            post(inspection::transition)
                .layer(Extension(psi_application::inspection::Action::Post)),
        )
        .route("/lots", get(lot::list))
        .route("/lots/{id}/verify-dates", post(lot::verify_dates))
        .route(
            "/lots/{id}/trace",
            get(lot::trace).layer(Extension(lot::TraceKind::Lot)),
        )
        .route(
            "/serials/{id}/trace",
            get(lot::trace).layer(Extension(lot::TraceKind::Serial)),
        )
        .route("/lots/{id}/trace-exports", post(trace_export::create))
        .route("/trace-exports/{id}", get(trace_export::status))
        .route("/trace-exports/{id}/download", post(trace_export::download))
        .route("/recalls", get(recall::list).post(recall::create))
        .route("/recalls/{id}", get(recall::detail))
        .route("/recalls/{id}/shipments", get(recall::shipments))
        .route("/recalls/{id}/activate", post(recall::activate))
        .route("/recalls/{id}/dispositions", post(recall::dispose))
        .route(
            "/recalls/{id}/notifications/{line}",
            axum::routing::put(recall::notify),
        )
        .route(
            "/recalls/{id}/reviews",
            get(recall::reviews).post(recall::request_review),
        )
        .route("/recalls/{id}/reviews/{review}", get(recall::review))
        .route(
            "/recalls/{id}/reviews/{review}/decision",
            post(recall::decide),
        )
        .route(
            "/inventory/balances",
            get(inventory::list).layer(Extension(inventory::Resource::Balances)),
        )
        .route(
            "/inventory/entries",
            get(inventory::list).layer(Extension(inventory::Resource::Entries)),
        )
        .route(
            "/lots/expiring",
            get(inventory::list).layer(Extension(inventory::Resource::Expiring)),
        )
        .route("/warehouses", get(warehouses))
        .route("/warehouses/{id}", get(warehouse))
        .route_layer(middleware::from_fn_with_state(app.clone(), authenticate));
    Ok(Router::new()
        .nest("/api/v1", private)
        .merge(platform::routes(&app))
        .route("/health/live", get(|| async { StatusCode::NO_CONTENT }))
        .route("/health/ready", get(ready))
        .layer(middleware::from_fn_with_state(metrics, trace_request))
        .with_state(app))
}

#[derive(Debug, Clone)]
enum Error {
    Frozen,
    ReceiptFrozen(Vec<Uuid>),
    Insufficient,
    ReservationMismatch,
    LotRecalled(Uuid, Uuid),
    LotExpired(Uuid, Uuid),
    SerialConflict,
    InspectionQtyExceeded,
    InspectionTimeInFuture,
    ReturnExceeded,
    AlreadyReversed(Option<Uuid>),
    ReversalDependency(serde_json::Value),
    RecallIncomplete,
    RecallEvidenceChanged,
    Conflict,
    MemberExists,
    MemberVersion(i64),
    Version,
    State,
    CatalogCodeDuplicate,
    CatalogStructureLocked,
    WarehouseInUse,
    WarehouseTimezoneInvalid,
    Semantic,
    Invalid,
    ReportExpired,
    CommandReceiptExpired,
    TraceExportExpired,
    RateLimited,
    ReportRange,
    Unauthenticated,
    Denied,
    Hidden,
    WarehouseScopeUnavailable,
    Expired,
    Unavailable,
    ClockUntrusted,
}
impl Error {
    fn details(&self) -> (StatusCode, &'static str, &'static str) {
        match self {
            Self::CatalogCodeDuplicate => (
                StatusCode::CONFLICT,
                "CATALOG_CODE_DUPLICATE",
                "档案编码已存在",
            ),
            Self::CatalogStructureLocked => (
                StatusCode::CONFLICT,
                "CATALOG_STRUCTURE_LOCKED",
                "档案已经用于业务，相关规则已锁定",
            ),
            Self::WarehouseInUse => (
                StatusCode::CONFLICT,
                "WAREHOUSE_IN_USE",
                "仓库有库存或未完成的作业",
            ),
            Self::WarehouseTimezoneInvalid => (
                StatusCode::UNPROCESSABLE_ENTITY,
                "WAREHOUSE_TIMEZONE_INVALID",
                "仓库时区无效",
            ),
            Self::ReportRange => (
                StatusCode::BAD_REQUEST,
                "REPORT_RANGE_TOO_LARGE",
                "请拆分查询时间或对象范围",
            ),
            Self::CommandReceiptExpired => (
                StatusCode::GONE,
                "COMMAND_RECEIPT_EXPIRED",
                "原命令回执已过保留期，请核对业务结果",
            ),
            Self::ReportExpired => (
                StatusCode::GONE,
                "REPORT_EXPIRED",
                "报表快照已过期，请重新生成",
            ),
            Self::TraceExportExpired => (
                StatusCode::GONE,
                "TRACE_EXPORT_EXPIRED",
                "追溯导出已过期，请重新生成",
            ),
            Self::RateLimited => (
                StatusCode::TOO_MANY_REQUESTS,
                "RATE_LIMITED",
                "已达到追溯导出频率上限",
            ),
            Self::Insufficient => (
                StatusCode::CONFLICT,
                "STOCK_INSUFFICIENT",
                "订单待配量或可用库存不足",
            ),
            Self::ReservationMismatch => (
                StatusCode::CONFLICT,
                "RESERVATION_MISMATCH",
                "实际拣货与预留不符",
            ),
            Self::LotRecalled(..) => (StatusCode::CONFLICT, "LOT_RECALLED", "批次已被召回"),
            Self::LotExpired(..) => (StatusCode::CONFLICT, "LOT_EXPIRED", "批次不满足交付效期"),
            Self::Frozen | Self::ReceiptFrozen(_) => {
                (StatusCode::CONFLICT, "COUNT_FROZEN", "盘点期间库存已冻结")
            }
            Self::RecallIncomplete => (
                StatusCode::CONFLICT,
                "RECALL_INCOMPLETE",
                "召回通知、未追回原因或退回凭证尚未核对齐全",
            ),
            Self::RecallEvidenceChanged => (
                StatusCode::CONFLICT,
                "RECALL_EVIDENCE_CHANGED",
                "召回核对数据已变化，请重新提交审批",
            ),
            Self::ReversalDependency(_) => (
                StatusCode::CONFLICT,
                "REVERSAL_DEPENDENCY",
                "请先处理关联的后续单据",
            ),
            Self::AlreadyReversed(_) => (StatusCode::CONFLICT, "ALREADY_REVERSED", "原单已被冲销"),
            Self::ReturnExceeded => (
                StatusCode::CONFLICT,
                "RETURN_QTY_EXCEEDED",
                "退货数量超过来源行可退余量",
            ),
            Self::InspectionTimeInFuture => (
                StatusCode::UNPROCESSABLE_ENTITY,
                "INSPECTION_TIME_IN_FUTURE",
                "质检时间不能晚于当前时间",
            ),
            Self::InspectionQtyExceeded => (
                StatusCode::CONFLICT,
                "INSPECTION_QTY_EXCEEDED",
                "质检数量超过来源行待处置余量",
            ),
            Self::SerialConflict => (
                StatusCode::CONFLICT,
                "STATE_CONFLICT",
                "序列号已收货或重复扫描",
            ),
            Self::MemberExists => (
                StatusCode::CONFLICT,
                "MEMBER_ALREADY_EXISTS",
                "该账号已绑定本企业成员",
            ),
            Self::MemberVersion(_) => (StatusCode::CONFLICT, "VERSION_CONFLICT", "成员版本已变化"),
            Self::Conflict => (
                StatusCode::CONFLICT,
                "IDEMPOTENCY_CONFLICT",
                "幂等键已用于其他请求",
            ),
            Self::Version => (StatusCode::CONFLICT, "VERSION_CONFLICT", "单据版本已变化"),
            Self::State => (
                StatusCode::CONFLICT,
                "STATE_CONFLICT",
                "当前单据状态不允许此操作",
            ),
            Self::Semantic => (
                StatusCode::UNPROCESSABLE_ENTITY,
                "INVALID_ARGUMENT",
                "单据内容不符合业务规则",
            ),
            Self::Invalid => (StatusCode::BAD_REQUEST, "INVALID_ARGUMENT", "请求参数无效"),
            Self::Unauthenticated => (
                StatusCode::UNAUTHORIZED,
                "UNAUTHENTICATED",
                "需要有效的进销存访问令牌",
            ),
            Self::Denied => (
                StatusCode::FORBIDDEN,
                "PERMISSION_DENIED",
                "没有所需的企业或岗位权限",
            ),
            Self::Hidden => (
                StatusCode::NOT_FOUND,
                "RESOURCE_NOT_VISIBLE",
                "未找到可见的资源",
            ),
            Self::WarehouseScopeUnavailable => (
                StatusCode::NOT_FOUND,
                "WAREHOUSE_SCOPE_UNAVAILABLE",
                "当前权限下无法核对所选仓库",
            ),
            Self::Expired => (StatusCode::GONE, "CURSOR_EXPIRED", "分页游标已过期"),
            Self::ClockUntrusted => (
                StatusCode::SERVICE_UNAVAILABLE,
                "CLOCK_UNTRUSTED",
                "服务正在核实时钟同步状态",
            ),
            Self::Unavailable => (
                StatusCode::SERVICE_UNAVAILABLE,
                "SOURCE_UNAVAILABLE",
                "依赖服务暂不可用",
            ),
        }
    }
}
impl IntoResponse for Error {
    fn into_response(self) -> Response {
        (self.details().0, Extension(self)).into_response()
    }
}
impl From<sqlx::Error> for Error {
    fn from(err: sqlx::Error) -> Self {
        tracing::error!(error=%err,"business database request failed");
        Self::Unavailable
    }
}
#[derive(Clone)]
struct RequestIds {
    id: String,
    correlation: Option<String>,
}

async fn trace_request(
    State(metrics): State<psi_observability::HttpMetrics>,
    mut req: Request,
    next: Next,
) -> Response {
    let started = std::time::Instant::now();
    let route = req
        .extensions()
        .get::<axum::extract::MatchedPath>()
        .cloned();
    let method = req.method().clone();
    let req_id = Uuid::now_v7().to_string();
    let correlation = ["x-correlation-id", "x-request-id"]
        .iter()
        .find_map(|header| {
            req.headers()
                .get(*header)
                .and_then(|value| value.to_str().ok())
                .filter(|id| {
                    !id.is_empty()
                        && id.len() <= 128
                        && id.bytes().all(|byte| byte.is_ascii_graphic())
                })
                .map(str::to_owned)
        });
    req.extensions_mut().insert(RequestIds {
        id: req_id.clone(),
        correlation: correlation.clone(),
    });
    let mut res = next.run(req).await;
    if let Some(error) = res.extensions().get::<Error>().cloned() {
        let (status, code, message) = error.details();
        let mut body = json!({"code":code,"message":message,"request_id":req_id,"retryable":matches!(status, StatusCode::SERVICE_UNAVAILABLE | StatusCode::TOO_MANY_REQUESTS)});
        if let Error::AlreadyReversed(Some(id)) = error {
            body["details"] = json!({"reversal_id": id});
        }
        if let Error::LotExpired(line, lot) | Error::LotRecalled(line, lot) = error {
            body["details"] = json!({"line_id": line, "lot_id": lot});
        }
        if let Error::ReceiptFrozen(ref lines) = error {
            body["details"] = json!({"affected_line_ids": lines});
        }
        if let Error::ReversalDependency(ref blockers) = error {
            body["details"] = blockers.clone();
        }
        if let Error::MemberVersion(version) = error {
            body["details"] = json!({"current_version":version});
        }
        if let Some(id) = &correlation {
            body["correlation_id"] = json!(id);
        }
        res = (status, Json(body)).into_response();
    }
    res.headers_mut().insert(
        "x-request-id",
        HeaderValue::from_str(&req_id).expect("validated header"),
    );
    let elapsed = started.elapsed();
    if let Some(route) = &route {
        metrics.record(
            route.as_str(),
            method.as_str(),
            res.status().as_u16(),
            elapsed,
        );
    }
    tracing::info!(
        request_id=%req_id,correlation_id=%correlation.as_deref().unwrap_or(&req_id),
        route=route.as_ref().map(|path|path.as_str()),status=%res.status(),elapsed_ms=%elapsed.as_millis(),
        "request completed"
    );
    res
}

async fn ready(State(app): State<App>) -> Result<StatusCode, Error> {
    if !app.clock.healthy() {
        return Err(Error::ClockUntrusted);
    }
    let writable: bool = sqlx::query_scalar(
        "SELECT NOT pg_is_in_recovery() AND current_setting('transaction_read_only')='off'
            AND coalesce(has_table_privilege(to_regclass('public.organization'),'select'),false)",
    )
    .fetch_one(&app.db)
    .await?;
    if !writable {
        return Err(Error::Unavailable);
    }
    Ok(StatusCode::NO_CONTENT)
}
async fn authenticate(
    State(app): State<App>,
    mut req: Request,
    next: Next,
) -> Result<Response, Error> {
    if !app.clock.healthy() {
        return Err(Error::ClockUntrusted);
    }
    let token = req
        .headers()
        .get("authorization")
        .and_then(|s| s.to_str().ok())
        .and_then(|s| s.strip_prefix("Bearer "))
        .ok_or(Error::Unauthenticated)?;
    let user = app
        .accounts
        .verify(token, true)
        .await
        .map_err(|e| match e {
            AuthError::Invalid => Error::Unauthenticated,
            AuthError::Unavailable => Error::Unavailable,
        })?;
    if !app.clock.healthy() {
        return Err(Error::ClockUntrusted);
    }
    req.extensions_mut().insert(Arc::new(user));
    Ok(next.run(req).await)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Page {
    limit: Option<i64>,
    cursor: Option<String>,
}
#[derive(Serialize, FromRow)]
struct Organization {
    org_id: Uuid,
    member_id: Uuid,
    name: String,
}

fn page_start(
    app: &App,
    user: &User,
    resource: &str,
    org: Option<Uuid>,
    page: Page,
) -> Result<(i64, Option<Uuid>, cursor::Scope), Error> {
    page_start_at(app, user, resource, org, page)
}
fn page_start_at<P: serde::de::DeserializeOwned>(
    app: &App,
    user: &User,
    resource: &str,
    org: Option<Uuid>,
    page: Page,
) -> Result<(i64, Option<P>, cursor::Scope), Error> {
    let limit = page.limit.unwrap_or(50);
    if !(1..=200).contains(&limit) {
        return Err(Error::Invalid);
    }
    let scope = cursor::Scope {
        resource: Sha256::digest(resource.as_bytes()).into(),
        issuer: user.iss.clone(),
        subject: user.sub,
        org,
        grants: None,
    };
    let after = page
        .cursor
        .as_deref()
        .map(|c| cursor::decode(&app.cursor_key, c, &scope))
        .transpose()?;
    Ok((limit, after, scope))
}
fn page_response<T: Serialize, P: Serialize>(
    app: &App,
    mut rows: Vec<T>,
    limit: i64,
    scope: cursor::Scope,
    id: impl Fn(&T) -> P,
) -> Json<Value> {
    let next = if rows.len() > limit as usize {
        rows.truncate(limit as usize);
        rows.last()
            .map(|r| cursor::encode(&app.cursor_key, scope, id(r)))
    } else {
        None
    };
    Json(json!({"items":rows,"next_cursor":next,"read_at":Utc::now()}))
}

async fn organizations(
    State(app): State<App>,
    Extension(user): Extension<Arc<User>>,
    query: Result<Query<Page>, QueryRejection>,
) -> Result<Json<Value>, Error> {
    let (limit, after, scope) = page_start(
        &app,
        &user,
        "me/organizations",
        user.org_id,
        query.map_err(|_| Error::Invalid)?.0,
    )?;
    let rows=sqlx::query_as::<_,Organization>(
        "SELECT m.org_id,m.id AS member_id,o.name FROM member m JOIN organization o ON o.id=m.org_id
         WHERE m.issuer=$1 AND m.subject=$2 AND m.enabled AND ($3::uuid IS NULL OR m.org_id=$3)
           AND ($4::uuid IS NULL OR m.org_id>$4) ORDER BY m.org_id LIMIT $5"
    ).bind(&user.iss).bind(user.sub.to_string()).bind(user.org_id).bind(after).bind(limit+1).fetch_all(&app.db).await?;
    Ok(page_response(&app, rows, limit, scope, |r| r.org_id))
}

fn selected_org(headers: &HeaderMap, user: &User) -> Result<Uuid, Error> {
    let org = headers
        .get("x-org-id")
        .and_then(|s| s.to_str().ok())
        .and_then(|s| Uuid::parse_str(s).ok())
        .ok_or(Error::Invalid)?;
    if user.org_id.is_some_and(|id| id != org) {
        return Err(Error::Denied);
    }
    Ok(org)
}
async fn catalog_reader<'a>(
    app: &'a App,
    user: &User,
    org: Uuid,
    allow_maintainer: bool,
) -> Result<(Transaction<'a, Postgres>, Uuid), Error> {
    let mut tx = app.db.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .execute(&mut *tx)
        .await?;
    let member=sqlx::query_scalar("SELECT m.id FROM member m WHERE m.issuer=$1 AND m.subject=$2 AND m.org_id=$3 AND m.enabled
        AND (EXISTS (SELECT 1 FROM member_role r WHERE r.org_id=m.org_id AND r.member_id=m.id AND r.role_code <> 'enterprise_admin') OR ($4 AND EXISTS(SELECT FROM member_capability c WHERE c.org_id=m.org_id AND c.member_id=m.id AND c.capability='catalog.manage')))")
        .bind(&user.iss).bind(user.sub.to_string()).bind(org).bind(allow_maintainer).fetch_optional(&mut *tx).await?.ok_or(Error::Denied)?;
    Ok((tx, member))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WarehouseFilter {
    q: Option<String>,
    enabled: Option<bool>,
    limit: Option<i64>,
    cursor: Option<String>,
}
#[derive(FromRow, Serialize)]
struct Warehouse {
    id: Uuid,
    code: String,
    name: String,
    enabled: bool,
    timezone: String,
}

async fn warehouses(
    State(app): State<App>,
    Extension(user): Extension<Arc<User>>,
    headers: HeaderMap,
    query: Result<Query<WarehouseFilter>, QueryRejection>,
) -> Result<Json<Value>, Error> {
    let org = selected_org(&headers, &user)?;
    let query = query.map_err(|_| Error::Invalid)?.0;
    let filter = query.q.as_deref().unwrap_or("").trim();
    let binding = json!(["warehouses", filter, query.enabled]).to_string();
    let (limit, after, scope) = page_start(
        &app,
        &user,
        &binding,
        Some(org),
        Page {
            limit: query.limit,
            cursor: query.cursor,
        },
    )?;
    let (mut tx, member) = catalog_reader(&app, &user, org, true).await?;
    let rows = sqlx::query_as::<_, Warehouse>(
        "SELECT w.id,w.code,w.name,w.enabled,w.timezone FROM warehouse w
        JOIN business_warehouse_grant g ON g.org_id=w.org_id AND g.warehouse_id=w.id
        WHERE w.org_id=$1 AND g.member_id=$2
        AND ($3::boolean IS NULL OR w.enabled=$3) AND ($4::uuid IS NULL OR w.id>$4)
        AND (strpos(lower(w.code),lower($5))>0 OR strpos(lower(w.name),lower($5))>0)
        ORDER BY w.id LIMIT $6",
    )
    .bind(org)
    .bind(member)
    .bind(query.enabled)
    .bind(after)
    .bind(filter)
    .bind(limit + 1)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(page_response(&app, rows, limit, scope, |r| r.id))
}

async fn warehouse(
    State(app): State<App>,
    Extension(user): Extension<Arc<User>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    axum::extract::RawQuery(query): axum::extract::RawQuery,
) -> Result<Json<Value>, Error> {
    if query.is_some_and(|q| !q.is_empty()) {
        return Err(Error::Invalid);
    }
    let org = selected_org(&headers, &user)?;
    let id = Uuid::parse_str(&id).map_err(|_| Error::Invalid)?;
    let (mut tx, member) = catalog_reader(&app, &user, org, true).await?;
    let row=sqlx::query_scalar::<_,Value>("SELECT jsonb_build_object('id',w.id,'code',w.code,'name',w.name,'enabled',w.enabled,'timezone',w.timezone,'kind',w.kind)
        FROM warehouse w JOIN business_warehouse_grant g ON g.org_id=w.org_id AND g.warehouse_id=w.id
        WHERE w.org_id=$1 AND w.id=$2 AND g.member_id=$3")
        .bind(org).bind(id).bind(member).fetch_optional(&mut *tx).await?.ok_or(Error::Hidden)?;
    tx.commit().await?;
    Ok(Json(row))
}
