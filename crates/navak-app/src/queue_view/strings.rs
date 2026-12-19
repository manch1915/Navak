//! Strings of the message queue over the field, in both languages. They
//! reach the view through [`crate::i18n::Strings::queue`].

/// Strings of the message queue.
#[derive(Debug)]
pub struct QueueStrings {
    /// The queue's name for screen readers.
    pub label: &'static str,
    /// A card that waits for the turn to end.
    pub after_turn: &'static str,
    /// A card marked to go into the turn, not written yet.
    pub steer_waiting: &'static str,
    /// A card written into the turn, not read by the agent yet.
    pub steered: &'static str,
    /// What going into the turn means, for the steered card's tooltip.
    pub steer_explained: &'static str,
    /// Button: into the running turn.
    pub steer: &'static str,
    /// Button: change the text.
    pub edit: &'static str,
    /// Button: out of the queue.
    pub remove: &'static str,
    /// Button: keep the edited text.
    pub save: &'static str,
    /// Button: drop the edit.
    pub cancel: &'static str,
    /// Files sent with a message; `{n}` is their number.
    pub files: &'static str,
    /// Cards not drawn above the ones shown; `{n}` is their number.
    pub more_above: &'static str,
    /// Cards not drawn below the ones shown; `{n}` is their number.
    pub more_below: &'static str,
    /// The queue holds until the user continues it.
    pub paused: &'static str,
    /// Button: the paused queue goes on.
    pub resume: &'static str,
    /// The session waits for a free place to start its agent.
    pub waiting_for_slot: &'static str,
    /// A turn runs.
    pub working: &'static str,
    /// Button: stop the turn.
    pub stop: &'static str,
    /// The stop is on its way.
    pub stopping: &'static str,
    /// The turn did not stop within the engine's wait.
    pub stop_timed_out: &'static str,
    /// The text could not be changed.
    pub failed_edit: &'static str,
    /// The message could not be moved.
    pub failed_move: &'static str,
    /// The message could not be removed.
    pub failed_remove: &'static str,
    /// The message taken back into the field could not leave the queue.
    pub failed_take_back: &'static str,
    /// The message taken back had already reached the agent.
    pub taken_meanwhile: &'static str,
    /// The message could not go into the turn.
    pub failed_steer: &'static str,
    /// The answer to a take-back was lost; the text in the field is a copy.
    pub take_back_unknown: &'static str,
    /// An edit that could not be saved is in the field now.
    pub edit_in_field: &'static str,
    /// Files of a message taken back that did not fit; `{n}` is their number.
    pub files_left: &'static str,
    /// The queue could not be read.
    pub failed_read: &'static str,
    /// The queue could not go on.
    pub failed_resume: &'static str,
    /// The turn could not be stopped.
    pub failed_stop: &'static str,
    /// A command cannot go into a turn.
    pub cannot_steer_command: &'static str,
    /// Key hint: move between cards.
    pub hint_select: &'static str,
    /// Key hint: reorder.
    pub hint_move: &'static str,
    /// Key hint: back to the field.
    pub hint_back: &'static str,
    /// Beside the first waiting message while a turn runs.
    pub behind_turn: &'static str,
}

/// English.
pub const QUEUE_EN: QueueStrings = QueueStrings {
    label: "Message queue",
    after_turn: "After the turn",
    steer_waiting: "Steer",
    steered: "Steered",
    steer_explained: "The agent reads it once its current tool call finishes",
    steer: "Steer",
    edit: "Edit",
    remove: "Remove",
    save: "Save",
    cancel: "Cancel",
    files: "{n} files",
    more_above: "{n} more above",
    more_below: "{n} more below",
    paused: "The queue is paused",
    resume: "Continue",
    waiting_for_slot: "Waiting for a free slot to start the agent",
    working: "The agent is working",
    stop: "Stop",
    stopping: "Stopping…",
    stop_timed_out: "The turn did not stop within 10 seconds; it may still end on its own",
    failed_edit: "The message was not changed.",
    failed_move: "The message was not moved.",
    failed_remove: "The message was not removed.",
    failed_take_back: "The message stayed in the queue.",
    taken_meanwhile: "The agent had already taken this message; it stays where it is.",
    failed_steer: "The message did not go into the turn.",
    take_back_unknown: "It is not known whether the message left the queue: the text in the field is a copy, check the queue before sending it.",
    edit_in_field: "The message had left the queue before the edit was saved; the edited text is in the message field.",
    files_left: "{n} files of the message did not fit into the field; attach them again.",
    failed_read: "The queue could not be read; the cards may be out of date.",
    failed_resume: "The queue did not continue.",
    failed_stop: "The turn was not stopped.",
    cannot_steer_command: "A command cannot go into a turn; it waits for the turn to end.",
    hint_select: "select",
    hint_move: "move",
    hint_back: "back to the field",
    behind_turn: "queued behind this turn",
};

