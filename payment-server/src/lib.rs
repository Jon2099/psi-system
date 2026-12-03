//! Synchronous simulated payment adapter hosted in the isolated finance database.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::{PgConnection, Row};
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Collection,
    Payout,
    Refund,
}

impl Kind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Collection => "collection",
            Self::Payout => "payout",
            Self::Refund => "refund",
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Command {
    pub org_id: Uuid,
    pub instruction_id: Uuid,
    pub merchant_id: Uuid,
    pub partner_id: Uuid,
    pub kind: Kind,
    pub currency: String,
    pub amount_minor: i64,
    pub counterparty_ref: String,
    pub payee_snapshot: Option<serde_json::Value>,
    pub original_payment_id: Option<Uuid>,
    pub refund_reason: Option<String>,
}

impl Command {
    pub fn request_hash(&self) -> Vec<u8> {
        // The typed command and JSON map order are stable between retries.
        Sha256::digest(serde_json::to_vec(self).expect("command is JSON serializable")).to_vec()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Receipt {
    pub operation_id: Uuid,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub payment_id: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub refund_id: Option<Uuid>,
    pub status: &'static str,
    pub simulated: bool,
}

impl Receipt {
    fn success(command: &Command) -> Self {
        let refund = command.kind == Kind::Refund;
        Self {
            operation_id: command.instruction_id,
            payment_id: (!refund).then_some(command.instruction_id),
            refund_id: refund.then_some(command.instruction_id),
            status: "succeeded",
            simulated: true,
        }
    }
}

#[derive(Debug)]
pub enum Error {
    Disabled,
    InvalidCommand,
    IdempotencyConflict,
    RefundUnavailable,
    Database(sqlx::Error),
}

impl From<sqlx::Error> for Error {
    fn from(error: sqlx::Error) -> Self {
        Self::Database(error)
    }
}

/// Submit using the host's active database transaction. A successful operation and
/// its financial posting commit together, including the original payment's refund total.
pub async fn submit(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    command: &Command,
) -> Result<Receipt, Error> {
    if command.currency != "CNY"
        || command.amount_minor <= 0
        || command.counterparty_ref.trim().is_empty()
        || (command.kind == Kind::Payout) != command.payee_snapshot.is_some()
        || (command.kind == Kind::Refund) != command.original_payment_id.is_some()
        || (command.kind == Kind::Refund)
            != command
                .refund_reason
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty())
        || command.original_payment_id == Some(command.instruction_id)
    {
        return Err(Error::InvalidCommand);
    }

    let conn: &mut PgConnection = tx;
    let mode: Option<String> =
        sqlx::query_scalar("SELECT mode FROM finance_installation WHERE singleton")
            .fetch_optional(&mut *conn)
            .await?;
    if mode.as_deref() != Some("simulation") {
        return Err(Error::Disabled);
    }

    let operation_key = format!("simulation:{}:{}", command.org_id, command.instruction_id);
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(operation_key)
        .execute(&mut *conn)
        .await?;

    let hash = command.request_hash();
    let prior: Option<Vec<u8>> = sqlx::query_scalar(
        "SELECT request_hash FROM simulated_payment WHERE org_id=$1 AND instruction_id=$2",
    )
    .bind(command.org_id)
    .bind(command.instruction_id)
    .fetch_optional(&mut *conn)
    .await?;
    if let Some(prior) = prior {
        return if prior == hash {
            Ok(Receipt::success(command))
        } else {
            Err(Error::IdempotencyConflict)
        };
    }

    if let Some(original_id) = command.original_payment_id {
        let updated = sqlx::query(
            "UPDATE simulated_payment SET refund_minor=refund_minor+$6
             WHERE org_id=$1 AND instruction_id=$2 AND merchant_id=$3 AND partner_id=$4
               AND currency=$5 AND kind='collection' AND amount_minor-refund_minor >= $6",
        )
        .bind(command.org_id)
        .bind(original_id)
        .bind(command.merchant_id)
        .bind(command.partner_id)
        .bind(&command.currency)
        .bind(command.amount_minor)
        .execute(&mut *conn)
        .await?;
        if updated.rows_affected() != 1 {
            return Err(Error::RefundUnavailable);
        }
    }

    sqlx::query(
        "INSERT INTO simulated_payment
         (org_id,instruction_id,merchant_id,partner_id,kind,currency,amount_minor,original_payment_id,request_hash)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9)",
    ).bind(command.org_id).bind(command.instruction_id).bind(command.merchant_id)
     .bind(command.partner_id).bind(command.kind.as_str()).bind(&command.currency)
     .bind(command.amount_minor).bind(command.original_payment_id).bind(hash)
     .execute(conn).await?;
    Ok(Receipt::success(command))
}

