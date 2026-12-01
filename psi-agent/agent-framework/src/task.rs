//! Attach a stable task identity to each new or continued run.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Origin<Id> {
    Message,
    Inherited {
        #[serde(skip_serializing_if = "Option::is_none")]
        run_id: Option<Id>,
    },
    Preference,
    Default,
    Model,
}

impl<Id: Copy> Origin<Id> {
    pub const fn inherited() -> Self {
        Self::Inherited { run_id: None }
    }

    pub fn attach_base(&mut self, base: Id) {
        if let Self::Inherited { run_id } = self
            && run_id.is_none()
        {
            *run_id = Some(base);
        }
    }
}

/// Select a condition and record the origin of that same value. Hosts represent an
/// explicit removal as a present value and omit a field only when it was unspecified.
pub fn merge_condition<K: Ord, T, Id>(
    sources: &mut BTreeMap<K, Origin<Id>>,
    field: K,
    current: Option<T>,
    inherited: Option<T>,
    base: Option<Id>,
) -> Option<T> {
    let (value, source) = match (current, inherited) {
        (Some(value), _) => (value, Origin::Message),
        (None, Some(value)) => (value, Origin::Inherited { run_id: base }),
        (None, None) => {
            sources.remove(&field);
            return None;
        }
    };
    sources.insert(field, source);
    Some(value)
}

#[derive(Debug, PartialEq, Eq)]
pub struct Version<Id> {
    pub task_id: Id,
    pub based_on_run_id: Option<Id>,
}

impl<Id: Copy> Version<Id> {
    pub fn bind(run_id: Id, base: Option<(Id, Option<Id>)>) -> Self {
        match base {
            Some((previous_run, task_id)) => Self {
                task_id: task_id.unwrap_or(previous_run),
                based_on_run_id: Some(previous_run),
            },
            None => Self {
                task_id: run_id,
                based_on_run_id: None,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Version;

    #[test]
    fn branches_keep_their_task_and_use_the_exact_base() {
        let first = Version::bind(1, None);
        let second = Version::bind(2, Some((1, Some(first.task_id))));
        let another = Version::bind(3, None);
        let branch = Version::bind(4, Some((1, Some(first.task_id))));
        assert_eq!(second, branch);
        assert_eq!(another.task_id, 3);
        assert_eq!(
            Version::bind(5, Some((2, Some(second.task_id)))).based_on_run_id,
            Some(2)
        );
        assert_eq!(Version::bind(10, Some((7, None))).task_id, 7);
    }
}
