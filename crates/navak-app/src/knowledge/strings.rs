//! Strings of the skills, memory and instructions screens, in both languages. They reach
//! the views through [`crate::i18n::Strings::knowledge`].

#[derive(Debug)]
pub(super) struct PublicationStrings {
    pub(super) waiting: &'static str,
    pub(super) title: &'static str,
    pub(super) open: &'static str,
    pub(super) settings: &'static str,
    pub(super) go_settings: &'static str,
    pub(super) upload: &'static str,
    pub(super) public: &'static str,
    pub(super) token: &'static str,
    pub(super) keep: &'static str,
    pub(super) ready: &'static str,
    pub(super) missing: &'static str,
    pub(super) off: &'static str,
    pub(super) pick: &'static str,
    pub(super) prepare: &'static str,
    pub(super) held: &'static str,
    pub(super) outbox: &'static str,
    pub(super) save: &'static str,
    pub(super) disable: &'static str,
    pub(super) retry: &'static str,
    pub(super) changed: &'static str,
    pub(super) invalid: &'static str,
    pub(super) failed: &'static str,
    pub(super) unsure: &'static str,
    pub(super) back: &'static str,
}

#[derive(Debug)]
pub(super) struct ArtifactStrings {
    pub(super) diagram: &'static str,
    pub(super) document: &'static str,
    pub(super) diagram_show: &'static str,
    pub(super) diagram_source: &'static str,
    pub(super) diagram_loading: &'static str,
    pub(super) diagram_failed: &'static str,
    pub(super) diagram_unavailable: &'static str,
    pub(super) diagram_retry: &'static str,
    pub(super) publication: PublicationStrings,
    pub(super) title: &'static str,
    pub(super) session: &'static str,
    pub(super) all: &'static str,
    pub(super) bin: &'static str,
    pub(super) live: &'static str,
    pub(super) empty: &'static str,
    pub(super) bin_empty: &'static str,
    pub(super) delete: &'static str,
    pub(super) restore: &'static str,
    pub(super) compare: &'static str,
    pub(super) source: &'static str,
    pub(super) export: &'static str,
    pub(super) diagram_format: &'static str,
    pub(super) cancel: &'static str,
    pub(super) exported: &'static str,
    pub(super) export_failed: &'static str,
    pub(super) replace_file: &'static str,
    pub(super) replace: &'static str,
    pub(super) cancel_export: &'static str,
    pub(super) prev_version: &'static str,
    pub(super) next_version: &'static str,
    pub(super) prev_page: &'static str,
    pub(super) next_page: &'static str,
    pub(super) back: &'static str,
    pub(super) truncated: &'static str,
    pub(super) empty_text: &'static str,
    pub(super) no_changes: &'static str,
    pub(super) list_keys: &'static str,
    pub(super) bin_keys: &'static str,
    pub(super) detail_keys: &'static str,
    pub(super) document_keys: &'static str,
    pub(super) document_single_keys: &'static str,
}

/// Strings of the three screens.
#[derive(Debug)]
pub struct KnowledgeStrings {
    pub(super) artifacts: ArtifactStrings,
    // --- Shared ---
    /// The engine is too old for this screen.
    pub unsupported: &'static str,
    /// The file changed since it was read.
    pub changed: &'static str,
    /// The engine refused without words.
    pub refused: &'static str,
    /// The call did not go through.
    pub failed: &'static str,
    /// Reading.
    pub loading: &'static str,
    /// Claude Code.
    pub claude: &'static str,
    /// Codex.
    pub codex: &'static str,

