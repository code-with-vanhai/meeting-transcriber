//! IDs and notification routing for the desktop owner's WM_COMMAND.
pub(crate) const OPEN: usize = 101;
pub(crate) const START: usize = 102;
pub(crate) const STOP: usize = 103;
pub(crate) const COPY: usize = 104;
pub(crate) const TXT: usize = 105;
pub(crate) const SRT: usize = 106;
pub(crate) const DETAILS: usize = 107;
pub(crate) const END: usize = 108;
pub(crate) const LANGUAGE: usize = 109;
pub(crate) const EDIT: usize = 110;
pub(crate) const ERROR_TEXT: usize = 111;
pub(crate) const AUX1: usize = 112;
pub(crate) const AUX2: usize = 113;
pub(crate) const REFRESH: usize = 114;
pub(crate) const SUBTITLES: usize = 115;
pub(crate) const SOURCE: usize = 118;
pub(crate) const COPY_SELECTED: usize = 126;
pub(crate) const MIC_TOGGLE: usize = 127;
pub(crate) const TABS_FILE: usize = 120;
pub(crate) const TABS_LIVE: usize = 121;
pub(crate) const ZOOM_IN: usize = 122;
pub(crate) const ZOOM_OUT: usize = 123;
pub(crate) const ZOOM_RESET: usize = 124;
pub(crate) const RECORD: usize = 125;

pub(crate) fn command(wparam: usize) -> Option<usize> {
    let id = wparam & 0xffff;
    match (id, wparam >> 16) {
        // BN_CLICKED (also commands posted by the transcript context menu).
        (
            OPEN | START | STOP | COPY | TXT | SRT | DETAILS | END | AUX1 | AUX2 | REFRESH
            | SUBTITLES | RECORD | TABS_FILE | TABS_LIVE | COPY_SELECTED | MIC_TOGGLE,
            0,
        ) => Some(id),
        (SOURCE, 1) => Some(id), // CBN_SELCHANGE
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn actionable_controls_forward_clicks_or_source_selection() {
        for id in [
            OPEN,
            START,
            STOP,
            COPY,
            TXT,
            SRT,
            DETAILS,
            END,
            AUX1,
            AUX2,
            REFRESH,
            SUBTITLES,
            RECORD,
            TABS_FILE,
            TABS_LIVE,
            COPY_SELECTED,
            MIC_TOGGLE,
        ] {
            assert_eq!(command(id), Some(id), "control {id}");
            assert_eq!(command(id | (1 << 16)), None);
        }
        assert_eq!(command(SOURCE | (1 << 16)), Some(SOURCE));
        assert_eq!(command(SOURCE), None);
    }

    #[test]
    fn tab_notifications_shortcuts_and_passive_controls_are_not_clicks() {
        for id in [ZOOM_IN, ZOOM_OUT, ZOOM_RESET, LANGUAGE, EDIT, ERROR_TEXT] {
            assert_eq!(command(id), None, "control {id}");
            assert_eq!(command(id | (1 << 16)), None);
        }
    }
}
