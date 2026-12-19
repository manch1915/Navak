//! The menu at the caret, for both `/` (commands and skills) and `@`
//! (files): what it lists, which row is selected, and when it opens and
//! closes. No drawing: the view reads [`Popup`] and draws one component for
//! both menus.
//!
//! The menu follows the open query before the caret ([`Popup::follow`]):
//! a query that appears opens it, typing filters it, a query that goes
//! closes it. `Esc` closes it for that query only ([`Popup::dismiss`]): it
//! stays closed while the same trigger is being typed and opens again for
//! the next one. Picking a row ([`Popup::accept`]) gives the range of the
//! query and the chip that replaces it.
//!
//! Rows are items and group headings; the selection only ever stands on an
//! item and wraps around the ends.

use std::ops::Range;
use std::sync::Arc;

use navak_core::model::{CommandKind, CommandSource};

use super::buffer::ChipKind;
use super::trigger::{Query, TriggerKind};

/// Where a command or skill comes from, as the menu groups them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Origin {
    /// The project's `.claude` folder.
    Project,
    /// The user's own folder.
    User,
    /// Built into the agent, or from a plugin.
    Agent,
    /// A source this build does not know.
    Other,
}

impl Origin {
    /// The origin of an entry of `commands.list`.
    pub fn of(source: &CommandSource) -> Self {
        match source {
            CommandSource::Project => Self::Project,
            CommandSource::User => Self::User,
            CommandSource::Agent => Self::Agent,
            CommandSource::Other(_) => Self::Other,
        }
    }
}

/// A group of rows under one heading.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Group {
    /// Skills of one origin.
    Skills(Origin),
    /// Commands of one origin.
    Commands(Origin),
    /// Files and folders: one group, no heading.
    Files,
}

impl Group {
    /// The group of a command entry.
    pub fn of(kind: CommandKind, source: &CommandSource) -> Self {
        match kind {
            CommandKind::Skill => Self::Skills(Origin::of(source)),
            CommandKind::Command => Self::Commands(Origin::of(source)),
        }
    }

    /// The order of groups with no query: the project's own first, then the
    /// user's, then what the agent brings; skills before commands.
    fn rank(self) -> (u8, u8) {
        let origin = |origin: Origin| origin as u8;
        match self {
            Self::Skills(o) => (origin(o), 0),
            Self::Commands(o) => (origin(o), 1),
            Self::Files => (u8::MAX, 0),
        }
    }

    /// Whether the group shows a heading.
    pub fn has_heading(self) -> bool {
        self != Self::Files
    }
}

/// One row the user can pick.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MenuItem {
    /// What the row shows first: a command's name, a file's path.
    pub label: String,
    /// One line about it: a description, or nothing.
    pub detail: Option<String>,
    /// The arguments a command takes, e.g. `[issue-number]`.
    pub hint: Option<String>,
    /// Its group.
    pub group: Group,
    /// The chip a pick puts into the text.
    pub chip: ChipKind,
    /// Byte ranges of `label` the query matched.
    pub highlights: Vec<Range<usize>>,
    /// Higher is better; equal ones keep their order.
    pub score: u32,
}

/// One row of the drawn list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Row {
    /// A group heading.
    Heading(Group),
    /// An item, by its index in [`Menu::items`].
    Item(usize),
}

/// What the menu is waiting for, or why it is empty.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MenuStatus {
    /// The list is being read (commands) or built (the file index).
    Loading,
    /// The items are current.
    Ready,
    /// The list could not be read.
    Failed,
}

/// A remark under the list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MenuNote {
    /// Commands read from folders without a running agent: built-in and
    /// plugin commands are missing.
    Scanned,
    /// The file index stopped at its limit; this many entries are in it.
    Truncated(usize),
    /// The index is being rebuilt; what is shown is from the last one.
    Refreshing,
}