pub async fn projection(
    conn: &mut PgConnection,
    org_id: Uuid,
    merchant_id: Uuid,
    instruction_id: Uuid,
    include_refund_balance: bool,
) -> Result<Option<serde_json::Value>, sqlx::Error> {
    let row = sqlx::query(
        "SELECT p.instruction_id, p.kind, p.currency, p.amount_minor, p.confirmed_at::text,
                o.instruction_id AS payment_id, o.amount_minor AS paid_minor, o.refund_minor
         FROM simulated_payment p LEFT JOIN simulated_payment o
           ON o.org_id=p.org_id AND o.merchant_id=p.merchant_id AND o.kind='collection'
           AND o.instruction_id=coalesce(p.original_payment_id,p.instruction_id)
         WHERE p.org_id=$1 AND p.merchant_id=$2 AND p.instruction_id=$3",
    )
    .bind(org_id)
    .bind(merchant_id)
    .bind(instruction_id)
    .fetch_optional(conn)
    .await?;
    let Some(row) = row else { return Ok(None) };
    let mut result = serde_json::json!({
        "operation_id": instruction_id, "status":"succeeded", "simulated":true,
        "confirmed_at": row.try_get::<String, _>("confirmed_at")?,
        "confirmed_amount_minor": row.try_get::<i64, _>("amount_minor")?.to_string(),
    });
    if include_refund_balance
        && let Some(payment_id) = row.try_get::<Option<Uuid>, _>("payment_id")?
    {
        let paid: i64 = row.try_get("paid_minor")?;
        let refunded: i64 = row.try_get("refund_minor")?;
        result["refund_balance"] = serde_json::json!({
            "payment_id":payment_id, "currency":row.try_get::<String, _>("currency")?,
            "paid_minor":paid.to_string(),"refunded_minor":refunded.to_string(),
            "refund_held_minor":"0","refundable_minor":(paid-refunded).to_string(),
        });
    }
    Ok(Some(result))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn command(kind: Kind) -> Command {
        Command {
            org_id: Uuid::from_u128(1),
            instruction_id: Uuid::from_u128(2),
            merchant_id: Uuid::from_u128(3),
            partner_id: Uuid::from_u128(4),
            kind,
            currency: "CNY".into(),
            amount_minor: 6000,
            counterparty_ref: "test-counterparty".into(),
            payee_snapshot: (kind == Kind::Payout).then(|| json!({"name": "test", "ref": "A"})),
            original_payment_id: (kind == Kind::Refund).then(|| Uuid::from_u128(5)),
            refund_reason: (kind == Kind::Refund).then(|| "test refund".into()),
        }
    }

    #[test]
    fn receipt_serializes_only_the_identifier_for_its_operation_kind() {
        for (kind, identifier) in [
            (Kind::Collection, "payment_id"),
            (Kind::Payout, "payment_id"),
            (Kind::Refund, "refund_id"),
        ] {
            let command = command(kind);
            let mut expected = json!({
                "operation_id": command.instruction_id,
                "status": "succeeded",
                "simulated": true
            });
            expected[identifier] = json!(command.instruction_id);
            assert_eq!(
                serde_json::to_value(Receipt::success(&command)).unwrap(),
                expected,
                "{kind:?}"
            );
        }
    }

    #[test]
    fn payment_request_hash_ignores_snapshot_key_order_and_detects_payload_changes() {
        let payout = command(Kind::Payout);
        let hash = payout.request_hash();
        let reordered = Command {
            payee_snapshot: Some(serde_json::from_str(r#"{"ref":"A", "name":"test"}"#).unwrap()),
            ..payout.clone()
        };
        assert_eq!(reordered.request_hash(), hash);

        for (field, changed) in [
            (
                "amount",
                Command {
                    amount_minor: 6001,
                    ..payout.clone()
                },
            ),
            (
                "merchant",
                Command {
                    merchant_id: Uuid::from_u128(6),
                    ..payout.clone()
                },
            ),
            (
                "counterparty",
                Command {
                    counterparty_ref: "another-counterparty".into(),
                    ..payout.clone()
                },
            ),
            (
                "payee snapshot",
                Command {
                    payee_snapshot: Some(json!({"name": "test", "ref": "B"})),
                    ..payout
                },
            ),
        ] {
            assert_ne!(changed.request_hash(), hash, "changed {field}");
        }
    }
}
