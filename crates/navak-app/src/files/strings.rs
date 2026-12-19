//! Strings of the file tree and the file viewer, in both languages. They
//! reach the views through [`crate::i18n::Strings::files`].

/// Strings of the file tree and viewer.
#[derive(Debug)]
pub struct FilesStrings {
    /// The panel's name for screen readers and its header.
    pub label: &'static str,
    /// Tooltip of the close button.
    pub close: &'static str,
    /// Tooltip of the reload button.
    pub reload: &'static str,
    /// No session is open.
    pub no_session: &'static str,
    /// The folder or a directory is being read.
    pub loading: &'static str,
    /// An empty directory.
    pub empty: &'static str,
    /// The «more» row: `{n}` entries wait.
    pub more: &'static str,
    /// A directory could not be read: `{reason}`.
    pub list_failed: &'static str,
    /// The directory has more entries than the engine reads.
    pub truncated: &'static str,
    /// Names left out: `{n}`.
    pub skipped: &'static str,
    /// The engine watches too many directories.
    pub watch_refused: &'static str,
    /// A link: not followed.
    pub link: &'static str,
    /// The quick search: `{query}`.
    pub search: &'static str,
    /// The quick search found nothing: `{query}`.
    pub search_none: &'static str,
    /// Hint of the tree's keys.
    pub keys_tree: &'static str,
    /// Hint of the viewer's keys.
    pub keys_viewer: &'static str,
    /// Tooltip of an ignored entry.
    pub ignored: &'static str,
    /// Tooltips of the git marks: modified, added, deleted, renamed,
    /// copied, type changed, untracked, conflicted, other.
    pub marks: [&'static str; 9],
    /// Tooltip of a directory with marks inside.
    pub marks_inside: &'static str,
    /// Button: back to the tree.
    pub back: &'static str,
    /// Button: open in the external editor.
    pub open_external: &'static str,
    /// Button: show in Explorer.
    pub reveal: &'static str,
    /// The viewer reads the file.
    pub reading: &'static str,
    /// A binary file: `{size}`.
    pub binary: &'static str,
    /// The engine does not read a file this large.
    pub too_large: &'static str,
    /// An empty file.
    pub empty_file: &'static str,
    /// The viewer shows the start: `{shown}` of `{size}`.
    pub cut: &'static str,
    /// Bytes not valid in the encoding were replaced.
    pub lossy: &'static str,
    /// The file could not be read: `{reason}`.
    pub read_failed: &'static str,
    /// Windows denied access.
    pub denied: &'static str,
    /// The file or directory is gone.
    pub gone: &'static str,
    /// The engine does not serve such a path.
    pub refused: &'static str,
    /// A program or a script: not opened.
    pub risky: &'static str,
    /// A path with a comma: not handed to Explorer.
    pub comma: &'static str,
    /// The file is not there as a plain file.
    pub not_a_file: &'static str,
    /// Explorer did not start.
    pub spawn_failed: &'static str,
    /// The path is not one the tree could have given.
    pub bad_path: &'static str,
    /// Handed to the external program.
    pub opened: &'static str,
    /// Lines: `{n}`.
    pub lines: &'static str,
    /// The button that opens the file in the external editor; its key is
    /// drawn beside it.
    pub open_external_button: &'static str,
    /// The button that shows the file in Explorer; its key is drawn beside it.
    pub reveal_button: &'static str,
}

/// English.
pub const FILES_EN: FilesStrings = FilesStrings {
    label: "Files",
    close: "Close (Esc)",
    reload: "Read the folder again (F5)",
    no_session: "Open a session to see its files",
    loading: "Reading…",
    empty: "Empty",
    more: "{n} more — Enter",
    list_failed: "Not read: {reason}. Enter — try again",
    truncated: "More than 100,000 entries: not all are listed",
    skipped: "{n} names that are not Unicode are left out",
    watch_refused: "Too many folders are open: changes here are not followed",
    link: "A link: Navak does not go into it",
    search: "Search: {query}",
    search_none: "No «{query}» among the rows shown",
    keys_tree: "↑↓ move · → open · ← close · Enter file · letters search · F5 read again · Ctrl+Enter external editor · Shift+Alt+R Explorer",
    keys_viewer: "↑↓ PageUp PageDown lines · Esc back · Ctrl+Enter external editor · Shift+Alt+R Explorer",
    ignored: "Ignored by git",
    marks: [
        "Modified",
        "Added",
        "Deleted",
        "Renamed",
        "Copied",
        "Type changed",
        "Untracked",
        "Conflicted",
        "Changed",
    ],
    marks_inside: "Changes inside",
    back: "Back to the tree (Esc)",
    open_external: "Open in the external editor (Ctrl+Enter)",
    reveal: "Show in Explorer (Shift+Alt+R)",
    reading: "Reading the file…",
    binary: "A binary file, {size}: not shown",
    too_large: "The file is too large to show: open it in the external editor",
    empty_file: "The file is empty",
    cut: "Showing the first {shown} of {size}: the rest is in the external editor",
    lossy: "Some bytes are not valid in the file's encoding and show as �",
    read_failed: "Not read: {reason}",
    denied: "Windows denied access",
    gone: "It is not there any more",
    refused: "The engine does not open such a path (a link or a device)",
    risky: "A program or a script: Navak does not start it. Show it in Explorer instead",
    comma: "Explorer would misread a path with a comma: open it by hand",
    not_a_file: "Not there as a plain file",
    spawn_failed: "Explorer did not start",
    bad_path: "The path is not inside the session's folder",
    opened: "Handed to the program Windows opens it with",
    lines: "{n} lines",
    open_external_button: "External editor",
    reveal_button: "Explorer",
};

/// Russian.
pub const FILES_RU: FilesStrings = FilesStrings {
    label: "Файлы",
    close: "Закрыть (Esc)",
    reload: "Перечитать папку (F5)",
    no_session: "Откройте сессию, чтобы увидеть её файлы",
    loading: "Читаю…",
    empty: "Пусто",
    more: "Ещё {n} — Enter",
    list_failed: "Не прочитано: {reason}. Enter — ещё раз",
    truncated: "Больше 100 000 записей: показаны не все",
    skipped: "Пропущено имён не в Юникоде: {n}",
    watch_refused: "Открыто слишком много папок: изменения здесь не отслеживаются",
    link: "Ссылка: Navak в неё не заходит",
    search: "Поиск: {query}",
    search_none: "Среди показанного нет «{query}»",
    keys_tree: "↑↓ строки · → открыть · ← закрыть · Enter файл · буквы — поиск · F5 перечитать · Ctrl+Enter внешний редактор · Shift+Alt+R проводник",
    keys_viewer: "↑↓ PageUp PageDown строки · Esc назад · Ctrl+Enter внешний редактор · Shift+Alt+R проводник",
    ignored: "Исключён правилами git",
    marks: [
        "Изменён",
        "Добавлен",
        "Удалён",
        "Переименован",
        "Скопирован",
        "Сменился тип",
        "Не отслеживается",
        "Конфликт",
        "Изменён",
    ],
    marks_inside: "Внутри есть изменения",
    back: "К дереву (Esc)",
    open_external: "Открыть во внешнем редакторе (Ctrl+Enter)",
    reveal: "Показать в проводнике (Shift+Alt+R)",
    reading: "Читаю файл…",
    binary: "Двоичный файл, {size}: не показывается",
    too_large: "Файл слишком большой для показа: откройте его во внешнем редакторе",
    empty_file: "Файл пустой",
    cut: "Показаны первые {shown} из {size}: остальное — во внешнем редакторе",
    lossy: "Часть байтов не по кодировке файла: показаны как �",
    read_failed: "Не прочитано: {reason}",
    denied: "Windows не дала доступ",
    gone: "Этого уже нет",
    refused: "Движок не открывает такой путь (ссылка или устройство)",
    risky: "Это программа или сценарий: Navak такое не запускает. Покажите файл в проводнике",
    comma: "Проводник неверно прочтёт путь с запятой: откройте его вручную",
    not_a_file: "Файла нет или это не обычный файл",
    spawn_failed: "Проводник не запустился",
    bad_path: "Путь не внутри папки сессии",
    opened: "Передано программе, которой Windows открывает такие файлы",
    lines: "Строк: {n}",
    open_external_button: "Внешний редактор",
    reveal_button: "Проводник",
};
