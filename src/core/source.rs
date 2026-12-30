/// Prefer the lone active Teams output; otherwise use the default output.
pub(crate) fn preferred_output(
    mut teams: impl Iterator<Item = usize>,
    default: Option<usize>,
) -> Option<usize> {
    let first = teams.next();
    if first.is_some() && teams.next().is_none() {
        first
    } else {
        default
    }
}

#[cfg(test)]
mod tests {
    use super::preferred_output;

    #[test]
    fn output_recommendation_is_independent_of_teams_availability() {
        assert_eq!(preferred_output([].into_iter(), Some(1)), Some(1));
        assert_eq!(preferred_output([0].into_iter(), Some(1)), Some(0));
        assert_eq!(preferred_output([0, 2].into_iter(), Some(1)), Some(1));
        assert_eq!(preferred_output([0, 2].into_iter(), None), None);
        assert_eq!(preferred_output([2].into_iter(), None), Some(2));
        assert_eq!(preferred_output([].into_iter(), None), None);
    }
}
