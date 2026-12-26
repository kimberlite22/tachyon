//! Agent tab groups: the unpinned tabs one agent session opened sit side by side behind a chip
//! with the few words the agent gave: what it is doing, or what the user should do in its tabs. The
//! agent can change them at any time or clear them; a group without words shows no chip. A group
//! starts open, as in Chrome; clicking the chip folds it to its tabs' icons and opens it again.
//!
//! A group is one of Chrome's tab groups among the user's tabs: it opens where Chrome opens a new
//! tab, stays where it is, and no other tab is dropped into it. The user can drag an agent's tab out
//! of its group; it stays the agent's tab, drawn as a plain one, until they drop it back beside
//! the group.

use super::menu::GroupAction;
use super::*;

/// The most characters a label keeps: a short task, or a short note to the user.
const LABEL_MAX: usize = 32;
/// A chip's slot besides its label's text, in logical pixels, as app.slint's AgentGroup lays it
/// out: 3px to the band's edge, 4px into the band, 8px padding, the label, 8px padding, and 4px
/// before the first tab's slot.
pub(super) const CHIP_EXTRA: f32 = 27.0;

/// An agent's tab group, shared by every window it has tabs in.
#[derive(Clone, Debug, Default)]
pub(super) struct AgentGroup {
    /// What the agent said it is doing, cleaned; empty until it says.
    pub label: String,
    /// Shows only its tabs' icons; open, the default, they take full width.
    pub folded: bool,
}

/// Where a tab sits on the strip: among the pinned tabs, in an agent's group, or among the rest.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Lane<'a> {
    Pinned,
    /// The user's own tabs, and agent tabs dragged out of their group.
    Free,
    /// One agent session's group, by the session's key.
    Group(&'a str),
}

impl Tab {
    pub(super) fn lane(&self) -> Lane<'_> {
        if self.pinned {
            Lane::Pinned
        } else if self.agent && !self.loose {
            Lane::Group(&self.group)
        } else {
            Lane::Free
        }
    }
}

/// Whether a tab may sit between neighbours in `left` and `right`: never inside a group other
/// than its own. `own` is the agent group the tab belongs to, if it is an agent's tab.
pub(super) fn may_sit(left: Option<Lane>, right: Option<Lane>, own: Option<&str>) -> bool {
    match (left, right) {
        (Some(Lane::Group(a)), Some(Lane::Group(b))) if a == b => own == Some(a),
        _ => true,
    }
}

/// The number the strip knows an agent group by, the same in every window; 0 is no group.
pub(super) fn group_id(key: &str) -> i32 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    key.hash(&mut hasher);
    ((hasher.finish() >> 33) as i32).max(1)
}

/// What an agent gave as its label, made fit for a chip: one line, single spaces, at most
/// `LABEL_MAX` characters, cut between words where it can be.
pub(super) fn clean_label(raw: &str) -> String {
    let raw: String = raw.chars().filter(|c| !c.is_control()).collect();
    let mut out = String::new();
    for word in raw.split_whitespace() {
        let len = out.chars().count();
        let next = if out.is_empty() { 0 } else { len + 1 } + word.chars().count();
        if next > LABEL_MAX {
            if out.is_empty() {
                out = word.chars().take(LABEL_MAX).collect();
            }
            break;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(word);
    }
    out
}

/// The strip's order in the shape Chrome keeps it, as indices into `lanes`: the pinned tabs
/// first, and each group's tabs side by side where its first tab is. Every other tab keeps its
/// place.
pub(super) fn gather(lanes: &[Lane]) -> Vec<usize> {
    let mut order: Vec<usize> = (0..lanes.len())
        .filter(|&i| lanes[i] == Lane::Pinned)
        .collect();
    let mut seen: Vec<&str> = Vec::new();
    for (i, lane) in lanes.iter().enumerate() {
        match *lane {
            Lane::Pinned => {}
            Lane::Free => order.push(i),
            Lane::Group(key) if !seen.contains(&key) => {
                seen.push(key);
                order.extend((i..lanes.len()).filter(|&j| lanes[j] == *lane));
            }
            Lane::Group(_) => {}
        }
    }
    order
}

/// A tab's place among the strip's agent groups, as its TabData carries it to the strip.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Slot {
    pub grouped: bool,
    pub group_start: bool,
    pub group_first: usize,
    pub group_last: usize,
    pub folded: bool,
    /// Folded tabs before this one.
    pub icons_before: usize,
    /// The width of the chips at or before this tab's slot.
    pub lead: f32,
    /// On a group's first tab: its chip's slot.
    pub chip_w: f32,
}

