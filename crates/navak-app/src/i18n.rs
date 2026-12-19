//! Interface strings in Russian and English.
//!
//! Each language is a `const` table of the same struct, so a string missing in
//! one language is a compile error rather than a key that silently falls back
//! at run time.

pub mod desktop_card;

/// A language the interface is available in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Language {
    /// English, also the fallback for any unsupported locale.
    English,
    /// Russian.
    Russian,
}

impl Language {
    /// Picks the language from the user's preferred languages, most preferred
    /// first (BCP 47 tags such as `ru-RU` or `en-US`).
    ///
    /// The first tag whose primary subtag is supported wins; with none, the
    /// interface is in English.
    pub fn from_preferred<I, S>(preferred: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        preferred
            .into_iter()
            .find_map(|tag| Self::from_tag(tag.as_ref()))
            .unwrap_or(Self::English)
    }

    /// Reads the user's preferred UI languages from Windows.
    ///
    /// This is a single in-memory system call: nothing is read from disk.
    pub fn detect() -> Self {
        Self::from_preferred(sys_locale::get_locales())
    }

    fn from_tag(tag: &str) -> Option<Self> {
        let primary = tag.split(['-', '_']).next()?.trim();
        if primary.eq_ignore_ascii_case("ru") {
            Some(Self::Russian)
        } else if primary.eq_ignore_ascii_case("en") {
            Some(Self::English)
        } else {
            None
        }
    }

    /// The tag the component library uses for its own built-in strings.
    pub fn code(self) -> &'static str {
        match self {
            Self::English => "en",
            Self::Russian => "ru",
        }
    }

    /// The string table for this language.
    pub fn strings(self) -> &'static Strings {
        match self {
            Self::English => &EN,
            Self::Russian => &RU,
        }
    }

    /// The string table of the component gallery.
    pub fn gallery_strings(self) -> &'static GalleryStrings {
        match self {
            Self::English => &GALLERY_EN,
            Self::Russian => &GALLERY_RU,
        }
    }
}

/// Every user-visible string of the window.
#[derive(Debug)]
pub struct Strings {
    /// Product name: window title, taskbar and title bar.
    pub app_name: &'static str,
    /// Placeholder in the content area while no session is shown.
    pub no_session: &'static str,
    /// The line under it: how to get a session from the keyboard.
    pub no_session_hint: &'static str,
    /// Status bar: opening the link to the engine.
    pub engine_connecting: &'static str,
    /// Browser stop latch and the fraction of host confirmations.
    pub browser_stop_confirmed: &'static str,
    /// The stop stays active when the last native browser disconnects.
    pub browser_stop_no_hosts: &'static str,
    /// Status bar: a lost link is being restored.
    pub engine_reconnecting: &'static str,
    /// Status bar: the link to the engine works; the engine version follows.
    pub engine_connected: &'static str,
    /// Status bar: no working link; a reason follows.
    pub engine_unavailable: &'static str,
    /// Reason: nobody listens on the engine pipe.
    pub engine_not_running: &'static str,
    /// Reason: the engine did not accept the connection in time.
    pub engine_busy: &'static str,
    /// Reason: the engine speaks another protocol version.
    pub engine_incompatible: &'static str,
    /// Reason: an established connection closed.
    pub engine_connection_lost: &'static str,
    /// Reason: the window could not start the engine.
    pub engine_launch_failed: &'static str,
    /// Reason: anything else; details are in the log.
    pub engine_failed: &'static str,
    /// Session state: the session waits for the user.
    pub session_waiting: &'static str,
    /// Session state: a turn is running.
    pub session_working: &'static str,
    /// Session state: no process, no memory in use.
    pub session_sleeping: &'static str,
    /// Session state: the session failed.
    pub session_error: &'static str,
    /// Session list group: sessions that want the user.
    pub group_waiting: &'static str,
    /// Session list group: sessions starting or running a turn.
    pub group_working: &'static str,
    /// Session list group: sessions whose last start or turn failed.
    pub group_failed: &'static str,
    /// Session list group: asleep or idle sessions.
    pub group_resting: &'static str,
    /// Session list: a row's project before the engine named it.
    pub project_unknown: &'static str,
    /// Session list: the first read of the list is under way.
    pub sessions_loading: &'static str,
    /// Session list: the engine has no sessions.
    pub sessions_empty: &'static str,
    /// Session list: how sessions come to be, under the empty message.
    pub sessions_empty_hint: &'static str,
    /// Session list: no list was read and the engine is unavailable.
    pub sessions_unavailable: &'static str,
    /// Session list: what the list shows once the engine is back.
    pub sessions_unavailable_hint: &'static str,
    /// Search field of the session list, while empty.
    pub search_placeholder: &'static str,
    /// The key that brings focus to the search field, as printed on its cap.
    pub search_shortcut: &'static str,
    /// Before the number of sessions a search found.
    pub search_found: &'static str,
    /// A search found nothing.
    pub search_empty: &'static str,
    /// What search looks at, under the "nothing found" message.
    pub search_empty_hint: &'static str,
    /// Age of the last activity under a minute.
    pub age_now: &'static str,
    /// Unit after a number of minutes.
    pub age_minutes: &'static str,
    /// Unit after a number of hours.
    pub age_hours: &'static str,
    /// Unit after a number of days.
    pub age_days: &'static str,
    /// Unit after a number of weeks.
    pub age_weeks: &'static str,
    /// Unit after a number of months.
    pub age_months: &'static str,
    /// Unit after a number of years.
    pub age_years: &'static str,
    /// Between the number and the unit of an age: "5 мин", but "5m".
    pub age_gap: &'static str,
    /// Switch above the list: active sessions grouped by state.
    pub view_states: &'static str,
    /// Switch above the list: active sessions grouped by project.
    pub view_projects: &'static str,
    /// Switch above the list: the archive.
    pub view_archive: &'static str,
    /// The archive holds nothing.
    pub archive_empty: &'static str,
    /// How sessions get into the archive, under the empty message.
    pub archive_empty_hint: &'static str,
    /// Command: pin the session to the top of its group.
    pub action_pin: &'static str,
    /// Command: unpin the session.
    pub action_unpin: &'static str,
    /// Command: edit the session's title in place.
    pub action_rename: &'static str,
    /// Command: the user has seen what the session waits with.
    pub action_mark_read: &'static str,
    /// Command: move the session into the archive.
    pub action_archive: &'static str,
    /// Command: bring the session back from the archive.
    pub action_unarchive: &'static str,
    /// Command: group the list by project.
    pub action_group_by_project: &'static str,
    /// Command: group the list by state.
    pub action_group_by_state: &'static str,
    /// Command: show the archive.
    pub action_show_archive: &'static str,
    /// Command: show the active sessions.
    pub action_show_active: &'static str,
    /// Notice after archiving; `{title}` is the session's title.
    pub archived_notice: &'static str,
    /// Button of that notice: bring the session back.
    pub undo: &'static str,
    /// Notice title: pinning failed.
    pub failed_pin: &'static str,
    /// Notice title: unpinning failed.
    pub failed_unpin: &'static str,
    /// Notice title: archiving failed.
    pub failed_archive: &'static str,
    /// Notice title: bringing back from the archive failed.
    pub failed_unarchive: &'static str,
    /// Notice title: renaming failed.
    pub failed_rename: &'static str,
    /// Notice title: marking read failed.
    pub failed_mark_read: &'static str,
    /// Why archiving failed: the session is starting, working or has queued messages.
    pub reason_busy_archive: &'static str,
    /// Why another action failed: the session is busy.
    pub reason_busy: &'static str,
    /// Why an action failed: the session is gone.
    pub reason_not_found: &'static str,
    /// Why an action failed: the engine refused the request.
    pub reason_rejected: &'static str,
    /// Why an action failed: no link to the engine.
    pub reason_unavailable: &'static str,
    /// Why an action failed: anything else.
    pub reason_failed: &'static str,
    /// Under the title field: the title is too long; `{max}` and `{count}`
    /// are numbers of characters.
    pub rename_too_long: &'static str,
    /// The empty title field.
    pub rename_placeholder: &'static str,
    /// The session feed.
    pub feed: FeedStrings,
    /// The message field under the feed.
    pub composer: ComposerStrings,
    /// The message queue over the field.
    pub queue: crate::queue_view::strings::QueueStrings,
    /// The request cards: agents' permissions and questions.
    pub requests: crate::requests_view::strings::RequestStrings,
    /// The switches under the message field.
    pub switches: crate::switches_view::strings::SwitchStrings,
    /// A new session and the marks of a session's agent.
    pub agents: crate::new_session::strings::AgentStrings,
    /// The task strip, the turn line and the next-step button.
    pub tasks: crate::tasks_view::strings::TasksStrings,
    /// The right-hand panel: MCP servers and resources.
    pub panels: crate::side_panel::strings::PanelStrings,
    /// The changes panel: diff, git, worktrees.
    pub changes: crate::changes::strings::ChangesStrings,
    /// Consent for a local application.
    pub desktop_card: desktop_card::Words,
    /// Strings for masked secrets.
    pub secrets: crate::secrets::strings::SecretStrings,
    /// The files panel: tree and viewer.
    pub files: crate::files::strings::FilesStrings,
    /// The handoff to another agent.
    pub handoff: crate::handoff::strings::HandoffStrings,
    /// The check of a session's changes by two agents.
    pub review: crate::review::strings::ReviewStrings,
    /// The outbox: actions waiting for the owner's decision.
    pub outbox: crate::outbox::strings::OutboxStrings,
    /// The terminal panel.
    pub terminal: crate::terminal::strings::TerminalStrings,
    /// The command palette and the keys screen.
    pub palette: crate::commands::strings::PaletteStrings,
    /// The split window.
    pub split: crate::split::strings::SplitStrings,
    /// Updates of Navak.
    pub update: crate::update::strings::UpdateStrings,
    /// Tasks that run on a schedule.
    pub schedule: crate::schedule::strings::ScheduleStrings,
    /// The search of the history of sessions.
    pub history_search: crate::history_search::strings::HistorySearchStrings,
    /// The agents' subscription limits.
    pub limits: crate::limits::strings::LimitsStrings,
    /// The tool rules.
    pub rules: crate::rules::strings::RulesStrings,
    /// The skills, memory and instructions screens.
    pub knowledge: crate::knowledge::strings::KnowledgeStrings,
    /// Replies to clients.
    pub replies: crate::replies::strings::RepliesStrings,
    /// The compatibility check of the agent CLI.
    pub compat: crate::compat::strings::CompatStrings,
    /// The model providers in the settings.
    pub providers: crate::providers::strings::ProvidersStrings,
    /// The window's title bar.
    pub title_bar: crate::ui::strings::TitleBarStrings,
    /// The session list's overview.
    pub sidebar: crate::sidebar::strings::SidebarStrings,
    /// The settings screen.
    pub settings: crate::settings_view::strings::SettingsStrings,
    /// The window's empty states.
    pub welcome: crate::welcome::strings::WelcomeStrings,
    /// Key hints and captions of the panels beside the feed.
    pub panel_frame: crate::panel_frame::strings::PanelFrameStrings,
}

