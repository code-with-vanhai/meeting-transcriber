use std::fmt::Write;

use super::Cue;

fn timestamp(ms: u64, separator: char) -> String {
    format!(
        "{:02}:{:02}:{:02}{separator}{:03}",
        ms / 3_600_000,
        ms / 60_000 % 60,
        ms / 1000 % 60,
        ms % 1000
    )
}

pub(crate) fn txt(cues: &[Cue]) -> String {
    let mut output = String::new();
    for cue in cues {
        let _ = writeln!(
            output,
            "[{} --> {}] {}",
            timestamp(cue.start_ms, '.'),
            timestamp(cue.end_ms, '.'),
            cue.text
        );
    }
    output
}

pub(crate) fn srt(cues: &[Cue]) -> String {
    srt_with(cues, |output, text| output.push_str(text))
}

fn srt_with<'a>(
    cues: impl IntoIterator<Item = &'a Cue>,
    mut append_text: impl FnMut(&mut String, &str),
) -> String {
    let mut output = String::new();
    for (index, cue) in cues.into_iter().enumerate() {
        let _ = write!(
            output,
            "{}\n{} --> {}\n",
            index + 1,
            timestamp(cue.start_ms, ','),
            timestamp(cue.end_ms, ','),
        );
        append_text(&mut output, &cue.text);
        output.push_str("\n\n");
    }
    output
}

#[cfg(any(test, all(windows, feature = "desktop")))]
pub(crate) fn clock(ms: u64) -> String {
    format!(
        "{:02}:{:02}:{:02}",
        ms / 3_600_000,
        ms / 60_000 % 60,
        ms / 1000 % 60
    )
}

#[cfg(any(test, all(windows, feature = "desktop")))]
pub(crate) fn desktop_text(cues: &[Cue], bom: bool) -> String {
    let mut output = String::new();
    if bom {
        output.push('\u{feff}');
    }
    for cue in cues {
        let _ = write!(output, "[{}] {}\r\n", clock(cue.start_ms), cue.text);
    }
    output
}

#[cfg(any(test, all(windows, feature = "desktop")))]
pub(crate) fn desktop_text_suffix<'a>(shown: &[Cue], finished: &'a [Cue]) -> Option<&'a [Cue]> {
    let suffix = finished.get(shown.len()..)?;
    shown
        .iter()
        .zip(finished)
        .all(|(old, new)| old.start_ms == new.start_ms && old.text == new.text)
        .then_some(suffix)
}

#[cfg(any(test, all(windows, feature = "desktop")))]
pub(crate) fn desktop_srt(cues: &[Cue]) -> String {
    if cues.is_sorted_by_key(|cue| cue.start_ms) {
        return srt_with(cues, wrap_subtitle);
    }
    // A mic cue can finalize after a later speaker cue. Export by timestamp without
    // changing the displayed order or shortening either channel's speech.
    let mut ordered: Vec<_> = cues.iter().collect();
    ordered.sort_by_key(|cue| cue.start_ms);
    srt_with(ordered, wrap_subtitle)
}