    // --- Skills ---
    /// The skills screen's title.
    pub skills_title: &'static str,
    /// Tab: installed skills.
    pub skills_installed: &'static str,
    /// Tab: the catalog.
    pub skills_catalog: &'static str,
    /// The filter's placeholder.
    pub skills_filter: &'static str,
    /// The catalog search's placeholder.
    pub skills_search: &'static str,
    /// No skills.
    pub skills_empty: &'static str,
    /// Nothing matches the filter.
    pub skills_none_match: &'static str,
    /// The catalog before a search.
    pub skills_catalog_hint: &'static str,
    /// The catalog found nothing.
    pub skills_catalog_empty: &'static str,
    /// Sources.
    pub source_user: &'static str,
    /// A project skill.
    pub source_project: &'static str,
    /// A plugin skill.
    pub source_plugin: &'static str,
    /// Another source.
    pub source_other: &'static str,
    /// The state: on.
    pub state_on: &'static str,
    /// The state: off.
    pub state_off: &'static str,
    /// Switched on or off.
    pub skills_switched: &'static str,
    /// Installed; `{dir}`.
    pub skills_installed_at: &'static str,
    /// Installs counted by the catalog; `{count}`.
    pub skills_installs: &'static str,
    /// The preview's heading: what will be installed.
    pub preview_caption: &'static str,
    /// The pinned commit; `{commit}`.
    pub preview_commit: &'static str,
    /// The findings' caption.
    pub preview_findings: &'static str,
    /// Nothing found by the scan.
    pub preview_clean: &'static str,
    /// The files' caption.
    pub preview_files: &'static str,
    /// A binary file.
    pub preview_binary: &'static str,
    /// A file whose text was left out.
    pub preview_omitted: &'static str,
    /// What an install replaces; `{dirs}`.
    pub preview_replaces: &'static str,
    /// The install needs consent.
    pub preview_needs_consent: &'static str,
    /// The consent switch, off and on.
    pub preview_accept: &'static str,
    /// The consent, given.
    pub preview_accepted: &'static str,
    /// Where it goes; `{agent}`, `{scope}`.
    pub preview_target: &'static str,
    /// Personal folder.
    pub scope_user: &'static str,
    /// The project's folder.
    pub scope_project: &'static str,
    /// The install button.
    pub install: &'static str,
    /// Back from the preview.
    pub back: &'static str,
    /// The switch button.
    pub toggle: &'static str,
    /// The search button.
    pub search: &'static str,
    /// The keys of the installed face.
    pub skills_keys: &'static str,
    /// The keys of the catalog.
    pub catalog_keys: &'static str,
    /// The keys of the preview.
    pub preview_keys: &'static str,

    // --- Memory ---
    /// The memory screen's title.
    pub memory_title: &'static str,
    /// The search's placeholder.
    pub memory_search: &'static str,
    /// No notes.
    pub memory_empty: &'static str,
    /// The notes folder is not set; the engine's words follow.
    pub memory_off: &'static str,
    /// The count of notes; `{count}`.
    pub memory_count: &'static str,
    /// The count of hits; `{count}`, `{query}`.
    pub memory_hits: &'static str,
    /// The quick note button.
    pub memory_quick: &'static str,
    /// The quick note's placeholder.
    pub memory_quick_placeholder: &'static str,
    /// The quick note's caption with a session.
    pub memory_quick_session: &'static str,
    /// The quick note's caption without one.
    pub memory_quick_plain: &'static str,
    /// Save the quick note.
    pub memory_save: &'static str,
    /// Saved; `{path}`.
    pub memory_saved: &'static str,
    /// The keys of the list.
    pub memory_keys: &'static str,
    /// The keys of a note.
    pub note_keys: &'static str,
    /// The keys of the quick note.
    pub quick_keys: &'static str,

    // --- Instructions ---
    /// The editor's title.
    pub instructions_title: &'static str,
    /// The project place.
    pub place_project: &'static str,
    /// The global place.
    pub place_global: &'static str,
    /// The editor's caption.
    pub editor: &'static str,
    /// The preview's caption.
    pub preview: &'static str,
    /// The file does not exist yet.
    pub missing: &'static str,
    /// Unsaved changes.
    pub unsaved: &'static str,
    /// Saved; `{backup}`.
    pub saved_backup: &'static str,
    /// Saved, nothing to keep.
    pub saved: &'static str,
    /// The switch would drop the draft.
    pub leave_unsaved: &'static str,
    /// No session in front.
    pub no_session: &'static str,
    /// Save.
    pub save: &'static str,
    /// Read again.
    pub reload: &'static str,
    /// The keys of the editor.
    pub instructions_keys: &'static str,
}

