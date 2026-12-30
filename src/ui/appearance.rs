//! Follows the terminal between light and dark, by asking for its background
//! color (OSC 11) while dtop runs. The terminal's own notification (mode 2031)
//! isn't usable: crossterm can't parse it and then drops all later input.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::terminal_probe::parse_osc11;

pub const QUERY: &str = "\x1b]11;?\x1b\\";
const QUERY_INTERVAL: Duration = Duration::from_secs(2);
/// How long to wait for a reply before handing the terminal to someone else
const SETTLE_TIMEOUT: Duration = Duration::from_millis(500);

/// Decides when to query, and tracks a reply still on its way
pub struct BackgroundWatch {
    enabled: bool,
    last_query: Instant,
    /// Shared with the keyboard worker, which reads the reply
    awaiting: Arc<AtomicBool>,
}

impl BackgroundWatch {
    /// `enabled` only for a terminal that answered the startup probe
    pub fn new(enabled: bool, awaiting: Arc<AtomicBool>) -> Self {
        Self {
            enabled,
            last_query: Instant::now(),
            awaiting,
        }
    }

    /// The query to write now, if one is due
    pub fn due(&mut self) -> Option<&'static str> {
        if !self.enabled || self.last_query.elapsed() < QUERY_INTERVAL {
            return None;
        }
        self.last_query = Instant::now();
        self.awaiting.store(true, Ordering::Relaxed);
        Some(QUERY)
    }

    /// Waits for a reply on its way, which would otherwise be typed into a
    /// shell session or left on screen after dtop exits
    pub async fn settle(&self) {
        let deadline = Instant::now() + SETTLE_TIMEOUT;
        while self.awaiting.load(Ordering::Relaxed) && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
}

/// What a key event was to `BackgroundReply`
#[derive(Debug, PartialEq)]
pub enum Collected {
    /// An ordinary key
    Key,
    /// Part of a reply
    Part,
    /// The end of a reply
    Background((u8, u8, u8)),
}

/// Picks the OSC 11 reply out of the key events. crossterm has no parser for
/// it: `ESC ]` arrives as Alt+], the body as plain keys, and the terminator as
/// Alt+\ (ST) or Ctrl+G (BEL)
#[derive(Default)]
pub struct BackgroundReply {
    body: Option<String>,
    /// The last key was Esc, which may be the start of a reply split over two reads
    after_esc: bool,
}

impl BackgroundReply {
    pub fn feed(&mut self, key: KeyEvent) -> Collected {
        const PREFIX: &str = "11;rgb:";
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let control = key.modifiers.contains(KeyModifiers::CONTROL);

        let Some(body) = &mut self.body else {
            let after_esc = std::mem::replace(&mut self.after_esc, key.code == KeyCode::Esc);
            if (alt || after_esc) && key.code == KeyCode::Char(']') {
                self.body = Some(String::new());
                return Collected::Part;
            }
            return Collected::Key;
        };

        match key.code {
            // ST split over two reads arrives as Esc, then `\`
            KeyCode::Esc => return Collected::Part,
            KeyCode::Char('\\') => {}
            KeyCode::Char('g') if control => {}
            KeyCode::Char(c) if !alt && !control => {
                body.push(c);
                let valid = PREFIX.starts_with(body.as_str())
                    || body.strip_prefix(PREFIX).is_some_and(|color| {
                        color.len() <= 14
                            && color.chars().all(|c| c.is_ascii_hexdigit() || c == '/')
                    });
                if valid {
                    return Collected::Part;
                }
                self.body = None;
                return Collected::Key;
            }
            _ => {
                self.body = None;
                return Collected::Key;
            }
        }

        let reply = format!("\x1b]{body}\x07");
        self.body = None;
        parse_osc11(reply.as_bytes()).map_or(Collected::Part, Collected::Background)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(c: char, modifiers: KeyModifiers) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), modifiers)
    }

    /// Feeds a reply as crossterm delivers it
    fn feed(reply: &mut BackgroundReply, body: &str, end: KeyEvent) -> Collected {
        assert_eq!(reply.feed(key(']', KeyModifiers::ALT)), Collected::Part);
        for c in body.chars() {
            assert_eq!(reply.feed(key(c, KeyModifiers::NONE)), Collected::Part);
        }
        reply.feed(end)
    }

    #[test]
    fn reads_a_reply_with_either_terminator() {
        let mut reply = BackgroundReply::default();
        for end in [
            key('\\', KeyModifiers::ALT),
            key('g', KeyModifiers::CONTROL),
        ] {
            assert_eq!(
                feed(&mut reply, "11;rgb:ffff/ffff/ffff", end),
                Collected::Background((255, 255, 255))
            );
        }
    }

    #[test]
    fn reads_a_reply_with_a_split_terminator() {
        let mut reply = BackgroundReply::default();
        assert_eq!(reply.feed(key(']', KeyModifiers::ALT)), Collected::Part);
        for c in "11;rgb:1616/1818/1a1a".chars() {
            reply.feed(key(c, KeyModifiers::NONE));
        }
        assert_eq!(reply.feed(KeyCode::Esc.into()), Collected::Part);
        assert_eq!(
            reply.feed(key('\\', KeyModifiers::NONE)),
            Collected::Background((22, 24, 26))
        );
    }

    /// The Esc has to pass, since it may be a typed one. The rest must not be
    /// typed into dtop, where `/` opens the search
    #[test]
    fn reads_a_reply_with_a_split_start() {
        let mut reply = BackgroundReply::default();
        assert_eq!(reply.feed(KeyCode::Esc.into()), Collected::Key);
        for c in "]11;rgb:ffff/ffff/ffff".chars() {
            assert_eq!(reply.feed(key(c, KeyModifiers::NONE)), Collected::Part);
        }
        assert_eq!(
            reply.feed(key('\\', KeyModifiers::ALT)),
            Collected::Background((255, 255, 255))
        );
        // Without an Esc right before it, `]` is an ordinary key
        reply.feed(KeyCode::Esc.into());
        reply.feed(key('j', KeyModifiers::NONE));
        assert_eq!(reply.feed(key(']', KeyModifiers::NONE)), Collected::Key);
    }

    #[test]
    fn keys_that_are_not_a_reply_pass_through() {
        let mut reply = BackgroundReply::default();
        assert_eq!(reply.feed(key('q', KeyModifiers::NONE)), Collected::Key);
        // Alt+] typed by hand, then an ordinary key
        reply.feed(key(']', KeyModifiers::ALT));
        assert_eq!(reply.feed(key('q', KeyModifiers::NONE)), Collected::Key);
        assert_eq!(reply.feed(key('1', KeyModifiers::NONE)), Collected::Key);
    }
}