#[cfg(any(test, all(windows, feature = "desktop")))]
fn wrap_subtitle(output: &mut String, text: &str) {
    let text = text.trim();
    let count = text.chars().count();
    let split = (count > 42)
        .then(|| {
            text.char_indices()
                .enumerate()
                .filter(|&(_, (_, c))| c.is_whitespace())
                .min_by_key(|&(i, _)| i.abs_diff(count / 2))
                .map(|(_, (byte, _))| byte)
        })
        .flatten();
    if let Some(byte) = split {
        output.push_str(text[..byte].trim_end());
        output.push('\n');
        output.push_str(text[byte..].trim_start());
    } else {
        output.push_str(text);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::Transcript;

    #[test]
    fn desktop_text_bom_and_subtitle_wrap_preserve_vietnamese_and_audio_bounds() {
        let cues = [Cue {
            start_ms: 3123,
            end_ms: 4689,
            text: "Xin chào các bạn. Đây là ví dụ chép lời bằng tiếng Việt.".into(),
        }];
        let plain = "[00:00:03] Xin chào các bạn. Đây là ví dụ chép lời bằng tiếng Việt.\r\n";
        assert_eq!(desktop_text(&cues, false), plain);
        assert_eq!(
            desktop_text(&cues, true)
                .as_bytes()
                .strip_prefix(b"\xef\xbb\xbf"),
            Some(plain.as_bytes())
        );
        assert_eq!(desktop_srt(&cues),
            "1\n00:00:03,123 --> 00:00:04,689\nXin chào các bạn. Đây là ví\ndụ chép lời bằng tiếng Việt.\n\n");
    }

    #[test]
    fn finishing_with_a_different_cue_at_the_same_index_requires_replacing_visible_text() {
        let cue = |start_ms, end_ms, text: &str| Cue {
            start_ms,
            end_ms,
            text: text.into(),
        };
        let shown = [cue(0, 500, "retained"), cue(600, 800, "removed")];
        let finished = [cue(0, 490, "retained"), cue(500, 580, "added")];
        let update = |shown: &[Cue]| match desktop_text_suffix(shown, &finished) {
            Some(suffix) => desktop_text(shown, false) + &desktop_text(suffix, false),
            None => desktop_text(&finished, false),
        };
        let expected = "[00:00:00] retained\r\n[00:00:00] added\r\n";
        assert_eq!(update(&shown), expected);
        assert_eq!(update(&shown[..1]), expected);
        assert!(desktop_text_suffix(&shown, &finished[..1]).is_none());
    }

    #[test]
    fn desktop_subtitle_leading_whitespace_does_not_create_an_empty_line() {
        let cues = [Cue {
            start_ms: 0,
            end_ms: 1000,
            text: format!(
                "{}{}",
                " ".repeat(80),
                "abcdefghijklmnopqrstuvwxyz".repeat(2)
            ),
        }];
        assert_eq!(
            desktop_srt(&cues),
            "1\n00:00:00,000 --> 00:00:01,000\nabcdefghijklmnopqrstuvwxyzabcdefghijklmnopqrstuvwxyz\n\n"
        );
    }

    #[test]
    fn live_srt_orders_late_mic_finals_without_truncating_overlapping_speech() {
        let cues = [
            Cue {
                start_ms: 1000,
                end_ms: 1800,
                text: "Loa".into(),
            },
            Cue {
                start_ms: 800,
                end_ms: 1500,
                text: "Tôi: Xin chào".into(),
            },
        ];
        assert_eq!(
            desktop_srt(&cues),
            "1\n00:00:00,800 --> 00:00:01,500\nTôi: Xin chào\n\n2\n00:00:01,000 --> 00:00:01,800\nLoa\n\n"
        );
        assert!(desktop_text(&cues, false).starts_with("[00:00:01] Loa"));
    }

    #[test]
    fn export_clamps_overlapping_cues_to_audio() {
        let cue = |start_ms, end_ms, text: &str| Cue {
            start_ms,
            end_ms,
            text: text.into(),
        };
        assert_eq!(
            srt(&[cue(100, 400, "One"), cue(2000, 2450, "Two")]),
            "1\n00:00:00,100 --> 00:00:00,400\nOne\n\n2\n00:00:02,000 --> 00:00:02,450\nTwo\n\n"
        );
        let mut session = Transcript::default();
        session.commit(cue(0, 1000, "Xin chào!"));
        session.commit(cue(990, 2100, "Hello."));
        let cues = session.finish(2000);
        assert_eq!(
            txt(&cues),
            "[00:00:00.000 --> 00:00:01.000] Xin chào!\n[00:00:01.000 --> 00:00:02.000] Hello.\n"
        );
        assert_eq!(srt(&cues), "1\n00:00:00,000 --> 00:00:01,000\nXin chào!\n\n2\n00:00:01,000 --> 00:00:02,000\nHello.\n\n");
    }
}
