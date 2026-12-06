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
        Self::admission_operation(
            self.run,
            self.evidence_id,
            self.read_id,
            self.tool,
            &self.args,
        )
    }

    pub fn admission_operation(
        run: Uuid,
        evidence_id: Uuid,
        read_id: Uuid,
        tool: Tool,
        args: &Value,
    ) -> AdmissionOperation {
        let membership = tool.reads_organization();
        AdmissionOperation {
            purpose: if membership {
                "organization_read"
            } else {
                "evidence_read"
            }
            .into(),
            run_id: run.to_string(),
            evidence_id: if membership {
                String::new()
            } else {
                evidence_id.to_string()
            },
            read_id: read_id.to_string(),
            request_hash: fingerprint(
                serde_json::to_vec(&(tool, args)).expect("serializable read"),
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn serialized_review_uses_the_same_signed_operation_for_both_read_kinds() {
        let run = Uuid::now_v7();
        let evidence = Uuid::now_v7();
        let read = Uuid::now_v7();
        for (tool, args, purpose) in [
            (
                Tool::FinanceSelfOrganization,
                json!({}),
                "organization_read",
            ),
            (
                Tool::FinanceInstructionStatus,
                json!({"instruction_id":Uuid::now_v7()}),
                "evidence_read",
            ),
        ] {
            let api = Review::admission_operation(run, evidence, read, tool, &args);
            let worker: Review = serde_json::from_value(json!({
                "run":run, "evidence_id":evidence, "read_id":read, "tool":tool, "args":args,
                "credential":{"grant":run,"subject":run,"org":run,"token":"fixture","scopes":[],"expiry":1}
            })).unwrap();
            assert_eq!(api, worker.operation());
            assert_eq!(api.purpose, purpose);
            assert_eq!(
                api.evidence_id,
                if purpose == "organization_read" {
                    String::new()
                } else {
                    evidence.to_string()
                }
            );
            assert_eq!(
                api.request_hash,
                fingerprint(serde_json::to_vec(&(tool, &worker.args)).unwrap())
            );
        }
    }
}
