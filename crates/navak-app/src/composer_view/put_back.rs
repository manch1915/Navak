//! A message taken back from the queue comes into the field: its text at
//! the end, its files among the attachments.

use gpui_kit::{Context, Window};
use navak_core::model::Attachment;

use super::ComposerView;

impl ComposerView {
    /// Puts `text` at the end of the field and `files` among its
    /// attachments, ready under their engine ids, so nothing the field
    /// already held goes. Returns how many files did not fit.
    pub fn put_back(
        &mut self,
        text: &str,
        files: &[Attachment],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> usize {
        self.sync(cx);
        let left = crate::queue::put_back_files(self.desk.composer_mut().attachments_mut(), files);
        let existing = self.input.read(cx).value();
        let piece = crate::queue::put_back_text(&existing, text);
        let end = existing.len();
        self.input.update(cx, |input, cx| {
            input.set_selected_range_with_direction(end..end, false, cx);
            input.insert(piece, window, cx);
        });
        self.changed(cx);
        self.follow(cx);
        cx.notify();
        left
    }
}
