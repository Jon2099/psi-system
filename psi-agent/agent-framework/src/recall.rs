//! Resolve ordered, visible versions by their host-defined effective conditions.

use std::collections::BTreeSet;

pub enum Recall<T> {
    Missing,
    Selected(T),
    Clarify(Vec<T>),
}

/// Input is ordered from most to least relevant. A partial search can offer
/// choices, but cannot establish that a single visible match is unique.
pub fn resolve<T, K: Ord>(
    candidates: impl IntoIterator<Item = T>,
    key: impl Fn(&T) -> K,
    max_choices: usize,
    complete: bool,
) -> Recall<T> {
    let mut seen = BTreeSet::new();
    let mut choices: Vec<_> = candidates
        .into_iter()
        .filter(|item| seen.insert(key(item)))
        .take(max_choices.max(2))
        .collect();
    match choices.len() {
        0 => Recall::Missing,
        1 if complete => Recall::Selected(choices.pop().unwrap()),
        _ => Recall::Clarify(choices),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duplicate_effective_versions_keep_the_first_visible_source() {
        let versions = [(132, "title only"), (17, "title only")];
        assert!(matches!(
            resolve(versions, |item| item.1, 3, true),
            Recall::Selected((132, _))
        ));
        assert!(matches!(resolve(versions, |item| item.1, 3, false),
            Recall::Clarify(items) if items == vec![versions[0]]));
        let versions = [(132, "A"), (131, "A"), (17, "B"), (1, "C")];
        assert!(matches!(resolve(versions, |item| item.1, 2, true),
            Recall::Clarify(items) if items == vec![versions[0], versions[2]]));
    }
}
