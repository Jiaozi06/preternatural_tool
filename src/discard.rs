use crate::windows::{key, scan, send};
use std::io;
use std::time::{Duration, Instant};

pub const VK_G: u32 = b'G' as u32;
const KEYS: &[u8] = b"1G2G3G4G5G6G7G";

#[derive(Clone, Copy, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Config {
    pub enabled: bool,
    pub hold_ms: u32,
    pub interval_ms: u32,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            enabled: false,
            hold_ms: 500,
            interval_ms: 40,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    ReleaseTrigger,
    Key(u8, bool),
}

pub fn emit(event: Event) -> io::Result<()> {
    match event {
        Event::ReleaseTrigger => crate::windows::release_discard_trigger(),
        Event::Key(vk, up) => send(&[key(scan(u32::from(vk))?, up)]),
    }
}

pub struct Discard<F: FnMut(Event) -> io::Result<()>> {
    emit: F,
    threshold: Duration,
    interval: Duration,
    deadline: Option<Instant>,
    next: Option<(usize, Instant)>,
    held: Option<(u8, Instant)>,
}

impl<F: FnMut(Event) -> io::Result<()>> Discard<F> {
    pub fn new(config: Config, emit: F) -> Self {
        Self {
            emit,
            threshold: Duration::from_millis(config.hold_ms.into()),
            interval: Duration::from_millis(config.interval_ms.into()),
            deadline: None,
            next: None,
            held: None,
        }
    }

    pub fn active(&self) -> bool {
        self.next.is_some() || self.held.is_some()
    }

    fn release(&mut self) -> io::Result<()> {
        if let Some((vk, _)) = self.held {
            (self.emit)(Event::Key(vk, true))?;
            self.held = None;
        }
        Ok(())
    }

    pub fn cancel(&mut self) -> io::Result<()> {
        self.deadline = None;
        self.next = None;
        self.release()
    }

    pub fn update(&mut self, pressed: bool, down: bool, now: Instant) -> io::Result<()> {
        // The first G has already reached the game. Never replay a short tap.
        if !self.active() {
            if !down {
                self.deadline = None;
                return Ok(());
            }
            if pressed {
                self.deadline = Some(now + self.threshold);
            }
            if self.deadline.is_none_or(|due| now < due) {
                return Ok(());
            }
            self.deadline = None;
            (self.emit)(Event::ReleaseTrigger)?;
            self.next = Some((0, now));
        }
        // Once committed, finish the entire sequence even after key-up.
        // Only a fresh physical edge can start another round.
        if let Some((_, due)) = self.held {
            if now >= due {
                self.release()?;
            }
            return Ok(());
        }
        if let Some((index, due)) = self.next {
            if now >= due {
                let vk = KEYS[index];
                (self.emit)(Event::Key(vk, false))?;
                let duration = (self.interval / 2).min(Duration::from_millis(20));
                self.held = Some((vk, now + duration));
                self.next = (index + 1 < KEYS.len()).then_some((index + 1, now + self.interval));
            }
        }
        Ok(())
    }
}

impl<F: FnMut(Event) -> io::Result<()>> Drop for Discard<F> {
    fn drop(&mut self) {
        let _ = self.cancel();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn simulate(events: &[(u64, bool, bool)], stop_ms: u64) -> Vec<(u64, Event)> {
        let start = Instant::now();
        let time = std::cell::Cell::new(0);
        let mut inputs = vec![];
        let mut discard = Discard::new(
            Config {
                hold_ms: 300,
                interval_ms: 30,
                ..Config::default()
            },
            |event| {
                inputs.push((time.get(), event));
                Ok(())
            },
        );
        let mut down = false;
        for ms in 0..=stop_ms {
            time.set(ms);
            let mut pressed = false;
            if let Some(&(_, edge, held)) = events.iter().find(|e| e.0 == ms) {
                pressed = edge;
                down = held;
            }
            discard
                .update(pressed, down, start + Duration::from_millis(ms))
                .unwrap();
        }
        drop(discard);
        inputs
    }

    #[test]
    fn short_taps_never_generate_additional_input() {
        for events in [
            vec![(0, true, true), (299, false, false)],
            vec![(299, true, false)],
        ] {
            assert!(simulate(&events, 900).is_empty());
        }
    }

    #[test]
    fn release_after_threshold_and_indefinite_hold_both_finish_exactly_once() {
        for events in [
            vec![(0, true, true), (301, false, false)],
            vec![(0, true, true)],
        ] {
            let steps = simulate(&events, 3000);
            assert_eq!(steps.len(), 29);
            assert_eq!(steps[0], (300, Event::ReleaseTrigger));
            for (i, vk) in b"1G2G3G4G5G6G7G".iter().enumerate() {
                let at = 300 + i as u64 * 30;
                assert_eq!(steps[i * 2 + 1], (at, Event::Key(*vk, false)));
                assert_eq!(steps[i * 2 + 2], (at + 15, Event::Key(*vk, true)));
            }
        }
    }

    #[test]
    fn another_round_requires_release_and_a_new_full_hold() {
        let events = [(0, true, true), (800, false, false), (900, true, true)];
        let starts: Vec<_> = simulate(&events, 2500)
            .into_iter()
            .filter_map(|(ms, event)| (event == Event::ReleaseTrigger).then_some(ms))
            .collect();
        assert_eq!(starts, [300, 1200]);
    }

    #[test]
    fn stopping_during_a_key_releases_it_and_stops_the_sequence() {
        assert!(simulate(&[(0, true, true)], 299).is_empty());
        assert_eq!(
            simulate(&[(0, true, true)], 304),
            [
                (300, Event::ReleaseTrigger),
                (300, Event::Key(b'1', false)),
                (304, Event::Key(b'1', true))
            ]
        );
    }
}
