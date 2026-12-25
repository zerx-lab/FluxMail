//! Steps through the calendar by a wheel or a touchpad. The system says how
//! far each turn goes and not where a gesture ends, and a flick on a
//! touchpad glides on long after the fingers left: one gesture is one step.

use std::time::Duration;

use nsh_core::{WheelEvent, platform::Os, prelude::*, time::Instant};

/// How far the fingers go on a touchpad for a step, in points.
const TRAVEL: f32 = 48.0;

/// A touchpad that rests this long begins another gesture.
const REST: Duration = Duration::from_millis(160);

/// The least time between the steps of a wheel's notches: as long as a step
/// takes to slide in, so a turn of several can be followed.
const NOTCH: Duration = Duration::from_millis(240);

/// Which way a step was turned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Turn {
    Sideways,
    Down,
}

/// The gesture under way.
#[derive(Default)]
struct Gesture {
    last: Option<Instant>,
    travelled: f32,
    /// How it goes on once it made its step: the rest of it does nothing.
    glide: Option<Glide>,
}

/// The fastest a gesture went, and the slowest it went after that.
struct Glide {
    peak: f32,
    slowest: f32,
}

impl Gesture {
    /// The fingers moved by `by` points at `now`: the step this completes,
    /// forward (1) or back (-1).
    fn moved(&mut self, by: f32, now: Instant) -> Option<i64> {
        let rested = self
            .last
            .is_none_or(|last| now.saturating_duration_since(last) > REST);
        let speed = by.abs();
        // Once it slows down a glide only gets slower: what speeds up again
        // is another flick.
        let flicked = self.glide.as_ref().is_some_and(|glide| {
            glide.slowest < glide.peak / 2.0 && speed > 2.0 * glide.slowest + 8.0
        });
        if rested || flicked {
            self.travelled = 0.0;
            self.glide = None;
        }
        self.last = Some(now);
        self.travelled += by;
        if let Some(glide) = &mut self.glide {
            if speed > glide.peak {
                *glide = Glide {
                    peak: speed,
                    slowest: speed,
                };
            } else {
                glide.slowest = glide.slowest.min(speed);
            }
            return None;
        }
        if self.travelled.abs() < TRAVEL {
            return None;
        }
        self.glide = Some(Glide {
            peak: speed,
            slowest: speed,
        });
        Some(way(self.travelled))
    }

    /// A wheel turned by a notch: a step at once.
    fn notched(&mut self, by: f32, now: Instant) -> Option<i64> {
        let soon = self
            .last
            .is_some_and(|last| now.saturating_duration_since(last) < NOTCH);
        if soon {
            return None;
        }
        self.last = Some(now);
        Some(way(by))
    }
}

fn way(by: f32) -> i64 {
    if by < 0.0 { -1 } else { 1 }
}

/// How far `event` goes, and which way; `None` where that way is not the
/// area's own: a `sideways` one leaves a turn down to what scrolls in it.
fn turn(event: &WheelEvent, sideways: bool) -> Option<(f32, Turn)> {
    let (x, y) = event.delta.xy();
    // Shift turns a plain wheel sideways where the system does not itself.
    let (x, y) = if event.modifiers.shift && x == 0.0 {
        (y, 0.0)
    } else {
        (x, y)
    };
    if x.abs() > 1.5 * y.abs() {
        Some((x, Turn::Sideways))
    } else if sideways || y == 0.0 {
        None
    } else {
        Some((y, Turn::Down))
    }
}

/// `area` steps by a wheel or a touchpad turned over it, only `sideways`
/// where it scrolls the other way. `on_step` hears the step, forward (1) or
/// back (-1), and which way the turn went.
pub(crate) fn turnable(area: View, sideways: bool, on_step: impl Fn(i64, Turn) + 'static) -> View {
    let gesture = stored(Gesture::default());
    area.on_wheel(move |event: &WheelEvent| {
        // With Control or Command a wheel zooms.
        if event.modifiers.ctrl || event.modifiers.cmd {
            return;
        }
        let Some((by, turn)) = turn(event, sideways) else {
            return;
        };
        let now = nsh_core::time::now();
        let step = gesture.with(|gesture| {
            if event.delta.precise() {
                gesture.moved(by, now)
            } else if by.abs() >= 1.0 || os() == Os::MacOs {
                // macOS tells a slow notch as a part of a line too.
                gesture.notched(by, now)
            } else {
                // Elsewhere those come from a touchpad or a smooth wheel.
                gesture.moved(by * TRAVEL, now)
            }
        });
        if let Some(way) = step {
            on_step(way, turn);
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The steps of turns `by` points, `every` milliseconds apart.
    fn steps(gesture: &mut Gesture, from: Instant, every: u64, by: &[f32]) -> (Vec<i64>, Instant) {
        let mut now = from;
        let mut steps = Vec::new();
        for by in by {
            now += Duration::from_millis(every);
            steps.extend(gesture.moved(*by, now));
        }
        (steps, now)
    }

    /// A hard flick on a MacBook's touchpad, as recorded: the fingers speed up
    /// long after the first step, then it glides.
    const FLICK: [f32; 18] = [
        1.0, 9.0, 22.0, 39.0, 60.0, 101.0, 124.0, 186.0, 218.0, 190.0, 150.0, 96.0, 61.0, 34.0,
        19.0, 8.0, 3.0, 1.0,
    ];

    #[test]
    fn a_flick_and_its_glide_are_one_step() {
        let mut gesture = Gesture::default();
        let (forward, end) = steps(&mut gesture, nsh_core::time::now(), 16, &FLICK);
        assert_eq!(forward, [1]);
        let back = FLICK.map(|by| -by);
        assert_eq!(steps(&mut gesture, end, 16, &back).0, [-1]);
    }

    #[test]
    fn a_second_flick_steps_again_before_the_first_has_glided_out() {
        let mut gesture = Gesture::default();
        let (_, end) = steps(&mut gesture, nsh_core::time::now(), 16, &FLICK);
        assert_eq!(steps(&mut gesture, end, 16, &FLICK).0, [1]);
    }

    #[test]
    fn a_finger_that_trembles_after_its_step_does_not_step_again() {
        let mut gesture = Gesture::default();
        let trembles = [30.0, 30.0, 6.0, -2.0, 3.0, -4.0, 5.0, 2.0, -3.0];
        assert_eq!(
            steps(&mut gesture, nsh_core::time::now(), 16, &trembles).0,
            [1]
        );
    }

    #[test]
    fn a_small_move_does_not_step_and_a_rest_forgets_it() {
        let mut gesture = Gesture::default();
        let (none, end) = steps(&mut gesture, nsh_core::time::now(), 16, &[10.0, 20.0]);
        assert!(none.is_empty());
        assert!(steps(&mut gesture, end, 400, &[20.0]).0.is_empty());
    }

    #[test]
    fn each_notch_of_a_wheel_steps_unless_they_come_at_once() {
        let mut gesture = Gesture::default();
        let from = nsh_core::time::now();
        let at = |millis| from + Duration::from_millis(millis);
        assert_eq!(gesture.notched(0.1, at(0)), Some(1));
        assert_eq!(gesture.notched(3.0, at(40)), None);
        assert_eq!(gesture.notched(3.0, at(300)), Some(1));
        assert_eq!(gesture.notched(-0.1, at(600)), Some(-1));
    }
}