/// The open menu.
#[derive(Clone, Debug)]
pub struct Menu {
    kind: TriggerKind,
    range: Range<usize>,
    text: String,
    status: MenuStatus,
    note: Option<MenuNote>,
    items: Arc<[MenuItem]>,
    rows: Arc<[Row]>,
    selected: Option<usize>,
    /// The items are for the query as it reads now: typing since makes
    /// them stale until the next search answers, and a stale row is never
    /// picked.
    current: bool,
}

impl Menu {
    fn new(query: &Query) -> Self {
        Self {
            kind: query.kind,
            range: query.range.clone(),
            text: query.text.clone(),
            status: MenuStatus::Loading,
            note: None,
            items: Arc::from([]),
            rows: Arc::from([]),
            selected: None,
            current: false,
        }
    }

    /// Which menu this is.
    pub fn kind(&self) -> TriggerKind {
        self.kind
    }

    /// The query's range in the text: what a pick replaces.
    pub fn range(&self) -> Range<usize> {
        self.range.clone()
    }

    /// What was typed after the trigger.
    pub fn text(&self) -> &str {
        &self.text
    }

    /// Loading, ready or failed.
    pub fn status(&self) -> MenuStatus {
        self.status
    }

    /// The remark under the list.
    pub fn note(&self) -> Option<MenuNote> {
        self.note
    }

    /// The items, best first within their groups.
    pub fn items(&self) -> &Arc<[MenuItem]> {
        &self.items
    }

    /// The rows to draw: headings and items.
    pub fn rows(&self) -> &Arc<[Row]> {
        &self.rows
    }

    /// The selected row, always an item.
    pub fn selected_row(&self) -> Option<usize> {
        self.selected
    }

    /// The selected item.
    pub fn selected(&self) -> Option<&MenuItem> {
        match self.rows.get(self.selected?)? {
            Row::Item(index) => self.items.get(*index),
            Row::Heading(_) => None,
        }
    }

    /// Whether `Enter` or `Tab` would pick something.
    pub fn can_accept(&self) -> bool {
        self.current && self.selected().is_some()
    }

    /// The search for the query as it reads now has answered, with nothing.
    pub fn is_empty_answer(&self) -> bool {
        self.status == MenuStatus::Ready && self.current && self.rows.is_empty()
    }

    /// Puts `items` in: grouped, groups in order (with a query, the group
    /// of the best item first), the first item selected.
    fn set_items(&mut self, mut items: Vec<MenuItem>, note: Option<MenuNote>) {
        let filtered = !self.text.trim().is_empty();
        // Best score of each group, for ordering groups under a query.
        let mut best: Vec<(Group, u32)> = Vec::new();
        for item in &items {
            match best.iter_mut().find(|(group, _)| *group == item.group) {
                Some((_, score)) => *score = (*score).max(item.score),
                None => best.push((item.group, item.score)),
            }
        }
        let group_order = |group: Group| -> (u32, (u8, u8)) {
            let score = best
                .iter()
                .find(|(g, _)| *g == group)
                .map_or(0, |(_, s)| *s);
            (if filtered { u32::MAX - score } else { 0 }, group.rank())
        };
        // Stable: items of equal score keep the order they came in.
        items.sort_by(|a, b| {
            group_order(a.group)
                .cmp(&group_order(b.group))
                .then(b.score.cmp(&a.score))
        });
        let mut rows = Vec::with_capacity(items.len() + 8);
        let mut last: Option<Group> = None;
        for (index, item) in items.iter().enumerate() {
            if last != Some(item.group) {
                if item.group.has_heading() {
                    rows.push(Row::Heading(item.group));
                }
                last = Some(item.group);
            }
            rows.push(Row::Item(index));
        }
        self.selected = rows.iter().position(|row| matches!(row, Row::Item(_)));
        self.items = items.into();
        self.rows = rows.into();
        self.status = MenuStatus::Ready;
        self.note = note;
        self.current = true;
    }

