//! Read-only Teams mic policy, independent of the Windows providers.
use std::{borrow::Cow, sync::Arc, time::Duration};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Label {
    Live,
    Muted,
    Unknown,
    Presence,
}

#[derive(Clone, Copy)]
pub(crate) enum Source {
    Button,
    Tray,
}

// Tray presence can also come from the apps-using-your-microphone list.
const LABELS: [[&str; 2]; 2] = [
    ["unmute mic", "mute mic"],
    [
        "microphone muted: microsoft teams",
        "microphone unmuted: microsoft teams",
    ],
];

pub(crate) fn parse(source: Source, name: &str) -> Option<Label> {
    let name = name.to_ascii_lowercase();
    let [muted, live] = LABELS[source as usize];
    let (is_muted, is_live) = match source {
        Source::Button => (name.contains(muted), name.contains(live)),
        Source::Tray => {
            let first = name.lines().next()?.split(" | ").next()?;
            if !first.starts_with("microphone") && !first.starts_with("privacy microphone") {
                return None;
            }
            (first.starts_with(muted), first.starts_with(live))
        }
    };
    if is_muted {
        Some(Label::Muted)
    } else if is_live {
        Some(Label::Live)
    } else if matches!(source, Source::Button) {
        Some(Label::Unknown)
    } else if name.contains("microsoft teams") {
        Some(Label::Presence)
    } else {
        None
    }
}

#[derive(Default, Clone, Copy)]
pub(crate) struct Signal {
    pub failed: bool,
    label: Option<Label>,
}

impl Signal {
    pub fn present(self) -> bool {
        self.label.is_some()
    }

    pub fn add(&mut self, label: Label) {
        self.label = Some(match (self.label, label) {
            (Some(Label::Muted), _) | (_, Label::Muted) => Label::Muted,
            (Some(Label::Unknown), _) | (_, Label::Unknown) => Label::Unknown,
            (Some(Label::Live), _) | (_, Label::Live) => Label::Live,
            _ => Label::Presence,
        });
    }
}

#[repr(u8)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum State {
    #[default]
    Unknown,
    Muted,
    Live,
    Outside,
    Ended,
    NoDevice,
}

impl State {
    pub fn from_status(status: u8) -> Self {
        match status {
            x if x == Self::Muted as u8 => Self::Muted,
            x if x == Self::Live as u8 => Self::Live,
            x if x == Self::Outside as u8 => Self::Outside,
            x if x == Self::Ended as u8 => Self::Ended,
            x if x == Self::NoDevice as u8 => Self::NoDevice,
            _ => Self::Unknown,
        }
    }
}

#[derive(Default)]
pub(crate) struct Call {
    seen: bool,
}

impl Call {
    pub fn observe(&mut self) {
        self.seen = true;
    }

    pub fn sample(&mut self, running: bool, mut a: Signal, b: Signal, c: Option<bool>) -> State {
        if a.present() || b.present() || c == Some(true) {
            self.observe();
        }
        if let Some(label) = b.label {
            a.add(label);
        }
        match a.label {
            Some(Label::Muted) => State::Muted,
            Some(Label::Live) => State::Live,
            None if !running || (!a.failed && !b.failed && c == Some(false)) => {
                if self.seen {
                    State::Ended
                } else {
                    State::Outside
                }
            }
            _ => State::Unknown,
        }
    }
}

// The maximum time we will hold audio waiting for the second reading, and the
// maximum span of a usable bracket, both on the WASAPI 100 ns clock.
pub(crate) const LIMIT: u64 = 10_750_000;

#[derive(Default)]
pub(crate) struct Endpoints {
    // Older endpoints precede endpoints first seen active on a later poll.
    active: Vec<String>,
    route: Option<Arc<str>>,
    generation: u64,
}