/// English.
pub const KNOWLEDGE_EN: KnowledgeStrings = KnowledgeStrings {
    artifacts: ArtifactStrings {
        publication: PublicationStrings {
            title: "Publish a version",
            waiting: "Waiting for the engine…",
            open: "Prepare this version for the Outbox (P)",
            settings: "WebDAV settings",
            go_settings: "Open WebDAV settings (P)",
            upload: "WebDAV folder URL",
            public: "Public folder URL (optional)",
            token: "Bearer token",
            keep: "Leave the token blank to keep it for the same WebDAV folder.",
            ready: "Credential saved",
            missing: "A token is required for this destination.",
            off: "No WebDAV folder configured.",
            pick: "Open a version in its session to prepare a publication.",
            prepare: "Add to Outbox",
            held: "Waiting for your approval in Outbox.",
            outbox: "Open Outbox",
            save: "Save settings",
            disable: "Disconnect WebDAV",
            retry: "Refresh settings",
            changed: "The version or destination changed. Refresh the settings and check the selected version.",
            invalid: "Check the folder URLs and bearer token. Use HTTPS, or HTTP on this computer.",
            failed: "Could not complete the request. Refresh the settings and try again.",
            unsure: "The engine did not confirm the card. Check Outbox or try again.",
            back: "Back to artifacts",
        },
        title: "Artifacts",
        diagram: "Diagram",
        document: "Document",
        diagram_show: "Show preview (I)",
        diagram_source: "Show source (I)",
        diagram_loading: "Preparing preview…",
        diagram_failed: "Could not show this preview.",
        diagram_unavailable: "The preview renderer is busy or unavailable. Try again.",
        diagram_retry: "Retry preview",
        session: "This session",
        all: "All sessions",
        bin: "Recycle bin",
        live: "Library",
        empty: "No artifacts yet",
        bin_empty: "The recycle bin is empty",
        delete: "Move to bin",
        restore: "Restore",
        compare: "Compare with previous version",
        source: "Show source",
        export: "Save version to file (Ctrl+S)",
        diagram_format: "Save diagram as",
        cancel: "Cancel",
        exported: "Version saved",
        export_failed: "Could not save the file. Check the folder and try again.",
        replace_file: "Replace the existing file with this version?",
        replace: "Replace",
        cancel_export: "Keep existing file",
        prev_version: "Previous version",
        next_version: "Next version",
        prev_page: "Previous page",
        next_page: "Next page",
        back: "Back to list",
        truncated: "The preview shows the beginning of the text.",
        empty_text: "Empty version",
        no_changes: "No changes",
        list_keys: "↑↓ — select · Enter — open · P — WebDAV",
        bin_keys: "↑↓ — select · Enter — restore",
        detail_keys: "←→ — versions · Space — compare · P — publish · Esc — back",
        document_keys: "PgUp/PgDn — pages · I — source · Esc — back",
        document_single_keys: "I — source · Esc — back",
    },
    unsupported: "The engine is older than this screen. Update Navak and restart it.",
    changed: "The file changed on disk since it was read. Read it again (Ctrl+R) and repeat the change.",
    refused: "The engine refused.",
    failed: "No answer from the engine.",
    loading: "Reading…",
    claude: "Claude Code",
    codex: "Codex",

    skills_title: "Skills",
    skills_installed: "Installed",
    skills_catalog: "Catalog",
    skills_filter: "Filter skills",
    skills_search: "Search the catalog",
    skills_empty: "No skills yet",
    skills_none_match: "No skill matches",
    skills_catalog_hint: "Type what the skill should do and press Enter",
    skills_catalog_empty: "The catalog found nothing",
    source_user: "personal",
    source_project: "project",
    source_plugin: "plugin",
    source_other: "other",
    state_on: "on",
    state_off: "off",
    skills_switched: "Switched. New sessions load the change.",
    skills_installed_at: "Installed into {dir}. New sessions load it.",
    skills_installs: "{count} installs",
    preview_caption: "Read before installing: nothing here has run",
    preview_commit: "commit {commit}",
    preview_findings: "What the check found",
    preview_clean: "The check found nothing",
    preview_files: "Files",
    preview_binary: "binary file, not shown",
    preview_omitted: "Text omitted from preview",
    preview_replaces: "Replaces {dirs}; the old folder is kept in a backup",
    preview_needs_consent: "The check found something serious, or not every file is shown. Install only if you trust it.",
    preview_accept: "I read it, install anyway",
    preview_accepted: "Read and accepted",
    preview_target: "Into {agent} · {scope}",
    scope_user: "personal folder",
    scope_project: "this project",
    install: "Install",
    back: "Back",
    toggle: "Switch",
    search: "Search",
    skills_keys: "↑↓ move · Space switch · Tab catalog · Esc close",
    catalog_keys: "↑↓ move · Enter search or open · Tab installed · Esc close",
    preview_keys: "Alt+G agent · Alt+P folder · Alt+A accept · Ctrl+Enter install · Esc back",

    memory_title: "Memory",
    memory_search: "Search notes, Enter",
    memory_empty: "No notes yet",
    memory_off: "Notes are off",
    memory_count: "{count} notes",
    memory_hits: "{count} found for “{query}”",
    memory_quick: "Quick note",
    memory_quick_placeholder: "What to remember. The first line becomes the title.",
    memory_quick_session: "From the session in front",
    memory_quick_plain: "No session in front: a plain note",
    memory_save: "Save",
    memory_saved: "Saved as {path}",
    memory_keys: "↑↓ move · Enter search or open · Alt+N quick note · Esc close",
    note_keys: "Esc back to the list",
    quick_keys: "Ctrl+Enter save · Esc back",

    instructions_title: "Instructions",
    place_project: "Project",
    place_global: "Global",
    editor: "Text",
    preview: "Preview",
    missing: "The file does not exist yet: saving creates it.",
    unsaved: "Unsaved changes",
    saved_backup: "Saved. The previous text is in {backup}",
    saved: "Saved.",
    leave_unsaved: "Unsaved changes: press again to drop them, or Ctrl+S to save.",
    no_session: "No session in front: only the global files.",
    save: "Save",
    reload: "Read again",
    instructions_keys: "Ctrl+S save · Ctrl+R read again · Alt+F file · Alt+G project or global · Esc close",
};

