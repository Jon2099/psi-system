use crate::{
    auth::{mac, secret},
    redis_transport::{Commands, namespace},
};
use anyhow::Result;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use hmac::Mac;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use uuid::Uuid;

const TTL_MS: i64 = 120_000;
const MAX_BYTES: usize = 8_192;
const MAX_TOTAL: u32 = 2_048;
const MAX_TENANT: u32 = 128;
const MAX_CONVERSATION: u32 = 16;

const READ: &str = "
    if redis.call('STRLEN', KEYS[1]) > tonumber(ARGV[1]) then return nil end
    return redis.call('GET', KEYS[1])";

// A single operation reserves the shared limits before adding a new version.
const STORE: &str = "
    if redis.call('EXISTS', KEYS[1]) == 1 or redis.call('EXISTS', KEYS[5]) == 1 then return 0 end
    local now = redis.call('TIME')
    local ms = tonumber(now[1]) * 1000 + math.floor(tonumber(now[2]) / 1000)
    local ttl = tonumber(ARGV[2])
    for i=2,4 do
        redis.call('ZREMRANGEBYSCORE', KEYS[i], '-inf', ms)
        if redis.call('ZCARD', KEYS[i]) >= tonumber(ARGV[i+1]) then return 0 end
    end
    for i=2,4 do
        redis.call('ZADD', KEYS[i], ms+ttl, KEYS[1])
        redis.call('PEXPIRE', KEYS[i], ttl)
    end
    redis.call('PSETEX', KEYS[1], ttl, ARGV[1])
    return 1";

const PURGE: &str = "
    local items = redis.call('ZRANGE', KEYS[1], 0, tonumber(ARGV[2])-1)
    for _,item in ipairs(items) do
        if string.sub(item, 1, string.len(ARGV[1])) == ARGV[1] then
            redis.call('DEL', item)
            redis.call('ZREM', KEYS[2], item)
            redis.call('ZREM', KEYS[3], item)
        end
    end
    redis.call('DEL', KEYS[1])
    if redis.call('EXISTS', KEYS[4]) == 0 then
        local now = redis.call('TIME')
        local ms = tonumber(now[1]) * 1000 + math.floor(tonumber(now[2]) / 1000)
        local ttl = tonumber(ARGV[3])
        for i=2,3 do
            redis.call('ZREMRANGEBYSCORE', KEYS[i], '-inf', ms)
            if redis.call('ZCARD', KEYS[i]) >= tonumber(ARGV[i+2]) then return #items end
        end
        for i=2,3 do
            redis.call('ZADD', KEYS[i], ms+ttl, KEYS[4])
            redis.call('PEXPIRE', KEYS[i], ttl)
        end
        redis.call('PSETEX', KEYS[4], ttl, '1')
    end
    return #items";

#[derive(Clone, Default)]
pub struct ContextCache(Option<Arc<Backend>>);

struct Backend {
    redis: Commands,
    prefix: String,
    key: Vec<u8>,
}

pub struct Scope<'a> {
    backend: &'a Backend,
    conversation: String,
    tenant: String,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub struct TurnIndex {
    pub id: Uuid,
    pub sequence: i64,
}

impl ContextCache {
    pub fn load(restored: Option<Uuid>) -> Result<Self> {
        let Ok(url) = crate::setting("AGENT_REDIS_CONTEXT_URL") else {
            return Ok(Self::default());
        };
        let mut tag = namespace()?;
        if let Some(id) = restored {
            tag = format!("{tag}:restore:{}", id.simple());
        }
        Self::connect(&url, &tag, secret("AGENT_REDIS_CONTEXT_KEY")?)
    }

    fn connect(url: &str, namespace: &str, key: Vec<u8>) -> Result<Self> {
        Ok(Self(Some(Arc::new(Backend {
            redis: Commands::open(url)?,
            prefix: format!("psi-agent:{namespace}:context:v1"),
            key,
        }))))
    }

    pub fn scope(
        &self,
        org: Uuid,
        issuer: &str,
        subject: Uuid,
        conversation: Uuid,
    ) -> Option<Scope<'_>> {
        let backend = self.0.as_deref()?;
        let mut owner = mac(&backend.key, b"owner\0");
        owner.update(subject.as_bytes());
        owner.update(issuer.as_bytes());
        let owner = URL_SAFE_NO_PAD.encode(owner.finalize().into_bytes());
        Some(Scope {
            backend,
            conversation: format!("{}:{org}:{owner}:{conversation}", backend.prefix),
            tenant: format!("{}:tenant:{org}", backend.prefix),
        })
    }
}

impl Backend {
    fn signature(&self, key: &str, bytes: &[u8]) -> hmac::Hmac<sha2::Sha256> {
        let mut tag = mac(&self.key, b"entry\0");
        tag.update(key.as_bytes());
        tag.update(b"\0");
        tag.update(bytes);
        tag
    }
}

