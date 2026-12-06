use super::Models;
use crate::auth::fingerprint;
use anyhow::{Context, Result, ensure};
use serde_json::{Map, Value};
use sqlx::PgPool;

#[derive(sqlx::FromRow)]
struct Checkpoint {
    revision: i64,
    definition: Value,
    credential_digests: Value,
}

impl Checkpoint {
    fn new(raw: &str, revision: i64) -> Result<Self> {
        let mut definition: Value = serde_json::from_str(raw)?;
        let providers = definition["providers"]
            .as_object_mut()
            .context("missing model providers")?;
        let mut credential_digests = Map::new();
        for (name, provider) in providers {
            let key = provider["api_key"]
                .as_str()
                .context("missing provider key")?;
            credential_digests.insert(name.clone(), Value::String(fingerprint(key.trim())));
            provider["api_key"] = Value::String(String::new());
        }
        Ok(Self {
            revision,
            definition,
            credential_digests: Value::Object(credential_digests),
        })
    }

    fn restore(&self, current: Option<&str>) -> Result<String> {
        let source: Option<Value> = current.map(serde_json::from_str).transpose()?;
        let mut definition = self.definition.clone();
        if let Some(source) = &source {
            let providers = definition["providers"]
                .as_object_mut()
                .context("missing checkpoint providers")?;
            for (name, provider) in providers {
                let offered = &source["providers"][name.as_str()];
                if offered["kind"] == provider["kind"]
                    && offered["url"] == provider["url"]
                    && let Some(key) = offered["api_key"].as_str()
                    && self.credential_digests[name.as_str()] == fingerprint(key.trim())
                {
                    provider["api_key"] = Value::String(key.into());
                }
            }
        }
        Ok(definition.to_string())
    }
}

impl Models {
    pub(super) async fn sync_catalog(
        &self,
        db: &PgPool,
        source: &str,
        raw: Option<&str>,
    ) -> Result<()> {
        let mut tx = db.begin().await?;
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,0))")
            .bind(source)
            .execute(&mut *tx)
            .await?;
        let previous: Option<Checkpoint> = sqlx::query_as(
            "SELECT revision,definition,credential_digests FROM agent_model_catalog WHERE source=$1",
        )
        .bind(source)
        .fetch_optional(&mut *tx)
        .await?;
        let prepared = raw.map(|raw| self.prepare_catalog(raw)).transpose()?;
        let selected = match (raw, prepared, previous) {
            (Some(raw), Some(prepared), previous)
                if previous
                    .as_ref()
                    .is_none_or(|old| prepared.routing.revision >= old.revision) =>
            {
                let checkpoint = Checkpoint::new(raw, prepared.routing.revision)?;
                if let Some(old) = &previous
                    && old.revision == checkpoint.revision
                {
                    let shape = self.prepare_catalog(&old.restore(Some(raw))?)?;
                    ensure!(
                        prepared.same_definition(&shape.routing, &shape.candidates),
                        "model catalog changes other than credentials require a new revision"
                    );
                }
                if previous.as_ref().is_none_or(|old| {
                    old.revision != checkpoint.revision
                        || old.definition != checkpoint.definition
                        || old.credential_digests != checkpoint.credential_digests
                }) {
                    sqlx::query(
                        "INSERT INTO agent_model_catalog(source,revision,definition,credential_digests)
                         VALUES($1,$2,$3,$4) ON CONFLICT(source) DO UPDATE
                         SET revision=excluded.revision, definition=excluded.definition,
                             credential_digests=excluded.credential_digests",
                    )
                    .bind(source)
                    .bind(checkpoint.revision)
                    .bind(&checkpoint.definition)
                    .bind(&checkpoint.credential_digests)
                    .execute(&mut *tx)
                    .await?;
                }
                Some(prepared)
            }
            (raw, _, Some(old)) => {
                let already_applied = {
                    let state = self.runtime.read().unwrap();
                    state.catalog_digest.is_some() && state.routing.revision >= old.revision
                };
                if already_applied {
                    None
                } else {
                    // Provider secrets only come from the current authenticated Nacos response.
                    Some(self.prepare_catalog(&old.restore(raw)?)?)
                }
            }
            _ => None,
        };
        tx.commit().await?;
        if let Some(selected) = selected {
            self.apply_prepared_catalog(selected)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{DEFAULT_SYSTEM_PROMPT, RuntimeState, WorkerConfig};
    use serde_json::json;
    use std::sync::{Arc, RwLock};

    fn worker() -> Models {
        Models {
            http: reqwest::Client::new(),
            system_prompt: Arc::from(DEFAULT_SYSTEM_PROMPT),
            prompt_fingerprint: Arc::from(super::super::prompt_fingerprint(DEFAULT_SYSTEM_PROMPT)),
            managed_origins: Some(vec!["https://catalog.example.test".into()]),
            runtime: Arc::new(RwLock::new(RuntimeState {
                routing: Models::default_route(&[], 0),
                candidates: Arc::new(vec![]),
                worker_revision: 0,
                catalog_digest: None,
                max_concurrent_runs: WorkerConfig::default().max_concurrent_runs,
            })),
        }
    }

    fn publication(revision: i64, primary: &str, key: &str) -> String {
        let org = "10000000-0000-4000-8000-000000000001";
        json!({
            "schema_version":1,"revision":revision,
            "providers":{"a":{
                "kind":"openai_compatible","url":"https://catalog.example.test/chat/completions","api_key":key
            }},
            "primary":{"alias":primary,"provider":"a","model":primary,"organizations":[org]},
            "fallbacks":[{"alias":"fallback","provider":"a","model":"fallback","organizations":[org]}]
        }).to_string()
    }

    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires an isolated local PostgreSQL instance with database creation enabled"]
    async fn restart_keeps_the_highest_catalog_without_persisting_provider_keys(db: PgPool) {
        let live = worker();
        let old = publication(20, "old", "qa-test-key");
        let new = publication(22, "new", "qa-test-key");
        live.sync_catalog(&db, "expected", Some(&new))
            .await
            .unwrap();
        live.sync_catalog(&db, "expected", Some(&old))
            .await
            .unwrap();
        let restarted = worker();
        restarted
            .sync_catalog(&db, "expected", Some(&old))
            .await
            .unwrap();
        {
            let state = restarted.runtime.read().unwrap();
            assert_eq!(state.routing.revision, 22);
            assert_eq!(state.routing.order[0], "new");
            assert!(state.candidates[0].provider.enabled());
        }
        let checkpoint: Checkpoint = sqlx::query_as(
            "SELECT revision,definition,credential_digests FROM agent_model_catalog WHERE source='expected'",
        ).fetch_one(&db).await.unwrap();
        assert_eq!(checkpoint.definition["providers"]["a"]["api_key"], "");
        assert!(!checkpoint.definition.to_string().contains("qa-test-key"));
        let unknown = worker();
        unknown
            .sync_catalog(
                &db,
                "expected",
                Some(&publication(20, "old", "other-test-key")),
            )
            .await
            .unwrap();
        assert!(
            !unknown.runtime.read().unwrap().candidates[0]
                .provider
                .enabled()
        );
        assert!(
            restarted
                .sync_catalog(
                    &db,
                    "expected",
                    Some(&publication(22, "old", "qa-test-key"))
                )
                .await
                .is_err()
        );
        restarted
            .sync_catalog(
                &db,
                "expected",
                Some(&publication(23, "old", "rotated-test-key")),
            )
            .await
            .unwrap();
        assert_eq!(restarted.runtime.read().unwrap().routing.order[0], "old");
    }
}