/// Strings of the message field.
#[derive(Debug)]
pub struct ComposerStrings {
    /// The field's name for screen readers.
    pub label: &'static str,
    /// Empty field, the agent waits.
    pub placeholder_idle: &'static str,
    /// Empty field while a turn runs.
    pub placeholder_turn: &'static str,
    /// Empty field of a sleeping session.
    pub placeholder_asleep: &'static str,
    /// Empty field of a session whose last start failed.
    pub placeholder_failed: &'static str,
    /// No link to the engine.
    pub placeholder_offline: &'static str,
    /// No session open.
    pub placeholder_no_session: &'static str,
    /// Key hint: send.
    pub hint_send: &'static str,
    /// Key hint: send and wake the session.
    pub hint_wake: &'static str,
    /// Key hint: queue after the turn.
    pub hint_queue: &'static str,
    /// Key hint: steer into the turn.
    pub hint_steer: &'static str,
    /// Key hint: a new line.
    pub hint_newline: &'static str,
    /// The send button's tooltip.
    pub send: &'static str,
    /// The button in the field while a turn runs: it stops the turn.
    pub stop: &'static str,
    /// A message is on its way.
    pub sending: &'static str,
    /// The engine did not take the message.
    pub failed_send: &'static str,
    /// The message stays in the field after a refusal.
    pub kept: &'static str,
    /// An attachment is still uploading.
    pub attachments_pending: &'static str,
    /// An attachment was refused.
    pub attachment_refused: &'static str,
    /// The link broke before the engine answered: the message may be queued.
    pub failed_unknown: &'static str,
    /// A press of the same text after an unknown outcome: one more sends it.
    pub confirm_repeat: &'static str,
    /// The text is longer than one message can carry.
    pub too_long: &'static str,
    /// The session's parked draft was dropped for room.
    pub draft_lost: &'static str,
    /// Another session's message still waits for its answer.
    pub wait_previous: &'static str,
    /// A lost answer: the message goes again by itself, queued once.
    pub retrying: &'static str,
    /// The repeats of a lost message ran out.
    pub lost: &'static str,
    /// The engine holds another message under this message's id.
    pub id_taken: &'static str,
    /// Selected page elements cannot be attached on this engine.
    pub pick_unsupported: &'static str,
    /// A new native selection is needed.
    pub pick_expired: &'static str,
    /// Limit of selected elements per draft.
    pub too_many_picks: &'static str,
    /// Heading: skills of the project.
    pub menu_skills_project: &'static str,
    /// Heading: the user's own skills.
    pub menu_skills_user: &'static str,
    /// Heading: skills the agent brings (plugins).
    pub menu_skills_agent: &'static str,
    /// Heading: skills from elsewhere.
    pub menu_skills_other: &'static str,
    /// Heading: commands of the project.
    pub menu_commands_project: &'static str,
    /// Heading: the user's own commands.
    pub menu_commands_user: &'static str,
    /// Heading: built-in and plugin commands.
    pub menu_commands_agent: &'static str,
    /// Heading: commands from elsewhere.
    pub menu_commands_other: &'static str,
    /// The command list is being read.
    pub menu_loading_commands: &'static str,
    /// The file index is being built.
    pub menu_loading_files: &'static str,
    /// The list could not be read.
    pub menu_failed: &'static str,
    /// Nothing matches.
    pub menu_empty: &'static str,
    /// A command list read from folders.
    pub menu_scanned: &'static str,
    /// The file index stopped at its limit; `{n}` is its size.
    pub menu_truncated: &'static str,
    /// The index is being rebuilt.
    pub menu_refreshing: &'static str,
    /// Keys of the menu.
    pub menu_keys: &'static str,
    /// An attachment is on its way.
    pub attach_uploading: &'static str,
    /// Refused: too large.
    pub attach_too_large: &'static str,
    /// Refused: not a file that can go.
    pub attach_unsupported: &'static str,
    /// Refused: the file is gone.
    pub attach_not_found: &'static str,
    /// Refused: the engine is too old.
    pub attach_engine_old: &'static str,
    /// Refused for another reason.
    pub attach_failed: &'static str,
    /// The upload stopped with the window.
    pub attach_interrupted: &'static str,
    /// Other uploads on their way hold too many bytes together.
    pub attach_busy: &'static str,
    /// Some of the files dropped or pasted did not fit in the message.
    pub attachments_omitted: &'static str,
    /// The draft is too large for the drafts file: it is not kept on disk.
    pub draft_not_saved: &'static str,
    /// Tooltip of the remove button.
    pub attach_remove: &'static str,
    /// Name of an inline reference picked from the local project preview.
    pub page_element: &'static str,
    /// Action on that reference before the message is sent.
    pub remove_page_element: &'static str,
    /// Tooltip of the button that picks files to attach.
    pub attach_pick: &'static str,
    /// Title of the file picker.
    pub attach_pick_prompt: &'static str,
    pub(crate) dictation: crate::composer_view::dictation::Labels,
    /// The computer the session runs on, in the line under the field.
    pub this_computer: &'static str,
    /// Name of the line under the field for screen readers.
    pub place_label: &'static str,
}

const COMPOSER_EN: ComposerStrings = ComposerStrings {
    label: "Message",
    placeholder_idle: "Message the agent. @ files, / commands",
    placeholder_turn: "The agent is working; Enter queues the message for after the turn",
    placeholder_asleep: "The session sleeps; sending wakes it",
    placeholder_failed: "The last start failed; sending tries again",
    placeholder_offline: "No link to the engine; what you type stays here",
    placeholder_no_session: "Pick a session to write to it",
    hint_send: "send",
    hint_wake: "send and wake",
    hint_queue: "queue",
    hint_steer: "steer",
    hint_newline: "new line",
    send: "Send",
    stop: "Stop",
    sending: "Sending…",
    failed_send: "Not sent",
    kept: "The text stays in the field.",
    attachments_pending: "Wait for the attachments to upload",
    attachment_refused: "Remove the refused attachment first",
    failed_unknown: "The link broke before the engine answered, so the message may already be queued. Check the feed; Enter sends it again.",
    confirm_repeat: "This message may already be queued. Press Enter once more to send it again.",
    too_long: "The message is longer than the engine takes at once (about 8 MB). Shorten it or attach it as a file.",
    draft_lost: "This session's draft did not fit in the window's memory and was not kept.",
    wait_previous: "Wait for the engine to answer the previous message",
    retrying: "No answer from the engine yet; sending again under the same id, so it is queued once",
    lost: "The engine did not answer. Enter sends the message again; it will not be queued twice.",
    pick_unsupported: "Update the engine to send page elements, or remove them from the draft.",
    pick_expired: "The page selection expired. Remove the element and pick it again.",
    too_many_picks: "A message can have up to 8 page elements. Remove one to pick another.",
    id_taken: "The engine already holds another message under this one's id. Enter sends it as a new message.",
    menu_skills_project: "Project skills",
    menu_skills_user: "Your skills",
    menu_skills_agent: "Plugin skills",
    menu_skills_other: "Other skills",
    menu_commands_project: "Project commands",
    menu_commands_user: "Your commands",
    menu_commands_agent: "Built-in and plugin commands",
    menu_commands_other: "Other commands",
    menu_loading_commands: "Reading commands…",
    menu_loading_files: "Indexing files…",
    menu_failed: "Could not read the list. Close the menu and type the trigger again to retry.",
    menu_empty: "Nothing matches",
    menu_scanned: "The agent is not running: built-in and plugin commands are not listed",
    menu_truncated: "Only the first {n} files are indexed",
    menu_refreshing: "Updating the file list…",
    menu_keys: "↑↓ choose · Enter or Tab insert · Esc close",
    attach_uploading: "uploading…",
    attach_too_large: "too large (files up to 32 MB, pictures up to 5 MB)",
    attach_unsupported: "not a file that can be attached",
    attach_not_found: "the file is gone",
    attach_engine_old: "the engine is too old for attachments",
    attach_failed: "not attached; remove it and try again",
    attach_interrupted: "upload interrupted; attach again",
    attach_busy: "other uploads are still on their way; attach it again once they finish",
    attachments_omitted: "A message takes at most 20 attachments: the rest were not added.",
    draft_not_saved: "This draft is too large to keep on disk: it will not survive a restart.",
    attach_remove: "Remove attachment",
    page_element: "Page element",
    remove_page_element: "Remove page element",
    attach_pick: "Attach files",
    attach_pick_prompt: "Attach",
    dictation: crate::composer_view::dictation::EN,
    this_computer: "This computer",
    place_label: "Where the session works",
};

