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

fn srt_with(cues: &[Cue], mut append_text: impl FnMut(&mut String, &str)) -> String {
    let mut output = String::new();
    for (index, cue) in cues.iter().enumerate() {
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
pub(crate) fn desktop_srt(cues: &[Cue]) -> String {
    srt_with(cues, |output, text| {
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
    })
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
    fn export_drops_partial_and_clamps_overlapping_cues_to_audio() {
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
        session.revise(Some(cue(0, 700, "draft")));
        session.commit(cue(0, 1000, "Xin chào!"));
        session.commit(cue(990, 2100, "Hello."));
        session.revise(Some(cue(2000, 3000, "never committed")));
        let cues = session.finish(2000);
        assert_eq!(
            txt(&cues),
            "[00:00:00.000 --> 00:00:01.000] Xin chào!\n[00:00:01.000 --> 00:00:02.000] Hello.\n"
        );
        assert_eq!(srt(&cues), "1\n00:00:00,000 --> 00:00:01,000\nXin chào!\n\n2\n00:00:01,000 --> 00:00:02,000\nHello.\n\n");
    }
}