/// The strip's totals over its agent groups.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Totals {
    pub folded: usize,
    pub chips: f32,
}

/// Lays out the agent groups of a strip in its order: whether each group (by key) is open, and
/// how wide its chip's slot is.
pub(super) fn slots(
    lanes: &[Lane],
    open: impl Fn(&str) -> bool,
    chip_w: impl Fn(&str) -> f32,
) -> (Vec<Slot>, Totals) {
    let mut out = vec![Slot::default(); lanes.len()];
    let mut totals = Totals::default();
    let mut i = 0;
    while i < lanes.len() {
        let Lane::Group(key) = lanes[i] else {
            out[i].icons_before = totals.folded;
            out[i].lead = totals.chips;
            i += 1;
            continue;
        };
        let end = i + lanes[i..].iter().take_while(|l| **l == lanes[i]).count();
        let folded = !open(key);
        let chip = chip_w(key);
        totals.chips += chip;
        for (j, slot) in out.iter_mut().enumerate().take(end).skip(i) {
            *slot = Slot {
                grouped: true,
                group_start: j == i,
                group_first: i,
                group_last: end - 1,
                folded,
                icons_before: totals.folded,
                lead: totals.chips,
                chip_w: if j == i { chip } else { 0.0 },
            };
            if folded {
                totals.folded += 1;
            }
        }
        i = end;
    }
    (out, totals)
}

impl App {
    /// Keeps this window's strip in shape (see `gather`) and the same tab active. Tabs are put in
    /// place as they open and move, so this changes nothing unless one of them slipped.
    pub(super) fn settle_tabs(&mut self) {
        let order = gather(&self.tabs.iter().map(Tab::lane).collect::<Vec<_>>());
        if order.iter().enumerate().all(|(at, &i)| at == i) {
            return;
        }
        let active = self.tabs.get(self.active).map(|t| t.id);
        let mut tabs: Vec<Option<Tab>> = std::mem::take(&mut self.tabs)
            .into_iter()
            .map(Some)
            .collect();
        self.tabs = order.into_iter().filter_map(|i| tabs[i].take()).collect();
        if let Some(id) = active {
            self.active = self.index_of(id).unwrap_or(0);
        }
        self.session_dirty = true;
    }

    /// The slots of the group `key`'s tabs in this window, side by side.
    pub(super) fn run_of(&self, key: &str) -> Option<std::ops::Range<usize>> {
        let first = self
            .tabs
            .iter()
            .position(|t| t.lane() == Lane::Group(key))?;
        let len = self.tabs[first..]
            .iter()
            .take_while(|t| t.lane() == Lane::Group(key))
            .count();
        Some(first..first + len)
    }

    /// An agent's tab at `idx` just landed there: it is in its group when it lands beside the
    /// group's tabs, or when the group has no other tab in this window; anywhere else it is a
    /// plain tab of the agent's, as a tab dragged out of a group in Chrome.
    pub(super) fn fix_membership(&mut self, idx: usize) {
        let Some(tab) = self.tabs.get(idx).filter(|t| t.agent && !t.pinned) else {
            return;
        };
        let key = tab.group.as_str();
        let banded = |i: usize| {
            i != idx
                && self
                    .tabs
                    .get(i)
                    .is_some_and(|t| t.agent && !t.loose && !t.pinned && t.group == key)
        };
        let others = (0..self.tabs.len()).any(banded);
        let beside = idx.checked_sub(1).is_some_and(banded) || banded(idx + 1);
        let loose = others && !beside;
        if self.tabs[idx].loose != loose {
            self.tabs[idx].loose = loose;
            self.session_dirty = true;
        }
    }

