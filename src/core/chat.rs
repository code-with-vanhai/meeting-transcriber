//! Geometry and grouping shared by the Win32 transcript and portable tests.

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Source {
    Speaker,
    Me,
    File,
    Event,
}

pub(crate) fn joins(
    previous: Source,
    next: Source,
    previous_ms: u64,
    next_ms: u64,
    height: i32,
    cap: i32,
) -> bool {
    previous == next
        && next != Source::Event
        && (previous_ms..=previous_ms.saturating_add(20_000)).contains(&next_ms)
        && height <= cap
}

pub(crate) fn row_at(ends: &[i32], y: i32) -> usize {
    ends.partition_point(|&end| end <= y)
}

pub(crate) fn top(ends: &[i32], row: usize) -> i32 {
    row.checked_sub(1)
        .and_then(|i| ends.get(i))
        .copied()
        .unwrap_or(0)
}

pub(crate) fn visible(ends: &[i32], start: i32, end: i32) -> std::ops::Range<usize> {
    row_at(ends, start)
        ..ends
            .partition_point(|&bottom| bottom < end)
            .saturating_add(1)
            .min(ends.len())
}

pub(crate) fn restore(ends: &[i32], row: usize, offset: i32, height: i32, following: bool) -> i32 {
    let max = (ends.last().copied().unwrap_or(0) - height).max(0);
    if following {
        return max;
    }
    let offset = ends
        .get(row)
        .map_or(0, |end| offset.clamp(0, (end - top(ends, row) - 1).max(0)));
    (top(ends, row) + offset).clamp(0, max)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn groups_only_consecutive_same_source_with_room() {
        assert!(joins(Source::Me, Source::Me, 10, 20_010, 240, 240));
        assert!(!joins(Source::Me, Source::Me, 10, 20_011, 240, 240));
        assert!(!joins(Source::Me, Source::Speaker, 10, 11, 100, 240));
        assert!(!joins(Source::File, Source::File, 10, 11, 241, 240));
        assert!(!joins(Source::Event, Source::Event, 10, 11, 10, 240));
    }

    #[test]
    fn tall_rows_are_visible_inside_and_appending_does_not_shift_anchor() {
        let before = [42, 800, 859];
        assert_eq!(visible(&before, 500, 700), 1..2);
        assert_eq!(visible(&before, 42, 800), 1..2);
        let after = [50, 850, 965, 1075];
        let row = row_at(&before, 500);
        assert_eq!(
            restore(&after, row, 500 - top(&before, row), 200, false),
            508
        );
        assert_eq!(restore(&after, row, 0, 200, true), 875);
        assert_eq!(restore(&[80], 0, 0, 200, true), 0);
        assert_eq!(restore(&[80], 0, 0, 200, false), 0);
    }
}