impl Endpoints {
    pub fn route(&self) -> Option<&Arc<str>> {
        self.route.as_ref()
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn observe(
        &mut self,
        state: State,
        teams: Option<Vec<String>>,
        default: Option<String>,
    ) -> State {
        let route = match state {
            State::Outside => {
                let Some(id) = default else {
                    return State::NoDevice;
                };
                self.active.clear();
                Some(Cow::Owned(id))
            }
            State::Ended => {
                self.active.clear();
                None
            }
            _ => {
                let Some(observed) = teams.filter(|ids| !ids.is_empty()) else {
                    return if state == State::Muted {
                        State::Muted
                    } else {
                        State::Unknown
                    };
                };
                Self::choose(&mut self.active, observed, self.route.as_deref()).map(Cow::Borrowed)
            }
        };
        if route.as_deref() != self.route.as_deref() {
            self.route = route.as_deref().map(Arc::from);
            self.generation += 1;
        }
        state
    }

    fn choose<'a>(
        active: &'a mut Vec<String>,
        mut observed: Vec<String>,
        current: Option<&str>,
    ) -> Option<&'a str> {
        active.retain(|id| observed.contains(id));
        observed.retain(|id| !active.contains(id));
        active.extend(observed);
        current
            .and_then(|id| active.iter().find(|active| *active == id))
            .or_else(|| active.last())
            .map(String::as_str)
    }
}

#[derive(Default)]
pub(crate) struct MicRetry {
    generation: u64,
    failures: usize,
    next: Duration,
}

impl MicRetry {
    pub fn ready(&mut self, generation: u64, now: Duration) -> bool {
        if self.generation != generation {
            self.generation = generation;
            self.delivered();
        }
        now >= self.next
    }

    pub fn delivered(&mut self) {
        self.failures = 0;
        self.next = Duration::ZERO;
    }

    /// Returns true only for the first failure of this loss episode.
    pub fn failed(&mut self, now: Duration) -> bool {
        const BACKOFF_MS: [u64; 5] = [100, 200, 400, 800, 1000];
        self.next = now + Duration::from_millis(BACKOFF_MS[self.failures]);
        let first = self.failures == 0;
        self.failures = (self.failures + 1).min(BACKOFF_MS.len() - 1);
        first
    }
}

pub(crate) fn admit_timestamp(state: State, timestamp_error: bool) -> bool {
    !timestamp_error || state == State::Outside
}

