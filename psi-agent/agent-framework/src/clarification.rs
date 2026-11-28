//! Bind a reply to an open clarification and its original anchor.

pub struct Clarification<Id, Anchor, State> {
    pub id: Id,
    pub anchor: Anchor,
    pub state: State,
}

#[derive(Debug, PartialEq, Eq)]
pub struct ClarificationChanged;

/// The host passes a visible clarification only if it still belongs to the latest applicable
/// turn. An explicit reply fails when that target has expired or is no longer visible.
pub fn bind<Id: Eq, Anchor, State>(
    reply_to: Option<&Id>,
    open: Option<Clarification<Id, Anchor, State>>,
) -> Result<Option<Clarification<Id, Anchor, State>>, ClarificationChanged> {
    if let Some(expected) = reply_to
        && open.as_ref().is_none_or(|item| &item.id != expected)
    {
        return Err(ClarificationChanged);
    }
    Ok(open)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_only_the_visible_open_target_and_carries_its_anchor() {
        let open = || {
            Some(Clarification {
                id: 24,
                anchor: "version-3",
                state: "choose a section",
            })
        };
        let resolved = bind(Some(&24), open()).unwrap().unwrap();
        assert_eq!(
            (resolved.anchor, resolved.state),
            ("version-3", "choose a section")
        );
        assert!(matches!(bind(Some(&23), open()), Err(ClarificationChanged)));
        assert!(matches!(
            bind::<_, (), ()>(Some(&24), None),
            Err(ClarificationChanged)
        ));
        assert!(bind(None, open()).unwrap().is_some());
        assert!(bind::<i32, (), ()>(None, None).unwrap().is_none());
    }
}
