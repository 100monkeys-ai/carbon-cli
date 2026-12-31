//! The starts that were checked, and the helper that works from each (Carbon
//! Forge ADR-0249, clause 17).
//!
//! A start serves one helper. The harness says which one came of it only after
//! the helper began to run, and of one in the foreground only when it has ended.
//! Until then a helper that appears has a place among the open starts of its
//! type, and may work from one that names its seat and item. What the harness
//! says then holds: the start is the reported helper's, and one that worked
//! from it in its place moves to a start alike or stops.

use std::collections::{HashMap, HashSet};

use crate::orders::{Item, Work};

/// Why a helper that worked does so no longer.
const STOPPED: &str =
    "You can't work from that start any more: it was another helper's, or it is over.";

/// A start that was checked.
#[derive(Debug, Clone)]
pub struct Checked {
    /// How many were checked before it.
    nth: u64,
    /// The harness's id of the call that made it.
    call: String,
    /// The agent that made it.
    pub by: String,
    pub work: Work,
    /// The helper that came of it, once that is known. Until then it is open.
    helper: Option<String>,
    /// The helper that works from it.
    user: Option<String>,
}

/// A helper the harness runs.
#[derive(Debug, Clone)]
struct Seen {
    /// How many starts had been checked when it appeared.
    before: u64,
    /// The type of ours that its own type means, if any.
    kind: Option<String>,
    /// Whether its type is that one, and not another of the same short name.
    is_of_kind: bool,
    /// Whether it has a place among the open starts of `kind`.
    has_place: bool,
    /// The call of the start it came of, once that is known.
    start: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct Starts {
    /// How many starts were checked.
    count: u64,
    /// The calls that made them, by the harness's ids.
    calls: HashSet<String>,
    checked: Vec<Checked>,
    /// The helpers that appeared. They are kept as long as this program runs: a
    /// helper that has ended can be woken.
    appeared: HashMap<String, Seen>,
    /// The item of each helper whose start was found, none for a type without
    /// one; or why it can't work.
    works: HashMap<String, Result<Option<Item>, String>>,
    /// How many turns of each agent have ended.
    turns: HashMap<String, u64>,
}

impl Starts {
    /// The start that the agent `by` makes with this `call` was checked. The
    /// harness may ask twice about one call; that is one start.
    pub fn begin(&mut self, call: String, work: Work, by: String) {
        if !self.calls.insert(call.clone()) {
            return;
        }
        self.checked.push(Checked {
            nth: self.count,
            call,
            by,
            work,
            helper: None,
            user: None,
        });
        self.count += 1;
    }

    /// The harness runs `agent`. `kind` is the type of ours that its own type
    /// means, and whether it is that type. It takes a place among the open
    /// starts of `kind`; where none is free it can't work until the harness
    /// says which start it came of. One of another type uses the place up too:
    /// the start was its own. The first word on a helper stays: one that is
    /// woken appears again.
    pub fn appears(&mut self, agent: String, kind: Option<(&str, bool)>) {
        if self.appeared.contains_key(&agent) {
            return;
        }
        let has_place = kind.is_some_and(|(kind, _)| self.open(kind) > self.placed(kind));
        let seen = Seen {
            before: self.count,
            kind: kind.map(|(kind, _)| kind.to_string()),
            is_of_kind: kind.is_some_and(|(_, is_of_kind)| is_of_kind),
            has_place,
            start: None,
        };
        self.appeared.insert(agent, seen);
    }

    /// The start that this `call` made has run, and `helper` came of it. Where
    /// the harness did not say which, the start stays open until its turn ends.
    pub fn ran(&mut self, call: &str, helper: Option<&str>) {
        let (Some(at), Some(helper)) = (self.open_at(call), helper.map(str::to_owned)) else {
            return;
        };
        let user = self.checked[at].user.clone();
        let work = self.checked[at].work.clone();
        self.checked[at].helper = Some(helper.clone());
        let before = self.count;
        let seen = self.appeared.entry(helper.clone()).or_insert_with(|| Seen {
            before,
            kind: Some(work.kind.clone()),
            is_of_kind: true,
            has_place: false,
            start: None,
        });
        // One that is started again keeps the start it has.
        let is_new = seen.start.is_none();
        if is_new {
            seen.start = Some(call.to_string());
        }
        if user.as_ref() != Some(&helper) {
            self.checked[at].user = None;
            if is_new {
                // From here on `at` may be another start's place.
                self.moves(&helper, at);
            }
            if let Some(other) = user {
                self.moves_on(&other, &work);
            }
        }
        self.settle(&work.kind);
    }

    /// The start that this `call` made has failed or was denied. No helper goes
    /// on from it: one in the background never began, and one in the foreground
    /// has ended.
    pub fn fails(&mut self, call: &str) {
        if let Some(at) = self.open_at(call) {
            self.end(at);
        }
    }

