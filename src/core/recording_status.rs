pub(crate) const PARTIAL: &str = "Chỉ lưu được một phần bản ghi âm.";

pub(crate) fn failure_hint(saved: bool, mic: bool) -> &'static str {
    match (saved, mic) {
        (true, true) => "Chỉ lưu được một phần bản ghi âm. Vẫn chép cả micro của bạn.",
        (true, false) => "Chỉ lưu được một phần bản ghi âm. Vẫn chép âm thanh máy tính.",
        (false, true) => "Không lưu được bản ghi âm. Vẫn chép cả micro của bạn.",
        (false, false) => "Không lưu được bản ghi âm. Vẫn chép âm thanh máy tính.",
    }
}

#[cfg(test)]
mod tests {
    use super::{failure_hint, PARTIAL};

    #[test]
    fn saving_failure_discloses_live_mic_and_agrees_with_the_partial_banner() {
        for (saved, prefix) in [(false, "Không lưu được bản ghi âm."), (true, PARTIAL)] {
            let active = failure_hint(saved, true);
            assert!(active.starts_with(prefix));
            assert!(active.contains("Vẫn chép cả micro của bạn"));
            let inactive = failure_hint(saved, false);
            assert!(inactive.starts_with(prefix));
            assert!(!inactive.contains("micro"));
            assert!(inactive.contains("Vẫn chép âm thanh máy tính"));
        }
    }
}
