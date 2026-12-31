use std::{
    borrow::Cow,
    fmt, io,
    sync::{
        atomic::{AtomicU64, Ordering::Relaxed},
        mpsc::{SyncSender, TrySendError},
    },
    time::{Duration, Instant},
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Day {
    year: u16,
    month: u16,
    day: u16,
}

impl Day {
    pub fn new(year: u16, month: u16, day: u16) -> Option<Self> {
        let leap = leap(year);
        let days = [
            31,
            28 + u16::from(leap),
            31,
            30,
            31,
            30,
            31,
            31,
            30,
            31,
            30,
            31,
        ];
        (year > 0
            && year <= 9999
            && day > 0
            && days
                .get(usize::from(month).wrapping_sub(1))
                .is_some_and(|&max| day <= max))
        .then_some(Self { year, month, day })
    }

    pub fn ordinal(self) -> i32 {
        let y = i32::from(self.year) - 1;
        let month_days = [0, 31, 59, 90, 120, 151, 181, 212, 243, 273, 304, 334];
        let leap = leap(self.year);
        365 * y + y / 4 - y / 100
            + y / 400
            + month_days[usize::from(self.month - 1)]
            + i32::from(self.day)
            + i32::from(leap && self.month > 2)
    }
}

fn leap(year: u16) -> bool {
    year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400))
}

impl fmt::Display for Day {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:04}-{:02}-{:02}", self.year, self.month, self.day)
    }
}

pub(crate) fn expired(name: &str, today: Day) -> bool {
    let Some(date) = name.strip_suffix(".log") else {
        return false;
    };
    let b = date.as_bytes();
    if b.len() != 10
        || b[4] != b'-'
        || b[7] != b'-'
        || b.iter()
            .enumerate()
            .any(|(i, c)| i != 4 && i != 7 && !c.is_ascii_digit())
    {
        return false;
    }
    Day::new(
        date[..4].parse().unwrap_or(0),
        date[5..7].parse().unwrap_or(0),
        date[8..].parse().unwrap_or(0),
    )
    .is_some_and(|day| today.ordinal() - day.ordinal() > 30)
}

pub(crate) fn base_banner_visible(file: bool, running: bool, neutral: bool, extras: bool) -> bool {
    !neutral || if file { running } else { extras }
}

pub(crate) fn banner_text(text: &str, visible: bool, log_notice: bool) -> Cow<'_, str> {
    const NOTICE: &str = "Không lưu được nhật ký chẩn đoán. App vẫn hoạt động.";
    if !log_notice {
        Cow::Borrowed(text)
    } else if !visible || text.is_empty() {
        Cow::Borrowed(NOTICE)
    } else {
        Cow::Owned(format!("{text}\n{NOTICE}"))
    }
}

#[derive(Default)]
pub(crate) struct Recovery {
    retry_at: Option<Instant>,
    notified: bool,
}

impl Recovery {
    pub fn write(
        &mut self,
        now: Instant,
        dropped: &AtomicU64,
        append: impl FnOnce(u64) -> io::Result<()>,
    ) -> bool {
        if self.retry_at.is_some_and(|retry| now < retry) {
            dropped.fetch_add(1, Relaxed);
            return false;
        }
        let lost = dropped.swap(0, Relaxed);
        if append(lost).is_ok() {
            self.retry_at = None;
            return false;
        }
        dropped.fetch_add(lost + 1, Relaxed);
        self.retry_at = Some(Instant::now().max(now) + Duration::from_secs(5));
        !std::mem::replace(&mut self.notified, true)
    }
}

fn path_like(value: &str) -> bool {
    let value = value.trim();
    if value.contains('\\') || value.starts_with('/') || value.contains(":/") {
        return true;
    }
    let Some((left, right)) = value.split_once('/') else {
        return false;
    };
    if right.contains('/') || left == "." || left == ".." {
        return true;
    }
    let channel_pair = left.ends_with(|c: char| c.is_ascii_digit())
        && right.starts_with(|c: char| c.is_ascii_digit());
    !(channel_pair || left.ends_with(' ') && right.starts_with(' '))
}

pub(crate) struct Field<'a>(pub &'a str);
impl fmt::Display for Field<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        use fmt::Write;
        f.write_char('"')?;
        // Device names are the only free-text input. Redact path-like values.
        let value = if path_like(self.0) {
            "[redacted]"
        } else {
            self.0
        };
        for c in value.chars().take(128) {
            if c.is_control() || matches!(c, '\u{2028}' | '\u{2029}') {
                write!(f, "\\u{{{:x}}}", c as u32)?;
            } else if c == '"' {
                f.write_str("\\\"")?;
            } else {
                f.write_char(c)?;
            }
        }
        f.write_char('"')
    }
}

#[derive(Default)]
pub(crate) struct Changes<T>(Option<T>);
impl<T: PartialEq + Copy> Changes<T> {
    pub fn update(&mut self, value: T) -> bool {
        self.0.replace(value) != Some(value)
    }
}

pub(crate) fn offer<T>(tx: &SyncSender<T>, value: T, dropped: &AtomicU64) {
    if let Err(TrySendError::Full(_)) = tx.try_send(value) {
        dropped.fetch_add(1, Relaxed);
    }
}

