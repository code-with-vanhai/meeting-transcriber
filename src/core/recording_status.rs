use super::teams_mic::State;

pub(crate) const PARTIAL: &str = "Chỉ lưu được một phần bản ghi âm.";

pub(crate) fn failure_hint(saved: bool, mic: bool) -> &'static str {
    match (saved, mic) {
        (true, true) => "Chỉ lưu được một phần bản ghi âm. Vẫn chép cả micro của bạn.",
        (true, false) => "Chỉ lưu được một phần bản ghi âm. Vẫn chép âm thanh máy tính.",
        (false, true) => "Không lưu được bản ghi âm. Vẫn chép cả micro của bạn.",
        (false, false) => "Không lưu được bản ghi âm. Vẫn chép âm thanh máy tính.",
    }
}

pub(crate) fn mic_withheld_hint(
    state: State,
    ready: bool,
    device_warning: bool,
) -> Option<&'static str> {
    match state {
        State::Muted => Some("Micro Teams đang tắt; không ghi giọng của bạn."),
        State::Ended => Some("Đã rời cuộc gọi Teams; không ghi giọng của bạn."),
        State::NoDevice => Some("Không tìm thấy micro; chỉ thu âm thanh máy tính."),
        State::Unknown if ready && !device_warning => {
            Some("Không đọc được trạng thái micro Teams; không ghi giọng của bạn.")
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::{failure_hint, mic_withheld_hint, State, PARTIAL};

    #[test]
    fn missing_default_mic_and_muted_teams_are_not_reported_as_teams_read_errors() {
        assert_eq!(
            mic_withheld_hint(State::NoDevice, true, true),
            Some("Không tìm thấy micro; chỉ thu âm thanh máy tính.")
        );
        assert_eq!(
            mic_withheld_hint(State::Muted, true, true),
            Some("Micro Teams đang tắt; không ghi giọng của bạn.")
        );
        assert_eq!(mic_withheld_hint(State::Live, true, false), None);
    }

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
