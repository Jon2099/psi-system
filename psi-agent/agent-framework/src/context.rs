//! Context budgeting operates on whole turns. The adapter supplies the wire cost.
use serde::Serialize;
use std::num::NonZeroUsize;

#[derive(Clone, Copy)]
pub struct Budget {
    pub window: usize,
    pub output: usize,
}

#[derive(Clone, Copy)]
pub struct HistoryPolicy {
    compact_at_percent: u8,
    keep_percent: u8,
    summary_percent: u8,
    summary_cap: usize,
    reserve_divisor: NonZeroUsize,
}

impl HistoryPolicy {
    pub fn new(
        compact_at_percent: u8,
        keep_percent: u8,
        summary_percent: u8,
        summary_cap: usize,
        reserve_divisor: NonZeroUsize,
    ) -> Option<Self> {
        (compact_at_percent <= 100 && keep_percent <= compact_at_percent && summary_percent <= 100)
            .then_some(Self {
                compact_at_percent,
                keep_percent,
                summary_percent,
                summary_cap,
                reserve_divisor,
            })
    }
}

impl Default for HistoryPolicy {
    fn default() -> Self {
        Self::new(85, 70, 25, 1024, NonZeroUsize::new(32).unwrap()).unwrap()
    }
}

fn percent(total: usize, rate: u8) -> usize {
    let rate = usize::from(rate);
    total / 100 * rate + total % 100 * rate / 100
}

pub struct ConfiguredBudget {
    budget: Budget,
    policy: HistoryPolicy,
}

#[derive(Debug, PartialEq, Eq)]
pub struct HistoryBudget {
    pub recent: usize,
    pub summary: usize,
    pub compact: bool,
}

#[derive(Serialize)]
pub struct HistoryContext<T> {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub summary: Vec<T>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub recent: Vec<T>,
}

impl<T> Default for HistoryContext<T> {
    fn default() -> Self {
        Self {
            summary: vec![],
            recent: vec![],
        }
    }
}

pub struct Turn<T> {
    pub sequence: i64,
    pub visible: Option<T>,
}

pub struct HistoryPlan<T> {
    pub summary_through: Option<i64>,
    recent: Vec<T>,
    summary_budget: usize,
    input_limit: usize,
    required: usize,
}

impl Budget {
    pub fn with_policy(self, policy: HistoryPolicy) -> ConfiguredBudget {
        ConfiguredBudget {
            budget: self,
            policy,
        }
    }

    pub fn input_limit(self) -> usize {
        self.with_policy(HistoryPolicy::default()).input_limit()
    }

    pub fn history(
        self,
        required: usize,
        desired: usize,
        truncated: bool,
    ) -> Option<HistoryBudget> {
        self.with_policy(HistoryPolicy::default())
            .history(required, desired, truncated)
    }

    pub fn plan<T: Clone>(
        self,
        required: usize,
        turns: &[Turn<T>],
        previous_turn: i64,
        truncated: bool,
        measure: impl Fn(&HistoryContext<T>) -> usize,
    ) -> Option<HistoryPlan<T>> {
        self.with_policy(HistoryPolicy::default()).plan(
            required,
            turns,
            previous_turn,
            truncated,
            measure,
        )
    }
}

impl ConfiguredBudget {
    pub fn input_limit(&self) -> usize {
        self.budget
            .window
            .saturating_sub(self.budget.output)
            .saturating_sub(self.budget.window / self.policy.reserve_divisor.get())
    }

    pub fn history(
        &self,
        required: usize,
        desired: usize,
        truncated: bool,
    ) -> Option<HistoryBudget> {
        let available = self.input_limit().checked_sub(required)?;
        let compact = truncated
            || (available > 0 && desired >= percent(available, self.policy.compact_at_percent));
        let target = if compact {
            percent(available, self.policy.keep_percent)
        } else {
            available
        };
        let summary = if compact {
            percent(target, self.policy.summary_percent).min(self.policy.summary_cap)
        } else {
            0
        };
        Some(HistoryBudget {
            recent: target - summary,
            summary,
            compact,
        })
    }

