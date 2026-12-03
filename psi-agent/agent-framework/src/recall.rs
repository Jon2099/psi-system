//! Resolve ordered, visible versions by their host-defined effective conditions.

use std::collections::BTreeSet;

pub enum Recall<T> {
    Missing,
    Selected(T),
    Clarify(Vec<T>),
}

#[derive(Clone, Copy)]
pub enum Visibility<T> {
    Visible(T),
    Hidden,
    Unavailable,
}

impl<T> Visibility<T> {
    pub fn map<U>(self, project: impl FnOnce(T) -> U) -> Visibility<U> {
        match self {
            Self::Visible(value) => Visibility::Visible(project(value)),
            Self::Hidden => Visibility::Hidden,
            Self::Unavailable => Visibility::Unavailable,
        }
    }
}

struct Choices<T, K> {
    items: Vec<T>,
    seen: BTreeSet<K>,
    limit: usize,
}

impl<T, K: Ord> Choices<T, K> {
    fn new(limit: usize) -> Self {
        Self {
            items: Vec::new(),
            seen: BTreeSet::new(),
            limit: limit.max(2),
        }
    }

    /// Returns true when the ordered choice list reaches its limit.
    fn add(&mut self, key: K, item: T) -> bool {
        if self.seen.insert(key) {
            self.items.push(item);
        }
        self.items.len() == self.limit
    }

    fn finish(mut self, complete: bool) -> Recall<T> {
        match self.items.len() {
            0 => Recall::Missing,
            1 if complete => Recall::Selected(self.items.pop().unwrap()),
            _ => Recall::Clarify(self.items),
        }
    }
}

/// Input is ordered from most to least relevant. A partial search can offer
/// choices, but cannot establish that a single visible match is unique.
pub fn resolve<T, K: Ord>(
    candidates: impl IntoIterator<Item = T>,
    key: impl Fn(&T) -> K,
    max_choices: usize,
    complete: bool,
) -> Recall<T> {
    let mut choices = Choices::new(max_choices);
    for item in candidates {
        if choices.add(key(&item), item) {
            break;
        }
    }
    choices.finish(complete)
}

/// Inspect up to `search_limit` ordered sources. Supply an extra source when
/// the query is truncated so a sole visible match cannot be treated as unique.
/// Prepare each candidate locally and defer its visibility check until polled.
pub async fn resolve_checked<S, T, K, E, F>(
    sources: impl ExactSizeIterator<Item = S>,
    search_limit: usize,
    max_choices: usize,
    prepare: impl FnMut(S) -> Option<(K, F)>,
) -> Result<Recall<T>, E>
where
    K: Ord,
    F: Future<Output = Result<Visibility<T>, E>>,
{
    let mut complete = sources.len() <= search_limit;
    let mut choices = Choices::new(max_choices);
    for (key, check) in sources.take(search_limit).filter_map(prepare) {
        if choices.seen.contains(&key) {
            continue;
        }
        match check.await? {
            Visibility::Visible(item) => {
                if choices.add(key, item) {
                    break;
                }
            }
            Visibility::Hidden => {}
            Visibility::Unavailable => complete = false,
        }
    }
    Ok(choices.finish(complete))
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

    #[tokio::test]
    async fn checks_until_enough_distinct_visible_choices_are_found() {
        let checked = &std::cell::RefCell::new(Vec::new());
        let keys = ["A", "A", "A", "A", "B", "C"];
        let result = resolve_checked(keys.into_iter().enumerate(), 6, 2, |(id, key)| {
            if id == 0 {
                return None;
            }
            Some((key, async move {
                checked.borrow_mut().push(id);
                Ok::<_, ()>(if id == 1 {
                    Visibility::Hidden
                } else {
                    Visibility::Visible(id)
                })
            }))
        })
        .await
        .unwrap();
        assert_eq!(*checked.borrow(), [1, 2, 4]);
        assert!(matches!(result, Recall::Clarify(ids) if ids == [2, 4]));
    }

    #[tokio::test]
    async fn a_single_visible_choice_requires_a_complete_search() {
        use Visibility::*;
        for (checks, search_limit, unique) in [
            (vec![Hidden, Visible(1)], 2, true),
            (vec![Unavailable, Visible(1)], 2, false),
            (vec![Visible(1), Visible(2)], 1, false),
        ] {
            let result = resolve_checked(checks.into_iter(), search_limit, 3, |check| {
                Some(("same conditions", std::future::ready(Ok::<_, ()>(check))))
            })
            .await
            .unwrap();
            if unique {
                assert!(matches!(result, Recall::Selected(1)));
            } else {
                assert!(matches!(result, Recall::Clarify(ids) if ids == [1]));
            }
        }
    }
}