    /// Moves the selection by `steps` items (negative: up), wrapping
    /// around the ends; headings are stepped over.
    fn step(&mut self, steps: isize) {
        let items: Vec<usize> = self
            .rows
            .iter()
            .enumerate()
            .filter_map(|(row, kind)| matches!(kind, Row::Item(_)).then_some(row))
            .collect();
        if items.is_empty() {
            self.selected = None;
            return;
        }
        let count = items.len() as isize;
        let current = self
            .selected
            .and_then(|row| items.iter().position(|r| *r == row))
            .map_or(if steps > 0 { -1 } else { 0 }, |at| at as isize);
        let next = (current + steps).rem_euclid(count) as usize;
        self.selected = items.get(next).copied();
    }

    /// Moves the selection by `steps` items without wrapping: `Page Up` and
    /// `Page Down` stop at the ends.
    fn page(&mut self, steps: isize) {
        let items: Vec<usize> = self
            .rows
            .iter()
            .enumerate()
            .filter_map(|(row, kind)| matches!(kind, Row::Item(_)).then_some(row))
            .collect();
        let Some(last) = items.len().checked_sub(1) else {
            return;
        };
        let current = self
            .selected
            .and_then(|row| items.iter().position(|r| *r == row))
            .unwrap_or(0) as isize;
        let next = (current + steps).clamp(0, last as isize) as usize;
        self.selected = items.get(next).copied();
    }
}

/// What `Enter` (or `Tab`) does while the menu at the caret is open.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MenuKey {
    /// Pick the selected item.
    Accept,
    /// Nothing: the menu has nothing current to pick, or the field takes
    /// no edits now. The draft stays as it is and nothing is sent.
    Hold,
    /// No menu: the key is the field's.
    Pass,
}

/// What following the query asks of the view.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Follow {
    /// Nothing changed.
    Same,
    /// A menu opened: fetch its list.
    Opened(TriggerKind),
    /// The query's text changed: filter again.
    Filter,
    /// The menu closed.
    Closed,
}

/// The menu at the caret, or none. See the module documentation.
#[derive(Clone, Debug, Default)]
pub struct Popup {
    menu: Option<Menu>,
    /// The trigger `Esc` closed the menu for: its kind and where it starts.
    dismissed: Option<(TriggerKind, usize)>,
}

impl Popup {
    /// No menu.
    pub fn new() -> Self {
        Self::default()
    }

    /// The open menu.
    pub fn menu(&self) -> Option<&Menu> {
        self.menu.as_ref()
    }

    /// Whether a menu is open.
    pub fn is_open(&self) -> bool {
        self.menu.is_some()
    }

    /// Follows the open query before the caret.
    pub fn follow(&mut self, query: Option<&Query>) -> Follow {
        let Some(query) = query else {
            self.dismissed = None;
            return if self.menu.take().is_some() {
                Follow::Closed
            } else {
                Follow::Same
            };
        };
        let key = (query.kind, query.range.start);
        if self.dismissed == Some(key) {
            return Follow::Same;
        }
        self.dismissed = None;
        match &mut self.menu {
            Some(menu) if (menu.kind, menu.range.start) == key => {
                menu.range = query.range.clone();
                if menu.text == query.text {
                    Follow::Same
                } else {
                    menu.text = query.text.clone();
                    menu.current = false;
                    Follow::Filter
                }
            }
            _ => {
                self.menu = Some(Menu::new(query));
                Follow::Opened(query.kind)
            }
        }
    }

    /// `Esc`: closes the menu until another trigger is typed.
    pub fn dismiss(&mut self) -> bool {
        let Some(menu) = self.menu.take() else {
            return false;
        };
        self.dismissed = Some((menu.kind, menu.range.start));
        true
    }

    /// Closes the menu with no trace: the session changed, the field
    /// emptied.
    pub fn close(&mut self) {
        self.menu = None;
        self.dismissed = None;
    }

    /// Puts the items of a finished search in, if the menu of `kind` for
    /// the query `text` is still open. Returns whether they were taken.
    pub fn set_items(
        &mut self,
        kind: TriggerKind,
        text: &str,
        items: Vec<MenuItem>,
        note: Option<MenuNote>,
    ) -> bool {
        match &mut self.menu {
            Some(menu) if menu.kind == kind && menu.text == text => {
                menu.set_items(items, note);
                true
            }
            _ => false,
        }
    }

