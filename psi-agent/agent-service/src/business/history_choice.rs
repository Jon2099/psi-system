use psi_agent_framework::time::Window;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub struct Choice {
    pub run_id: Uuid,
    pub turn_seq: i64,
    pub label: String,
    pub question: String,
    pub window: Window,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comparison: Option<Window>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub struct Offered {
    pub choice: Choice,
    pub(crate) fingerprint: String,
}
