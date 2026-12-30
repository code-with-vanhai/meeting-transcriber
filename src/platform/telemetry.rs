pub(super) fn p95(values: &mut [u64]) -> Option<u64> {
    let i = (values.len() * 95).div_ceil(100).checked_sub(1)?;
    Some(*values.select_nth_unstable(i).1)
}

#[cfg(test)]
mod tests {
    use super::p95;

    #[test]
    fn latency_uses_nearest_rank_and_distinguishes_missing_measurement() {
        assert_eq!(p95(&mut []), None);
        assert_eq!(p95(&mut [800]), Some(800));
        let mut descending = std::array::from_fn::<_, 20, _>(|index| 20 - index as u64);
        assert_eq!(p95(&mut descending), Some(19));
    }
}
