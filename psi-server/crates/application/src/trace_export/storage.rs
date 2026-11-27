use object_store::{Certificate, ClientOptions, ObjectStore, aws::AmazonS3Builder, path::Path};
use std::{env, fs, sync::Arc, time::Duration};
use uuid::Uuid;

pub type Store = Arc<dyn ObjectStore>;

pub fn load() -> anyhow::Result<Option<Store>> {
    let Some(bucket) = env::var_os("PSI_TRACE_EXPORT_BUCKET") else {
        return Ok(None);
    };
    let bucket = bucket
        .into_string()
        .map_err(|_| anyhow::anyhow!("invalid trace export bucket"))?;
    let mut client = ClientOptions::new()
        .with_allow_http(false)
        .with_timeout(Duration::from_secs(120))
        .with_connect_timeout(Duration::from_secs(5));
    if let Some(path) = env::var_os("PSI_TRACE_EXPORT_CA_FILE") {
        for certificate in Certificate::from_pem_bundle(&fs::read(path)?)? {
            client = client.with_root_certificate(certificate);
        }
    }
    let store = AmazonS3Builder::from_env()
        .with_bucket_name(bucket)
        .with_skip_signature(false)
        .with_client_options(client)
        .build()?;
    Ok(Some(Arc::new(store)))
}

pub fn key(org: Uuid, export: Uuid, attempt: Uuid) -> Path {
    Path::from(format!("trace-exports/{org}/{export}/{attempt}.ndjson"))
}
