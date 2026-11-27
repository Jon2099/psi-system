use super::*;
use sha2::{Digest, Sha256};

pub(super) async fn read(
    app: &App,
    cred: &Credential,
    member_id: Uuid,
    issue: bool,
) -> Result<Value, Error> {
    let mut tx = app.db.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ")
        .execute(&mut *tx)
        .await?;
    let actor = members::actor(&mut tx, cred.org, &cred.user.iss, cred.user.sub, true).await?;
    let target = members::get(&mut tx, cred.org, member_id).await?;
    let complete = actor.covers(&target);
    let warehouses: Vec<_> = target
        .warehouse_ids
        .iter()
        .filter(|w| actor.warehouse_ids.binary_search(w).is_ok())
        .collect();
    let mut result = json!({"member_id":target.member_id,"roles":target.roles,"warehouse_ids":warehouses,
        "warehouse_ids_complete":complete,"cost_access":target.cost_access,"enabled":target.enabled,
        "coverage":if complete {"complete"}else{"partial"},"read_at":target.read_at});
    if issue {
        if !complete || !target.enabled {
            return Err(Error::Hidden);
        }
        let reference = format!("psi-server:{}", Uuid::new_v4());
        sqlx::query("INSERT INTO member_directory_ref(token_hash,org_id,caller_id,caller_version,target_id,target_version)
            VALUES($1,$2,$3,$4,$5,$6)")
            .bind(Sha256::digest(reference.as_bytes()).as_slice()).bind(cred.org).bind(actor.member_id)
            .bind(actor.version).bind(target.member_id).bind(target.version).execute(&mut *tx).await?;
        result["target_ref"] = json!(reference);
    }
    tx.commit().await?;
    Ok(result)
}
