//! When a program that keeps the server's list of tools asks for it again. A
//! release of the server may change the list while the program runs, and no
//! answer says so for certain: a server marks a call of a changed tool only in
//! the session that listed the tools (`schema_changed`). So a mark, or a
//! refused argument, makes the program look at once, and without either it
//! looks after a long while.

use std::cell::Cell;
use std::time::{Duration, Instant};

/// How old the list may be when an agent calls.
const OLD: Duration = Duration::from_secs(600);

/// How long a look that found nothing new holds off the next one for a mark or
/// a refusal: most refused arguments are an agent's mistake.
const REST: Duration = Duration::from_secs(60);

/// What is known of the age of the list.
#[derive(Debug, Default)]
pub struct ListAge {
    /// When the server was last asked for it.
    asked_at: Cell<Option<Instant>>,
    /// When a look last found nothing new, if the last one did.
    in_vain_at: Cell<Option<Instant>>,
    /// An answer since then speaks for another list.
    is_doubted: Cell<bool>,
    /// A look is under way.
    is_looking: Cell<bool>,
}

impl ListAge {
    /// The server is asked for the list.
    pub fn asked(&self, now: Instant) {
        self.asked_at.set(Some(now));
    }

    /// An answer of the server speaks for another list.
    pub fn doubted(&self) {
        self.is_doubted.set(true);
    }

    /// Whether to look now. Who is told so looks, and then says
    /// [`ListAge::looked`]; until then nobody else does.
    pub fn begins(&self, now: Instant) -> bool {
        let is_past = |at: Option<Instant>, long: Duration| {
            at.is_some_and(|at| now.saturating_duration_since(at) >= long)
        };
        let in_vain_at = self.in_vain_at.get();
        let may_doubt = in_vain_at.is_none() || is_past(in_vain_at, REST);
        let is_due = (self.is_doubted.get() && may_doubt) || is_past(self.asked_at.get(), OLD);
        if self.is_looking.get() || !is_due {
            return false;
        }
        self.is_doubted.set(false);
        self.is_looking.set(true);
        true
    }

    /// The look is over, and found another list or not.
    pub fn looked(&self, now: Instant, is_new: bool) {
        self.in_vain_at.set((!is_new).then_some(now));
        self.is_looking.set(false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_old_list_is_looked_at_again_and_a_young_one_is_not() {
        let start = Instant::now();
        let age = ListAge::default();
        assert!(!age.begins(start + OLD), "there is no list yet");
        age.asked(start);
        assert!(!age.begins(start + OLD / 2));
        assert!(age.begins(start + OLD));
        assert!(!age.begins(start + OLD), "one look at a time");
        age.asked(start + OLD);
        age.looked(start + OLD, false);
        assert!(!age.begins(start + OLD + REST));
        assert!(age.begins(start + OLD * 2));
    }

    #[test]
    fn a_doubt_is_looked_into_at_once_but_not_again_and_again() {
        let start = Instant::now();
        let age = ListAge::default();
        age.asked(start);
        age.doubted();
        assert!(age.begins(start));
        age.looked(start, true);
        assert!(!age.begins(start));
        // What was new may be followed by more.
        age.doubted();
        assert!(age.begins(start));
        age.looked(start, false);
        age.doubted();
        assert!(!age.begins(start + REST / 2));
        // The doubt is kept until then.
        assert!(age.begins(start + REST));
    }
}
