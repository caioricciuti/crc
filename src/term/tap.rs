//! The sessions a window has open, offered to others in this process.
//!
//! A window that attaches a held session has its screen and the way to
//! its program. Offered here under the session's id, both can be used
//! without a second connection to the helper: the screen is the one the
//! window draws, and what is typed goes the way the window's keys do.
//! That holds for a helper of any age, which a connection of one's own
//! does not (see [`super::hold::watch`]).
//!
//! An offer lasts as long as the session that made it.

use super::Term;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

/// What a window offers of one session.
#[derive(Clone)]
pub struct Tap {
    /// The screen, as the window has it.
    pub term: Arc<Mutex<Term>>,
    /// Types into the program, in order with what the window types.
    pub type_in: Arc<dyn Fn(Vec<u8>) -> bool + Send + Sync>,
    /// Whether the program has ended, and how: its code, -1 for a signal
    /// or when it is not known.
    pub ended: Arc<dyn Fn() -> Option<i32> + Send + Sync>,
}

/// What a client is shown of a screen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Screen {
    pub cols: usize,
    pub rows: usize,
    /// The cursor: row, then column.
    pub cursor: (usize, usize),
    pub text: String,
}

impl Tap {
    /// The screen now, when it has changed since `seen`, with the count to
    /// pass next time. The window's own lock is held only to copy it.
    pub fn screen_since(&self, seen: Option<u64>) -> Option<(u64, Screen)> {
        let term = self.term.lock().unwrap_or_else(|e| e.into_inner());
        if seen == Some(term.generation) {
            return None;
        }
        let screen = Screen {
            cols: term.cols(),
            rows: term.rows(),
            cursor: term.cursor(),
            text: term.screen_text(),
        };
        Some((term.generation, screen))
    }
}

fn offers() -> &'static Mutex<HashMap<String, (u64, Tap)>> {
    static OFFERS: OnceLock<Mutex<HashMap<String, (u64, Tap)>>> = OnceLock::new();
    OFFERS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// An offer, withdrawn when it is dropped.
pub struct Offer {
    id: String,
    number: u64,
}

/// Offers `tap` as the session `id`. A later offer of the same id takes
/// its place, as a window that attaches again should.
pub fn offer(id: &str, tap: Tap) -> Offer {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let number = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    offers()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(id.to_owned(), (number, tap));
    Offer {
        id: id.to_owned(),
        number,
    }
}

impl Drop for Offer {
    fn drop(&mut self) {
        let mut offers = offers().lock().unwrap_or_else(|e| e.into_inner());
        // Only its own: a later offer of the same id stays.
        if offers
            .get(&self.id)
            .is_some_and(|(number, _)| *number == self.number)
        {
            offers.remove(&self.id);
        }
    }
}

/// What is offered as the session `id`, if a window has it open.
pub fn of(id: &str) -> Option<Tap> {
    offers()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(id)
        .map(|(_, tap)| tap.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tap(term: Arc<Mutex<Term>>) -> Tap {
        Tap {
            term,
            type_in: Arc::new(|_| true),
            ended: Arc::new(|| None),
        }
    }

    #[test]
    fn an_offer_lasts_as_long_as_it_is_held_and_a_later_one_takes_its_place() {
        let id = format!("tap-test-{}", std::process::id());
        assert!(of(&id).is_none());
        let first = Arc::new(Mutex::new(Term::new(10, 2)));
        let second = Arc::new(Mutex::new(Term::new(20, 4)));
        let offered = offer(&id, tap(first));
        assert_eq!(of(&id).unwrap().term.lock().unwrap().cols(), 10);
        let again = offer(&id, tap(second));
        assert_eq!(of(&id).unwrap().term.lock().unwrap().cols(), 20);
        // The first going does not take the second with it.
        drop(offered);
        assert_eq!(of(&id).unwrap().term.lock().unwrap().cols(), 20);
        drop(again);
        assert!(of(&id).is_none());
    }

    #[test]
    fn a_screen_is_given_only_when_it_changed() {
        let term = Arc::new(Mutex::new(Term::new(10, 2)));
        let tap = tap(term.clone());
        let (seen, screen) = tap.screen_since(None).unwrap();
        assert_eq!((screen.cols, screen.rows), (10, 2));
        assert_eq!(screen.text, "");
        assert!(tap.screen_since(Some(seen)).is_none());
        term.lock().unwrap().advance(b"hello");
        let (next, screen) = tap.screen_since(Some(seen)).unwrap();
        assert_ne!(next, seen);
        assert_eq!(screen.text, "hello");
        assert_eq!(screen.cursor, (0, 5));
    }
}
