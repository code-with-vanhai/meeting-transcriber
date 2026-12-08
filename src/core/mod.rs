#![forbid(unsafe_code)]

#[derive(Default)]
pub(crate) enum AppState {
    #[default]
    Idle,
    Running,
    Finished,
}

pub(crate) enum Event {
    Start,
    Finish,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Effect {
    Started,
    Finished,
}

impl AppState {
    pub(crate) fn step(&mut self, event: Event) -> Vec<Effect> {
        let (next_state, effect) = match (&*self, event) {
            (Self::Idle, Event::Start) => (Self::Running, Effect::Started),
            (Self::Running, Event::Finish) => (Self::Finished, Effect::Finished),
            _ => return Vec::new(),
        };
        *self = next_state;
        vec![effect]
    }
}

#[cfg(test)]
mod tests {
    use super::{AppState, Effect, Event};

    #[test]
    fn a_run_emits_start_and_finish_once() {
        let mut state = AppState::default();
        assert_eq!(state.step(Event::Start), [Effect::Started]);
        assert!(state.step(Event::Start).is_empty());
        assert_eq!(state.step(Event::Finish), [Effect::Finished]);
        assert!(state.step(Event::Finish).is_empty());
        assert!(state.step(Event::Start).is_empty());
    }

    #[test]
    fn finishing_before_a_start_does_not_consume_the_run() {
        let mut state = AppState::default();
        assert!(state.step(Event::Finish).is_empty());
        assert_eq!(state.step(Event::Start), [Effect::Started]);
        assert_eq!(state.step(Event::Finish), [Effect::Finished]);
    }
}