    /// The turn of the agent `by` has ended. The harness has reported each of
    /// its starts that ran by then, so no helper comes of the others.
    pub fn turn_ends(&mut self, by: &str) {
        *self.turns.entry(by.to_string()).or_default() += 1;
        self.end_those_of(by);
    }

    /// How many turns of the agent `by` have ended: another number later says
    /// that the turn it was in is over.
    pub fn turns_of(&self, by: &str) -> u64 {
        self.turns.get(by).copied().unwrap_or_default()
    }

    /// Takes the start of this `work` for `agent`: its own where that is known,
    /// else the last open one checked before it appeared. None where there is
    /// none, where another helper works from it, or `agent` works already.
    pub fn take(&mut self, agent: &str, work: &Work) -> Option<Checked> {
        let seen = self.appeared.get(agent)?;
        if self.works_from_one(agent) {
            return None;
        }
        let at = if let Some(call) = &seen.start {
            let is_own = |c: &Checked| c.call == *call && c.work == *work && c.user.is_none();
            self.checked.iter().position(is_own)?
        } else {
            if !seen.has_place || !seen.is_of_kind {
                return None;
            }
            self.last_open(work, seen.before)?
        };
        self.checked[at].user = Some(agent.to_string());
        Some(self.checked[at].clone())
    }

    /// `agent` could not begin yet, so nobody works from the start it took.
    pub fn give_back(&mut self, agent: &str) {
        for start in &mut self.checked {
            if start.user.as_deref() == Some(agent) {
                start.user = None;
            }
        }
    }

    /// Whether `agent` has taken a start and still has it.
    pub fn works_from_one(&self, agent: &str) -> bool {
        let mut users = self.checked.iter().map(|c| c.user.as_deref());
        users.any(|user| user == Some(agent))
    }

    /// The item `agent` works from, none for a type without one, or why it
    /// can't work; none before its first call.
    pub fn work_of(&self, agent: &str) -> Option<Result<Option<Item>, String>> {
        self.works.get(agent).cloned()
    }

    /// `agent` works from this, or can't for this reason. One that works is
    /// not stopped by a second call it made beside the first.
    pub fn give(&mut self, agent: String, work: Result<Option<Item>, String>) {
        if work.is_ok() || !matches!(self.works.get(&agent), Some(Ok(_))) {
            self.works.insert(agent, work);
        }
    }

    /// Where the open start of this `call` is.
    fn open_at(&self, call: &str) -> Option<usize> {
        let is_it = |c: &Checked| c.call == call && c.helper.is_none();
        self.checked.iter().position(is_it)
    }

    /// The last open start of this `work` that nobody works from, among the
    /// first `before`.
    fn last_open(&self, work: &Work, before: u64) -> Option<usize> {
        let is_free = |c: &Checked| c.helper.is_none() && c.user.is_none();
        self.checked
            .iter()
            .rposition(|c| is_free(c) && c.nth < before && c.work == *work)
    }

    /// How many starts of this type are open.
    fn open(&self, kind: &str) -> usize {
        let is_open = |c: &&Checked| c.helper.is_none() && c.work.kind == kind;
        self.checked.iter().filter(is_open).count()
    }

    /// How many helpers have a place among them.
    fn placed(&self, kind: &str) -> usize {
        let is_placed = |s: &&Seen| has_place_in(s, kind);
        self.appeared.values().filter(is_placed).count()
    }

    /// Without an open start of this type no helper has a place among them.
    fn settle(&mut self, kind: &str) {
        if self.open(kind) > 0 {
            return;
        }
        for seen in self.appeared.values_mut() {
            if has_place_in(seen, kind) {
                seen.has_place = false;
            }
        }
    }

    /// `helper` came of the start at `at`. Where it took another one before
    /// that was known, it changes to its own; if that names other work, it was
    /// not started on what it works from, and stops.
    fn moves(&mut self, helper: &str, at: usize) {
        if !self.works_from_one(helper) {
            return;
        }
        let took = |c: &&Checked| c.user.as_deref() == Some(helper);
        let took = self.checked.iter().find(took);
        let is_alike = took.is_some_and(|c| c.work == self.checked[at].work);
        self.give_back(helper);
        if is_alike {
            self.checked[at].user = Some(helper.to_string());
        } else {
            self.stops(helper);
        }
    }

    /// The start of this `work` from which `other` worked is another helper's.
    /// `other` goes on from an open one alike, or stops.
    fn moves_on(&mut self, other: &str, work: &Work) {
        let before = self.appeared.get(other).map_or(0, |seen| seen.before);
        if let Some(alike) = self.last_open(work, before) {
            self.checked[alike].user = Some(other.to_string());
        } else {
            self.stops(other);
        }
    }

    /// No helper came of the start at `at`, so whoever works from it stops.
    fn end(&mut self, at: usize) {
        let start = self.checked.remove(at);
        if let Some(user) = &start.user {
            self.stops(user);
        }
        self.settle(&start.work.kind);
    }