    /// Makes `idx` a tab of the agent session `key`, naming its group when the agent gave a
    /// label, and moves it into the group. Returns where the tab is then.
    pub(super) fn join_group(&mut self, idx: usize, key: &str, label: Option<&str>) -> usize {
        let group = self.group_mut(key);
        if let Some(label) = label.map(clean_label).filter(|l| !l.is_empty()) {
            group.label = label;
            self.session_dirty = true;
        }
        let id = self.tabs[idx].id;
        let had_unresponsive = std::mem::replace(&mut self.tabs[idx].unresponsive, false);
        self.tabs[idx].agent = true;
        if let Some(view) = &self.tabs[idx].view {
            view.set_agent(true);
        }
        let cleared_cert = self.tabs[idx].cert_error.take().is_some();
        self.tabs[idx].group = key.to_string();
        self.settle_tabs();
        let at = self.index_of(id).unwrap_or(idx);
        if had_unresponsive {
            self.refresh_unresponsive_prompt();
        }
        if cleared_cert && at == self.active {
            self.sync_address();
            self.refresh_toolbar();
            self.layout_views();
        }
        at
    }

    /// The group `key`, made on first use. The key is copied only then.
    fn group_mut(&mut self, key: &str) -> &mut AgentGroup {
        if self.agent_groups.contains_key(key) {
            self.agent_groups.get_mut(key).unwrap()
        } else {
            self.agent_groups.entry(key.to_owned()).or_default()
        }
    }

    /// Whether the group `key` shows its tabs in full. A group without a label has no chip to
    /// unfold it by, so it stays open.
    pub(super) fn group_expanded(&self, key: &str) -> bool {
        self.agent_groups
            .get(key)
            .is_none_or(|g| !g.folded || g.label.is_empty())
    }

    /// The group's label; empty while its agent has given none or cleared it.
    pub(super) fn group_label(&self, key: &str) -> String {
        self.agent_groups
            .get(key)
            .map(|g| g.label.clone())
            .unwrap_or_default()
    }

    /// What the hover card says a tab is for: its group's label, for an agent's tab.
    pub(super) fn task_of(&self, tab: &Tab) -> String {
        if tab.agent {
            self.group_label(&tab.group)
        } else {
            String::new()
        }
    }

    /// Sets the label of the agent session `key`'s group, even before it has tabs; an empty one
    /// takes the chip away. Returns the label as the chip shows it.
    pub(super) fn label_group(&mut self, key: &str, label: &str) -> String {
        let label = clean_label(label);
        self.group_mut(key).label = label.clone();
        self.session_dirty = true;
        self.for_each_window(|app| app.refresh_tabs());
        label
    }

    /// A chip's slot for `label`: the label measured once by the UI, at the chip's font.
    pub(super) fn chip_width(&self, label: &str) -> f32 {
        if let Some(&w) = self.chip_widths.borrow().get(label) {
            return w;
        }
        self.ui.set_chip_probe(label.into());
        let text = self.ui.get_chip_probe_width();
        if text <= 0.0 {
            // No font to measure with yet: a guess, measured properly next time.
            return label.chars().count() as f32 * 6.5 + CHIP_EXTRA;
        }
        let w = text.ceil() + CHIP_EXTRA;
        self.chip_widths.borrow_mut().insert(label.to_string(), w);
        w
    }

    /// Where this window's tabs sit among its agent groups.
    pub(super) fn group_slots(&self) -> (Vec<Slot>, Totals) {
        let lanes: Vec<Lane> = self.tabs.iter().map(Tab::lane).collect();
        slots(
            &lanes,
            |key| self.group_expanded(key),
            |key| {
                self.agent_groups
                    .get(key)
                    .map(|g| g.label.as_str())
                    .filter(|label| !label.is_empty())
                    .map_or(0.0, |label| self.chip_width(label))
            },
        )
    }

    /// The group whose tabs include `idx`, by key.
    fn group_at(&self, idx: usize) -> Option<String> {
        match self.tabs.get(idx).map(Tab::lane) {
            Some(Lane::Group(key)) => Some(key.to_string()),
            _ => None,
        }
    }

    /// Folds the group `key` to its icons, or opens it, in every window it has tabs in.
    fn toggle_group_key(&mut self, key: &str) {
        let group = self.group_mut(key);
        group.folded = !group.folded;
        self.session_dirty = true;
        self.for_each_window(|app| app.refresh_tabs());
    }

