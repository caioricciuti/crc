//! Only the highlight travels. Labels, hit targets and keyboard focus
//! move to their final state immediately, even during a second click.
use super::{Viewport, keep_animating};
use std::cell::{Cell, RefCell};
use std::time::{Duration, Instant};

const SLIDE: Duration = Duration::from_millis(170);

struct Slide {
    track: Viewport,
    from: Viewport,
    target: Viewport,
    start: Instant,
    visible: bool,
}

impl Slide {
    fn sample(&self, now: Instant) -> Viewport {
        let elapsed = now.saturating_duration_since(self.start);
        if elapsed >= SLIDE || self.from == self.target {
            return self.target;
        }
        let t = elapsed.as_secs_f32() / SLIDE.as_secs_f32();
        let mix = |a: f32, b: f32| b + (a - b) * (1.0 - t).powi(3);
        Viewport {
            x: mix(self.from.x, self.target.x),
            y: mix(self.from.y, self.target.y),
            width: mix(self.from.width, self.target.width),
            height: mix(self.from.height, self.target.height),
        }
    }

    fn update(&mut self, target: Viewport, now: Instant) -> Viewport {
        self.visible = true;
        let current = self.sample(now);
        if self.target != target {
            self.start = now;
            self.from = current;
            self.target = target;
        }
        current
    }
}

thread_local! {
    static SLIDES: RefCell<Vec<Slide>> = const { RefCell::new(Vec::new()) };
    static REDUCED: Cell<bool> = const { Cell::new(false) };
}

pub fn set_reduced_motion(reduced: bool) {
    REDUCED.set(reduced);
}

pub(super) fn reduced() -> bool {
    REDUCED.get()
}

pub(super) fn begin() {
    SLIDES.with_borrow_mut(|slides| {
        slides.retain_mut(|s| std::mem::take(&mut s.visible) && !reduced());
    });
}

/// A stationary control owns its indicator while it remains on screen.
/// Resizing, scrolling or reopening a page starts at the new location.
pub(super) fn slide(track: Viewport, target: Viewport) -> Viewport {
    if reduced() {
        return target;
    }
    SLIDES.with_borrow_mut(|slides| {
        let now = Instant::now();
        if let Some(s) = slides.iter_mut().find(|s| s.track == track) {
            let current = s.update(target, now);
            if current != target {
                keep_animating();
            }
            return current;
        }
        slides.push(Slide {
            track,
            from: target,
            target,
            start: now,
            visible: true,
        });
        target
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_reversal_continues_from_the_visible_position_and_stops() {
        let start = Instant::now();
        let left = Viewport::new(92.0, 26.0);
        let right = Viewport {
            x: 92.0,
            width: 100.0,
            ..left
        };
        let mut slide = Slide {
            track: Viewport::new(192.0, 26.0),
            from: left,
            target: left,
            start,
            visible: true,
        };
        assert_eq!(slide.update(right, start), left);
        let mid = start + SLIDE / 2;
        let at = slide.sample(mid);
        assert!(at.x > left.x && at.x < right.x && at.width > left.width);
        assert_eq!(slide.update(left, mid), at);
        assert_eq!(slide.sample(mid + SLIDE), left);
    }

    #[test]
    fn reduced_motion_and_reopened_controls_show_the_destination_immediately() {
        let track = Viewport::new(120.0, 32.0);
        let left = Viewport::new(60.0, 32.0);
        let right = Viewport { x: 60.0, ..left };
        assert_eq!(slide(track, left), left);
        begin();
        begin();
        assert_eq!(slide(track, right), right);
        set_reduced_motion(true);
        begin();
        assert_eq!(slide(track, left), left);
        set_reduced_motion(false);
    }
}