    /// The open starts that the agent `by` made are over.
    fn end_those_of(&mut self, by: &str) {
        let is_open = |c: &Checked| c.by == by && c.helper.is_none();
        while let Some(at) = self.checked.iter().position(is_open) {
            self.end(at);
        }
    }

    /// `agent` has no start to work from any more, and those it made that are
    /// still open serve nobody.
    fn stops(&mut self, agent: &str) {
        if let Some(seen) = self.appeared.get_mut(agent) {
            seen.has_place = false;
        }
        self.works.insert(agent.to_string(), Err(STOPPED.into()));
        self.end_those_of(agent);
    }
}

/// Whether a helper has a place among the open starts of `kind`. One whose own
/// start is known needs none.
fn has_place_in(seen: &Seen, kind: &str) -> bool {
    seen.has_place && seen.start.is_none() && seen.kind.as_deref() == Some(kind)
}

#[cfg(test)]
mod tests {
    use super::*;

    const KIND: Option<(&str, bool)> = Some(("kit:hand", true));

    fn on(seat: &str) -> Work {
        Work {
            kind: "kit:hand".into(),
            seat: seat.into(),
            item: None,
        }
    }

    /// Whether `agent` took a start of `work`, as its first call does.
    fn works(starts: &mut Starts, agent: &str, work: &Work) -> bool {
        let is_taken = starts.take(agent, work).is_some();
        if is_taken {
            starts.give(agent.into(), Ok(None));
        }
        is_taken
    }

    #[test]
    fn a_helper_reported_before_it_appears_has_its_start() {
        let mut starts = Starts::default();
        starts.begin("call-1".into(), on("north"), "main".into());
        starts.ran("call-1", Some("one"));
        starts.appears("one".into(), KIND);
        starts.appears("two".into(), KIND);
        assert!(!works(&mut starts, "two", &on("north")));
        assert!(works(&mut starts, "one", &on("north")));
    }

    #[test]
    fn a_helper_works_only_from_what_its_own_start_names() {
        let mut starts = Starts::default();
        starts.begin("call-1".into(), on("north"), "main".into());
        starts.begin("call-2".into(), on("south"), "main".into());
        starts.appears("one".into(), KIND);
        starts.appears("two".into(), KIND);
        assert!(works(&mut starts, "one", &on("south")));
        starts.ran("call-1", Some("one"));
        assert!(matches!(starts.work_of("one"), Some(Err(_))));
        assert!(!works(&mut starts, "one", &on("south")));
        // The start it leaves is there for the helper that came of it.
        starts.ran("call-2", Some("two"));
        assert!(works(&mut starts, "two", &on("south")));
        assert!(works(&mut starts, "one", &on("north")));
    }

    #[test]
    fn a_helper_started_again_keeps_what_it_works_from() {
        let mut starts = Starts::default();
        starts.begin("call-1".into(), on("north"), "main".into());
        starts.appears("one".into(), KIND);
        starts.ran("call-1", Some("one"));
        assert!(works(&mut starts, "one", &on("north")));
        starts.begin("call-2".into(), on("south"), "main".into());
        starts.ran("call-2", Some("one"));
        starts.turn_ends("main");
        assert_eq!(starts.work_of("one"), Some(Ok(None)));
        // That start was used up.
        starts.appears("two".into(), KIND);
        assert!(!works(&mut starts, "two", &on("south")));
    }

    #[test]
    fn the_open_starts_of_a_helper_that_stops_are_over() {
        let mut starts = Starts::default();
        starts.begin("call-1".into(), on("south"), "main".into());
        starts.appears("one".into(), KIND);
        assert!(works(&mut starts, "one", &on("south")));
        starts.begin("call-2".into(), on("north"), "one".into());
        starts.begin("call-3".into(), on("north"), "main".into());
        starts.appears("two".into(), KIND);
        assert!(works(&mut starts, "two", &on("north")));
        // It was started on other work than it took, and stops. The one that
        // worked from its start can't go on from one that it made.
        starts.ran("call-3", Some("one"));
        for helper in ["one", "two"] {
            assert!(matches!(starts.work_of(helper), Some(Err(_))), "{helper}");
        }
        starts.appears("three".into(), KIND);
        assert!(!works(&mut starts, "three", &on("north")));
        assert!(works(&mut starts, "three", &on("south")));
    }

    #[test]
    fn a_start_that_ran_without_a_name_is_over_with_its_turn() {
        let mut starts = Starts::default();
        starts.begin("call-1".into(), on("north"), "main".into());
        starts.appears("one".into(), KIND);
        assert!(works(&mut starts, "one", &on("north")));
        starts.ran("call-1", None);
        assert_eq!(starts.work_of("one"), Some(Ok(None)));
        starts.turn_ends("main");
        assert!(matches!(starts.work_of("one"), Some(Err(_))));
    }
}