const COMPOSER_RU: ComposerStrings = ComposerStrings {
    label: "Сообщение",
    placeholder_idle: "Сообщение агенту. @ файлы, / команды",
    placeholder_turn: "Агент работает; Enter поставит сообщение в очередь после хода",
    placeholder_asleep: "Сессия спит; отправка её разбудит",
    placeholder_failed: "Последний запуск не удался; отправка попробует снова",
    placeholder_offline: "Нет связи с движком; набранное останется здесь",
    placeholder_no_session: "Выберите сессию, чтобы написать в неё",
    hint_send: "отправить",
    hint_wake: "отправить и разбудить",
    hint_queue: "в очередь",
    hint_steer: "вклинить",
    hint_newline: "новая строка",
    send: "Отправить",
    stop: "Остановить",
    sending: "Отправляю…",
    failed_send: "Не отправлено",
    kept: "Текст остался в поле.",
    attachments_pending: "Дождитесь загрузки вложений",
    attachment_refused: "Сначала уберите отклонённое вложение",
    failed_unknown: "Связь оборвалась до ответа движка, поэтому сообщение могло уже встать в очередь. Проверьте ленту; Enter отправит его ещё раз.",
    confirm_repeat: "Это сообщение могло уже встать в очередь. Нажмите Enter ещё раз, чтобы отправить его повторно.",
    too_long: "Сообщение длиннее, чем движок принимает за раз (около 8 МБ). Сократите его или приложите файлом.",
    draft_lost: "Черновик этой сессии не поместился в память окна и не сохранён.",
    wait_previous: "Дождитесь ответа движка на предыдущее сообщение",
    retrying: "Движок пока не ответил; отправляю ещё раз под тем же номером, в очередь встанет одно",
    lost: "Движок не ответил. Enter отправит сообщение ещё раз, дубля не будет.",
    pick_unsupported: "Для отправки элементов страницы обновите движок или уберите их из черновика.",
    pick_expired: "Выбор устарел. Уберите элемент страницы и выберите его заново.",
    too_many_picks: "Можно приложить до 8 элементов страницы. Уберите один, чтобы выбрать другой.",
    id_taken: "Под номером этого сообщения движок уже хранит другое. Enter отправит его как новое.",
    menu_skills_project: "Скиллы проекта",
    menu_skills_user: "Ваши скиллы",
    menu_skills_agent: "Скиллы плагинов",
    menu_skills_other: "Другие скиллы",
    menu_commands_project: "Команды проекта",
    menu_commands_user: "Ваши команды",
    menu_commands_agent: "Встроенные команды и плагины",
    menu_commands_other: "Другие команды",
    menu_loading_commands: "Читаю команды…",
    menu_loading_files: "Собираю список файлов…",
    menu_failed: "Не удалось прочитать список. Закройте меню и наберите знак заново, чтобы повторить.",
    menu_empty: "Ничего не найдено",
    menu_scanned: "Агент не запущен: встроенных команд и команд плагинов в списке нет",
    menu_truncated: "В списке только первые {n} файлов",
    menu_refreshing: "Обновляю список файлов…",
    menu_keys: "↑↓ выбрать · Enter или Tab вставить · Esc закрыть",
    attach_uploading: "загружаю…",
    attach_too_large: "слишком большой (файл до 32 МБ, картинка до 5 МБ)",
    attach_unsupported: "такой файл приложить нельзя",
    attach_not_found: "файла больше нет",
    attach_engine_old: "движок слишком старый для вложений",
    attach_failed: "не приложилось; уберите и попробуйте снова",
    attach_interrupted: "загрузка прервалась; приложите заново",
    attach_busy: "ещё идут другие загрузки; приложите снова, когда они закончатся",
    attachments_omitted: "К сообщению можно приложить не больше 20 файлов: остальные не добавлены.",
    draft_not_saved: "Черновик слишком большой для файла черновиков: после перезапуска его не будет.",
    attach_remove: "Убрать вложение",
    page_element: "Элемент страницы",
    remove_page_element: "Убрать элемент страницы",
    attach_pick: "Приложить файлы",
    attach_pick_prompt: "Приложить",
    dictation: crate::composer_view::dictation::RU,
    this_computer: "Этот компьютер",
    place_label: "Где работает сессия",
};