    /// Turns are oldest first. Keep invisible turns as positions when finding the prefix boundary.
    pub fn plan<T: Clone>(
        &self,
        required: usize,
        turns: &[Turn<T>],
        previous_turn: i64,
        truncated: bool,
        measure: impl Fn(&HistoryContext<T>) -> usize,
    ) -> Option<HistoryPlan<T>> {
        let recent = |suffix: &[Turn<T>]| {
            suffix
                .iter()
                .filter_map(|turn| turn.visible.clone())
                .collect()
        };
        let cost = |suffix: &[Turn<T>]| {
            measure(&HistoryContext {
                recent: recent(suffix),
                summary: vec![],
            })
            .saturating_sub(required)
        };
        let allowance = self.history(required, cost(turns), truncated)?;
        let start = recent_start(turns, allowance.recent, cost);
        let through = turns
            .get(start)
            .map_or(previous_turn, |turn| turn.sequence - 1);
        Some(HistoryPlan {
            summary_through: (allowance.compact && through > 0).then_some(through),
            recent: recent(&turns[start..]),
            summary_budget: allowance.summary,
            input_limit: self.input_limit(),
            required,
        })
    }
}

impl<T: Clone> HistoryPlan<T> {
    /// The adapter supplies visible summary candidates newest first, and chooses their priority.
    pub fn finish<C>(
        self,
        candidates: &[(i64, C, T)],
        priority: impl Fn(&C) -> bool,
        measure: impl Fn(&HistoryContext<T>) -> usize,
    ) -> Option<HistoryContext<T>> {
        let summary = self.summary_through.map_or_else(Vec::new, |through| {
            let candidates: Vec<_> = candidates
                .iter()
                .filter(|(turn, _, _)| *turn <= through)
                .collect();
            fit_summary(&candidates, self.summary_budget, priority, |summary| {
                measure(&HistoryContext {
                    summary,
                    recent: vec![],
                })
                .saturating_sub(self.required)
            })
        });
        let mut context = HistoryContext {
            summary,
            recent: self.recent,
        };
        // Encoding both partitions can cost more than measuring each on its own.
        while measure(&context) > self.input_limit {
            if !context.summary.is_empty() {
                context.summary.remove(0);
            } else if !context.recent.is_empty() {
                context.recent.remove(0);
            } else {
                return None;
            }
        }
        Some(context)
    }
}

fn fit_summary<C, T: Clone>(
    candidates: &[&(i64, C, T)],
    allowance: usize,
    priority: impl Fn(&C) -> bool,
    measure: impl Fn(Vec<T>) -> usize,
) -> Vec<T> {
    let mut selected = vec![false; candidates.len()];
    let items = |selected: &[bool]| {
        candidates
            .iter()
            .zip(selected)
            .rev()
            .filter(|(_, keep)| **keep)
            .map(|((_, _, value), _)| value.clone())
            .collect()
    };
    let indices = candidates.iter().enumerate();
    let preferred = |entry: &(usize, &&(i64, C, T))| priority(&entry.1.1);
    for (index, _) in indices
        .clone()
        .filter(preferred)
        .chain(indices.filter(|entry| !preferred(entry)))
    {
        selected[index] = true;
        if measure(items(&selected)) > allowance {
            selected[index] = false;
        }
    }
    items(&selected)
}

#[derive(PartialEq, Eq)]
pub enum SummaryKey<Condition, Source> {
    Condition(Condition),
    Result(Source),
}

/// Apply the next turn's references in source order. Replace the same condition or result source,
/// then keep at most `result_limit` results, including identical values from different sources.
pub fn merge_references<T, C: Eq, S: Eq>(
    refs: &mut Vec<T>,
    incoming: impl IntoIterator<Item = T>,
    result_limit: usize,
    key: impl Fn(&T) -> SummaryKey<C, S>,
) {
    for item in incoming {
        let identity = key(&item);
        refs.retain(|old| key(old) != identity);
        refs.push(item);
    }
    let is_result = |item: &T| matches!(key(item), SummaryKey::Result(_));
    let mut extra = refs
        .iter()
        .filter(|item| is_result(item))
        .count()
        .saturating_sub(result_limit);
    refs.retain(|item| {
        if extra > 0 && is_result(item) {
            extra -= 1;
            false
        } else {
            true
        }
    });
}