    /// A group's chip was clicked: `idx` is the group's first tab.
    pub(super) fn toggle_group(&mut self, idx: usize) {
        if let Some(key) = self.group_at(idx) {
            self.toggle_group_key(&key);
        }
    }

    /// A group's chip was right-clicked: `idx` is the group's first tab.
    pub(super) fn group_context_menu(&mut self, idx: usize) {
        let Some(key) = self.group_at(idx) else {
            return;
        };
        let open = !self.agent_groups.get(&key).is_some_and(|g| g.folded);
        let tabs = self
            .all_tabs()
            .filter(|t| t.lane() == Lane::Group(&key))
            .count();
        let entries = menu::group_menu_entries(open, tabs);
        let anchor = Anchor::Pointer(win::cursor_pos());
        self.open_menu(MenuKind::Group(key), anchor, Line::flat(entries));
    }

    pub(super) fn group_menu_picked(&mut self, key: &str, action: GroupAction) {
        match action {
            GroupAction::Toggle => self.toggle_group_key(key),
            GroupAction::Close => {
                let label = self.group_label(key);
                let closed = self.close_agent_tabs(Some(key));
                self.set_status(&if label.is_empty() {
                    format!("Closed {closed} agent tab(s)")
                } else {
                    format!("Closed {closed} tab(s) of {label}")
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_stay_a_short_single_line() {
        assert_eq!(clean_label("  Site\n deploy  "), "Site deploy");
        assert_eq!(
            clean_label("Switch every card to my Revolut card, please"),
            "Switch every card to my Revolut"
        );
        assert_eq!(
            clean_label("Supercalifragilisticexpialidocious!!"),
            "Supercalifragilisticexpialidocio"
        );
        assert_eq!(clean_label("Tab\u{7}groups"), "Tabgroups");
        assert_eq!(clean_label(" \t "), "");
    }

    #[test]
    fn groups_stay_where_they_are_and_keep_their_tabs_together() {
        use Lane::*;
        // A group sits wherever its first tab is, even before the user's tabs; only a pinned tab
        // and a straggler of group "b" move.
        let lanes = [Group("b"), Free, Pinned, Group("a"), Free, Group("b")];
        assert_eq!(gather(&lanes), [2, 0, 5, 1, 3, 4]);
        let tidy = [Pinned, Free, Group("a"), Group("a"), Free, Group("b")];
        assert_eq!(gather(&tidy), [0, 1, 2, 3, 4, 5]);
    }

    #[test]
    fn no_tab_lands_inside_another_group() {
        use Lane::*;
        let a = Some(Group("a"));
        assert!(may_sit(a, a, Some("a")));
        assert!(!may_sit(a, a, None));
        assert!(!may_sit(a, a, Some("b")));
        // At a group's edge any tab may sit.
        assert!(may_sit(a, Some(Free), None));
        assert!(may_sit(Some(Group("b")), a, None));
        assert!(may_sit(None, a, Some("b")));
        assert_ne!(group_id("a"), group_id("b"));
        assert!(group_id("") > 0);
    }

    #[test]
    fn folded_groups_count_their_icons_and_chips() {
        use Lane::*;
        let lanes = [
            Pinned,
            Free,
            Group("a"),
            Group("a"),
            Group("b"),
            Group("b"),
            Group("b"),
        ];
        let (slots, totals) = slots(
            &lanes,
            |key| key == "b",
            |key| if key == "a" { 60.0 } else { 80.0 },
        );
        assert_eq!(
            totals,
            Totals {
                folded: 2,
                chips: 140.0
            }
        );
        assert!(!slots[1].grouped && slots[1].lead == 0.0);
        let a = &slots[2];
        assert!(a.group_start && a.folded && a.chip_w == 60.0 && a.lead == 60.0);
        assert_eq!((a.group_first, a.group_last, a.icons_before), (2, 3, 0));
        assert_eq!(slots[3].icons_before, 1);
        let b = &slots[4];
        assert!(b.group_start && !b.folded && b.lead == 140.0);
        assert_eq!((b.group_first, b.group_last, b.icons_before), (4, 6, 2));
        assert_eq!((slots[6].icons_before, slots[6].chip_w), (2, 0.0));
    }
}