#[derive(Clone, Copy)]
pub(crate) struct Reading {
    pub start: u64,
    pub end: u64,
    pub state: State,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub(crate) enum Admission {
    Admitted,
    Muted,
    StateChange,
    NoBefore,
    Timeout,
    Span,
    #[cfg(all(windows, feature = "desktop"))]
    Route,
    #[cfg(all(windows, feature = "desktop"))]
    Timestamp,
    #[cfg(all(windows, feature = "desktop"))]
    Capacity,
    #[cfg(all(windows, feature = "desktop"))]
    Tail,
}

#[cfg(all(windows, feature = "desktop"))]
impl Admission {
    pub const NAMES: [&'static str; 10] = [
        "admitted",
        "muted",
        "state_change",
        "no_before",
        "timeout",
        "span",
        "route",
        "timestamp",
        "capacity",
        "tail",
    ];
}

pub(crate) fn display_state(readings: impl Iterator<Item = Reading>, now: u64) -> State {
    readings
        .take_while(|read| now.saturating_sub(read.end) < LIMIT)
        .find(|read| read.state != State::Unknown)
        .map_or(State::Unknown, |read| read.state)
}

pub(crate) fn bracket(
    readings: impl DoubleEndedIterator<Item = Reading>,
    start: u64,
    end: u64,
    now: u64,
) -> Option<Admission> {
    // Unknown is not an observation of mute or of live. Skip it but never
    // extend the interval between two conclusive observations past LIMIT.
    let mut after: Option<Reading> = None;
    let mut contrary = None;
    for read in readings.rev().filter(|r| r.state != State::Unknown) {
        if read.start >= end {
            after = Some(read);
            contrary = (!matches!(read.state, State::Live | State::Outside)).then_some(
                if read.state == State::Muted {
                    Admission::Muted
                } else {
                    Admission::StateChange
                },
            );
        } else if let Some(after) = after {
            if read.state != after.state {
                let reason = if read.state == State::Muted {
                    Admission::Muted
                } else {
                    Admission::StateChange
                };
                if contrary != Some(Admission::Muted) {
                    contrary = Some(reason);
                }
            }
            if read.end <= start {
                return Some(contrary.unwrap_or_else(|| {
                    if after.end.saturating_sub(read.start) <= LIMIT {
                        Admission::Admitted
                    } else {
                        Admission::Span
                    }
                }));
            }
        }
    }
    contrary.or_else(|| {
        if after.is_some() {
            Some(Admission::NoBefore)
        } else if now.saturating_sub(end) >= LIMIT {
            Some(Admission::Timeout)
        } else {
            None
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn signal(labels: &[Label]) -> Signal {
        let mut signal = Signal::default();
        for &label in labels {
            signal.add(label);
        }
        signal
    }

    #[test]
    fn parses_english_without_treating_unmute_as_live() {
        assert_eq!(
            parse(Source::Button, "Unmute mic (Ctrl+Shift+M)"),
            Some(Label::Muted)
        );
        assert_eq!(parse(Source::Button, "Mute mic"), Some(Label::Live));
        assert_eq!(parse(Source::Button, "Other label"), Some(Label::Unknown));
        assert_eq!(
            parse(Source::Tray, "Microphone Unmuted: Microsoft Teams"),
            Some(Label::Live)
        );
        assert_eq!(
            parse(Source::Tray, "Microphone Muted: Microsoft Teams"),
            Some(Label::Muted)
        );
        assert_eq!(
            parse(
                Source::Tray,
                "Microphone in use by:\nApps using your microphone:\nMicrosoft Teams"
            ),
            Some(Label::Presence)
        );
        assert_eq!(parse(Source::Tray, "Microphone in use: Zalo"), None);
        assert_eq!(parse(Source::Tray, "Microsoft Teams - Busy"), None);
        assert_eq!(
            parse(
                Source::Tray,
                "Privacy Microphone in use by: | MeetingTranscriber-Desktop"
            ),
            None
        );
        assert_eq!(parse(Source::Tray, "Microphone Unmuted: Microsoft Teams | To toggle mute button, press Win+Alt+K. |  | Apps using your microphone: | MeetingTranscriber-Desktop | Microsoft Teams"), Some(Label::Live));
        assert_eq!(parse(Source::Tray, "Microphone Muted: Microsoft Teams | To toggle mute button, press Win+Alt+K. |  | Apps using your microphone: | MeetingTranscriber-Desktop | Microsoft Teams"), Some(Label::Muted));
        let mut call = Call::default();
        let tray = signal(&[Label::Presence]);
        assert_eq!(
            call.sample(true, Signal::default(), tray, None),
            State::Unknown
        );
        assert_eq!(
            call.sample(true, signal(&[Label::Live]), tray, None),
            State::Live
        );
    }

    #[test]
    fn replays_native_join_share_disagreement_and_leave() {
        use Label::{Live, Muted};
        use State::{Outside, Unknown};
        let mut call = Call::default();
        for (a, b, c, expected) in [
            (&[][..], &[][..], false, Outside),
            (&[], &[], true, Unknown), // C active before A/B
            (&[], &[Muted], true, State::Muted),
            (&[Live], &[Live], true, State::Live),
            (&[Live, Muted], &[Muted], true, State::Muted),
            (&[Muted, Live], &[Live], true, State::Muted),
            (&[], &[Muted], true, State::Muted), // share gap in A
            (&[], &[], true, Unknown),
            (&[Muted], &[Muted], false, State::Muted),
            (&[], &[], false, State::Ended), // left while muted
            (&[Live], &[Live], true, State::Live),
        ] {
            assert_eq!(call.sample(true, signal(a), signal(b), Some(c)), expected);
        }
        assert_eq!(
            call.sample(false, signal(&[]), signal(&[]), Some(false)),
            State::Ended
        );
    }

    #[test]
    fn failures_cannot_prove_no_call() {
        assert_eq!(State::from_status(State::Muted as u8), State::Muted);
        let mut call = Call::default();
        let error = Signal {
            failed: true,
            ..Signal::default()
        };
        let none = Signal::default();
        assert_eq!(call.sample(true, error, error, None), State::Unknown);
        assert_eq!(call.sample(true, none, error, Some(false)), State::Unknown);
        assert_eq!(call.sample(true, none, none, Some(false)), State::Outside);
        assert_eq!(call.sample(false, error, error, None), State::Outside);
        assert_eq!(call.sample(true, none, none, Some(true)), State::Unknown);
    }

    #[test]
    fn keeps_join_endpoint_in_run2_until_only_the_array_remains_and_follows_changes() {
        let mut active = Vec::new();
        let mut pick = |ids: &[&str], current| {
            Endpoints::choose(
                &mut active,
                ids.iter().map(|id| (*id).to_owned()).collect(),
                current,
            )
            .map(str::to_owned)
        };
        assert_eq!(pick(&["jack"], None).as_deref(), Some("jack")); // 41.690
        assert_eq!(
            pick(&["jack", "array"], Some("jack")).as_deref(),
            Some("jack")
        ); // 44.171
        assert_eq!(pick(&["array", "jack"], None).as_deref(), Some("array")); // latest active
        assert_eq!(pick(&["array"], Some("jack")).as_deref(), Some("array")); // 53.320
        assert_eq!(pick(&["usb"], Some("array")).as_deref(), Some("usb"));
        assert_eq!(pick(&[], Some("usb")), None); // left
    }

    #[test]
    fn endpoint_decision_matrix() {
        use State::{Ended, Live, Muted, NoDevice, Outside, Unknown};
        // Each result is (route, published state), in observation order:
        // complete same, complete different, complete empty, incomplete.
        let keep = [(Some("jack"), NoDevice); 4];
        let closed = [(None, Ended); 4];
        let inputs = [
            Some(vec!["jack".to_owned()]),
            Some(vec!["array".to_owned()]),
            Some(vec![]),
            None,
        ];
        for (state, default, with_current, without_current) in [
            (
                Outside,
                Some("default"),
                [(Some("default"), Outside); 4],
                [(Some("default"), Outside); 4],
            ),
            (Outside, None, keep, [(None, NoDevice); 4]),
            (Ended, None, closed, closed),
            (
                Live,
                None,
                [
                    (Some("jack"), Live),
                    (Some("array"), Live),
                    (Some("jack"), Unknown),
                    (Some("jack"), Unknown),
                ],
                [
                    (Some("jack"), Live),
                    (Some("array"), Live),
                    (None, Unknown),
                    (None, Unknown),
                ],
            ),
            (
                Muted,
                None,
                [
                    (Some("jack"), Muted),
                    (Some("array"), Muted),
                    (Some("jack"), Muted),
                    (Some("jack"), Muted),
                ],
                [
                    (Some("jack"), Muted),
                    (Some("array"), Muted),
                    (None, Muted),
                    (None, Muted),
                ],
            ),
            (
                Unknown,
                None,
                [
                    (Some("jack"), Unknown),
                    (Some("array"), Unknown),
                    (Some("jack"), Unknown),
                    (Some("jack"), Unknown),
                ],
                [
                    (Some("jack"), Unknown),
                    (Some("array"), Unknown),
                    (None, Unknown),
                    (None, Unknown),
                ],
            ),
        ] {
            for (initial, expected) in [(Some("jack"), with_current), (None, without_current)] {
                for (teams, (route, published)) in inputs.iter().zip(expected) {
                    let mut endpoint = Endpoints::default();
                    if let Some(id) = initial {
                        endpoint.observe(Outside, None, Some(id.into()));
                    }
                    let generation = endpoint.generation();
                    assert_eq!(
                        endpoint.observe(state, teams.clone(), default.map(str::to_owned)),
                        published
                    );
                    assert_eq!(endpoint.route().map(AsRef::as_ref), route);
                    assert_eq!(
                        endpoint.generation(),
                        generation + u64::from(route != initial)
                    );
                }
            }
        }
    }

    #[test]
    fn an_empty_poll_with_an_error_does_not_reopen_mic_and_a_proven_leave_does_close_it() {
        use State::{Ended, Live, Outside, Unknown};
        let mut endpoint = Endpoints::default();
        for (state, teams, default, route, generation, expected) in [
            (
                Outside,
                Some(vec![]),
                Some("jack"),
                Some("jack"),
                1,
                Outside,
            ),
            (Unknown, Some(vec![]), None, Some("jack"), 1, Unknown),
            (
                Outside,
                Some(vec![]),
                Some("jack"),
                Some("jack"),
                1,
                Outside,
            ),
            (
                Live,
                Some(vec!["jack".into(), "usb".into()]),
                None,
                Some("jack"),
                1,
                Live,
            ),
            (
                Live,
                Some(vec!["jack".into(), "usb".into(), "array".into()]),
                None,
                Some("jack"),
                1,
                Live,
            ),
            (Live, None, None, Some("jack"), 1, Unknown),
            (
                Live,
                Some(vec!["array".into(), "usb".into()]),
                None,
                Some("array"),
                2,
                Live,
            ),
            (Ended, Some(vec![]), None, None, 3, Ended),
        ] {
            assert_eq!(
                endpoint.observe(state, teams, default.map(str::to_owned)),
                expected
            );
            assert_eq!(endpoint.route().map(AsRef::as_ref), route);
            assert_eq!(endpoint.generation(), generation);
        }
    }

    #[test]
    fn mic_retry_caps_the_reopen_rate_and_reports_each_loss_once() {
        let mut retry = MicRetry::default();
        let mut now = Duration::ZERO;
        let ms = Duration::from_millis;
        for (attempt, delay) in [100, 200, 400, 800, 1000, 1000].into_iter().enumerate() {
            assert!(retry.ready(1, now));
            assert_eq!(retry.failed(now), attempt == 0);
            assert!(!retry.ready(1, now + ms(delay - 1)));
            now += ms(delay);
        }
        assert!(!retry.failed(now));
        assert!(retry.ready(2, now)); // changed device, no wait for the dead one
        assert!(retry.failed(now));
        retry.delivered(); // only a packet, never Started alone, ends the episode
        assert!(retry.ready(2, now));
        assert!(retry.failed(now));
        assert!(retry.ready(2, now + ms(100)));
    }

    #[test]
    fn invalid_timestamp_is_never_admitted_during_or_after_a_call() {
        assert!(admit_timestamp(State::Outside, true));
        for state in [
            State::Live,
            State::Muted,
            State::Unknown,
            State::Ended,
            State::NoDevice,
        ] {
            assert!(!admit_timestamp(state, true));
        }
        assert!(admit_timestamp(State::Live, false));
    }

    #[test]
    fn brackets_entire_packet_and_rejects_unresolved_or_mixed_intervals() {
        let live = |start| Reading {
            start,
            end: start + 10,
            state: State::Live,
        };
        let muted = Reading {
            state: State::Muted,
            ..live(40)
        };
        let outside = Reading {
            state: State::Outside,
            ..live(0)
        };
        assert_eq!(
            bracket([live(0), live(20), live(40)].into_iter(), 15, 35, 50),
            Some(Admission::Admitted)
        );
        assert_eq!(
            bracket([live(0), live(20), muted, live(60)].into_iter(), 15, 55, 70),
            Some(Admission::Muted)
        );
        assert_eq!(
            bracket([live(0), live(20)].into_iter(), 5, 15, 30),
            Some(Admission::NoBefore)
        );
        assert_eq!(
            bracket([outside, live(20)].into_iter(), 15, 19, 30),
            Some(Admission::StateChange)
        );
        assert_eq!(bracket([live(0)].into_iter(), 15, 19, 30), None);
        assert_eq!(
            bracket([live(0)].into_iter(), 15, 19, 19 + LIMIT),
            Some(Admission::Timeout)
        );
        assert_eq!(
            bracket([live(0), live(LIMIT)].into_iter(), 15, 19, LIMIT + 10),
            Some(Admission::Span)
        );
    }

    #[test]
    fn replay_slow_live_poll_and_one_missing_sample_without_chopping_audio() {
        let reading = |start: u64, end: u64, state| Reading {
            start: start * 10_000,
            end: end * 10_000,
            state,
        };
        let slow = reading(100, 600, State::Live);
        let missing = reading(610, 650, State::Unknown);
        let first = reading(0, 40, State::Live);
        let last = reading(670, 720, State::Live);
        let live = [first, slow, missing, last];
        let muted = [
            first,
            slow,
            Reading {
                state: State::Muted,
                ..missing
            },
            last,
        ];
        for start in (40..=660).step_by(10) {
            let range = (start * 10_000, (start + 10) * 10_000);
            assert_eq!(
                bracket(live.into_iter(), range.0, range.1, last.end),
                Some(Admission::Admitted)
            );
            let expected = if start + 10 <= 100 {
                Admission::Admitted
            } else {
                Admission::Muted
            };
            assert_eq!(
                bracket(muted.into_iter(), range.0, range.1, last.end),
                Some(expected)
            );
        }
        assert_eq!(
            display_state(live[..3].iter().rev().copied(), missing.end),
            State::Live
        );
        assert_eq!(
            display_state(live[..3].iter().rev().copied(), slow.end + LIMIT),
            State::Unknown
        );
        assert_eq!(
            display_state(muted[..3].iter().rev().copied(), missing.end),
            State::Muted
        );
    }

    #[test]
    fn hai_pc_0594624a_replay_preserves_live_and_rejects_transitions() {
        let mut lines = include_str!("teams_replay_0594624a.txt").lines();
        let origin = lines
            .next()
            .and_then(|line| line.parse::<i64>().ok())
            .unwrap_or_default();
        let reads: Vec<_> = lines
            .map(|line| {
                let mut fields = line.split_whitespace();
                let start = fields
                    .next()
                    .and_then(|s| s.parse().ok())
                    .unwrap_or_default();
                let end = fields
                    .next()
                    .and_then(|s| s.parse().ok())
                    .unwrap_or_default();
                let state = match fields.next() {
                    Some("Live") => State::Live,
                    Some("Muted") => State::Muted,
                    Some("Ended") => State::Ended,
                    other => panic!("unexpected replay state {other:?}"),
                };
                Reading { start, end, state }
            })
            .collect();
        assert_eq!(reads.len(), 741);
        let mut max_live = 0;
        let mut rejected = 0;
        for start in (origin.rem_euclid(100_000) as u64..reads[740].start).step_by(100_000) {
            let end = start + 100_000;
            let left = reads.partition_point(|read| read.end <= start);
            let right = reads.partition_point(|read| read.start < end);
            if left == 0 || right == reads.len() {
                continue;
            }
            let bracket_reads = &reads[left - 1..=right];
            let actual = bracket(bracket_reads.iter().copied(), start, end, reads[right].end);
            if bracket_reads.iter().all(|read| read.state == State::Live) {
                max_live = max_live.max(reads[right].end - reads[left - 1].start);
                assert_eq!(actual, Some(Admission::Admitted), "at {start}");
            } else {
                assert!(
                    matches!(actual, Some(Admission::Muted | Admission::StateChange)),
                    "at {start}"
                );
                rejected += 1;
            }
        }
        assert_eq!(max_live, 10_732_716);
        assert!(rejected > 2000);
    }

    #[test]
    fn missing_sample_can_wait_but_cannot_release_unbracketed_audio() {
        let first = Reading {
            start: 0,
            end: 10,
            state: State::Live,
        };
        let missing = Reading {
            start: 25,
            end: 30,
            state: State::Unknown,
        };
        let later = Reading {
            start: 40,
            end: 50,
            state: State::Live,
        };
        assert_eq!(bracket([first, missing].into_iter(), 11, 20, 31), None);
        assert_eq!(
            bracket([first, missing].into_iter(), 11, 20, 20 + LIMIT),
            Some(Admission::Timeout)
        );
        assert_eq!(
            bracket([first, missing, later].into_iter(), 11, 20, 50),
            Some(Admission::Admitted)
        );
        // A device change clears the old generation; a post-switch read alone cannot admit.
        assert_eq!(
            bracket([later].into_iter(), 11, 20, 50),
            Some(Admission::NoBefore)
        );
        assert_eq!(
            bracket(
                [
                    first,
                    Reading {
                        state: State::Ended,
                        ..missing
                    },
                    later
                ]
                .into_iter(),
                11,
                35,
                50
            ),
            Some(Admission::StateChange)
        );
    }
}