/// The newest contiguous suffix that fits the adapter's measurement.
pub fn recent_start<T>(turns: &[T], allowance: usize, measure: impl Fn(&[T]) -> usize) -> usize {
    let mut start = turns.len();
    while start > 0 && measure(&turns[start - 1..]) <= allowance {
        start -= 1;
    }
    start
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn custom_policy_controls_threshold_target_and_reserve() {
        let policy = HistoryPolicy::new(60, 50, 50, 128, NonZeroUsize::new(10).unwrap()).unwrap();
        let budget = Budget {
            window: 1000,
            output: 100,
        }
        .with_policy(policy);
        assert_eq!(budget.input_limit(), 800);
        assert!(!budget.history(200, 359, false).unwrap().compact);
        assert_eq!(
            budget.history(200, 360, false),
            Some(HistoryBudget {
                recent: 172,
                summary: 128,
                compact: true
            })
        );
    }

    #[test]
    fn threshold_and_full_turn_boundaries() {
        let budget = Budget {
            window: 8192,
            output: 1024,
        };
        assert_eq!(budget.input_limit(), 6912);
        assert!(!budget.history(1792, 4351, false).unwrap().compact);
        assert_eq!(
            budget.history(1792, 4352, false),
            Some(HistoryBudget {
                recent: 2688,
                summary: 896,
                compact: true,
            })
        );
        assert_eq!(recent_start(&[3, 4, 2], 5, |turns| turns.iter().sum()), 2);
        assert!(budget.history(6912, 0, false).is_some());
        assert!(budget.history(6913, 0, false).is_none());
    }

    #[test]
    fn compaction_keeps_disjoint_turns_and_recounts_the_full_wire_input() {
        let budget = Budget {
            window: 320,
            output: 0,
        };
        let turns = [
            Turn {
                sequence: 2,
                visible: Some(60),
            },
            Turn {
                sequence: 3,
                visible: None,
            },
            Turn {
                sequence: 4,
                visible: Some(75),
            },
        ];
        let single_cost = |context: &HistoryContext<usize>| {
            100 + context.recent.iter().chain(&context.summary).sum::<usize>()
        };
        let combined_cost = |context: &HistoryContext<usize>| {
            single_cost(context)
                + usize::from(!context.recent.is_empty() && !context.summary.is_empty()) * 150
        };
        let candidates = [(3, true, 1), (2, false, 33), (1, true, 30)];
        let plan = || budget.plan(100, &turns, 4, true, single_cost).unwrap();
        assert_eq!(plan().summary_through, Some(2));
        let context = plan()
            .finish(&candidates, |fact| *fact, single_cost)
            .unwrap();
        assert_eq!(context.recent, [75]);
        assert_eq!(context.summary, [30]);
        let context = plan()
            .finish(&candidates, |fact| *fact, combined_cost)
            .unwrap();
        assert_eq!(context.recent, [75]);
        assert!(context.summary.is_empty());
        assert!(budget.plan(311, &turns, 4, true, single_cost).is_none());
    }

    #[test]
    fn wide_window_compacts_older_turns_and_small_window_rebuilds_the_boundary() {
        let turns: Vec<_> = (65..=80)
            .map(|sequence| Turn {
                sequence,
                visible: Some((sequence, 500)),
            })
            .collect();
        let measure = |context: &HistoryContext<(i64, usize)>| {
            256 + context
                .recent
                .iter()
                .chain(&context.summary)
                .map(|item| item.1)
                .sum::<usize>()
        };
        let candidates = [
            (78, true, (78, 100)),
            (72, true, (72, 100)),
            (64, true, (64, 100)),
        ];
        for (window, boundary, summary_turns) in
            [(500_000, 64, &[64][..]), (4096, 77, &[64, 72][..])]
        {
            let budget = Budget {
                window,
                output: 256,
            };
            let plan = budget.plan(256, &turns, 80, true, measure).unwrap();
            assert_eq!(plan.summary_through, Some(boundary));
            let context = plan.finish(&candidates, |fact| *fact, measure).unwrap();
            assert_eq!(
                context
                    .summary
                    .iter()
                    .map(|item| item.0)
                    .collect::<Vec<_>>(),
                summary_turns
            );
            assert_eq!(context.recent.first().unwrap().0, boundary + 1);
            assert!(measure(&context) <= budget.input_limit());
        }
    }

    #[test]
    fn replayed_sources_replace_themselves_and_equal_facts_keep_their_origins() {
        use SummaryKey::*;
        let key = |item: &(SummaryKey<&'static str, u8>, i32)| match item.0 {
            Condition(field) => Condition(field),
            Result(source) => Result(source),
        };
        let mut refs = vec![(Condition("metric"), 1), (Result(1), 7), (Result(2), 7)];
        merge_references(
            &mut refs,
            [(Condition("metric"), 2), (Result(2), 7), (Result(3), 7)],
            2,
            key,
        );
        assert_eq!(refs.len(), 3);
        assert!(matches!(
            refs.as_slice(),
            [(Condition("metric"), 2), (Result(2), 7), (Result(3), 7)]
        ));
    }
}
