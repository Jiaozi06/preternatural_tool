use crate::windows::{key, mouse_button, scan, send};
use crate::SLOTS;
use std::io;
use std::time::{Duration, Instant};
use windows_sys::Win32::UI::WindowsAndMessaging::{GetCursorInfo, CURSORINFO};

pub fn valid_slots(slots: &[u8]) -> bool {
    (2..=SLOTS.len()).contains(&slots.len())
        && slots
            .iter()
            .enumerate()
            .all(|(i, slot)| SLOTS.contains(slot) && !slots[..i].contains(slot))
}

pub fn resize(slots: &mut Vec<u8>, count: usize) {
    slots.truncate(count);
    for slot in 1..=SLOTS.len() as u8 {
        if slots.len() >= count {
            break;
        }
        if !slots.contains(&slot) {
            slots.push(slot);
        }
    }
}

pub fn assign(slots: &mut [u8], index: usize, slot: u8) {
    if let Some(other) = slots.iter().position(|&value| value == slot) {
        slots.swap(index, other);
    } else {
        slots[index] = slot;
    }
}

// Called by the worker, never by the low-level input callbacks. Custom game
// cursors aren't always reported, so only a dedicated hotkey may start a shot.
pub fn cursor_hidden() -> bool {
    let mut cursor = CURSORINFO {
        cbSize: std::mem::size_of::<CURSORINFO>() as u32,
        ..Default::default()
    };
    unsafe { GetCursorInfo(&mut cursor) != 0 && cursor.flags == 0 }
}

const HOLD: Duration = Duration::from_millis(20);
const EQUIP: Duration = Duration::from_millis(80);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Button {
    Slot(u8),
    Left,
}

pub fn emit(button: Button, up: bool) -> io::Result<()> {
    let event = match button {
        Button::Slot(slot) => key(scan(u32::from(b'0' + slot))?, up),
        Button::Left => mouse_button(1, up).expect("left mouse button"),
    };
    send(&[event])
}

#[derive(Clone, Copy)]
enum Step {
    ReleaseFirst,
    Fire,
    ReleaseLeft,
    SelectNext,
    ReleaseNext,
    Ready,
}

pub struct GunCycle<'a, F: FnMut(Button, bool) -> io::Result<()>> {
    slots: &'a [u8],
    selected: Option<usize>,
    delay: Duration,
    cooldown: Duration,
    pending: Option<(Step, Instant)>,
    cooldown_until: Option<Instant>,
    emit: F,
}

impl<'a, F: FnMut(Button, bool) -> io::Result<()>> GunCycle<'a, F> {
    #[allow(dead_code)]
    pub fn new(slots: &'a [u8], delay_ms: u32, emit: F) -> Self {
        Self::with_cooldown(slots, delay_ms, 0, emit)
    }

    pub fn with_cooldown(slots: &'a [u8], delay_ms: u32, cooldown_ms: u32, emit: F) -> Self {
        debug_assert!(valid_slots(slots));
        Self {
            slots,
            delay: Duration::from_millis(u64::from(delay_ms)),
            cooldown: Duration::from_millis(u64::from(cooldown_ms)),
            emit,
            selected: None,
            pending: None,
            cooldown_until: None,
        }
    }

    pub fn active(&self) -> bool {
        self.pending.is_some() || self.cooldown_until.is_some()
    }

    pub fn cancel(&mut self, physical_left: bool) -> io::Result<()> {
        match self.pending {
            Some((Step::ReleaseLeft, _)) if !physical_left => (self.emit)(Button::Left, true)?,
            Some((Step::ReleaseFirst | Step::ReleaseNext, _)) => {
                (self.emit)(Button::Slot(self.slots[self.selected.unwrap()]), true)?;
            }
            _ => {}
        }
        self.pending = None;
        self.selected = None;
        self.cooldown_until = None;
        Ok(())
    }

    #[allow(dead_code)]
    pub fn update(&mut self, pressed: bool, now: Instant) -> io::Result<()> {
        self.update_with_attack(pressed, now, true)
    }

    pub fn update_with_attack(
        &mut self,
        pressed: bool,
        now: Instant,
        auto_attack: bool,
    ) -> io::Result<()> {
        self.update_mode(pressed, pressed, now, auto_attack, false)
    }

