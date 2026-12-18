//! Agent tab groups: the unpinned tabs one agent session opened sit together at the end of the
//! strip, behind a chip with the few words the agent gave: what it is doing, or what Tim should
//! do in its tabs. The agent can change them at any time or clear them; a group without words
//! shows no chip. A group starts open, as in Chrome; clicking the chip folds it to its tabs'
//! icons and opens it again.

use super::menu::GroupAction;
use super::*;

/// The most characters a label keeps: a short task, or a short note to Tim.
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

/// The run of the strip a tab belongs to. A tab moves only within its own run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Lane<'a> {
    Pinned,
    /// The user's own tabs.
    Free,
    /// One agent session's tabs, by the session's key.
    Group(&'a str),
}

impl Tab {
    pub(super) fn lane(&self) -> Lane<'_> {
        if self.pinned {
            Lane::Pinned
        } else if self.agent {
            Lane::Group(&self.group)
        } else {
            Lane::Free
        }
    }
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

/// Where each tab goes: pinned tabs, then the user's, then each agent group in the order it first
/// appears. A stable sort by these keeps the tabs of each run in their order.
pub(super) fn run_ranks(lanes: &[Lane]) -> Vec<usize> {
    let mut groups: Vec<&str> = Vec::new();
    lanes
        .iter()
        .map(|lane| match *lane {
            Lane::Pinned => 0,
            Lane::Free => 1,
            Lane::Group(key) => {
                2 + groups.iter().position(|g| *g == key).unwrap_or_else(|| {
                    groups.push(key);
                    groups.len() - 1
                })
            }
        })
        .collect()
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
    pub grouped: usize,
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
        totals.grouped += end - i;
        i = end;
    }
    (out, totals)
}

impl App {
    /// Puts this window's tabs in the strip's order (see `run_ranks`), keeping the same tab active.
    pub(super) fn settle_tabs(&mut self) {
        let active = self.tabs.get(self.active).map(|t| t.id);
        let ranks = run_ranks(&self.tabs.iter().map(Tab::lane).collect::<Vec<_>>());
        if ranks.windows(2).all(|w| w[0] <= w[1]) {
            return;
        }
        let mut ranked: Vec<(usize, Tab)> = ranks
            .into_iter()
            .zip(std::mem::take(&mut self.tabs))
            .collect();
        ranked.sort_by_key(|(rank, _)| *rank);
        self.tabs = ranked.into_iter().map(|(_, tab)| tab).collect();
        if let Some(id) = active {
            self.active = self.index_of(id).unwrap_or(0);
        }
        self.session_dirty = true;
    }

    /// Makes `idx` a tab of the agent session `key`, naming its group when the agent gave a
    /// label, and moves it into the group. Returns where the tab is then.
    pub(super) fn join_group(&mut self, idx: usize, key: &str, label: Option<&str>) -> usize {
        let group = self.agent_groups.entry(key.to_string()).or_default();
        if let Some(label) = label.map(clean_label).filter(|l| !l.is_empty()) {
            group.label = label;
            self.session_dirty = true;
        }
        let id = self.tabs[idx].id;
        self.tabs[idx].agent = true;
        self.tabs[idx].group = key.to_string();
        self.settle_tabs();
        self.index_of(id).unwrap_or(idx)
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
        self.agent_groups.entry(key.to_string()).or_default().label = label.clone();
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

    /// Where this window's tabs sit among its agent groups. A group without a label has no chip
    /// to unfold it by, so it stays open.
    pub(super) fn group_slots(&self) -> (Vec<Slot>, Totals) {
        let lanes: Vec<Lane> = self.tabs.iter().map(Tab::lane).collect();
        slots(
            &lanes,
            |key| {
                self.agent_groups
                    .get(key)
                    .is_none_or(|g| !g.folded || g.label.is_empty())
            },
            |key| match self.group_label(key) {
                label if label.is_empty() => 0.0,
                label => self.chip_width(&label),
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
        let group = self.agent_groups.entry(key.to_string()).or_default();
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
    fn the_chip_menu_names_what_it_does() {
        let labels = |open| {
            menu::group_menu_entries(open, 3)
                .into_iter()
                .map(|e| e.label.to_string())
                .collect::<Vec<_>>()
        };
        assert_eq!(labels(false), ["Expand group", "Close group (3)"]);
        assert_eq!(labels(true)[0], "Collapse group");
    }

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
    fn groups_gather_after_the_users_tabs_in_the_order_they_came() {
        use Lane::*;
        let lanes = [Group("b"), Free, Pinned, Group("a"), Free, Group("b")];
        let ranks = run_ranks(&lanes);
        let mut order: Vec<usize> = (0..lanes.len()).collect();
        order.sort_by_key(|&i| ranks[i]);
        assert_eq!(order, [2, 1, 4, 0, 5, 3]);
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
                grouped: 5,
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
