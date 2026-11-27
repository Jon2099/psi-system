mod write;
use crate::command::{Error, Result};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::BTreeSet;
use uuid::Uuid;
pub use write::{Change, Create, create, update};

pub const ROLES: &[(&str, &str)] = &[
    ("enterprise_admin", "企业管理员"),
    ("purchaser", "采购员"),
    ("salesperson", "销售员"),
    ("warehouse_operator", "仓管员"),
    ("warehouse_supervisor", "仓储主管"),
    ("quality_inspector", "质检员"),
    ("quality_supervisor", "质控主管"),
];

#[derive(Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct Member {
    pub read_at: chrono::DateTime<Utc>,
    pub member_id: Uuid,
    pub issuer: String,
    pub subject: String,
    pub enabled: bool,
    pub cost_access: bool,
    pub version: i64,
    pub roles: Vec<String>,
    pub warehouse_ids: Vec<Uuid>,
    #[serde(default)]
    pub direct_capabilities: Vec<String>,
    #[serde(default)]
    pub disabled_warehouses: Vec<Uuid>,
    #[serde(default)]
    has_system_grant: bool,
}

impl Member {
    pub fn admin(&self) -> bool {
        self.roles.iter().any(|r| r == "enterprise_admin")
    }
    pub fn covers(&self, target: &Member) -> bool {
        !target.has_system_grant
            && target
                .warehouse_ids
                .iter()
                .all(|id| self.warehouse_ids.binary_search(id).is_ok())
    }
    fn can_restore(&self, target: &Member) -> bool {
        self.covers(target)
            && target.disabled_warehouses.is_empty()
            && (!target.cost_access || self.cost_access)
            && target
                .direct_capabilities
                .iter()
                .all(|c| self.direct_capabilities.contains(c))
    }
    pub fn access(&self, org: Uuid) -> Value {
        let mut capabilities = BTreeSet::new();
        for role in &self.roles {
            let actions: &[&str] = match role.as_str() {
                "enterprise_admin" => &["member.read", "member.manage"],
                "purchaser" => &[
                    "purchase.read",
                    "purchase.create",
                    "order.cancel",
                    "order.close_remainder",
                    "purchase.confirm",
                    "receipt.read",
                    "purchase_return.read",
                ],
                "salesperson" => &[
                    "sales.read",
                    "sales.create",
                    "order.cancel",
                    "order.close_remainder",
                    "sales.confirm",
                    "shipment.read",
                    "sales_return.read",
                    "reservation.allocate",
                    "reservation.release",
                    "reservation.reallocate",
                ],
                "warehouse_operator" => &[
                    "unidentified_return.read",
                    "unidentified_return.register",
                    "unidentified_return.claim",
                    "purchase_return.read",
                    "purchase.read",
                    "receipt.read",
                    "receipt.create",
                    "receipt.post",
                    "inspection.read",
                    "sales.read",
                    "shipment.read",
                    "sales_return.read",
                    "shipment.create",
                    "shipment.post",
                    "sales_return.create",
                    "sales_return.post",
                    "purchase_return.create",
                    "purchase_return.post",
                    "transfer.read",
                    "transfer.create",
                    "transfer.dispatch",
                    "transfer.cancel",
                    "transfer.loss",
                    "transfer.send_back",
                    "transfer.receive",
                    "loss.read",
                    "count.read",
                    "count.create",
                    "count.freeze",
                    "count.record",
                    "count.discover",
                    "count.submit",
                    "count.post",
                    "loss.create",
                    "loss.edit",
                    "loss.submit",
                    "loss.withdraw_approval",
                    "loss.cancel",
                    "loss.post",
                    "reversal.read",
                    "reversal.create",
                    "reversal.submit",
                    "reversal.post",
                    "trade.retry",
                    "reversal.cancel",
                    "count.freeze",
                ],
                "warehouse_supervisor" => &[
                    "order.reopen",
                    "unidentified_return.read",
                    "purchase_return.read",
                    "purchase.read",
                    "receipt.read",
                    "inspection.read",
                    "shipment.read",
                    "sales_return.read",
                    "sales.read",
                    "reservation.release",
                    "reservation.reallocate",
                    "loss.read",
                    "count.read",
                    "transfer.read",
                    "count.approve",
                    "count.reject",
                    "count.withdraw_approval",
                    "count.confirm",
                    "count.cancel",
                    "loss.approve",
                    "reversal.read",
                    "reversal.approve",
                    "reversal.reject",
                    "reversal.cancel",
                    "loss.reject",
                    "loss.withdraw_approval",
                    "count.approve",
                ],
                "quality_inspector" => &[
                    "sales_return.read",
                    "receipt.read",
                    "lot.verify_dates",
                    "inspection.read",
                    "inspection.create",
                    "recall.notify",
                    "recall.request_close",
                    "recall.request_release",
                    "recall.withdraw_review",
                    "inspection.edit",
                    "inspection.post",
                ],
                "quality_supervisor" => &[
                    "sales_return.read",
                    "receipt.read",
                    "inspection.read",
                    "inspection.approve",
                    "recall.create",
                    "recall.activate",
                    "recall.notify",
                    "recall.request_close",
                    "recall.request_release",
                    "recall.withdraw_review",
                    "recall.decide_review",
                    "recall.disposition",
                ],
                _ => &[],
            };
            capabilities.extend(actions.iter().copied());
            if role != "enterprise_admin" {
                capabilities.extend(["catalog.read", "inventory.read", "lot.trace", "recall.read"]);
            }
        }
        capabilities.extend(self.direct_capabilities.iter().map(String::as_str));
        if self
            .direct_capabilities
            .iter()
            .any(|c| c == "catalog.manage")
        {
            capabilities.insert("catalog.read");
        }
        json!({"org_id":org,"member_id":self.member_id,"roles":self.roles,"capabilities":capabilities,
            "warehouse_ids":self.warehouse_ids,"field_access":{"cost":self.cost_access,"recall_contact":capabilities.contains("recall.contact.read")},"read_at":Utc::now()})
    }
    pub fn can_remove_admin(&self, active_admins: i64) -> bool {
        !(self.enabled && self.admin() && active_admins <= 1)
    }
    pub fn detail(&self, actor: &Member, current: &Member, active_admins: i64) -> Value {
        let visible: Vec<_> = self
            .warehouse_ids
            .iter()
            .filter(|w| actor.warehouse_ids.binary_search(w).is_ok())
            .collect();
        let complete = !self.has_system_grant && visible.len() == self.warehouse_ids.len();
        let own = actor.member_id == current.member_id;
        let mut actions = Vec::new();
        if !own || current.roles.len() > 1 {
            actions.push("roles.replace");
        }
        if current.cost_access || (actor.cost_access && !own) {
            actions.push("cost.update");
        }
        if complete && actor.covers(current) {
            actions.push("warehouse_grants.replace");
        }
        if (current.enabled && current.can_remove_admin(active_admins))
            || (!current.enabled && !own && actor.can_restore(current))
        {
            actions.push("status.update");
        }
        json!({"member_id":self.member_id,"issuer":self.issuer,"subject":self.subject,"enabled":self.enabled,
            "version":self.version,"roles":self.roles,"warehouse_ids":visible,"warehouse_ids_complete":complete,
            "field_access":{"cost":self.cost_access},"allowed_actions":actions,"read_at":self.read_at})
    }
}
pub async fn list(
    db: &mut PgConnection,
    org: Uuid,
    id: Option<Uuid>,
    enabled: Option<bool>,
    role: Option<&str>,
    after: Option<Uuid>,
    limit: i64,
) -> Result<Vec<Member>> {
    Ok(sqlx::query_as(include_str!("state.sql"))
        .bind(org)
        .bind(id)
        .bind(enabled)
        .bind(role)
        .bind(after)
        .bind(limit)
        .fetch_all(db)
        .await?)
}
pub async fn get(db: &mut PgConnection, org: Uuid, id: Uuid) -> Result<Member> {
    list(db, org, Some(id), None, None, None, 1)
        .await?
        .pop()
        .ok_or(Error::Hidden)
}
pub async fn actor(
    db: &mut PgConnection,
    org: Uuid,
    issuer: &str,
    subject: Uuid,
    admin: bool,
) -> Result<Member> {
    let id: Uuid = sqlx::query_scalar(
        "SELECT id FROM member WHERE org_id=$1 AND issuer=$2 AND subject=$3 AND enabled",
    )
    .bind(org)
    .bind(issuer)
    .bind(subject.to_string())
    .fetch_optional(&mut *db)
    .await?
    .ok_or(Error::Denied)?;
    let member = get(db, org, id).await?;
    if !member.enabled || (admin && !member.admin()) {
        return Err(Error::Denied);
    }
    Ok(member)
}
pub async fn active_admins(db: &mut PgConnection, org: Uuid) -> Result<i64> {
    Ok(sqlx::query_scalar(
        "SELECT count(*) FROM member m JOIN member_role r ON (r.org_id,r.member_id)=(m.org_id,m.id)
        WHERE m.org_id=$1 AND m.enabled AND r.role_code='enterprise_admin'",
    )
    .bind(org)
    .fetch_one(db)
    .await?)
}
pub fn role_options(actor: &Member, target: Option<&Member>, admins: i64) -> Vec<Value> {
    ROLES
        .iter()
        .map(|(code, label)| {
            let has = target.is_some_and(|m| m.roles.iter().any(|r| r == code));
            let own = target.is_some_and(|m| m.member_id == actor.member_id);
            let can_add = !has
                && !own
                && (*code != "enterprise_admin" || target.is_none_or(|m| actor.can_restore(m)));
            let can_remove = has
                && target.is_some_and(|m| {
                    m.roles.len() > 1 && (*code != "enterprise_admin" || m.can_remove_admin(admins))
                });
            json!({"code":code,"label":label,"can_add":can_add,"can_remove":can_remove})
        })
        .collect()
}