    /// The list of the open menu of `kind` is being read or rebuilt.
    pub fn set_status(&mut self, kind: TriggerKind, status: MenuStatus) {
        if let Some(menu) = &mut self.menu
            && menu.kind == kind
        {
            menu.status = status;
        }
    }

    /// Sets the remark of the open menu of `kind`.
    pub fn set_note(&mut self, kind: TriggerKind, note: Option<MenuNote>) {
        if let Some(menu) = &mut self.menu
            && menu.kind == kind
        {
            menu.note = note;
        }
    }

    /// `Down` (1) or `Up` (-1): moves the selection, wrapping around.
    pub fn step(&mut self, steps: isize) -> bool {
        match &mut self.menu {
            Some(menu) if !menu.rows.is_empty() => {
                menu.step(steps);
                true
            }
            _ => false,
        }
    }

    /// `Page Down` or `Page Up`: moves by `steps` items, stopping at the
    /// ends.
    pub fn page(&mut self, steps: isize) -> bool {
        match &mut self.menu {
            Some(menu) if !menu.rows.is_empty() => {
                menu.page(steps);
                true
            }
            _ => false,
        }
    }

    /// Selects the item on `row`, as a hover or a click does.
    pub fn select_row(&mut self, row: usize) {
        if let Some(menu) = &mut self.menu
            && matches!(menu.rows.get(row), Some(Row::Item(_)))
        {
            menu.selected = Some(row);
        }
    }

    /// What `Enter` or `Tab` does now; `editable` is false while the field
    /// takes no edits (a message on its way, a composition in progress).
    pub fn key(&self, editable: bool) -> MenuKey {
        match &self.menu {
            None => MenuKey::Pass,
            Some(menu) if editable && menu.can_accept() => MenuKey::Accept,
            // A search that answered with nothing has nothing to offer and
            // nothing more will come for this text: the key is the field's,
            // so an `@` written as plain text does not trap the message.
            Some(menu) if menu.is_empty_answer() => MenuKey::Pass,
            // While the list is being read (or is stale after typing), an
            // open menu keeps `Enter` from sending the bare query before the
            // items show: `Esc` first, then `Enter` sends it as typed.
            Some(_) => MenuKey::Hold,
        }
    }

    /// The field lost focus: the menu goes with no trace.
    pub fn blurred(&mut self) {
        self.close();
    }

    /// Focus moved somewhere; `in_field` says whether the field still has
    /// it. Returns whether the menu closed. Moves of the window's own keys
    /// (`F6`, `Shift+F6`, `F7`) ask this directly: a window that is not the
    /// active one gets no blur event, and the menu would stay over a field
    /// without focus.
    pub fn focus_moved(&mut self, in_field: bool) -> bool {
        if in_field || self.menu.is_none() {
            return false;
        }
        self.blurred();
        true
    }

