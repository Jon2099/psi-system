use crate::{
    auth::{Credential, digest},
    error::Error,
};
use aes_gcm::{
    Aes256Gcm, KeyInit, Nonce,
    aead::{Aead, AeadCore, OsRng, Payload},
};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use uuid::Uuid;

#[derive(Serialize, Deserialize)]
pub struct Claim {
    pub run: Uuid,
    pub epoch: i64,
    pub claim: Uuid,
}

#[derive(PartialEq, Eq, sqlx::FromRow)]
pub struct Binding {
    credential_ref: Uuid,
    grant_id: Uuid,
    org_id: Uuid,
    subject: Uuid,
}

impl Binding {
    async fn current(db: &PgPool, claim: &Claim) -> Result<Self, Error> {
        sqlx::query_as(
            "select r.credential_ref,r.grant_id,c.org_id,c.subject
             from agent_run r join agent_conversation c on c.id=r.conversation_id
             where r.id=$1 and r.lease_epoch=$2 and r.claim_digest=$3 and r.status='running'
             and r.lease_until>clock_timestamp() and r.deadline>clock_timestamp() and c.deleted_at is null",
        )
        .bind(claim.run)
        .bind(claim.epoch)
        .bind(digest(claim.claim.as_bytes()))
        .fetch_optional(db)
        .await?
        .ok_or(Error::LostLease)
    }

    pub async fn confirm(&self, db: &PgPool, claim: &Claim) -> Result<(), Error> {
        if Self::current(db, claim).await? != *self {
            return Err(Error::LostLease);
        }
        Ok(())
    }
}

#[derive(Clone)]
pub struct Vault {
    pub db: PgPool,
    key: Aes256Gcm,
}

impl Vault {
    pub async fn load() -> anyhow::Result<Self> {
        let key = Aes256Gcm::new_from_slice(&crate::auth::secret("AGENT_VAULT_KEY")?)
            .map_err(|_| anyhow::anyhow!("invalid vault key"))?;
        Ok(Self {
            db: crate::pool("AGENT_VAULT_DATABASE_URL", 4).await?,
            key,
        })
    }

    fn aad(id: Uuid, run: Uuid) -> [u8; 32] {
        let mut aad = [0; 32];
        aad[..16].copy_from_slice(id.as_bytes());
        aad[16..].copy_from_slice(run.as_bytes());
        aad
    }

    pub async fn store(&self, id: Uuid, run: Uuid, credential: &Credential) -> Result<(), Error> {
        let nonce = Aes256Gcm::generate_nonce(&mut OsRng);
        let plain = serde_json::to_vec(credential).map_err(|_| Error::Unavailable)?;
        let ciphertext = self
            .key
            .encrypt(
                &nonce,
                Payload {
                    msg: &plain,
                    aad: &Self::aad(id, run),
                },
            )
            .map_err(|_| Error::Unavailable)?;
        let mut sealed = nonce.to_vec();
        sealed.extend(ciphertext);
        sqlx::query("insert into agent_vault(id,run_id,expires_at,sealed) values($1,$2,to_timestamp($3),$4)")
            .bind(id).bind(run).bind(credential.expiry as f64).bind(sealed).execute(&self.db).await?;
        Ok(())
    }

    pub async fn read(&self, db: &PgPool, claim: &Claim) -> Result<(Binding, Credential), Error> {
        let binding = Binding::current(db, claim).await?;
        let id = binding.credential_ref;
        let run = claim.run;
        let sealed: Vec<u8> = sqlx::query_scalar(
            "select sealed from agent_vault where id=$1
            and run_id=$2 and expires_at>clock_timestamp()",
        )
        .bind(id)
        .bind(run)
        .fetch_optional(&self.db)
        .await?
        .ok_or(Error::Unauthorized)?;
        let (nonce, cipher) = sealed.split_at_checked(12).ok_or(Error::Unavailable)?;
        let plain = self
            .key
            .decrypt(
                Nonce::from_slice(nonce),
                Payload {
                    msg: cipher,
                    aad: &Self::aad(id, run),
                },
            )
            .map_err(|_| Error::Unavailable)?;
        let credential: Credential =
            serde_json::from_slice(&plain).map_err(|_| Error::Unavailable)?;
        if credential.grant != binding.grant_id
            || credential.org != binding.org_id
            || credential.subject != binding.subject
        {
            return Err(Error::Unauthorized);
        }
        Ok((binding, credential))
    }

    pub async fn remove(&self, id: Uuid) -> Result<(), Error> {
        sqlx::query("delete from agent_vault where id=$1")
            .bind(id)
            .execute(&self.db)
            .await?;
        Ok(())
    }

    pub async fn maintain(&self) -> Result<(), Error> {
        sqlx::query(
            "delete from agent_vault where id in
            (select id from agent_vault where expires_at<=statement_timestamp()
             order by expires_at limit 250 for update skip locked)",
        )
        .execute(&self.db)
        .await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[sqlx::test(migrations = "./vault")]
    #[ignore = "requires an isolated local PostgreSQL instance with database creation enabled"]
    async fn vault_cleanup_skips_locked_rows_and_keeps_live_credentials(db: PgPool) {
        let vault = Vault {
            db: db.clone(),
            key: Aes256Gcm::new_from_slice(&[0; 32]).unwrap(),
        };
        let blocked = Uuid::new_v4();
        let expired = Uuid::new_v4();
        let live = Uuid::new_v4();
        sqlx::query(
            "insert into agent_vault(id,run_id,expires_at,sealed) values
         ($1,$4,clock_timestamp()-interval '2 minutes','a'),
         ($2,$4,clock_timestamp()-interval '1 minute','b'),
         ($3,$4,clock_timestamp()+interval '1 minute','c')",
        )
        .bind(blocked)
        .bind(expired)
        .bind(live)
        .bind(Uuid::new_v4())
        .execute(&db)
        .await
        .unwrap();
        let mut blocker = db.begin().await.unwrap();
        sqlx::query("select id from agent_vault where id=$1 for update")
            .bind(blocked)
            .execute(&mut *blocker)
            .await
            .unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(1), vault.maintain())
            .await
            .unwrap()
            .unwrap();
        let present = |id| {
            sqlx::query_scalar::<_, bool>("select exists(select 1 from agent_vault where id=$1)")
                .bind(id)
                .fetch_one(&db)
        };
        assert!(present(blocked).await.unwrap());
        assert!(!present(expired).await.unwrap());
        blocker.commit().await.unwrap();
        vault.maintain().await.unwrap();
        assert!(!present(blocked).await.unwrap());
        assert!(present(live).await.unwrap());
    }
}