impl Scope<'_> {
    fn entry_key(&self, revision: i64, after: i64, through: i64, recent: bool) -> String {
        let order = if recent { "recent" } else { "archive" };
        format!(
            "{}:p:{revision}:{after}:{through}:{order}",
            self.conversation
        )
    }

    pub async fn get(
        &self,
        revision: i64,
        after: i64,
        through: i64,
        recent: bool,
    ) -> Option<Vec<TurnIndex>> {
        let key = self.entry_key(revision, after, through, recent);
        let mut cmd = redis::cmd("EVAL");
        cmd.arg(READ).arg(1).arg(&key).arg(MAX_BYTES);
        let value = self.backend.redis.query::<Option<Vec<u8>>>(cmd).await??;
        let (tag, bytes) = value.split_at_checked(32)?;
        self.backend.signature(&key, bytes).verify_slice(tag).ok()?;
        serde_json::from_slice(bytes).ok()
    }

    pub async fn put(
        &self,
        revision: i64,
        after: i64,
        through: i64,
        recent: bool,
        rows: &[TurnIndex],
    ) {
        let Ok(bytes) = serde_json::to_vec(rows) else {
            return;
        };
        if bytes.len() + 32 > MAX_BYTES {
            return;
        }
        let key = self.entry_key(revision, after, through, recent);
        let mut signed = self
            .backend
            .signature(&key, &bytes)
            .finalize()
            .into_bytes()
            .to_vec();
        signed.extend(bytes);
        let mut cmd = redis::cmd("EVAL");
        cmd.arg(STORE)
            .arg(5)
            .arg(key)
            .arg(format!("{}:all", self.backend.prefix))
            .arg(&self.tenant)
            .arg(format!("{}:pages", self.conversation))
            .arg(format!("{}:closed", self.conversation))
            .arg(signed)
            .arg(TTL_MS)
            .arg(MAX_TOTAL)
            .arg(MAX_TENANT)
            .arg(MAX_CONVERSATION);
        self.backend.redis.query::<u32>(cmd).await;
    }

    pub async fn purge(&self) {
        let mut cmd = redis::cmd("EVAL");
        cmd.arg(PURGE)
            .arg(4)
            .arg(format!("{}:pages", self.conversation))
            .arg(format!("{}:all", self.backend.prefix))
            .arg(&self.tenant)
            .arg(format!("{}:closed", self.conversation))
            .arg(format!("{}:p:", self.conversation))
            .arg(MAX_CONVERSATION)
            .arg(TTL_MS)
            .arg(MAX_TOTAL)
            .arg(MAX_TENANT);
        self.backend.redis.query::<u32>(cmd).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    #[ignore = "requires an isolated Redis or Valkey instance"]
    async fn redis_pages_are_scoped_bounded_and_removed() {
        let _ = tracing_subscriber::fmt()
            .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
            .with_test_writer()
            .try_init();
        let url = std::env::var("AGENT_TEST_REDIS_URL").unwrap();
        let namespace = format!("test-{}", Uuid::new_v4().simple());
        let cache = ContextCache::connect(&url, &namespace, vec![7; 32]).unwrap();
        let org = Uuid::new_v4();
        let user = Uuid::new_v4();
        let conversation = Uuid::new_v4();
        let scope = cache
            .scope(org, "fixture-issuer", user, conversation)
            .unwrap();
        let neighbor = cache
            .scope(org, "fixture-issuer", Uuid::new_v4(), conversation)
            .unwrap();
        let outsider = cache
            .scope(Uuid::new_v4(), "fixture-issuer", user, conversation)
            .unwrap();
        let rows = [TurnIndex {
            id: Uuid::new_v4(),
            sequence: 1,
        }];
        let backend = &scope.backend.redis;

        scope.put(1, 0, 1, true, &rows).await;
        assert_eq!(
            scope.get(1, 0, 1, true).await.as_deref(),
            Some(rows.as_slice())
        );
        assert!(scope.get(2, 0, 1, true).await.is_none());
        assert!(scope.get(1, 0, 2, true).await.is_none());
        assert!(neighbor.get(1, 0, 1, true).await.is_none());
        assert!(outsider.get(1, 0, 1, true).await.is_none());

        let key = scope.entry_key(1, 0, 1, true);
        assert!(!key.contains("fixture-issuer") && !key.contains(&user.to_string()));
        let bytes: Vec<u8> = backend
            .query(redis::cmd("GET").arg(&key).to_owned())
            .await
            .unwrap();
        assert_eq!(&bytes[32..], serde_json::to_vec(&rows).unwrap());
        let ttl: i64 = backend
            .query(redis::cmd("PTTL").arg(&key).to_owned())
            .await
            .unwrap();
        assert!((1..=TTL_MS).contains(&ttl));

        let foreign_key = outsider.entry_key(1, 0, 1, true);
        backend
            .query::<()>(
                redis::cmd("PSETEX")
                    .arg(&foreign_key)
                    .arg(TTL_MS)
                    .arg(&bytes)
                    .to_owned(),
            )
            .await
            .unwrap();
        assert!(outsider.get(1, 0, 1, true).await.is_none());
        backend
            .query::<u32>(redis::cmd("DEL").arg(&foreign_key).to_owned())
            .await
            .unwrap();

        neighbor.put(1, 0, 1, true, &rows).await;
        for revision in 2..=i64::from(MAX_CONVERSATION) + 1 {
            scope.put(revision, 0, 1, true, &rows).await;
        }
        assert!(
            scope
                .get(i64::from(MAX_CONVERSATION) + 1, 0, 1, true)
                .await
                .is_none()
        );
        scope.purge().await;
        assert!(scope.get(1, 0, 1, true).await.is_none());
        scope.put(1, 0, 1, true, &rows).await;
        assert!(scope.get(1, 0, 1, true).await.is_none());
        assert_eq!(
            neighbor.get(1, 0, 1, true).await.as_deref(),
            Some(rows.as_slice())
        );
        neighbor.purge().await;
    }
}
