//! Where a tab opens, which tab comes up when one closes, and where a moved tab may go, as
//! Chrome's TabStripModel decides them (DetermineInsertionIndex, DetermineNewSelectedIndex and
//! the opener bookkeeping around them). Agent groups play the part of Chrome's tab groups.

use super::agent_groups::{may_sit, Lane};
use super::*;
use std::cmp::Ordering;

/// What the strip's order rules need to know of a tab.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Kin<'a> {
    pub id: TabId,
    /// Its opener on the strip (`Tab::strip_opener`).
    pub opener: Option<TabId>,
    pub lane: Lane<'a>,
    /// In a folded group: not brought up in place of a closed tab.
    pub folded: bool,
}

/// The tab that comes up when tab `idx`, the one on screen, closes or leaves the window, as its
/// index once `idx` is gone: the nearest tab it opened, else the nearest tab its opener opened,
/// else its opener, else its neighbour in its group, else the next tab, to the right first.
pub(super) fn successor(tabs: &[Kin], idx: usize) -> Option<usize> {
    let n = tabs.len();
    if idx >= n || n < 2 {
        return None;
    }
    let me = tabs[idx];
    let shown = |i: usize| i != idx && !tabs[i].folded;
    let nearest =
        |want: &dyn Fn(usize) -> bool| (idx + 1..n).chain((0..idx).rev()).find(|&i| want(i));
    let opened_by = |opener: TabId| nearest(&|i| shown(i) && tabs[i].opener == Some(opener));
    let found = opened_by(me.id)
        .or_else(|| me.opener.and_then(opened_by))
        .or_else(|| {
            me.opener
                .and_then(|o| tabs.iter().position(|t| t.id == o))
                .filter(|&i| shown(i))
        })
        .or_else(|| match me.lane {
            Lane::Group(_) => [idx + 1, idx.wrapping_sub(1)]
                .into_iter()
                .find(|&i| i < n && tabs[i].lane == me.lane),
            _ => None,
        })
        .or_else(|| nearest(&shown))
        .or_else(|| nearest(&|i| i != idx))?;
    Some(if found > idx { found - 1 } else { found })
}

/// Where a tab that tab `from` opened by a link goes. In the foreground right after `from`; in
/// the background after the tabs `from` already opened there, and those they opened, so a row of
/// middle-clicks keeps its order, but never past the end of `from`'s group.
pub(super) fn link_index(tabs: &[Kin], from: usize, foreground: bool) -> usize {
    if foreground || from >= tabs.len() {
        return from + 1;
    }
    let mut family = vec![tabs[from].id];
    let mut last = None;
    for (i, t) in tabs.iter().enumerate().skip(from + 1) {
        if t.opener.is_some_and(|o| family.contains(&o)) {
            family.push(t.id);
            last = Some(i);
        } else if t.lane != Lane::Pinned {
            break;
        }
    }
    let Some(last) = last else {
        return from + 1;
    };
    let group = |i: usize| match tabs[i].lane {
        Lane::Group(key) => Some(key),
        _ => None,
    };
    (from + 1..=last)
        .find(|&i| group(i) != group(from))
        .unwrap_or(last + 1)
}