/// Strings of the session feed. Counts are three forms: one, few, many
/// (Russian rules; English uses the first two).
#[derive(Debug)]
pub struct FeedStrings {
    /// Label in front of what the user sent.
    pub you: &'static str,
    /// The first page of a session is being read.
    pub loading: &'static str,
    /// An older page is being read, at the top of the feed.
    pub loading_older: &'static str,
    /// The start of the session is shown.
    pub start: &'static str,
    /// The session has no messages yet.
    pub empty: &'static str,
    /// Under `empty`.
    pub empty_hint: &'static str,
    /// The feed could not be read.
    pub failed: &'static str,
    /// Under `failed`: the engine is older than the feed.
    pub failed_unsupported: &'static str,
    /// Under `failed`: the session is gone.
    pub failed_not_found: &'static str,
    /// Under `failed`: anything else.
    pub failed_other: &'static str,
    /// The button that reads the feed again.
    pub retry: &'static str,
    /// Banner over a feed whose link to the engine is down.
    pub link_lost: &'static str,
    /// Banner while the feed is read again after a gap, rows still shown.
    pub catching_up: &'static str,
    /// Banner over a feed that could not be read again after a gap: it may
    /// miss messages. The retry button follows.
    pub behind: &'static str,
    /// Banner after a reload that could not keep the place being read: the
    /// view went to the end.
    pub place_lost: &'static str,
    /// The button back to the newest entry.
    pub to_latest: &'static str,
    /// Verbs of tool cards, by [`crate::feed::ToolKind`] order: read, edit,
    /// write, command, search, fetch, sub-agent, plan, MCP.
    pub tool_verbs: [&'static str; 9],
    /// A card whose call is on an older page: only its result is here.
    pub tool_result_only: &'static str,
    /// A card while its call still streams.
    pub tool_running: &'static str,
    /// The tool reported a failure.
    pub tool_failed: &'static str,
    /// Lines, as counts.
    pub lines: [&'static str; 3],
    /// Matches found, as counts.
    pub matches: [&'static str; 3],
    /// Tool calls of a sub-agent, as counts.
    pub steps: [&'static str; 3],
    /// Items of a plan, as counts.
    pub items: [&'static str; 3],
    /// Files one change touched, as counts.
    pub files: [&'static str; 3],
    /// Output that was cut; `{shown}` and `{total}` are sizes.
    pub output_cut: &'static str,
    /// The button that shows the whole output.
    pub output_full: &'static str,
    /// The button that closes the whole output again.
    pub output_less: &'static str,
    /// The whole output is being read.
    pub output_loading: &'static str,
    /// Only the first lines of a long output are drawn; `{shown}` and
    /// `{total}` are line counts.
    pub output_lines_cut: &'static str,
    /// A picture; size details follow.
    pub image: &'static str,
    /// The agent's reasoning, collapsed.
    pub thinking: &'static str,
    /// Parts of the line of a folded run of work, as counts with `{n}`:
    /// pieces of reasoning.
    pub run_thoughts: [&'static str; 3],
    /// Files read.
    pub run_reads: [&'static str; 3],
    /// Files edited or written.
    pub run_edits: [&'static str; 3],
    /// Commands run.
    pub run_commands: [&'static str; 3],
    /// Searches.
    pub run_searches: [&'static str; 3],
    /// Pages fetched.
    pub run_fetches: [&'static str; 3],
    /// Sub-agents started.
    pub run_subagents: [&'static str; 3],
    /// Other calls.
    pub run_other: [&'static str; 3],
    /// Calls that failed.
    pub run_errors: [&'static str; 3],
    /// The end of a turn; duration and tokens follow.
    pub turn_done: &'static str,
    /// A turn that ended with an error.
    pub turn_failed: &'static str,
    /// Tokens, after a number.
    pub tokens: &'static str,
    /// The agent compacted its context here.
    pub compacted: &'static str,
    /// A block this build does not show; its type follows.
    pub unknown: &'static str,
    /// Kilobytes, after a number.
    pub kib: &'static str,
    /// Seconds, after a number.
    pub seconds: &'static str,
    /// The decimal separator.
    pub decimal: &'static str,
    /// The button that copies a code block.
    pub code_copy: &'static str,
    /// The copy button for a moment after copying.
    pub code_copied: &'static str,
    /// The last line of a copied text the engine shortened; `{note}` says
    /// how much of it was there.
    pub copy_partial: &'static str,
    /// What `copy_partial` says of a selection longer than the clipboard
    /// takes; `{size}` is how much of it was copied.
    pub selection_cut: &'static str,
    /// The button that opens a folded code block; `{n}` is its line count.
    pub code_show_all: &'static str,
    /// The button that folds a long code block again.
    pub code_fold: &'static str,
    /// Lines a file read covered; `{from}` and `{to}` are line numbers.
    pub read_range: &'static str,
    /// Exit code of a command; `{code}` is the number.
    pub exit_code: &'static str,
    /// Above the text an edit replaced.
    pub edit_before: &'static str,
    /// Above the text an edit put in.
    pub edit_after: &'static str,
    /// Above the arguments of a call.
    pub tool_arguments: &'static str,
    /// An edit's diff while it is being worked out.
    pub diff_pending: &'static str,
    /// A folded run of unchanged lines; `{lines}` is their count with its word.
    pub diff_unchanged: &'static str,
    /// An edit too large to compare; `{lines}` and `{size}` say how large.
    pub diff_too_large: &'static str,
    /// The button that shows an edit as plain text.
    pub diff_as_text: &'static str,
    /// The button that goes back from the text to the diff.
    pub diff_as_diff: &'static str,
    /// The engine shortened the edit's arguments.
    pub diff_cut: &'static str,
    /// After a line that has no line ending while the other side has one.
    pub diff_no_newline: &'static str,
    /// Pieces of an edit, as counts.
    pub hunks: [&'static str; 3],
    /// A picture whose bytes are on the way.
    pub image_loading: &'static str,
    /// A picture larger than the engine sends.
    pub image_too_large: &'static str,
    /// A picture the engine no longer has.
    pub image_missing: &'static str,
    /// A picture in a format the window does not show.
    pub image_unsupported: &'static str,
    /// A picture whose bytes do not decode.
    pub image_broken: &'static str,
    /// A picture that could not be fetched.
    pub image_failed: &'static str,
    /// The button that closes the large view of a picture.
    pub image_close: &'static str,
    /// The lead of a folded run's line: the calls it made, `{n}`.
    pub run_calls: [&'static str; 3],
    /// A call in the list after the lead, by kind (as `tool_verbs`);
    /// `{file}` is the file or tool name.
    pub run_items: [&'static str; 9],
    /// Calls past those listed, `{n}`.
    pub run_more: &'static str,
    /// The pill that goes to the start of the session; its time follows.
    pub to_start: &'static str,
    /// The line of a turn under way, when nothing more is known.
    pub turn_running: &'static str,
    /// The button on that line that stops the turn.
    pub turn_stop: &'static str,
    /// Lines a folded code block hides, `{n}`.
    pub code_more: [&'static str; 3],
    /// The empty state's hints, each next to its key.
    pub empty_keys: [&'static str; 3],
}

impl FeedStrings {
    /// `n` with the right form of `forms`.
    pub fn count(&self, n: u64, forms: [&'static str; 3]) -> String {
        format!("{} {}", group_digits(n), plural(n, forms))
    }

    /// The right form of `forms` for `n`, its `{n}` replaced by the number:
    /// for phrases whose other words agree with the number too
    /// («прочитано 5 файлов»).
    pub fn phrase(&self, n: u64, forms: [&'static str; 3]) -> String {
        plural(n, forms).replace("{n}", &group_digits(n))
    }
}

/// The form of `forms` (one, few, many) for `n`: Russian rules, or English
/// ones when the last two forms are the same.
fn plural(n: u64, forms: [&'static str; 3]) -> &'static str {
    if forms[1] == forms[2] {
        // English: one or other.
        if n == 1 { forms[0] } else { forms[1] }
    } else {
        let (tens, ones) = (n % 100, n % 10);
        if (11..=14).contains(&tens) {
            forms[2]
        } else if ones == 1 {
            forms[0]
        } else if (2..=4).contains(&ones) {
            forms[1]
        } else {
            forms[2]
        }
    }
}

/// Digits in groups of three with a thin space, as both languages write
/// long numbers.
pub fn group_digits(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3 * 3);
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) && digits.len() > 4 {
            out.push('\u{202f}');
        }
        out.push(digit);
    }
    out
}

const FEED_EN: FeedStrings = FeedStrings {
    you: "You",
    loading: "Reading the session…",
    loading_older: "Reading earlier messages…",
    start: "Start of the session",
    empty: "No messages yet",
    empty_hint: "What you send and what the agent answers appears here.",
    failed: "Could not read this session",
    failed_unsupported: "The engine is older than the window. Update it.",
    failed_not_found: "This session no longer exists.",
    failed_other: "Details are in the log.",
    retry: "Try again",
    link_lost: "No link to the engine. The feed catches up once it is back.",
    catching_up: "Catching up with messages missed while the link was down…",
    behind: "The feed may be missing messages: it could not be read again.",
    place_lost: "Too much was missed to keep your place; the feed is read again from the end.",
    to_latest: "To latest",
    tool_verbs: [
        "Read",
        "Edited",
        "Wrote",
        "Ran",
        "Searched",
        "Fetched",
        "Sub-agent",
        "Plan",
        "MCP",
    ],
    tool_result_only: "Result",
    tool_running: "running…",
    tool_failed: "failed",
    lines: ["line", "lines", "lines"],
    matches: ["match", "matches", "matches"],
    steps: ["step", "steps", "steps"],
    items: ["item", "items", "items"],
    files: ["file", "files", "files"],
    output_cut: "Shortened: {shown} of {total}",
    output_full: "Show all",
    output_less: "Show less",
    output_loading: "Reading the whole output…",
    output_lines_cut: "First {shown} of {total} lines",
    image: "Picture",
    thinking: "Reasoning",
    run_thoughts: ["Thought once", "Thought {n} times", "Thought {n} times"],
    run_reads: ["read {n} file", "read {n} files", "read {n} files"],
    run_edits: ["edited {n}", "edited {n}", "edited {n}"],
    run_commands: ["{n} command", "{n} commands", "{n} commands"],
    run_searches: ["{n} search", "{n} searches", "{n} searches"],
    run_fetches: ["fetched {n} page", "fetched {n} pages", "fetched {n} pages"],
    run_subagents: ["{n} sub-agent", "{n} sub-agents", "{n} sub-agents"],
    run_other: ["{n} call", "{n} calls", "{n} calls"],
    run_errors: ["{n} error", "{n} errors", "{n} errors"],
    turn_done: "Turn done",
    turn_failed: "Turn failed",
    tokens: "tokens",
    compacted: "Context compacted",
    unknown: "Not shown in this version",
    kib: "KB",
    seconds: "s",
    decimal: ".",
    code_copy: "Copy",
    code_copied: "Copied",
    copy_partial: "Not all copied. {note}",
    selection_cut: "Only the first {size} of the selection",
    code_show_all: "Show all lines ({n})",
    code_fold: "Fold",
    read_range: "lines {from}–{to}",
    exit_code: "exit code {code}",
    edit_before: "Before",
    edit_after: "After",
    tool_arguments: "Arguments",
    diff_pending: "Comparing…",
    diff_unchanged: "{lines} unchanged",
    diff_too_large: "Too large to compare: {lines}, {size}",
    diff_as_text: "Show as text",
    diff_as_diff: "Show the diff",
    diff_cut: "The engine shortened this edit: the diff is of what it kept",
    diff_no_newline: "no newline at end",
    hunks: ["piece", "pieces", "pieces"],
    image_loading: "Loading…",
    image_too_large: "Too large to show",
    image_missing: "No longer available",
    image_unsupported: "Format not shown",
    image_broken: "Cannot be read",
    image_failed: "Could not load",
    image_close: "Close",
    run_calls: ["{n} call", "{n} calls", "{n} calls"],
    run_items: [
        "read {file}",
        "edited {file}",
        "wrote {file}",
        "command",
        "search",
        "page",
        "sub-agent",
        "tasks",
        "{file}",
    ],
    run_more: "{n} more",
    to_start: "To the start",
    turn_running: "Working",
    turn_stop: "Stop",
    code_more: ["{n} more line", "{n} more lines", "{n} more lines"],
    empty_keys: ["New session", "Commands", "Next waiting session"],
};

const FEED_RU: FeedStrings = FeedStrings {
    you: "Ты",
    loading: "Читаю сессию…",
    loading_older: "Читаю ранние сообщения…",
    start: "Начало сессии",
    empty: "Сообщений пока нет",
    empty_hint: "Здесь появится то, что ты отправишь, и ответ агента.",
    failed: "Не удалось прочитать сессию",
    failed_unsupported: "Движок старше окна. Обнови его.",
    failed_not_found: "Этой сессии больше нет.",
    failed_other: "Подробности в журнале.",
    retry: "Повторить",
    link_lost: "Нет связи с движком. Лента догонит, когда связь вернётся.",
    catching_up: "Догоняю сообщения, пропущенные без связи…",
    behind: "В ленте могут не хватать сообщений: перечитать её не удалось.",
    place_lost: "Пропущено слишком много, место чтения не сохранить: лента перечитана с конца.",
    to_latest: "К последнему",
    tool_verbs: [
        "Прочитан",
        "Изменён",
        "Записан",
        "Запущено",
        "Поиск",
        "Загружено",
        "Субагент",
        "План",
        "MCP",
    ],
    tool_result_only: "Результат",
    tool_running: "выполняется…",
    tool_failed: "ошибка",
    lines: ["строка", "строки", "строк"],
    matches: ["совпадение", "совпадения", "совпадений"],
    steps: ["шаг", "шага", "шагов"],
    items: ["пункт", "пункта", "пунктов"],
    files: ["файл", "файла", "файлов"],
    output_cut: "Укорочено: {shown} из {total}",
    output_full: "Показать всё",
    output_less: "Свернуть",
    output_loading: "Читаю весь вывод…",
    output_lines_cut: "Первые {shown} из {total} строк",
    image: "Изображение",
    thinking: "Рассуждение",
    run_thoughts: ["Думал {n} раз", "Думал {n} раза", "Думал {n} раз"],
    run_reads: [
        "прочитан {n} файл",
        "прочитаны {n} файла",
        "прочитано {n} файлов",
    ],
    run_edits: ["изменён {n}", "изменены {n}", "изменено {n}"],
    run_commands: ["{n} команда", "{n} команды", "{n} команд"],
    run_searches: ["{n} поиск", "{n} поиска", "{n} поисков"],
    run_fetches: [
        "загружена {n} страница",
        "загружены {n} страницы",
        "загружено {n} страниц",
    ],
    run_subagents: ["{n} субагент", "{n} субагента", "{n} субагентов"],
    run_other: ["{n} вызов", "{n} вызова", "{n} вызовов"],
    run_errors: ["{n} ошибка", "{n} ошибки", "{n} ошибок"],
    turn_done: "Ход завершён",
    turn_failed: "Ход завершился ошибкой",
    tokens: "токенов",
    compacted: "Контекст сжат",
    unknown: "Не показывается в этой версии",
    kib: "КБ",
    seconds: "с",
    decimal: ",",
    code_copy: "Копировать",
    code_copied: "Скопировано",
    copy_partial: "Скопировано не всё. {note}",
    selection_cut: "Только первые {size} выделения",
    code_show_all: "Показать все строки ({n})",
    code_fold: "Свернуть",
    read_range: "строки {from}–{to}",
    exit_code: "код выхода {code}",
    edit_before: "Было",
    edit_after: "Стало",
    tool_arguments: "Аргументы",
    diff_pending: "Сравниваю…",
    diff_unchanged: "{lines} без изменений",
    diff_too_large: "Слишком большая правка для сравнения: {lines}, {size}",
    diff_as_text: "Показать как текст",
    diff_as_diff: "Показать дифф",
    diff_cut: "Движок укоротил эту правку: дифф — по тому, что осталось",
    diff_no_newline: "нет перевода строки в конце",
    hunks: ["кусок", "куска", "кусков"],
    image_loading: "Загружаю…",
    image_too_large: "Слишком большая",
    image_missing: "Больше недоступна",
    image_unsupported: "Формат не показывается",
    image_broken: "Не читается",
    image_failed: "Не загрузилась",
    image_close: "Закрыть",
    run_calls: ["{n} вызов", "{n} вызова", "{n} вызовов"],
    run_items: [
        "прочитан {file}",
        "изменён {file}",
        "создан {file}",
        "команда",
        "поиск",
        "страница",
        "субагент",
        "задачи",
        "{file}",
    ],
    run_more: "ещё {n}",
    to_start: "К началу сессии",
    turn_running: "Работает",
    turn_stop: "Остановить",
    code_more: ["ещё {n} строка", "ещё {n} строки", "ещё {n} строк"],
    empty_keys: ["Новая сессия", "Команды", "Следующая ждущая"],
};

const EN: Strings = Strings {
    app_name: "Navak",
    no_session: "No session open",
    no_session_hint: "Pick one on the left with ↑ ↓ and Enter, or start a new one with Ctrl+N",
    browser_stop_confirmed: "Browser stop · confirmed",
    browser_stop_no_hosts: "Browser stop active · no browsers connected",
    engine_connecting: "Connecting to the engine…",
    engine_reconnecting: "Connection to the engine lost, reconnecting…",
    engine_connected: "Engine connected",
    engine_unavailable: "Engine unavailable",
    engine_not_running: "not running",
    engine_busy: "busy, did not accept the connection",
    engine_incompatible: "its version does not match this window",
    engine_connection_lost: "connection lost",
    engine_launch_failed: "could not start it, see the log",
    engine_failed: "connection failed, see the log",
    session_waiting: "Waiting for you",
    session_working: "Working",
    session_sleeping: "Asleep",
    session_error: "Failed",
    group_waiting: "Waiting for you",
    group_working: "Working",
    group_failed: "Failed",
    group_resting: "Asleep",
    project_unknown: "project",
    sessions_loading: "Loading sessions…",
    sessions_empty: "No sessions yet",
    sessions_empty_hint: "Your sessions will appear here, along with Claude Code sessions from your history.",
    sessions_unavailable: "The engine is unavailable",
    sessions_unavailable_hint: "Sessions show up here once it is running again.",
    search_placeholder: "Search sessions",
    search_shortcut: "Ctrl F",
    search_found: "Found",
    search_empty: "Nothing found",
    search_empty_hint: "Search looks at session titles and project names. Esc clears the query.",
    age_now: "now",
    age_minutes: "m",
    age_hours: "h",
    age_days: "d",
    age_weeks: "w",
    age_months: "mo",
    age_years: "y",
    age_gap: "",
    view_states: "State",
    view_projects: "Projects",
    view_archive: "Archive",
    archive_empty: "The archive is empty",
    archive_empty_hint: "Archived sessions wait here (Ctrl+Shift+A). A working session cannot be archived.",
    action_pin: "Pin",
    action_unpin: "Unpin",
    action_rename: "Rename…",
    action_mark_read: "Mark as read",
    action_archive: "Archive",
    action_unarchive: "Restore from archive",
    action_group_by_project: "Group by project",
    action_group_by_state: "Group by state",
    action_show_archive: "Show archive",
    action_show_active: "Show active sessions",
    archived_notice: "“{title}” archived",
    undo: "Undo",
    failed_pin: "Couldn’t pin",
    failed_unpin: "Couldn’t unpin",
    failed_archive: "Couldn’t archive",
    failed_unarchive: "Couldn’t restore from archive",
    failed_rename: "Couldn’t rename",
    failed_mark_read: "Couldn’t mark as read",
    reason_busy_archive: "The session is working or has messages waiting. Archive it once the turn ends.",
    reason_busy: "The session is busy. Try again in a moment.",
    reason_not_found: "This session no longer exists.",
    reason_rejected: "The engine refused the request. Details are in the log.",
    reason_unavailable: "No connection to the engine. Try again once it is back.",
    reason_failed: "Something went wrong. Details are in the log.",
    rename_too_long: "At most {max} characters, this is {count}.",
    rename_placeholder: "Empty: the automatic title",
    feed: FEED_EN,
    composer: COMPOSER_EN,
    queue: crate::queue_view::strings::QUEUE_EN,
    requests: crate::requests_view::strings::REQUESTS_EN,
    switches: crate::switches_view::strings::SWITCHES_EN,
    agents: crate::new_session::strings::AGENTS_EN,
    tasks: crate::tasks_view::strings::TASKS_EN,
    panels: crate::side_panel::strings::PANELS_EN,
    changes: crate::changes::strings::CHANGES_EN,
    desktop_card: desktop_card::EN,
    secrets: crate::secrets::strings::SECRETS_EN,
    files: crate::files::strings::FILES_EN,
    handoff: crate::handoff::strings::HANDOFF_EN,
    review: crate::review::strings::REVIEW_EN,
    outbox: crate::outbox::strings::OUTBOX_EN,
    terminal: crate::terminal::strings::TERMINAL_EN,
    palette: crate::commands::strings::PALETTE_EN,
    split: crate::split::strings::SPLIT_EN,
    update: crate::update::strings::UPDATE_EN,
    schedule: crate::schedule::strings::SCHEDULE_EN,
    history_search: crate::history_search::strings::HISTORY_SEARCH_EN,
    limits: crate::limits::strings::LIMITS_EN,
    rules: crate::rules::strings::RULES_EN,
    knowledge: crate::knowledge::strings::KNOWLEDGE_EN,
    replies: crate::replies::strings::REPLIES_EN,
    compat: crate::compat::strings::COMPAT_EN,
    providers: crate::providers::strings::PROVIDERS_EN,
    title_bar: crate::ui::strings::TITLE_BAR_EN,
    sidebar: crate::sidebar::strings::SIDEBAR_EN,
    settings: crate::settings_view::strings::SETTINGS_EN,
    welcome: crate::welcome::strings::WELCOME_EN,
    panel_frame: crate::panel_frame::strings::PANEL_FRAME_EN,
};

const RU: Strings = Strings {
    app_name: "Navak",
    no_session: "Сессия не открыта",
    no_session_hint: "Выберите слева стрелками и Enter или начните новую — Ctrl+N",
    browser_stop_confirmed: "Остановка браузера · подтверждено",
    browser_stop_no_hosts: "Остановка действует · браузеры не подключены",
    engine_connecting: "Подключаюсь к движку…",
    engine_reconnecting: "Связь с движком потеряна, переподключаюсь…",
    engine_connected: "Движок подключён",
    engine_unavailable: "Движок недоступен",
    engine_not_running: "не запущен",
    engine_busy: "занят и не принял подключение",
    engine_incompatible: "его версия не подходит к этому окну",
    engine_connection_lost: "связь потеряна",
    engine_launch_failed: "не удалось запустить, подробности в журнале",
    engine_failed: "не удалось подключиться, подробности в журнале",
    session_waiting: "Ждёт ответа",
    session_working: "Работает",
    session_sleeping: "Спит",
    session_error: "Ошибка",
    group_waiting: "Ждут тебя",
    group_working: "Работают",
    group_failed: "С ошибкой",
    group_resting: "Спят",
    project_unknown: "проект",
    sessions_loading: "Загружаю сессии…",
    sessions_empty: "Сессий пока нет",
    sessions_empty_hint: "Здесь появятся ваши сессии, а также сессии Claude Code из истории.",
    sessions_unavailable: "Движок недоступен",
    sessions_unavailable_hint: "Сессии появятся здесь, когда он снова заработает.",
    search_placeholder: "Поиск сессий",
    search_shortcut: "Ctrl F",
    search_found: "Найдено",
    search_empty: "Ничего не найдено",
    search_empty_hint: "Поиск идёт по названиям сессий и проектов. Esc очищает запрос.",
    age_now: "сейчас",
    age_minutes: "мин",
    age_hours: "ч",
    age_days: "дн",
    age_weeks: "нед",
    age_months: "мес",
    age_years: "г",
    age_gap: " ",
    view_states: "Состояние",
    view_projects: "Проекты",
    view_archive: "Архив",
    archive_empty: "Архив пуст",
    archive_empty_hint: "Сюда попадают сессии из «В архив» (Ctrl+Shift+A). Работающую сессию архивировать нельзя.",
    action_pin: "Закрепить",
    action_unpin: "Открепить",
    action_rename: "Переименовать…",
    action_mark_read: "Отметить прочитанной",
    action_archive: "В архив",
    action_unarchive: "Вернуть из архива",
    action_group_by_project: "Группировать по проектам",
    action_group_by_state: "Группировать по состоянию",
    action_show_archive: "Показать архив",
    action_show_active: "Показать активные",
    archived_notice: "«{title}» в архиве",
    undo: "Отменить",
    failed_pin: "Не удалось закрепить",
    failed_unpin: "Не удалось открепить",
    failed_archive: "Не удалось убрать в архив",
    failed_unarchive: "Не удалось вернуть из архива",
    failed_rename: "Не удалось переименовать",
    failed_mark_read: "Не удалось отметить прочитанной",
    reason_busy_archive: "Сессия работает или ждёт отправки сообщений. Архивировать можно после хода.",
    reason_busy: "Сессия сейчас занята. Повторите чуть позже.",
    reason_not_found: "Этой сессии больше нет.",
    reason_rejected: "Движок не принял запрос. Подробности в журнале.",
    reason_unavailable: "Нет связи с движком. Повторите, когда она вернётся.",
    reason_failed: "Что-то пошло не так. Подробности в журнале.",
    rename_too_long: "Не длиннее {max} символов, сейчас {count}.",
    rename_placeholder: "Пусто — автоматическое название",
    feed: FEED_RU,
    composer: COMPOSER_RU,
    queue: crate::queue_view::strings::QUEUE_RU,
    requests: crate::requests_view::strings::REQUESTS_RU,
    switches: crate::switches_view::strings::SWITCHES_RU,
    agents: crate::new_session::strings::AGENTS_RU,
    tasks: crate::tasks_view::strings::TASKS_RU,
    panels: crate::side_panel::strings::PANELS_RU,
    changes: crate::changes::strings::CHANGES_RU,
    desktop_card: desktop_card::RU,
    secrets: crate::secrets::strings::SECRETS_RU,
    files: crate::files::strings::FILES_RU,
    handoff: crate::handoff::strings::HANDOFF_RU,
    review: crate::review::strings::REVIEW_RU,
    outbox: crate::outbox::strings::OUTBOX_RU,
    terminal: crate::terminal::strings::TERMINAL_RU,
    palette: crate::commands::strings::PALETTE_RU,
    split: crate::split::strings::SPLIT_RU,
    update: crate::update::strings::UPDATE_RU,
    schedule: crate::schedule::strings::SCHEDULE_RU,
    history_search: crate::history_search::strings::HISTORY_SEARCH_RU,
    limits: crate::limits::strings::LIMITS_RU,
    rules: crate::rules::strings::RULES_RU,
    knowledge: crate::knowledge::strings::KNOWLEDGE_RU,
    replies: crate::replies::strings::REPLIES_RU,
    compat: crate::compat::strings::COMPAT_RU,
    providers: crate::providers::strings::PROVIDERS_RU,
    title_bar: crate::ui::strings::TITLE_BAR_RU,
    sidebar: crate::sidebar::strings::SIDEBAR_RU,
    settings: crate::settings_view::strings::SETTINGS_RU,
    welcome: crate::welcome::strings::WELCOME_RU,
    panel_frame: crate::panel_frame::strings::PANEL_FRAME_RU,
};

/// Strings of the component gallery (`navak-gallery`), a development tool.
///
/// Kept apart from [`Strings`] so the window's executable carries none of
/// them: only the gallery calls [`Language::gallery_strings`].
#[derive(Debug)]
pub struct GalleryStrings {
    /// Window title.
    pub window_title: &'static str,
    /// Placeholder of the page search.
    pub search_placeholder: &'static str,
    /// The page list when the search matches nothing.
    pub no_matches: &'static str,
    /// Toolbar: label of the theme switch.
    pub theme_label: &'static str,
    /// Toolbar: system, dark, light, high contrast.
    pub theme_names: [&'static str; 4],
    /// Toolbar: label of the density switch.
    pub density_label: &'static str,
    /// Toolbar: densities, from the tightest.
    pub density_names: [&'static str; 3],
    /// Toolbar: label of the zoom switch.
    pub scale_label: &'static str,
    /// Toolbar: the grayscale check.
    pub grayscale_label: &'static str,
    /// Toolbar: label of the accent switch.
    pub accent_label: &'static str,
    /// Toolbar: Navak's accent, the system's.
    pub accent_names: [&'static str; 2],
    /// Status bar: keyboard shortcuts.
    pub hints: &'static str,
    /// Page title: colour roles.
    pub page_color: &'static str,
    /// Page title: type scale.
    pub page_text: &'static str,
    /// Page title: spacing, radii and heights.
    pub page_spacing: &'static str,
    /// Page title: session states.
    pub page_states: &'static str,
    /// Page title: library components.
    pub page_library: &'static str,
    /// Page title: the engine link in the status bar.
    pub page_link: &'static str,
    /// Page title: the tokens and shared pieces of direction 0.3.
    pub page_kit: &'static str,
    /// Sample words of that page: three button labels, the field's
    /// placeholder, a card row, a pill, the empty state's title and hint.
    pub kit_words: [&'static str; 8],
    /// Page title: the sample of the chosen look.
    pub page_sample: &'static str,
    /// Colour page: group headings (surfaces, text, lines, accent, signals,
    /// attention, session states, cards and journal, diff, code, shortcut
    /// caps).
    pub color_groups: [&'static str; 11],
    /// Colour page: before the role a contrast is measured against.
    pub color_contrast_on: &'static str,
    /// Colour page: a role WCAG asks no contrast from.
    pub color_no_requirement: &'static str,
    /// Colour page: source of a role from Navak's theme file.
    pub color_source_theme: &'static str,
    /// Colour page: source of a role from the system accent.
    pub color_source_accent: &'static str,
    /// Colour page: the contrast theme shows the system's colours.
    pub color_contrast_system: &'static str,
    /// Colour page: the contrast theme shows the built-in copy of Windows'
    /// black contrast theme.
    pub color_contrast_builtin: &'static str,
    /// Colour page: the system accent was chosen but refused.
    pub color_accent_refused: &'static str,
    /// Text page: names of the text roles, in `Typography::roles` order.
    pub text_roles: [&'static str; 7],
    /// Text page: interface sample with Latin, Cyrillic and digits.
    pub text_ui_sample: &'static str,
    /// Text page: code sample with Latin, Cyrillic and digits.
    pub text_code_sample: &'static str,
    /// Text page: heading of the digits section.
    pub text_digits: &'static str,
    /// Text page: digits with the font's default widths.
    pub text_proportional: &'static str,
    /// Text page: digits forced to equal widths.
    pub text_tabular: &'static str,
    /// Text page: heading of the rows section.
    pub text_rows: &'static str,
    /// Text page: one-line row text.
    pub text_row: &'static str,
    /// Text page: session row title.
    pub text_session_title: &'static str,
    /// Text page: session row preview.
    pub text_session_preview: &'static str,
    /// Text page: label of a library button.
    pub text_button: &'static str,
    /// Spacing page: heading of the spacing steps.
    pub spacing_steps: &'static str,
    /// Spacing page: heading of the radii.
    pub spacing_radii: &'static str,
    /// Spacing page: heading of the heights.
    pub spacing_heights: &'static str,
    /// Spacing page: row, session row, status bar, state dot.
    pub height_names: [&'static str; 4],
    /// States page: heading of the labels.
    pub states_as_label: &'static str,
    /// States page: heading of the list rows.
    pub states_as_row: &'static str,
    /// States page: session titles, in `SessionStatus::ALL` order.
    pub states_titles: [&'static str; 4],
    /// States page: session previews, in `SessionStatus::ALL` order.
    pub states_previews: [&'static str; 4],
    /// States page: how to check the states without colour.
    pub states_hint: &'static str,
    /// States page: heading of the three densities side by side.
    pub states_densities: &'static str,
    /// States page: heading of the narrow side panel.
    pub states_narrow: &'static str,
    /// States page: a session title too long for the narrow panel.
    pub states_long_title: &'static str,
    /// Library page: heading of the buttons.
    pub lib_buttons: &'static str,
    /// Library page: heading of the fields and toggles.
    pub lib_fields: &'static str,
    /// Library page: heading of menus, tooltips and dialogs.
    pub lib_overlays: &'static str,
    /// Library page: heading of the height comparison.
    pub lib_heights: &'static str,
    /// Library page: button label.
    pub lib_button_label: &'static str,
    /// Library page: a disabled button.
    pub lib_disabled: &'static str,
    /// Library page: a button that is busy.
    pub lib_loading: &'static str,
    /// Library page: input placeholder.
    pub lib_input_placeholder: &'static str,
    /// Library page: switch label.
    pub lib_switch_label: &'static str,
    /// Library page: checkbox label.
    pub lib_checkbox_label: &'static str,
    /// Library page: the button that opens the menu.
    pub lib_menu_button: &'static str,
    /// Library page: menu items.
    pub lib_menu_items: [&'static str; 3],
    /// Library page: the button with a tooltip.
    pub lib_tooltip_button: &'static str,
    /// Library page: the tooltip.
    pub lib_tooltip_text: &'static str,
    /// Library page: the button that opens the dialog.
    pub lib_dialog_button: &'static str,
    /// Library page: dialog title.
    pub lib_dialog_title: &'static str,
    /// Library page: dialog text.
    pub lib_dialog_body: &'static str,
    /// Library page: the dialog's cancel button.
    pub lib_dialog_cancel: &'static str,
    /// Library page: our own 28 px row.
    pub lib_heights_ours: &'static str,
    /// Library page: a library control at `Size::Small`.
    pub lib_heights_small: &'static str,
    /// Library page: a `Size::Small` control given the row height.
    pub lib_heights_small_row: &'static str,
    /// Library page: a library control at `Size::Medium`.
    pub lib_heights_medium: &'static str,
    /// Link page: what the page shows.
    pub link_note: &'static str,
    /// Sample page: the static fragments of the window.
    pub sample: SampleStrings,
}

/// One row of the sample session list.
#[derive(Debug)]
pub struct SampleRow {
    /// Session title.
    pub title: &'static str,
    /// Project name, shown before the preview.
    pub project: &'static str,
    /// Last line of the session.
    pub preview: &'static str,
    /// Time of the last event, or how long the turn runs.
    pub time: &'static str,
}

/// Text of the gallery's sample page: fragments of the main window built
/// from the tokens, with made-up content.
#[derive(Debug)]
pub struct SampleStrings {
    /// What the page is and is not.
    pub note: &'static str,
    /// Group headings of the list: waiting, working, failed, asleep.
    pub groups: [&'static str; 4],
    /// Rows: two waiting, one working, one failed, one asleep.
    pub rows: [SampleRow; 5],
    /// Heading of the answer text in the feed.
    pub answer_heading: &'static str,
    /// Bullets of the answer text.
    pub answer_points: [&'static str; 2],
    /// Collapsed tool card: verb, path, result.
    pub read: [&'static str; 3],
    /// Tool card with a diff: verb, path.
    pub edit: [&'static str; 2],
    /// Button that opens the diff.
    pub open_diff: &'static str,
    /// The removed and the added line of the diff.
    pub diff_lines: [&'static str; 2],
    /// Finished tool card: verb, command, result, duration.
    pub run: [&'static str; 4],
    /// Last line of the command output.
    pub run_output: &'static str,
    /// Question card: what is asked, for how long it waits, the file.
    pub ask: [&'static str; 3],
    /// Question card buttons: allow, allow in this session, deny.
    pub ask_buttons: [&'static str; 3],
    /// Attached file: name and size.
    pub attachment: [&'static str; 2],
    /// The message being typed.
    pub draft: &'static str,
    /// Switches under the field: CLI, model, effort, mode, MCP profile.
    pub switches: [&'static str; 5],
    /// Context use: label and value.
    pub context: [&'static str; 2],
    /// Tooltip of the send button.
    pub send: &'static str,
}

const GALLERY_EN: GalleryStrings = GalleryStrings {
    window_title: "Navak gallery",
    search_placeholder: "Find a page",
    no_matches: "No page matches",
    theme_label: "Theme",
    theme_names: ["System", "Dark", "Light", "High contrast"],
    density_label: "Density",
    density_names: ["Compact", "Standard", "Comfortable"],
    scale_label: "Zoom",
    grayscale_label: "Grayscale",
    accent_label: "Accent",
    accent_names: ["Navak", "System"],
    hints: "Ctrl+F or / search · ↑ ↓ Enter pages · Alt+T theme · Alt+D density · Alt+A accent · Ctrl+= Ctrl+− Ctrl+0 zoom · Alt+G grayscale",
    page_color: "Colour",
    page_text: "Text",
    page_spacing: "Spacing and radii",
    page_states: "Session states",
    page_library: "Library controls",
    page_link: "Engine link",
    page_kit: "Tokens and components 0.3",
    kit_words: [
        "Allow once",
        "Always for this project",
        "Deny",
        "Search",
        "Open project",
        "To the start of the session",
        "No session open",
        "Pick a session on the left or start a new one.",
    ],
    page_sample: "Sample",
    color_groups: [
        "Surfaces",
        "Text",
        "Lines",
        "Accent",
        "Signals",
        "Waits for you",
        "Session states",
        "Cards and journal",
        "Diff",
        "Code",
        "Shortcut caps",
    ],
    color_contrast_on: "on",
    color_no_requirement: "no requirement",
    color_source_theme: "theme file",
    color_source_accent: "system accent",
    color_contrast_system: "High contrast: every role is a colour of the Windows contrast theme in use.",
    color_contrast_builtin: "Windows is not in high contrast, so this is a built-in copy of its black contrast theme (Windows 10 \u{201c}High Contrast Black\u{201d}), not the system's colours.",
    color_accent_refused: "The system accent cannot meet the contrast thresholds in this theme, so Navak's own accent stays (see the log).",
    text_roles: [
        "Caption", "Body", "Strong", "Prose", "Subtitle", "Title", "Code",
    ],
    text_ui_sample: "Session waits for you — Сессия ждёт ответа: 0123456789",
    text_code_sample: "let путь = \"C:/Проекты/navak\"; // 0O 1lI {} 0123456789",
    text_digits: "Digits",
    text_proportional: "Default",
    text_tabular: "Tabular",
    text_rows: "Rows and controls",
    text_row: "Open project — Открыть проект",
    text_session_title: "Fix the build — Починить сборку",
    text_session_preview: "Waiting for an answer · Ждёт ответа · 12:04",
    text_button: "Send",
    spacing_steps: "Spacing",
    spacing_radii: "Radii",
    spacing_heights: "Heights",
    height_names: ["Row", "Session row", "Status bar", "State dot"],
    states_as_label: "As a label",
    states_as_row: "As a list row",
    states_titles: [
        "Release notes for 0.4",
        "Fix the flaky gateway test",
        "Translate the settings screen",
        "Migrate the history import",
    ],
    states_previews: [
        "Asks: push to main?",
        "Running cargo test · 2 min",
        "Idle since 09:12",
        "Process exited with code 1",
    ],
    states_hint: "Turn on Grayscale (Alt+G): the four states must stay apart by shape alone.",
    states_densities: "In three densities",
    states_narrow: "Narrow side panel, 240 px",
    states_long_title: "Move the release notes of version 0.4 into the documentation folder and check every link",
    lib_buttons: "Buttons",
    lib_fields: "Fields and toggles",
    lib_overlays: "Menu, tooltip, dialog",
    lib_heights: "Heights next to Navak rows",
    lib_button_label: "Send",
    lib_disabled: "Disabled",
    lib_loading: "Sending",
    lib_input_placeholder: "Message to the session",
    lib_switch_label: "Sleep idle sessions",
    lib_checkbox_label: "Ask before pushing",
    lib_menu_button: "Session",
    lib_menu_items: ["Rename", "Put to sleep", "Archive"],
    lib_tooltip_button: "Hover me",
    lib_tooltip_text: "Tooltips use the raised surface",
    lib_dialog_button: "Open dialog",
    lib_dialog_title: "Archive \"Fix the build\"?",
    lib_dialog_body: "The session leaves the list. Its history stays on disk.",
    lib_dialog_cancel: "Cancel",
    lib_heights_ours: "Navak row",
    lib_heights_small: "Library, Small",
    lib_heights_small_row: "Small with the row height",
    lib_heights_medium: "Library, Medium",
    link_note: "Every state of the link to the engine, as the status bar shows it.",
    sample: SampleStrings {
        note: "Static fragments of the main window built from the tokens: the look to check, not a working screen. Content is made up.",
        groups: ["Waiting for you", "Working", "Failed", "Asleep"],
        rows: [
            SampleRow {
                title: "Review PR #42: the queue",
                project: "navak",
                preview: "Asks: merge into main?",
                time: "14:20",
            },
            SampleRow {
                title: "Reconnect to the engine",
                project: "navak",
                preview: "Allow git push to origin?",
                time: "13:58",
            },
            SampleRow {
                title: "Tool cards in the feed",
                project: "navak",
                preview: "cargo clippy --workspace",
                time: "4:12",
            },
            SampleRow {
                title: "MCP gateway: profiles",
                project: "navak",
                preview: "Process exited with code 1",
                time: "13:40",
            },
            SampleRow {
                title: "Monthly order report",
                project: "ledger-app",
                preview: "Done, report in reports/",
                time: "Nov 30",
            },
        ],
        answer_heading: "What changed",
        answer_points: [
            "A tool card is its own feed item; code blocks no longer break.",
            "An expanded card reports its new height to the list.",
        ],
        read: ["Read", "crates/navak-app/src/feed.rs", "412 lines"],
        edit: ["Edited", "crates/navak-app/src/feed/tool_card.rs"],
        open_diff: "Open diff",
        diff_lines: [
            "-     h_flex().gap_2().child(self.name.clone())",
            "+     h_flex().gap_2().child(self.summary.clone())",
        ],
        run: [
            "Ran",
            "cargo test -p navak-app tool_card",
            "12 passed",
            "8.4 s",
        ],
        run_output: "test result: ok. 12 passed; 0 failed; finished in 0.84s",
        ask: [
            "The session asks to read a file outside the project",
            "waiting 0:21",
            "~/.cargo/…/message_scroller.rs",
        ],
        ask_buttons: ["Allow", "In this session", "Deny"],
        attachment: ["tool-card-spec.md", "4 KB"],
        draft: "Add the run time on the right of the card, with tabular digits.",
        switches: ["Claude Code", "Opus", "high", "Auto", "MCP: Development"],
        context: ["Context", "62%"],
        send: "Queue the message (Enter)",
    },
};

const GALLERY_RU: GalleryStrings = GalleryStrings {
    window_title: "Галерея Navak",
    search_placeholder: "Найти страницу",
    no_matches: "Ничего не найдено",
    theme_label: "Тема",
    theme_names: ["Системная", "Тёмная", "Светлая", "Контрастная"],
    density_label: "Плотность",
    density_names: ["Компактная", "Обычная", "Просторная"],
    scale_label: "Масштаб",
    grayscale_label: "Оттенки серого",
    accent_label: "Акцент",
    accent_names: ["Свой", "Системный"],
    hints: "Ctrl+F или / поиск · ↑ ↓ Enter страницы · Alt+T тема · Alt+D плотность · Alt+A акцент · Ctrl+= Ctrl+− Ctrl+0 масштаб · Alt+G серое",
    page_color: "Цвет",
    page_text: "Текст",
    page_spacing: "Отступы и радиусы",
    page_states: "Состояния сессии",
    page_library: "Элементы библиотеки",
    page_link: "Строка состояния связи",
    page_kit: "Токены и компоненты 0.3",
    kit_words: [
        "Разрешить один раз",
        "Всегда в этом проекте",
        "Запретить",
        "Поиск",
        "Открыть проект",
        "К началу сессии",
        "Сессия не открыта",
        "Выберите сессию слева или начните новую.",
    ],
    page_sample: "Образец",
    color_groups: [
        "Поверхности",
        "Текст",
        "Линии",
        "Акцент",
        "Сигналы",
        "Ждёт тебя",
        "Состояния сессии",
        "Карточки и журнал",
        "Дифф",
        "Код",
        "Клавиши",
    ],
    color_contrast_on: "к",
    color_no_requirement: "без требования",
    color_source_theme: "файл темы",
    color_source_accent: "системный акцент",
    color_contrast_system: "Высокий контраст: каждая роль — цвет действующей контрастной темы Windows.",
    color_contrast_builtin: "В Windows высокий контраст выключен, поэтому здесь встроенная копия её чёрной контрастной темы (Windows 10 «Контрастная чёрная»), а не системные цвета.",
    color_accent_refused: "Системный акцент не проходит пороги контраста в этой теме, поэтому остался свой (причина в журнале).",
    text_roles: [
        "Подпись",
        "Основной",
        "Выделенный",
        "Лента",
        "Подзаголовок",
        "Заголовок",
        "Код",
    ],
    text_ui_sample: "Сессия ждёт ответа — Session waits for you: 0123456789",
    text_code_sample: "let путь = \"C:/Проекты/navak\"; // 0O 1lI {} 0123456789",
    text_digits: "Цифры",
    text_proportional: "Обычные",
    text_tabular: "Табличные",
    text_rows: "Строки и элементы управления",
    text_row: "Открыть проект — Open project",
    text_session_title: "Починить сборку — Fix the build",
    text_session_preview: "Ждёт ответа · Waiting for an answer · 12:04",
    text_button: "Отправить",
    spacing_steps: "Отступы",
    spacing_radii: "Радиусы",
    spacing_heights: "Высоты",
    height_names: [
        "Строка",
        "Строка сессии",
        "Строка состояния",
        "Точка состояния",
    ],
    states_as_label: "Метка",
    states_as_row: "Строка списка",
    states_titles: [
        "Заметки к выпуску 0.4",
        "Починить нестабильный тест шлюза",
        "Перевести экран настроек",
        "Перенести импорт истории",
    ],
    states_previews: [
        "Спрашивает: пушить в main?",
        "Идёт cargo test · 2 мин",
        "Без дела с 09:12",
        "Процесс завершился с кодом 1",
    ],
    states_hint: "Включите оттенки серого (Alt+G): четыре состояния должны различаться одной формой.",
    states_densities: "В трёх плотностях",
    states_narrow: "Узкая боковая панель, 240 px",
    states_long_title: "Перенести заметки к выпуску 0.4 в папку документации и проверить все ссылки",
    lib_buttons: "Кнопки",
    lib_fields: "Поля и переключатели",
    lib_overlays: "Меню, подсказка, диалог",
    lib_heights: "Высоты рядом со строками Navak",
    lib_button_label: "Отправить",
    lib_disabled: "Недоступна",
    lib_loading: "Отправляю",
    lib_input_placeholder: "Сообщение в сессию",
    lib_switch_label: "Усыплять простаивающие сессии",
    lib_checkbox_label: "Спрашивать перед push",
    lib_menu_button: "Сессия",
    lib_menu_items: ["Переименовать", "Усыпить", "В архив"],
    lib_tooltip_button: "Наведите",
    lib_tooltip_text: "Подсказки на поднятой поверхности",
    lib_dialog_button: "Открыть диалог",
    lib_dialog_title: "Убрать «Починить сборку» в архив?",
    lib_dialog_body: "Сессия уйдёт из списка. История останется на диске.",
    lib_dialog_cancel: "Отмена",
    lib_heights_ours: "Строка Navak",
    lib_heights_small: "Библиотека, Small",
    lib_heights_small_row: "Small с высотой строки",
    lib_heights_medium: "Библиотека, Medium",
    link_note: "Все состояния связи с движком так, как их показывает строка состояния.",
    sample: SampleStrings {
        note: "Статичные фрагменты главного окна, собранные из токенов: образец вида, а не рабочий экран. Содержимое выдуманное.",
        groups: ["Ждут тебя", "Работают", "С ошибкой", "Спят"],
        rows: [
            SampleRow {
                title: "Ревью PR #42: очередь",
                project: "navak",
                preview: "Спрашивает: смержить в main?",
                time: "14:20",
            },
            SampleRow {
                title: "Переподключение к движку",
                project: "navak",
                preview: "Разрешить git push в origin?",
                time: "13:58",
            },
            SampleRow {
                title: "Карточки инструментов в ленте",
                project: "navak",
                preview: "cargo clippy --workspace",
                time: "4:12",
            },
            SampleRow {
                title: "Шлюз MCP: профили",
                project: "navak",
                preview: "Процесс завершился с кодом 1",
                time: "13:40",
            },
            SampleRow {
                title: "Отчёт по заказам за ноябрь",
                project: "ledger-app",
                preview: "Готово, отчёт в reports/",
                time: "30 нояб",
            },
        ],
        answer_heading: "Что сделано",
        answer_points: [
            "Карточка инструмента — отдельный элемент ленты, блок кода больше не рвётся.",
            "Высоту раскрытой карточки сообщаем списку.",
        ],
        read: ["Прочитан", "crates/navak-app/src/feed.rs", "412 строк"],
        edit: ["Изменён", "crates/navak-app/src/feed/tool_card.rs"],
        open_diff: "Открыть дифф",
        diff_lines: [
            "-     h_flex().gap_2().child(self.name.clone())",
            "+     h_flex().gap_2().child(self.summary.clone())",
        ],
        run: [
            "Запущено",
            "cargo test -p navak-app tool_card",
            "12 прошли",
            "8,4 с",
        ],
        run_output: "test result: ok. 12 passed; 0 failed; finished in 0.84s",
        ask: [
            "Сессия просит прочитать файл вне проекта",
            "ждёт 0:21",
            "~/.cargo/…/message_scroller.rs",
        ],
        ask_buttons: ["Разрешить", "В этой сессии", "Запретить"],
        attachment: ["tool-card-spec.md", "4 КБ"],
        draft: "Добавь в карточку время выполнения справа, цифры моноширинные.",
        switches: ["Claude Code", "Opus", "высокий", "Авто", "MCP: Разработка"],
        context: ["Контекст", "62%"],
        send: "В очередь (Enter)",
    },
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn russian_locales_pick_russian() {
        assert_eq!(Language::from_preferred(["ru-RU"]), Language::Russian);
        assert_eq!(Language::from_preferred(["ru"]), Language::Russian);
        assert_eq!(Language::from_preferred(["RU_ru"]), Language::Russian);
    }

    #[test]
    fn english_locales_pick_english() {
        assert_eq!(Language::from_preferred(["en-US"]), Language::English);
        assert_eq!(Language::from_preferred(["en-GB"]), Language::English);
    }

    #[test]
    fn unsupported_or_missing_locale_falls_back_to_english() {
        assert_eq!(Language::from_preferred(["de-DE"]), Language::English);
        assert_eq!(Language::from_preferred([""]), Language::English);
        assert_eq!(
            Language::from_preferred(Vec::<String>::new()),
            Language::English
        );
    }

    #[test]
    fn first_supported_preference_wins() {
        assert_eq!(
            Language::from_preferred(["hy-AM", "ru-RU", "en-US"]),
            Language::Russian
        );
        assert_eq!(
            Language::from_preferred(["en-US", "ru-RU"]),
            Language::English
        );
    }

    #[test]
    fn russian_is_not_matched_by_prefix_of_another_language() {
        // "rue" (Rusyn) shares the first two letters but is not Russian.
        assert_eq!(Language::from_preferred(["rue-SK"]), Language::English);
    }

    #[test]
    fn feed_counts_take_the_russian_forms() {
        let ru = &Language::Russian.strings().feed;
        assert_eq!(ru.count(1, ru.lines), "1 строка");
        assert_eq!(ru.count(3, ru.lines), "3 строки");
        assert_eq!(ru.count(12, ru.lines), "12 строк");
        assert_eq!(ru.count(21, ru.lines), "21 строка");
        assert_eq!(ru.count(412, ru.lines), "412 строк");
        let en = &Language::English.strings().feed;
        assert_eq!(en.count(1, en.lines), "1 line");
        assert_eq!(en.count(10_000, en.lines), "10\u{202f}000 lines");
    }

    #[test]
    fn feed_strings_are_filled_in_both_languages() {
        for language in [Language::English, Language::Russian] {
            let f = &language.strings().feed;
            let mut all = vec![
                f.you,
                f.loading,
                f.loading_older,
                f.start,
                f.empty,
                f.empty_hint,
                f.failed,
                f.failed_unsupported,
                f.failed_not_found,
                f.failed_other,
                f.retry,
                f.link_lost,
                f.catching_up,
                f.behind,
                f.place_lost,
                f.to_latest,
                f.tool_result_only,
                f.tool_running,
                f.tool_failed,
                f.output_cut,
                f.output_full,
                f.output_less,
                f.output_loading,
                f.output_lines_cut,
                f.image,
                f.thinking,
                f.turn_done,
                f.turn_failed,
                f.tokens,
                f.compacted,
                f.unknown,
                f.kib,
                f.seconds,
                f.code_copy,
                f.code_copied,
                f.copy_partial,
                f.selection_cut,
                f.code_show_all,
                f.code_fold,
                f.read_range,
                f.exit_code,
                f.edit_before,
                f.edit_after,
                f.tool_arguments,
                f.diff_pending,
                f.diff_unchanged,
                f.diff_too_large,
                f.diff_as_text,
                f.diff_as_diff,
                f.diff_cut,
                f.diff_no_newline,
                f.image_loading,
                f.image_too_large,
                f.image_missing,
                f.image_unsupported,
                f.image_broken,
                f.image_failed,
                f.image_close,
                f.run_more,
                f.to_start,
                f.turn_running,
                f.turn_stop,
            ];
            all.extend(f.run_items);
            all.extend(f.empty_keys);
            all.extend(f.run_calls);
            all.extend(f.code_more);
            all.extend(f.hunks);
            all.extend(f.tool_verbs);
            all.extend(f.lines);
            all.extend(f.matches);
            all.extend(f.steps);
            all.extend(f.files);
            all.extend(f.items);
            for forms in [
                f.run_thoughts,
                f.run_reads,
                f.run_edits,
                f.run_commands,
                f.run_searches,
                f.run_fetches,
                f.run_subagents,
                f.run_other,
                f.run_errors,
            ] {
                // Every form but English «once» carries its number.
                assert!(forms[1..].iter().all(|form| form.contains("{n}")));
                all.extend(forms);
            }
            assert!(all.iter().all(|text| !text.is_empty()), "{language:?}");
        }
    }

    #[test]
    fn composer_strings_are_filled_and_translated() {
        let table = |s: &ComposerStrings| {
            [
                s.label,
                s.placeholder_idle,
                s.placeholder_turn,
                s.placeholder_asleep,
                s.placeholder_failed,
                s.placeholder_offline,
                s.placeholder_no_session,
                s.hint_send,
                s.hint_wake,
                s.hint_queue,
                s.hint_steer,
                s.hint_newline,
                s.send,
                s.stop,
                s.sending,
                s.failed_send,
                s.kept,
                s.attachments_pending,
                s.attachment_refused,
                s.failed_unknown,
                s.confirm_repeat,
                s.too_long,
                s.draft_lost,
                s.wait_previous,
                s.retrying,
                s.lost,
                s.id_taken,
                s.menu_skills_project,
                s.menu_skills_user,
                s.menu_skills_agent,
                s.menu_skills_other,
                s.menu_commands_project,
                s.menu_commands_user,
                s.menu_commands_agent,
                s.menu_commands_other,
                s.menu_loading_commands,
                s.menu_loading_files,
                s.menu_failed,
                s.menu_empty,
                s.menu_scanned,
                s.menu_truncated,
                s.menu_refreshing,
                s.menu_keys,
                s.attach_uploading,
                s.attach_too_large,
                s.attach_unsupported,
                s.attach_not_found,
                s.attach_engine_old,
                s.attach_failed,
                s.attach_interrupted,
                s.attach_busy,
                s.attachments_omitted,
                s.draft_not_saved,
                s.attach_remove,
                s.page_element,
                s.remove_page_element,
            ]
        };
        let en = table(&Language::English.strings().composer);
        let ru = table(&Language::Russian.strings().composer);
        for (en, ru) in en.iter().zip(ru) {
            assert!(!en.is_empty() && !ru.is_empty());
            assert_ne!(*en, ru, "{en} is not translated");
        }
    }

    #[test]
    fn tables_are_filled_and_differ_where_translated() {
        for language in [Language::English, Language::Russian] {
            let strings = language.strings();
            assert!(!strings.app_name.is_empty());
            for text in [
                strings.no_session,
                strings.engine_connecting,
                strings.engine_reconnecting,
                strings.engine_launch_failed,
                strings.engine_connected,
                strings.engine_unavailable,
                strings.engine_not_running,
                strings.engine_busy,
                strings.engine_incompatible,
                strings.engine_connection_lost,
                strings.engine_failed,
                strings.session_waiting,
                strings.session_working,
                strings.session_sleeping,
                strings.session_error,
                strings.group_waiting,
                strings.group_working,
                strings.group_failed,
                strings.group_resting,
                strings.project_unknown,
                strings.sessions_loading,
                strings.sessions_empty,
                strings.sessions_empty_hint,
                strings.sessions_unavailable,
                strings.sessions_unavailable_hint,
                strings.search_placeholder,
                strings.search_shortcut,
                strings.search_found,
                strings.search_empty,
                strings.search_empty_hint,
                strings.age_now,
                strings.age_minutes,
                strings.age_hours,
                strings.age_days,
                strings.age_weeks,
                strings.age_months,
                strings.age_years,
                strings.view_states,
                strings.view_projects,
                strings.view_archive,
                strings.archive_empty,
                strings.archive_empty_hint,
                strings.action_pin,
                strings.action_unpin,
                strings.action_rename,
                strings.action_mark_read,
                strings.action_archive,
                strings.action_unarchive,
                strings.action_group_by_project,
                strings.action_group_by_state,
                strings.action_show_archive,
                strings.action_show_active,
                strings.archived_notice,
                strings.undo,
                strings.failed_pin,
                strings.failed_unpin,
                strings.failed_archive,
                strings.failed_unarchive,
                strings.failed_rename,
                strings.failed_mark_read,
                strings.reason_busy_archive,
                strings.reason_busy,
                strings.reason_not_found,
                strings.reason_rejected,
                strings.reason_unavailable,
                strings.reason_failed,
                strings.rename_too_long,
                strings.rename_placeholder,
            ]
            .into_iter()
            {
                assert!(!text.is_empty());
            }
        }
        assert_ne!(
            Language::English.strings().no_session,
            Language::Russian.strings().no_session
        );
    }

    #[test]
    fn text_samples_carry_both_scripts_and_digits() {
        for language in [Language::English, Language::Russian] {
            let strings = language.gallery_strings();
            for sample in [strings.text_ui_sample, strings.text_code_sample] {
                assert!(sample.chars().any(|c| c.is_ascii_alphabetic()), "{sample}");
                assert!(
                    sample
                        .chars()
                        .any(|c| ('\u{0400}'..='\u{04FF}').contains(&c)),
                    "{sample}"
                );
                assert!(sample.contains("0123456789"), "{sample}");
            }
        }
    }

    #[test]
    fn codes_match_component_library_locales() {
        assert_eq!(Language::English.code(), "en");
        assert_eq!(Language::Russian.code(), "ru");
    }
}
