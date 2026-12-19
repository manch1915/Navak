//! Where the keyboard stands on the settings screen, without the interface:
//! the chosen section, whether keys go to the section list or to the
//! section's options, and which option.
//!
//! The section list and the options are two panes. `↑↓` move inside the
//! pane with focus; `→`, `Tab` and `Enter` on the list go into the options;
//! `←` and `Shift+Tab` come back; `Ctrl+Tab` and `Ctrl+Shift+Tab` step the
//! sections round from anywhere.

/// The pane the keys go to.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Pane {
    /// The section list on the left.
    #[default]
    Sections,
    /// The options of the chosen section on the right.
    Options,
}

/// The keyboard's place on the screen.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Cursor {
    section: usize,
    pane: Pane,
    option: usize,
}

impl Cursor {
    /// The chosen section.
    pub fn section(&self) -> usize {
        self.section
    }

    /// The pane the keys go to.
    pub fn pane(&self) -> Pane {
        self.pane
    }

    /// The option under the cursor; meaningful in [`Pane::Options`].
    pub fn option(&self) -> usize {
        self.option
    }

    /// The option under the cursor while the options have the keys.
    pub fn focused_option(&self) -> Option<usize> {
        (self.pane == Pane::Options).then_some(self.option)
    }

    /// Opens section `section` of `sections`, keys on the list.
    pub fn open_at(&mut self, section: usize, sections: usize) {
        self.section = section.min(sections.saturating_sub(1));
        self.pane = Pane::Sections;
        self.option = 0;
    }

    /// A click on section `section`: chosen, keys on the list.
    pub fn choose(&mut self, section: usize, sections: usize) {
        if section < sections {
            if section != self.section {
                self.option = 0;
            }
            self.section = section;
            self.pane = Pane::Sections;
        }
    }

    /// A click on option `option` of the chosen section.
    pub fn point(&mut self, option: usize, options: usize) {
        if option < options {
            self.pane = Pane::Options;
            self.option = option;
        }
    }

    /// `↑` (`down` false) or `↓`: the previous or next section on the list,
    /// the previous or next option in the options; it stops at the ends.
    pub fn step(&mut self, down: bool, sections: usize, options: usize) {
        match self.pane {
            Pane::Sections => {
                let next = step_in(self.section, down, sections);
                if next != self.section {
                    self.section = next;
                    self.option = 0;
                }
            }
            Pane::Options => self.option = step_in(self.option, down, options),
        }
    }

    /// `Ctrl+Tab` (`forward`) or `Ctrl+Shift+Tab`: the next or previous
    /// section, round; the keys stay in the pane they were in, the option
    /// goes back to the first.
    pub fn cycle(&mut self, forward: bool, sections: usize) {
        if sections == 0 {
            return;
        }
        self.section = if forward {
            (self.section + 1) % sections
        } else {
            (self.section + sections - 1) % sections
        };
        self.option = 0;
    }

    /// `→`, `Tab` or `Enter` on the list: into the options, when the
    /// section has any. Returns whether the keys moved.
    pub fn enter(&mut self, options: usize) -> bool {
        if self.pane == Pane::Sections && options > 0 {
            self.pane = Pane::Options;
            self.option = self.option.min(options - 1);
            return true;
        }
        false
    }

    /// `←` or `Shift+Tab`: back to the list.
    pub fn leave(&mut self) {
        self.pane = Pane::Sections;
    }

    /// The section's options changed in number: the cursor stays on one
    /// that exists, and on the list when there is none.
    pub fn fit(&mut self, sections: usize, options: usize) {
        self.section = self.section.min(sections.saturating_sub(1));
        if options == 0 {
            self.option = 0;
            self.pane = Pane::Sections;
        } else {
            self.option = self.option.min(options - 1);
        }
    }
}

fn step_in(at: usize, down: bool, len: usize) -> usize {
    if len == 0 {
        return 0;
    }
    if down {
        (at + 1).min(len - 1)
    } else {
        at.saturating_sub(1)
    }
}

/// The index of the section named `id` among `ids`; the first for an
/// unknown name.
pub fn section_index(ids: &[&str], id: &str) -> usize {
    ids.iter().position(|known| *known == id).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arrows_walk_the_list_and_stop_at_its_ends() {
        let mut cursor = Cursor::default();
        cursor.step(false, 4, 0);
        assert_eq!(cursor.section(), 0);
        cursor.step(true, 4, 0);
        cursor.step(true, 4, 0);
        cursor.step(true, 4, 0);
        cursor.step(true, 4, 0);
        assert_eq!(cursor.section(), 3);
        assert_eq!(cursor.pane(), Pane::Sections);
    }

    #[test]
    fn the_options_take_the_keys_only_when_there_are_some() {
        let mut cursor = Cursor::default();
        assert!(!cursor.enter(0), "a section without options keeps the list");
        assert_eq!(cursor.focused_option(), None);
        assert!(cursor.enter(3));
        assert_eq!(cursor.focused_option(), Some(0));
        cursor.step(true, 4, 3);
        cursor.step(true, 4, 3);
        cursor.step(true, 4, 3);
        assert_eq!(cursor.option(), 2, "stops at the last option");
        assert_eq!(
            cursor.section(),
            0,
            "arrows in the options keep the section"
        );
        cursor.leave();
        assert_eq!(cursor.pane(), Pane::Sections);
        assert_eq!(cursor.focused_option(), None);
    }

    #[test]
    fn a_new_section_starts_at_its_first_option() {
        let mut cursor = Cursor::default();
        cursor.enter(5);
        cursor.step(true, 4, 5);
        cursor.leave();
        cursor.step(true, 4, 5);
        assert_eq!(cursor.section(), 1);
        assert_eq!(cursor.option(), 0);
        cursor.enter(5);
        cursor.cycle(true, 4);
        assert_eq!(cursor.section(), 2);
        assert_eq!(cursor.option(), 0);
        assert_eq!(cursor.pane(), Pane::Options);
    }

    #[test]
    fn cycling_goes_round_both_ways() {
        let mut cursor = Cursor::default();
        cursor.cycle(false, 4);
        assert_eq!(cursor.section(), 3);
        cursor.cycle(true, 4);
        assert_eq!(cursor.section(), 0);
        cursor.cycle(true, 0);
        assert_eq!(cursor.section(), 0);
    }

    #[test]
    fn clicks_choose_and_point() {
        let mut cursor = Cursor::default();
        cursor.choose(2, 4);
        assert_eq!((cursor.section(), cursor.pane()), (2, Pane::Sections));
        cursor.choose(9, 4);
        assert_eq!(cursor.section(), 2, "no such section");
        cursor.point(1, 3);
        assert_eq!(cursor.focused_option(), Some(1));
        cursor.point(7, 3);
        assert_eq!(cursor.option(), 1, "no such option");
    }

    #[test]
    fn fewer_options_pull_the_cursor_back() {
        let mut cursor = Cursor::default();
        cursor.enter(3);
        cursor.step(true, 4, 3);
        cursor.step(true, 4, 3);
        cursor.fit(4, 1);
        assert_eq!(cursor.option(), 0);
        assert_eq!(cursor.pane(), Pane::Options);
        cursor.fit(4, 0);
        assert_eq!(cursor.pane(), Pane::Sections);
        cursor.open_at(9, 4);
        assert_eq!(cursor.section(), 3);
    }

    #[test]
    fn sections_are_found_by_name() {
        let ids = ["appearance", "keys", "updates"];
        assert_eq!(section_index(&ids, "updates"), 2);
        assert_eq!(section_index(&ids, "providers"), 0);
    }
}