    /// `Enter` or `Tab`: the range to replace and the chip to put there.
    /// The menu closes.
    pub fn accept(&mut self) -> Option<(Range<usize>, ChipKind)> {
        let menu = self.menu.as_ref()?;
        if !menu.can_accept() {
            return None;
        }
        let item = menu.selected()?;
        let picked = (menu.range.clone(), item.chip.clone());
        self.menu = None;
        self.dismissed = None;
        Some(picked)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::composer::trigger::query_at;

    fn query(text: &str) -> Option<Query> {
        query_at(text, text.len(), &[])
    }

    fn file(path: &str, score: u32) -> MenuItem {
        MenuItem {
            label: path.to_owned(),
            detail: None,
            hint: None,
            group: Group::Files,
            chip: ChipKind::Path(path.to_owned()),
            highlights: Vec::new(),
            score,
        }
    }

    fn opened(text: &str, items: Vec<MenuItem>) -> Popup {
        let mut popup = Popup::new();
        let q = query(text);
        assert_eq!(
            popup.follow(q.as_ref()),
            Follow::Opened(TriggerKind::Mention)
        );
        let typed = q.map(|q| q.text).unwrap_or_default();
        assert!(popup.set_items(TriggerKind::Mention, &typed, items, None));
        popup
    }

    fn pick(popup: &Popup) -> Option<&str> {
        popup.menu()?.selected().map(|item| item.label.as_str())
    }

    #[test]
    fn typing_filters_the_open_menu_and_a_gone_query_closes_it() {
        let mut popup = Popup::new();
        assert_eq!(
            popup.follow(query("@").as_ref()),
            Follow::Opened(TriggerKind::Mention)
        );
        assert_eq!(popup.menu().map(Menu::status), Some(MenuStatus::Loading));
        assert_eq!(popup.follow(query("@").as_ref()), Follow::Same);
        assert_eq!(popup.follow(query("@sr").as_ref()), Follow::Filter);
        assert_eq!(popup.menu().map(Menu::range), Some(0..3));
        assert_eq!(popup.follow(query("@sr ").as_ref()), Follow::Closed);
        assert!(!popup.is_open());
    }

    #[test]
    fn esc_closes_the_menu_for_this_query_only() {
        let mut popup = opened("@a", vec![file("a.rs", 1)]);
        assert!(popup.dismiss());
        assert_eq!(
            popup.follow(query("@ab").as_ref()),
            Follow::Same,
            "typing on stays closed"
        );
        assert!(!popup.is_open());
        // The next trigger opens again.
        assert_eq!(
            popup.follow(query("@ab @").as_ref()),
            Follow::Opened(TriggerKind::Mention)
        );
        assert!(popup.dismiss());
        assert!(!popup.dismiss(), "a second Esc has no menu to close");
    }

    #[test]
    fn arrows_wrap_and_pages_stop_at_the_ends() {
        let items = (0..20)
            .map(|n| file(&format!("f{n:02}"), 100 - n))
            .collect();
        let mut popup = opened("@f", items);
        assert_eq!(pick(&popup), Some("f00"));
        popup.step(-1);
        assert_eq!(
            pick(&popup),
            Some("f19"),
            "up from the first goes to the last"
        );
        popup.step(1);
        assert_eq!(pick(&popup), Some("f00"));
        popup.page(8);
        assert_eq!(pick(&popup), Some("f08"));
        popup.page(100);
        assert_eq!(pick(&popup), Some("f19"));
        popup.page(-100);
        assert_eq!(pick(&popup), Some("f00"));
    }

    #[test]
    fn headings_are_stepped_over() {
        let mut popup = Popup::new();
        let q = query("/");
        popup.follow(q.as_ref());
        let item = |name: &str, group| MenuItem {
            label: name.to_owned(),
            detail: None,
            hint: None,
            group,
            chip: ChipKind::Command(name.to_owned()),
            highlights: Vec::new(),
            score: 0,
        };
        popup.set_items(
            TriggerKind::Command,
            "",
            vec![
                item("a", Group::Commands(Origin::Agent)),
                item("b", Group::Skills(Origin::User)),
            ],
            None,
        );
        let menu = popup.menu().expect("open");
        assert_eq!(
            menu.rows().as_ref(),
            [
                Row::Heading(Group::Skills(Origin::User)),
                Row::Item(0),
                Row::Heading(Group::Commands(Origin::Agent)),
                Row::Item(1),
            ]
        );
        assert_eq!(pick(&popup), Some("b"));
        popup.step(1);
        assert_eq!(pick(&popup), Some("a"));
        popup.select_row(0);
        assert_eq!(pick(&popup), Some("a"), "a heading cannot be selected");
    }

    #[test]
    fn a_pick_gives_the_query_range_and_the_chip_and_closes() {
        let mut popup = opened("see @ma", vec![file("src/main.rs", 5)]);
        assert_eq!(
            popup.accept(),
            Some((4..7, ChipKind::Path("src/main.rs".to_owned())))
        );
        assert!(!popup.is_open());
        assert_eq!(popup.accept(), None);
    }

    #[test]
    fn a_selection_from_the_previous_query_cannot_be_picked() {
        let mut popup = opened("@a", vec![file("a.rs", 1)]);
        assert_eq!(popup.follow(query("@az").as_ref()), Follow::Filter);
        assert_eq!(
            popup.accept(),
            None,
            "Enter picked a file of the previous query in place of the new one"
        );
    }

    #[test]
    fn enter_holds_the_draft_while_the_list_is_being_read() {
        let mut popup = Popup::new();
        popup.follow(query("/").as_ref());
        assert_eq!(
            popup.key(true),
            MenuKey::Hold,
            "Enter sent the bare query while the list was being read"
        );
        popup.dismiss();
        assert_eq!(popup.key(true), MenuKey::Pass, "after Esc, Enter sends");
    }

    #[test]
    fn a_menu_that_found_nothing_leaves_enter_and_tab_to_the_field() {
        let mut popup = Popup::new();
        let q = query("see @src/main.rs");
        popup.follow(q.as_ref());
        assert!(popup.set_items(TriggerKind::Mention, "src/main.rs", Vec::new(), None));
        assert!(popup.is_open(), "the menu stays to say nothing matched");
        assert_eq!(
            popup.key(true),
            MenuKey::Pass,
            "Enter did not send a message whose @ matched no file"
        );
        assert_eq!(popup.key(false), MenuKey::Pass);
        assert!(!popup.step(1), "an empty menu took the arrow keys");
    }

    #[test]
    fn typing_over_an_empty_answer_holds_until_the_next_one() {
        let mut popup = Popup::new();
        popup.follow(query("@x").as_ref());
        assert!(popup.set_items(TriggerKind::Mention, "x", Vec::new(), None));
        assert_eq!(popup.key(true), MenuKey::Pass);
        assert_eq!(popup.follow(query("@xy").as_ref()), Follow::Filter);
        assert_eq!(
            popup.key(true),
            MenuKey::Hold,
            "Enter sent before the search for the new text answered"
        );
        popup.set_status(TriggerKind::Mention, MenuStatus::Loading);
        assert_eq!(popup.key(true), MenuKey::Hold);
        assert!(popup.set_items(TriggerKind::Mention, "xy", vec![file("xy.rs", 1)], None));
        assert_eq!(popup.key(true), MenuKey::Accept);
    }

    #[test]
    fn a_field_that_takes_no_edits_picks_nothing() {
        let popup = opened("@a", vec![file("a.rs", 1)]);
        assert_eq!(popup.key(true), MenuKey::Accept);
        assert_eq!(
            popup.key(false),
            MenuKey::Hold,
            "a pick edited a field that is sending or composing"
        );
    }

    #[test]
    fn losing_focus_closes_the_menu() {
        let mut popup = opened("@a", vec![file("a.rs", 1)]);
        popup.blurred();
        assert!(
            !popup.is_open(),
            "the menu stayed over a field without focus"
        );
    }

    #[test]
    fn a_focus_move_out_of_the_field_closes_the_menu() {
        let mut popup = opened("@a", vec![file("a.rs", 1)]);
        assert!(
            !popup.focus_moved(true),
            "a move within the field closed it"
        );
        assert!(popup.is_open());
        assert!(popup.focus_moved(false));
        assert!(
            !popup.is_open(),
            "the menu stayed after focus went to another region"
        );
        assert!(!popup.focus_moved(false), "nothing left to close");
    }

    #[test]
    fn items_of_a_query_typed_over_since_are_not_taken() {
        let mut popup = opened("@a", vec![file("a.rs", 1)]);
        popup.follow(query("@ab").as_ref());
        assert!(!popup.set_items(TriggerKind::Mention, "a", vec![file("stale", 1)], None));
        assert!(!popup.set_items(TriggerKind::Command, "ab", Vec::new(), None));
        assert!(popup.set_items(TriggerKind::Mention, "ab", Vec::new(), None));
        assert!(
            !popup.menu().is_some_and(Menu::can_accept),
            "nothing to pick"
        );
    }
}