    pub fn update_mode(
        &mut self,
        pressed: bool,
        held: bool,
        now: Instant,
        auto_attack: bool,
        continuous: bool,
    ) -> io::Result<()> {
        if self.cooldown_until.is_some_and(|until| now >= until) {
            self.cooldown_until = None;
        }
        if self.cooldown_until.is_some() {
            return Ok(());
        }
        if continuous && !held {
            if self.pending.is_some() {
                self.cancel(false)?;
            }
            return Ok(());
        }
        // Never buffer a press made during another shot or weapon change.
        let step = match self.pending {
            Some((_, due)) if now < due => return Ok(()),
            Some((step, _)) => step,
            None if !pressed => return Ok(()),
            None if auto_attack && self.selected.is_some() => Step::Fire,
            None => Step::SelectNext,
        };
        let (following, wait) = match step {
            Step::SelectNext => {
                let next = self.selected.map_or(0, |i| (i + 1) % self.slots.len());
                (self.emit)(Button::Slot(self.slots[next]), false)?;
                let next_step = if self.selected.is_none() {
                    Step::ReleaseFirst
                } else {
                    Step::ReleaseNext
                };
                self.selected = Some(next);
                (next_step, HOLD)
            }
            Step::ReleaseFirst | Step::ReleaseNext => {
                (self.emit)(Button::Slot(self.slots[self.selected.unwrap()]), true)?;
                let next = if auto_attack && (continuous || matches!(step, Step::ReleaseFirst)) {
                    Step::Fire
                } else {
                    Step::Ready
                };
                let boundary = matches!(step, Step::ReleaseNext);
                if boundary && !self.cooldown.is_zero() {
                    self.cooldown_until = Some(now + self.cooldown);
                }
                (
                    next,
                    EQUIP
                        + if boundary {
                            self.cooldown
                        } else {
                            Duration::ZERO
                        },
                )
            }
            Step::Fire => {
                if !auto_attack {
                    self.pending = Some((Step::Ready, now + EQUIP));
                    return Ok(());
                }
                (self.emit)(Button::Left, false)?;
                (Step::ReleaseLeft, HOLD)
            }
            Step::ReleaseLeft => {
                (self.emit)(Button::Left, true)?;
                (Step::SelectNext, self.delay)
            }
            Step::Ready => {
                self.pending = None;
                return Ok(());
            }
        };
        self.pending = Some((following, now.max(Instant::now()) + wait));
        Ok(())
    }
}