/// Russian.
pub const KNOWLEDGE_RU: KnowledgeStrings = KnowledgeStrings {
    artifacts: ArtifactStrings {
        publication: PublicationStrings {
            title: "Публикация версии",
            waiting: "Ожидаем ответ движка…",
            open: "Подготовить эту версию для «Исходящих» (P)",
            settings: "Настройки WebDAV",
            go_settings: "Открыть настройки WebDAV (P)",
            upload: "Адрес папки WebDAV",
            public: "Публичный адрес папки (необязательно)",
            token: "Токен доступа",
            keep: "Оставьте поле токена пустым, чтобы сохранить его для той же папки WebDAV.",
            ready: "Токен сохранён",
            missing: "Для этого адреса нужен токен.",
            off: "Папка WebDAV ещё не настроена.",
            pick: "Для публикации откройте версию артефакта в его сессии.",
            prepare: "В «Исходящие»",
            held: "Ожидает вашего подтверждения в «Исходящих».",
            outbox: "Открыть «Исходящие»",
            save: "Сохранить настройки",
            disable: "Отключить WebDAV",
            retry: "Обновить настройки",
            changed: "Версия или адрес изменились. Обновите настройки и проверьте выбранную версию.",
            invalid: "Проверьте адреса папок и токен. Используйте HTTPS или HTTP на этом компьютере.",
            failed: "Запрос не выполнен. Обновите настройки и повторите.",
            unsure: "Движок не подтвердил создание карточки. Проверьте «Исходящие» или повторите.",
            back: "Назад к артефактам",
        },
        title: "Артефакты",
        diagram: "Диаграмма",
        document: "Документ",
        diagram_show: "Предпросмотр (I)",
        diagram_source: "Исходный текст (I)",
        diagram_loading: "Готовим предпросмотр…",
        diagram_failed: "Не удалось показать предпросмотр.",
        diagram_unavailable: "Предпросмотр сейчас недоступен. Попробуйте ещё раз.",
        diagram_retry: "Повторить",
        session: "Текущая сессия",
        all: "Все сессии",
        bin: "Корзина",
        live: "Библиотека",
        empty: "Артефактов пока нет",
        bin_empty: "Корзина пуста",
        delete: "В корзину",
        restore: "Восстановить",
        compare: "Сравнить с предыдущей версией",
        source: "Исходный текст",
        export: "Сохранить версию в файл (Ctrl+S)",
        diagram_format: "В каком формате сохранить диаграмму?",
        cancel: "Отмена",
        exported: "Версия сохранена",
        export_failed: "Не удалось сохранить файл. Проверьте папку и повторите.",
        replace_file: "Заменить существующий файл этой версией?",
        replace: "Заменить",
        cancel_export: "Оставить прежний файл",
        prev_version: "Предыдущая версия",
        next_version: "Следующая версия",
        prev_page: "Предыдущая страница",
        next_page: "Следующая страница",
        back: "Назад к списку",
        truncated: "Показано начало текста.",
        empty_text: "Пустая версия",
        no_changes: "Изменений нет",
        list_keys: "↑↓ — выбор · Enter — открыть · P — WebDAV",
        bin_keys: "↑↓ — выбор · Enter — восстановить",
        detail_keys: "←→ — версии · Пробел — сравнить · P — публикация · Esc — назад",
        document_keys: "PgUp/PgDn — страницы · I — исходник · Esc — назад",
        document_single_keys: "I — исходник · Esc — назад",
    },
    unsupported: "Движок старше этого экрана. Обновите Navak и перезапустите его.",
    changed: "Файл изменился на диске после чтения. Прочитайте заново (Ctrl+R) и повторите правку.",
    refused: "Движок отказал.",
    failed: "Движок не ответил.",
    loading: "Читаю…",
    claude: "Claude Code",
    codex: "Codex",

    skills_title: "Скиллы",
    skills_installed: "Установленные",
    skills_catalog: "Каталог",
    skills_filter: "Фильтр скиллов",
    skills_search: "Поиск в каталоге",
    skills_empty: "Скиллов пока нет",
    skills_none_match: "Ни один скилл не подходит",
    skills_catalog_hint: "Напишите, что должен уметь скилл, и нажмите Enter",
    skills_catalog_empty: "В каталоге ничего не нашлось",
    source_user: "личный",
    source_project: "проекта",
    source_plugin: "плагин",
    source_other: "другой",
    state_on: "вкл.",
    state_off: "выкл.",
    skills_switched: "Переключено. Новые сессии подхватят изменение.",
    skills_installed_at: "Установлен в {dir}. Новые сессии его подхватят.",
    skills_installs: "установок: {count}",
    preview_caption: "Прочитайте перед установкой: отсюда ничего не запускалось",
    preview_commit: "коммит {commit}",
    preview_findings: "Что нашла проверка",
    preview_clean: "Проверка ничего не нашла",
    preview_files: "Файлы",
    preview_binary: "двоичный файл, не показан",
    preview_omitted: "Текст не показан в предпросмотре",
    preview_replaces: "Заменит {dirs}; старая папка останется в резервной копии",
    preview_needs_consent: "Проверка нашла серьёзное или показаны не все файлы. Ставьте, только если доверяете источнику.",
    preview_accept: "Прочитал, всё равно установить",
    preview_accepted: "Прочитано и принято",
    preview_target: "В {agent} · {scope}",
    scope_user: "личная папка",
    scope_project: "этот проект",
    install: "Установить",
    back: "Назад",
    toggle: "Переключить",
    search: "Найти",
    skills_keys: "↑↓ — выбор · Space — вкл./выкл. · Tab — каталог · Esc — закрыть",
    catalog_keys: "↑↓ — выбор · Enter — найти или открыть · Tab — установленные · Esc — закрыть",
    preview_keys: "Alt+G — агент · Alt+P — папка · Alt+A — принять · Ctrl+Enter — установить · Esc — назад",

    memory_title: "Память",
    memory_search: "Поиск по заметкам, Enter",
    memory_empty: "Заметок пока нет",
    memory_off: "Заметки выключены",
    memory_count: "Заметок: {count}",
    memory_hits: "Найдено по «{query}»: {count}",
    memory_quick: "Быстрая заметка",
    memory_quick_placeholder: "Что запомнить. Первая строка станет заголовком.",
    memory_quick_session: "Из сессии на экране",
    memory_quick_plain: "Сессии на экране нет: обычная заметка",
    memory_save: "Сохранить",
    memory_saved: "Сохранено как {path}",
    memory_keys: "↑↓ — выбор · Enter — найти или открыть · Alt+N — быстрая заметка · Esc — закрыть",
    note_keys: "Esc — назад к списку",
    quick_keys: "Ctrl+Enter — сохранить · Esc — назад",

    instructions_title: "Инструкции",
    place_project: "Проект",
    place_global: "Общий",
    editor: "Текст",
    preview: "Просмотр",
    missing: "Файла ещё нет: сохранение создаст его.",
    unsaved: "Есть несохранённые правки",
    saved_backup: "Сохранено. Прежний текст — в {backup}",
    saved: "Сохранено.",
    leave_unsaved: "Есть несохранённые правки: нажмите ещё раз, чтобы их сбросить, или Ctrl+S, чтобы сохранить.",
    no_session: "Сессии на экране нет: доступны только общие файлы.",
    save: "Сохранить",
    reload: "Прочитать заново",
    instructions_keys: "Ctrl+S — сохранить · Ctrl+R — прочитать заново · Alt+F — файл · Alt+G — проект или общий · Esc — закрыть",
};