pub(crate) fn line(stamp: &str, instance: &str, session: u64, body: &str) -> String {
    format!("{stamp} instance={instance} session={session} {body}\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn calendar_rollover_and_exact_retention_boundary() {
        let before = Day::new(2024, 2, 29).unwrap_or_else(|| panic!("valid leap date"));
        let after = Day::new(2024, 3, 1).unwrap_or_else(|| panic!("valid date"));
        assert_eq!(before.to_string(), "2024-02-29");
        assert_eq!(after.ordinal(), before.ordinal() + 1);
        let today = Day::new(2024, 3, 31).unwrap_or_else(|| panic!("valid date"));
        assert!(expired("2024-02-29.log", today));
        for name in [
            "2024-03-01.log",
            "2023-02-29.log",
            "2024-02-30.log",
            "2024-2-29.log",
            "2024-02-29.log.bak",
            "2024-02-29.LOG",
            "2024-00-01.log",
        ] {
            assert!(!expired(name, today), "{name}");
        }
    }
    #[test]
    fn escapes_device_and_never_emits_an_extra_line() {
        let body = format!("event=mic_device name={}", Field("Mic\n\"USB\"\t"));
        let sample = line("2024-03-01T00:00:00+07:00", "sample", 1, &body);
        assert_eq!(sample.lines().count(), 1);
        assert!(sample.contains("name=\"Mic\\u{a}\\\"USB\\\"\\u{9}\""));
        assert_eq!(Field("C:\\Users\\private").to_string(), "\"[redacted]\"");
        for path in [
            "/home/private",
            "C:/private",
            "relative/private",
            "../private",
        ] {
            assert_eq!(Field(path).to_string(), "\"[redacted]\"");
        }
        for name in ["Audio Interface (Ch 1/2)", "USB-C / 3.5mm"] {
            assert_eq!(Field(name).to_string(), format!("\"{name}\""));
        }
        print!(
            "{}",
            line(
                "2024-02-29T23:59:59+07:00",
                "sample",
                1,
                "event=job_start mode=live language=vi recording=true"
            )
        );
        print!("{sample}");
        print!(
            "{}",
            line(
                "2024-03-01T00:01:00+07:00",
                "sample",
                1,
                "event=job_stop reason=user_stop error_code=0"
            )
        );
    }
    #[test]
    fn notice_preserves_visible_messages_and_replaces_hidden_placeholders() {
        // File idle, Live idle, Live running with/without recording, File running.
        for (file, running, extras, neutral_visible) in [
            (true, false, false, false),
            (false, false, false, false),
            (false, true, false, false),
            (false, true, true, true),
            (true, true, false, true),
        ] {
            for (text, neutral) in [
                ("Neutral", true),
                ("Warning", false),
                ("Error", false),
                ("Success", false),
            ] {
                let visible = base_banner_visible(file, running, neutral, extras);
                assert_eq!(visible, !neutral || neutral_visible);
                let with_notice = banner_text(text, visible, true);
                assert!(with_notice.ends_with("App vẫn hoạt động."));
                assert_eq!(with_notice.lines().next() == Some(text), visible);
                assert_eq!(banner_text(text, visible, false), text);
            }
        }
    }

    #[test]
    fn sink_recovers_after_rollover_or_write_failure_without_losing_drop_count() {
        let start = Instant::now();
        let dropped = AtomicU64::new(2);
        let mut recovery = Recovery::default();
        let mut rows = Vec::new();
        assert!(recovery.write(start, &dropped, |lost| {
            assert_eq!(lost, 2);
            Err(io::ErrorKind::PermissionDenied.into())
        }));
        assert!(
            !recovery.write(start + Duration::from_secs(1), &dropped, |_| {
                panic!("must drain without touching the sink during cooldown")
            })
        );
        let retry = start + Duration::from_secs(6);
        assert!(!recovery.write(retry, &dropped, |lost| {
            assert_eq!(lost, 4);
            Err(io::ErrorKind::WriteZero.into())
        }));
        let recovered = retry + Duration::from_secs(6);
        assert!(!recovery.write(recovered, &dropped, |lost| {
            rows.push(lost);
            Ok(())
        }));
        assert!(!recovery.write(recovered, &dropped, |lost| {
            rows.push(lost);
            Ok(())
        }));
        assert_eq!(rows, [5, 0]);
    }

    #[test]
    fn bounded_queue_and_state_changes() {
        let mut changes = Changes::default();
        assert!(changes.update(("live", "-")));
        assert!(!changes.update(("live", "-")));
        assert!(changes.update(("unknown", "route_switch")));
        assert!(!changes.update(("unknown", "route_switch")));
        assert!(changes.update(("unknown", "probe_timeout")));
        assert!(!changes.update(("unknown", "probe_timeout")));
        assert!(changes.update(("muted", "-")));
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        let dropped = AtomicU64::new(0);
        offer(&tx, 1, &dropped);
        offer(&tx, 2, &dropped);
        offer(&tx, 3, &dropped);
        assert_eq!(rx.try_recv().ok(), Some(1));
        assert_eq!(dropped.load(Relaxed), 2);
    }
}