impl<F: FnMut(Button, bool) -> io::Result<()>> Drop for GunCycle<'_, F> {
    fn drop(&mut self) {
        let _ = self.cancel(false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Button::{Left, Slot};

    #[test]
    fn changing_count_and_order_preserves_distinct_slots() {
        let mut slots = vec![7, 3, 1];
        assign(&mut slots, 0, 1);
        assert_eq!(slots, [1, 3, 7]);
        assign(&mut slots, 1, 6);
        resize(&mut slots, 7);
        assert_eq!(slots, [1, 6, 7, 2, 3, 4, 5]);
        assert!(valid_slots(&slots));
        resize(&mut slots, 2);
        assert_eq!(slots, [1, 6]);
        for bad in [&[1][..], &[2, 2], &[3, 0], &[1, 8]] {
            assert!(!valid_slots(bad));
        }
    }

    #[test]
    fn one_shot_per_edge_respects_delay_and_wraps_in_custom_order() {
        let mut events = Vec::new();
        let mut cycle = GunCycle::new(&[7, 3, 5], 150, |key, up| {
            events.push((key, up));
            Ok(())
        });
        let start = Instant::now() + Duration::from_secs(1);
        let mut tick = |ms, pressed| {
            cycle
                .update(pressed, start + Duration::from_millis(ms))
                .unwrap()
        };
        tick(0, true);
        tick(20, false);
        tick(100, false);
        tick(120, false);
        tick(269, true);
        tick(270, false);
        tick(290, false);
        tick(370, true);
        tick(450, false);
        assert!(!cycle.active());
        for ms in [500, 1000] {
            for dt in [0, 20, 170, 190, 270] {
                cycle
                    .update(dt == 0, start + Duration::from_millis(ms + dt))
                    .unwrap();
            }
            assert!(!cycle.active());
        }
        drop(cycle);
        let expected: Vec<_> = [Slot(7), Left, Slot(3), Left, Slot(5), Left, Slot(7)]
            .into_iter()
            .flat_map(|b| [(b, false), (b, true)])
            .collect();
        assert_eq!(events, expected);
    }

    #[test]
    fn interruption_releases_held_inputs_without_finishing_or_replaying_the_shot() {
        for count in 1..=6 {
            let mut events = Vec::new();
            let mut cycle = GunCycle::new(&[4, 7], 150, |key, up| {
                events.push((key, up));
                Ok(())
            });
            let start = Instant::now();
            for step in 0..count {
                cycle
                    .update(step == 0, start + Duration::from_secs(step))
                    .unwrap();
            }
            cycle.cancel(false).unwrap();
            cycle
                .update(false, start + Duration::from_secs(10))
                .unwrap();
            assert!(!cycle.active());
            cycle.update(true, start + Duration::from_secs(12)).unwrap();
            drop(cycle);
            let expected: Vec<_> = [Slot(4), Left, Slot(7)]
                .into_iter()
                .take(count.div_ceil(2) as usize)
                .chain([Slot(4)])
                .flat_map(|b| [(b, false), (b, true)])
                .collect();
            assert_eq!(events, expected);
        }
    }

    #[test]
    fn real_left_click_takes_over_without_a_synthetic_release_or_switch() {
        let mut events = Vec::new();
        let mut cycle = GunCycle::new(&[1, 2], 0, |key, up| {
            events.push((key, up));
            Ok(())
        });
        let start = Instant::now() + Duration::from_secs(1);
        for step in 0..3 {
            cycle
                .update(step == 0, start + Duration::from_secs(step))
                .unwrap();
        }
        cycle.cancel(true).unwrap();
        drop(cycle);
        assert_eq!(events, [(Slot(1), false), (Slot(1), true), (Left, false)]);
    }

    #[test]
    fn space_guard_only_switches_slots_and_never_emits_mouse_buttons() {
        let mut events = Vec::new();
        let mut cycle = GunCycle::new(&[7, 3, 5], 150, |key, up| {
            events.push((key, up));
            Ok(())
        });
        let start = Instant::now() + Duration::from_secs(1);
        for (offset, pressed) in [(0, true), (20, false), (100, false), (200, true)] {
            cycle
                .update_with_attack(pressed, start + Duration::from_millis(offset), false)
                .unwrap();
        }
        drop(cycle);
        assert_eq!(
            events,
            [
                (Slot(7), false),
                (Slot(7), true),
                (Slot(3), false),
                (Slot(3), true)
            ]
        );
        assert!(!events.iter().any(|(button, _)| matches!(button, Left)));
    }

    #[test]
    fn held_mode_repeats_after_each_switch_and_obeys_cooldown() {
        let events = std::cell::RefCell::new(Vec::new());
        let mut cycle = GunCycle::with_cooldown(&[7, 3], 0, 100, |key, up| {
            events.borrow_mut().push((key, up));
            Ok(())
        });
        let start = Instant::now() + Duration::from_secs(1);
        for offset in [0, 20, 100, 120, 121, 141] {
            cycle
                .update_mode(
                    true,
                    true,
                    start + Duration::from_millis(offset),
                    true,
                    true,
                )
                .unwrap();
        }
        assert_eq!(
            *events.borrow(),
            [
                (Slot(7), false),
                (Slot(7), true),
                (Left, false),
                (Left, true),
                (Slot(3), false),
                (Slot(3), true),
            ]
        );
        assert!(cycle.active());
        cycle
            .update_mode(true, true, start + Duration::from_millis(240), true, true)
            .unwrap();
        assert_eq!(events.borrow().len(), 6);
        cycle
            .update_mode(true, true, start + Duration::from_millis(321), true, true)
            .unwrap();
        assert_eq!(events.borrow().last(), Some(&(Left, false)));
        cycle
            .update_mode(false, false, start + Duration::from_millis(322), true, true)
            .unwrap();
        assert_eq!(events.borrow().last(), Some(&(Left, true)));
        assert!(!cycle.active());
    }
}