/// Russian.
pub const QUEUE_RU: QueueStrings = QueueStrings {
    label: "Очередь сообщений",
    after_turn: "После хода",
    steer_waiting: "Вклинить",
    steered: "Вклинено",
    steer_explained: "Агент прочитает его, когда закончит текущий вызов инструмента",
    steer: "Вклинить",
    edit: "Править",
    remove: "Убрать",
    save: "Сохранить",
    cancel: "Отмена",
    files: "файлов: {n}",
    more_above: "ещё {n} выше",
    more_below: "ещё {n} ниже",
    paused: "Очередь на паузе",
    resume: "Продолжить",
    waiting_for_slot: "Ждёт свободного места, чтобы запустить агента",
    working: "Агент работает",
    stop: "Остановить",
    stopping: "Останавливаю…",
    stop_timed_out: "Ход не остановился за 10 секунд; он может закончиться сам",
    failed_edit: "Сообщение не изменено.",
    failed_move: "Сообщение не переставлено.",
    failed_remove: "Сообщение не убрано.",
    failed_take_back: "Сообщение осталось в очереди.",
    taken_meanwhile: "Агент уже взял это сообщение; оно осталось на месте.",
    failed_steer: "Сообщение не вклинилось в ход.",
    take_back_unknown: "Неизвестно, ушло ли сообщение из очереди: текст в поле — копия, проверьте очередь перед отправкой.",
    edit_in_field: "Сообщение ушло из очереди раньше, чем сохранилась правка; исправленный текст — в поле ввода.",
    files_left: "файлов сообщения не поместилось в поле: {n}; прикрепите их заново.",
    failed_read: "Очередь не прочитана; карточки могут быть устаревшими.",
    failed_resume: "Очередь не продолжилась.",
    failed_stop: "Ход не остановлен.",
    cannot_steer_command: "Команду нельзя вклинить: она дождётся конца хода.",
    hint_select: "выбрать",
    hint_move: "переставить",
    hint_back: "к полю",
    behind_turn: "в очереди за этим ходом",
};

#[cfg(test)]
mod tests {
    use super::*;

    fn table(s: &QueueStrings) -> Vec<&'static str> {
        vec![
            s.label,
            s.after_turn,
            s.steer_waiting,
            s.steered,
            s.steer_explained,
            s.steer,
            s.edit,
            s.remove,
            s.save,
            s.cancel,
            s.files,
            s.more_above,
            s.more_below,
            s.paused,
            s.resume,
            s.waiting_for_slot,
            s.working,
            s.stop,
            s.stopping,
            s.stop_timed_out,
            s.failed_edit,
            s.failed_move,
            s.failed_remove,
            s.failed_take_back,
            s.taken_meanwhile,
            s.failed_steer,
            s.take_back_unknown,
            s.edit_in_field,
            s.files_left,
            s.failed_read,
            s.failed_resume,
            s.failed_stop,
            s.cannot_steer_command,
            s.hint_select,
            s.hint_move,
            s.hint_back,
            s.behind_turn,
        ]
    }

    #[test]
    fn queue_strings_are_filled_and_translated() {
        let (en, ru) = (table(&QUEUE_EN), table(&QUEUE_RU));
        for (en, ru) in en.iter().zip(&ru) {
            assert!(!en.is_empty() && !ru.is_empty());
            assert_ne!(en, ru, "{en} is not translated");
        }
        for s in [&QUEUE_EN, &QUEUE_RU] {
            for counted in [s.files, s.more_above, s.more_below, s.files_left] {
                assert!(counted.contains("{n}"), "{counted}");
            }
        }
    }
}
