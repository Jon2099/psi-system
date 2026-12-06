use crate::{
    auth::{Credential, fingerprint},
    business::Tool,
};
use account_delegation_client::AdmissionOperation;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

#[derive(Serialize, Deserialize)]
pub struct Review {
    pub credential: Credential,
    pub run: Uuid,
    pub evidence_id: Uuid,
    pub read_id: Uuid,
    pub tool: Tool,
    pub args: Value,
}

impl Review {
    pub fn operation(&self) -> AdmissionOperation {
        let membership = self.tool.reads_organization();
        AdmissionOperation {
            purpose: if membership {
                "organization_read"
            } else {
                "evidence_read"
            }
            .into(),
            run_id: self.run.to_string(),
            evidence_id: if membership {
                String::new()
            } else {
                self.evidence_id.to_string()
            },
            read_id: self.read_id.to_string(),
            request_hash: fingerprint(
                serde_json::to_vec(&(self.tool, &self.args)).expect("serializable read"),
            ),
        }
    }
}
