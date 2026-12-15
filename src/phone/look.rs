//! One held session, looked at by one client.
//!
//! When a window of this process has the session open, its own screen is
//! the one shown and what is typed goes the way its keys do (see
//! [`crate::term::tap`]): that works for a helper of any age, and the
//! client sees what the window shows. Otherwise the helper is looked on
//! directly: it sends what the program prints, and a terminal of our own,
//! never drawn, turns that into the screen.
//!
//! Either way the client is sent the screen as text whenever it has
//! changed, at most every [`PACE`], so a burst of output becomes a few
//! screens and not one message per write.

use super::{Out, say};
use crate::json::{self, Value};
use crate::term::Term;
use crate::term::hold::{self, Frame};
use crate::term::tap::{self, Screen, Tap};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// The least time between two screens sent.
const PACE: Duration = Duration::from_millis(50);

/// The way to the program.
enum Way {
    Window(Tap),
    Helper(UnixStream),
}

pub(crate) struct Look {
    id: String,
    way: Way,
    over: Arc<AtomicBool>,
}

/// What ended a look: the program, with its code, or nothing yet.
type Ended = Option<i32>;

impl Look {
    /// Starts looking at the session `id`, saying what is seen to `out`.
    pub(crate) fn start(id: &str, out: Out) -> std::io::Result<Look> {
        let over = Arc::new(AtomicBool::new(false));
        let way = match tap::of(id) {
            Some(tap) => {
                let seen = tap.clone();
                let mut count = None;
                send_screens(id, out, over.clone(), move || {
                    let screen = seen.screen_since(count).map(|(next, screen)| {
                        count = Some(next);
                        screen
                    });
                    (screen, (seen.ended)())
                });
                Way::Window(tap)
            }
            None => {
                let socket = hold::watch(id)?;
                let seen = read_helper(socket.try_clone()?);
                let mut count = 0;
                send_screens(id, out, over.clone(), move || {
                    let seen = seen.lock().unwrap_or_else(|e| e.into_inner());
                    if seen.changes == count {
                        return (None, None);
                    }
                    count = seen.changes;
                    let screen = Screen {
                        cols: seen.term.cols(),
                        rows: seen.term.rows(),
                        cursor: seen.term.cursor(),
                        text: seen.term.screen_text(),
                    };
                    (Some(screen), seen.ended)
                });
                Way::Helper(socket)
            }
        };
        Ok(Look {
            id: id.to_owned(),
            way,
            over,
        })
    }

    /// Keep both writes on this look. A terminal may treat Enter in the
    /// same write as pasted text, so give it a separate turn.
    pub(crate) fn input(&mut self, id: &str, text: &str, enter: bool) -> bool {
        if self.id != id || text.is_empty() || !self.type_in(text.as_bytes()) {
            return false;
        }
        if enter {
            std::thread::sleep(Duration::from_millis(80));
            return self.type_in(b"\r");
        }
        true
    }

    fn type_in(&mut self, bytes: &[u8]) -> bool {
        match &mut self.way {
            Way::Window(tap) => (tap.ended)().is_none() && (tap.type_in)(bytes.to_vec()),
            Way::Helper(socket) => hold::send(socket, &Frame::Input(bytes.to_vec())).is_ok(),
        }
    }
}

impl Drop for Look {
    fn drop(&mut self) {
        self.over.store(true, Ordering::Release);
        if let Way::Helper(socket) = &self.way {
            let _ = socket.shutdown(Shutdown::Both);
        }
    }
}

/// The sender: asks `look` for the screen every [`PACE`] and says it when
/// it is not the one said last, until the look is over, the client is
/// gone, or the program has ended, which is said too.
fn send_screens(
    id: &str,
    out: Out,
    over: Arc<AtomicBool>,
    mut look: impl FnMut() -> (Option<Screen>, Ended) + Send + 'static,
) {
    let id = id.to_owned();
    std::thread::spawn(move || {
        let mut last: Option<Screen> = None;
        while !over.load(Ordering::Acquire) {
            std::thread::sleep(PACE);
            let (screen, ended) = look();
            if let Some(screen) = screen
                && last.as_ref() != Some(&screen)
            {
                let said = json::object([
                    ("id", json::string(&id)),
                    ("cols", json::number(screen.cols)),
                    ("rows", json::number(screen.rows)),
                    ("row", json::number(screen.cursor.0)),
                    ("col", json::number(screen.cursor.1)),
                    ("text", json::string(&screen.text)),
                ]);
                if !say(&out, &json::object([("screen", said)])) {
                    return;
                }
                last = Some(screen);
            }
            if let Some(code) = ended {
                let _ = say(
                    &out,
                    &json::object([
                        ("gone", json::string(&id)),
                        ("code", Value::Number(code.to_string())),
                    ]),
                );
                return;
            }
        }
    });
}

/// What the reader of a helper has seen.
struct Seen {
    term: Term,
    /// Counts what was read, so the sender knows there is something new.
    changes: u64,
    /// The program ended, with this code, or the helper went.
    ended: Ended,
}

/// The reader of a helper looked on directly: its frames into a terminal
/// of our own, until the program ends or the helper is gone.
fn read_helper(mut reading: UnixStream) -> Arc<Mutex<Seen>> {
    let seen = Arc::new(Mutex::new(Seen {
        term: Term::new(80, 24),
        changes: 0,
        ended: None,
    }));
    let shared = seen.clone();
    std::thread::spawn(move || {
        let code = loop {
            let frame = hold::receive(&mut reading);
            let mut seen = shared.lock().unwrap_or_else(|e| e.into_inner());
            match frame {
                Ok(Frame::Size(cols, rows)) => seen.term.resize(cols.max(1), rows.max(1)),
                Ok(Frame::Output(bytes)) => {
                    seen.term.advance(&bytes);
                    // Answers to the program's questions are the window's
                    // to give, and so is its clipboard.
                    let _ = seen.term.take_replies();
                    let _ = seen.term.take_clipboard();
                    let _ = seen.term.take_notices();
                }
                Ok(Frame::Exited(code)) => break code,
                Ok(_) => {}
                Err(_) => break -1,
            }
            seen.changes += 1;
        };
        let mut seen = shared.lock().unwrap_or_else(|e| e.into_inner());
        seen.ended = Some(code);
        seen.changes += 1;
    });
    seen
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phone_input_stays_on_the_named_session() {
        let (tx, rx) = std::sync::mpsc::channel();
        let mut look = Look {
            id: "garden".into(),
            way: Way::Window(Tap {
                term: Arc::new(Mutex::new(Term::new(80, 24))),
                type_in: Arc::new(move |bytes| tx.send(bytes).is_ok()),
                ended: Arc::new(|| None),
            }),
            over: Arc::new(AtomicBool::new(false)),
        };
        assert!(!look.input("other", "lost", true));
        assert!(!look.input("", "lost", false));
        assert!(!look.input("garden", "", true));
        assert!(look.input("garden", "hello", true));
        assert!(look.input("garden", "1", false));
        assert_eq!(rx.try_recv().unwrap(), b"hello");
        assert_eq!(rx.try_recv().unwrap(), b"\r");
        assert_eq!(rx.try_recv().unwrap(), b"1");
        assert!(rx.try_recv().is_err());
        drop(rx);
        assert!(!look.input("garden", "closed", true));
    }
}