impl App {
    fn kin(&self) -> Vec<Kin<'_>> {
        self.tabs
            .iter()
            .map(|t| Kin {
                id: t.id,
                opener: t.strip_opener,
                lane: t.lane(),
                folded: self.is_folded(t),
            })
            .collect()
    }

    /// The tab shows only its icon, in a folded group.
    pub(super) fn is_folded(&self, tab: &Tab) -> bool {
        match tab.lane() {
            Lane::Group(key) => self
                .agent_groups
                .get(key)
                .is_some_and(|g| g.folded && !g.label.is_empty()),
            _ => false,
        }
    }

    /// The user went on to something else: no tab of this window counts as opened from another
    /// any more, as Chrome's ForgetAllOpeners.
    pub(super) fn forget_openers(&mut self) {
        for tab in &mut self.tabs {
            tab.strip_opener = None;
        }
    }

    /// Tab `id` left this window's strip or its place in it: the tabs it opened count as opened
    /// by its own opener, as Chrome's FixOpeners.
    pub(super) fn pass_on_openers(&mut self, id: TabId, opener: Option<TabId>) {
        for tab in &mut self.tabs {
            if tab.strip_opener == Some(id) {
                tab.strip_opener = opener.filter(|&o| o != tab.id);
            }
        }
    }

    /// The tab to bring up when tab `idx`, the active one, closes or leaves, as an index once it
    /// is gone.
    pub(super) fn successor(&self, idx: usize) -> Option<usize> {
        successor(&self.kin(), idx)
    }

    /// Where a tab opened by a link in tab `from` goes (see `link_index`).
    pub(super) fn link_index(&self, from: usize, foreground: bool) -> usize {
        link_index(&self.kin(), from, foreground)
    }

    /// Where `tab` goes when asked for `at`: pinned tabs among the pinned, the rest after them; a
    /// tab of a group inside its group, and any other tab never inside one (it goes after it).
    pub(super) fn fit(&self, at: usize, tab: &Tab) -> usize {
        let pins = self.tabs.iter().filter(|t| t.pinned).count();
        if tab.pinned {
            return at.min(pins);
        }
        let at = at.clamp(pins, self.tabs.len());
        if let Lane::Group(key) = tab.lane() {
            if let Some(run) = self.run_of(key) {
                return at.clamp(run.start, run.end);
            }
        }
        let lane = |i: Option<usize>| i.and_then(|i| self.tabs.get(i)).map(Tab::lane);
        match (lane(at.checked_sub(1)), lane(Some(at))) {
            (Some(Lane::Group(key)), right)
                if !may_sit(
                    Some(Lane::Group(key)),
                    right,
                    tab.agent.then_some(&*tab.group),
                ) =>
            {
                self.run_of(key).map_or(at, |run| run.end)
            }
            _ => at,
        }
    }

    /// Whether tab `idx`, moved to `to`, sits between tabs it may sit between.
    pub(super) fn may_land(&self, idx: usize, to: usize) -> bool {
        let (left, right) = match to.cmp(&idx) {
            Ordering::Greater => (Some(to), Some(to + 1)),
            Ordering::Less => (to.checked_sub(1), Some(to)),
            Ordering::Equal => return true,
        };
        let lane = |i: Option<usize>| i.and_then(|i| self.tabs.get(i)).map(Tab::lane);
        let tab = &self.tabs[idx];
        may_sit(lane(left), lane(right), tab.agent.then_some(&*tab.group))
    }

    /// Where moving tab `idx` one place left or right takes it, among the pinned tabs or among
    /// the rest: one place over, or past a whole group it cannot join.
    pub(super) fn step_target(&self, idx: usize, right: bool) -> Option<usize> {
        let pins = self.tabs.iter().filter(|t| t.pinned).count();
        let range = if self.tabs.get(idx)?.pinned {
            0..pins
        } else {
            pins..self.tabs.len()
        };
        let mut to = idx;
        loop {
            to = if right { to + 1 } else { to.checked_sub(1)? };
            if !range.contains(&to) {
                return None;
            }
            if self.may_land(idx, to) {
                return Some(to);
            }
        }
    }

    /// The user brought tab `idx` up. Going to a tab outside the family of the one on screen
    /// starts something else, so Chrome forgets every opener: a tab closed later hands over to
    /// its neighbour, not to a tab from long ago.
    pub(super) fn select_by_user(&mut self, idx: usize) {
        if let (Some(old), Some(new)) = (self.tabs.get(self.active), self.tabs.get(idx)) {
            if idx != self.active
                && new.strip_opener != old.strip_opener
                && new.strip_opener != Some(old.id)
                && old.strip_opener != Some(new.id)
            {
                self.forget_openers();
            }
        }
        self.activate_for(idx, ResumeCause::UserInput);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tab(id: TabId, opener: Option<TabId>) -> Kin<'static> {
        Kin {
            id,
            opener,
            lane: Lane::Free,
            folded: false,
        }
    }

    #[test]
    fn a_closed_tab_hands_over_as_in_chrome() {
        // 1 opened 2 and 3; 3 opened 4.
        let tabs = [
            tab(1, None),
            tab(2, Some(1)),
            tab(3, Some(1)),
            tab(4, Some(3)),
            tab(5, None),
        ];
        // A tab it opened comes first...
        assert_eq!(successor(&tabs, 2), Some(2));
        // ...then one its opener opened, right of it before left of it...
        assert_eq!(successor(&tabs, 1), Some(1));
        // ...then its opener.
        assert_eq!(successor(&tabs, 3), Some(2));
        // Without any, the tab to its right, or at the end the one to its left.
        assert_eq!(successor(&tabs, 4), Some(3));
        let plain = [tab(1, None), tab(2, None), tab(3, None)];
        assert_eq!(successor(&plain, 1), Some(1));
        assert_eq!(successor(&plain, 2), Some(1));
        assert_eq!(successor(&plain[..1], 0), None);
    }

    #[test]
    fn a_closed_group_tab_stays_in_its_group_and_skips_folded_ones() {
        let group = |id, lane, folded| Kin {
            id,
            opener: None,
            lane,
            folded,
        };
        let a = Lane::Group("a");
        let tabs = [
            group(1, Lane::Free, false),
            group(2, a, false),
            group(3, a, false),
            group(4, Lane::Free, false),
        ];
        // At the group's right end it goes left, inside the group.
        assert_eq!(successor(&tabs, 2), Some(1));
        let folded = [
            group(1, Lane::Free, false),
            group(2, Lane::Free, false),
            group(3, a, true),
            group(4, a, true),
        ];
        // The tab to its right is folded away: the one to its left comes up.
        assert_eq!(successor(&folded, 1), Some(0));
    }

    #[test]
    fn strip_rows_change_one_step_at_a_time() {
        use super::super::{row_change, RowChange::*};
        assert_eq!(row_change(&[1, 2, 3], &[1, 2, 3]), Same);
        assert_eq!(row_change(&[1, 2, 3], &[1, 3]), Remove(1));
        assert_eq!(row_change(&[1, 2, 3], &[1, 2, 3, 4]), Insert(3));
        assert_eq!(row_change(&[1, 2, 3, 4], &[1, 3, 4, 2]), Move(1, 3));
        assert_eq!(row_change(&[1, 2, 3, 4], &[1, 4, 2, 3]), Move(3, 1));
        assert_eq!(row_change(&[1, 2], &[2, 1]), Move(0, 1));
        assert_eq!(row_change(&[1, 2, 3], &[3]), Reset);
        assert_eq!(row_change(&[], &[1]), Insert(0));
    }

    #[test]
    fn links_open_in_order_after_their_tab() {
        // 2 is on screen; 3 and 4 it opened before, and 4 opened 5.
        let tabs = [
            tab(1, None),
            tab(2, None),
            tab(3, Some(2)),
            tab(4, Some(2)),
            tab(5, Some(4)),
            tab(6, None),
        ];
        assert_eq!(link_index(&tabs, 1, false), 5);
        assert_eq!(link_index(&tabs, 1, true), 2);
        assert_eq!(link_index(&tabs, 0, false), 1);
        // Never past the end of the opener's group.
        let a = Lane::Group("a");
        let mut grouped = tabs;
        grouped[1].lane = a;
        grouped[2].lane = a;
        assert_eq!(link_index(&grouped, 1, false), 3);
    }
}
