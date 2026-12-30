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
    let mut output = String::new();
    for (index, cue) in cues.iter().enumerate() {
        let _ = write!(
            output,
            "{}\n{} --> {}\n{}\n\n",
            index + 1,
            timestamp(cue.start_ms, ','),
            timestamp(cue.end_ms, ','),
            cue.text
        );
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::Transcript;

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
