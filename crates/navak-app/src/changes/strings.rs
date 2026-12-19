//! Strings of the changes panel (diff, git, worktree removal) and of the
//! worktree choice of a new session, in both languages. They reach the
//! views through [`crate::i18n::Strings::changes`].

/// Strings of the changes panel.
#[derive(Debug)]
pub struct ChangesStrings {
    /// The panel's name for screen readers.
    pub label: &'static str,
    /// Tab: the diff.
    pub tab_diff: &'static str,
    /// Tab: git.
    pub tab_git: &'static str,
    /// Tooltip of the close button.
    pub close: &'static str,
    /// Button: read again.
    pub reload: &'static str,
    /// The diff shows the working tree.
    pub target_unstaged: &'static str,
    /// The diff shows the index.
    pub target_staged: &'static str,
    /// Something is being read.
    pub loading: &'static str,
    /// No session is open.
    pub no_session: &'static str,
    /// The diff is empty.
    pub no_changes: &'static str,
    /// The diff was cut: not every file is listed.
    pub files_truncated: &'static str,
    /// The file's diff was cut.
    pub file_truncated: &'static str,
    /// A binary file.
    pub binary: &'static str,
    /// An untracked link, not read.
    pub link: &'static str,
    /// A file with no lines to show.
    pub empty_file: &'static str,
    /// Letters of a file's change: added, modified, deleted, renamed,
    /// copied, type changed, unmerged, untracked, other.
    pub letters: [&'static str; 9],
    /// A hunk put into the index.
    pub mark_accepted: &'static str,
    /// A hunk taken out of the working tree.
    pub mark_rejected: &'static str,
    /// Button: accept the hunk.
    pub accept_hunk: &'static str,
    /// Button: reject the hunk.
    pub reject_hunk: &'static str,
    /// Button: accept the file.
    pub accept_file: &'static str,
    /// Button: reject the file.
    pub reject_file: &'static str,
    /// Button: take the hunk out of the index.
    pub unstage_hunk: &'static str,
    /// Button: take the file out of the index.
    pub unstage_file: &'static str,
    /// Tooltip of a line's `+`.
    pub comment_add: &'static str,
    /// Placeholder of the comment being written.
    pub comment_placeholder: &'static str,
    /// `{n}` comments wait.
    pub comments_count: &'static str,
    /// Button: send the comments.
    pub send_comments: &'static str,
    /// The comments are on their way.
    pub sending: &'static str,
    /// Tooltip of a comment's remove button.
    pub comment_remove: &'static str,
    /// Keys of the diff.
    pub keys_diff: &'static str,
    /// The file changed after it was shown.
    pub changed: &'static str,
    /// The hunk's reject is armed.
    pub confirm_reject_hunk: &'static str,
    /// The file's reject is armed.
    pub confirm_reject_file: &'static str,
    /// Rejecting is for the working tree only.
    pub reject_unstaged_only: &'static str,
    /// A renamed or binary file goes whole.
    pub whole_file_only: &'static str,
    /// Another change is under way.
    pub busy: &'static str,
    /// `{n}` comments went to the agent.
    pub sent: &'static str,
    /// No answer came to the comments.
    pub send_unknown: &'static str,
    /// Too many comments.
    pub too_many_comments: &'static str,
    /// A comment too long.
    pub comment_too_long: &'static str,
    /// Commit `{oid}` made.
    pub committed: &'static str,
    /// The commit message is empty.
    pub empty_message: &'static str,
    /// Nothing in the index.
    pub nothing_staged: &'static str,
    /// Branch `{name}` checked out.
    pub switched: &'static str,
    /// Branch `{name}` created.
    pub branch_created: &'static str,
    /// The switch was refused over unsaved changes: `{detail}`.
    pub switch_dirty: &'static str,
    /// The agent is working.
    pub agent_working: &'static str,
    /// Git refused: `{detail}`.
    pub git_failed: &'static str,
    /// The folder is not a git working tree.
    pub not_a_repository: &'static str,
    /// The engine wanted a confirmation.
    pub confirmation_required: &'static str,
    /// The call did not go: `{reason}`.
    pub refused: &'static str,
    /// Label of the branch line.
    pub branch: &'static str,
    /// No branch checked out.
    pub detached: &'static str,
    /// `↑{ahead} ↓{behind}`.
    pub ahead_behind: &'static str,
    /// The working tree is clean.
    pub status_clean: &'static str,
    /// The status list was cut.
    pub status_truncated: &'static str,
    /// Heading of the status list.
    pub status_heading: &'static str,
    /// Placeholder of the commit message.
    pub message_placeholder: &'static str,
    /// Button: commit.
    pub commit: &'static str,
    /// Heading of the branches.
    pub branches_heading: &'static str,
    /// Mark of the current branch.
    pub current: &'static str,
    /// Button: switch.
    pub switch: &'static str,
    /// Placeholder of a new branch's name.
    pub new_branch_placeholder: &'static str,
    /// Button: create the branch.
    pub create_branch: &'static str,
    /// The working tree has unsaved changes.
    pub dirty_warning: &'static str,
    /// Keys of the git tab.
    pub keys_git: &'static str,
    /// Push and pull requests come later.
    pub no_push: &'static str,
    /// Heading of the removal.
    pub removal_title: &'static str,
    /// The report is being read.
    pub removal_checking: &'static str,
    /// Nothing would be lost.
    pub removal_clean: &'static str,
    /// Changed files: `{n}`.
    pub changed_files: &'static str,
    /// Untracked files: `{n}`.
    pub untracked_files: &'static str,
    /// Commits found only on this branch: `{n}`.
    pub unpushed: &'static str,
    /// The branch stays.
    pub branch_kept: &'static str,
    /// Button: remove.
    pub remove: &'static str,
    /// Button: remove by force.
    pub remove_force: &'static str,
    /// The forced removal is armed.
    pub confirm_force: &'static str,
    /// Button: cancel.
    pub cancel: &'static str,
    /// The worktree is gone.
    pub removed: &'static str,
    /// The removal finishes at the next start of the engine.
    pub deferred: &'static str,
    /// The removal did not go: `{reason}`.
    pub removal_failed: &'static str,
    /// The session has no worktree of its own.
    pub no_worktree: &'static str,
    /// A folder row of a new session in a worktree: `{name}`.
    pub worktree_row: &'static str,
    /// Its detail: `{path}`.
    pub worktree_detail: &'static str,
    /// Its search words.
    pub worktree_words: &'static str,
    /// Tooltip of the worktree mark in the session list.
    pub worktree_mark: &'static str,
    /// The GitHub row of the git tab.
    pub gh: super::gh::GhStrings,
}

/// English.
pub const CHANGES_EN: ChangesStrings = ChangesStrings {
    label: "Changes",
    tab_diff: "Changes",
    tab_git: "Git",
    close: "Close (Esc)",
    reload: "Read again (R)",
    target_unstaged: "Working tree",
    target_staged: "Index",
    loading: "Reading…",
    no_session: "Open a session to see its changes",
    no_changes: "No changes",
    files_truncated: "The diff is too large: not every file is listed",
    file_truncated: "The diff of this file is cut short",
    binary: "Binary file: accept or reject it whole",
    link: "A link, not read",
    empty_file: "No lines to show",
    letters: ["A", "M", "D", "R", "C", "T", "U", "?", "·"],
    mark_accepted: "accepted",
    mark_rejected: "rejected",
    accept_hunk: "Accept hunk (A)",
    reject_hunk: "Reject hunk (X twice)",
    accept_file: "Accept file (Shift+A)",
    reject_file: "Reject file (Shift+X twice)",
    unstage_hunk: "Out of the index (A)",
    unstage_file: "File out of the index (Shift+A)",
    comment_add: "Comment on the line (C)",
    comment_placeholder: "Comment on the line… Enter keeps it, Esc drops it",
    comments_count: "Comments: {n}",
    send_comments: "Send to the agent (Ctrl+Enter)",
    sending: "Sending…",
    comment_remove: "Remove the comment (Delete)",
    keys_diff: "↑↓ lines · Alt+↑↓ files · N/P hunks · A accept · X reject, twice · C comment · Ctrl+Enter send · S index",
    changed: "The file changed after it was shown: nothing applied, the diff is read again",
    confirm_reject_hunk: "Reject the hunk? The edit leaves the file. Press X again",
    confirm_reject_file: "Reject the whole file? Its edits leave the disk. Press Shift+X again",
    reject_unstaged_only: "Rejecting works on the working tree; switch with S",
    whole_file_only: "A renamed or binary file goes whole: Shift+A or Shift+X",
    busy: "Another change is under way",
    sent: "Sent to the agent: {n}",
    send_unknown: "No answer came: the comments may have gone. They stay here",
    too_many_comments: "At most 100 comments go in one message",
    comment_too_long: "The comment is too long (8 KB at most)",
    committed: "Committed {oid}",
    empty_message: "Write the commit message first",
    nothing_staged: "The index is empty: accept hunks first",
    switched: "On branch {name}",
    branch_created: "Branch {name} created",
    switch_dirty: "Did not switch: the working tree has unsaved changes. Commit or reject them first. Git: {detail}",
    agent_working: "The agent is working on these files: wait for its turn to end",
    git_failed: "Git refused: {detail}",
    not_a_repository: "The session's folder is not a git repository",
    confirmation_required: "The engine wants a confirmation: nothing done",
    refused: "Did not go: {reason}",
    branch: "Branch",
    detached: "detached HEAD",
    ahead_behind: "↑{ahead} ↓{behind}",
    status_clean: "Nothing changed",
    status_truncated: "Not every path is listed",
    status_heading: "Status: index · working tree",
    message_placeholder: "Commit message (Ctrl+Enter commits)",
    commit: "Commit",
    branches_heading: "Branches",
    current: "current",
    switch: "Switch (Enter)",
    new_branch_placeholder: "New branch name (Enter creates)",
    create_branch: "Create",
    dirty_warning: "Unsaved changes: git may refuse to switch",
    keys_git: "↑↓ branches · Enter switch · B new branch · M message · Ctrl+Enter commit · V pull request · P create PR · U push",
    no_push: "Push and pull requests wait in the outbox for your approval",
    removal_title: "Remove the worktree",
    removal_checking: "Checking what would be lost…",
    removal_clean: "Nothing unsaved",
    changed_files: "Changed files: {n}",
    untracked_files: "Untracked files: {n}",
    unpushed: "Commits only on this branch: {n}",
    branch_kept: "Branch {branch} stays: it has commits found nowhere else",
    remove: "Remove",
    remove_force: "Delete with the files",
    confirm_force: "The files are deleted for good. Press again to delete",
    cancel: "Cancel",
    removed: "The worktree is removed",
    deferred: "A file is held open: the engine finishes at its next start",
    removal_failed: "Not removed: {reason}",
    no_worktree: "This session has no worktree of its own",
    worktree_row: "{name} — in a worktree of its own",
    worktree_detail: "{path} · a new branch navak/…",
    worktree_words: "worktree branch separate isolated",
    worktree_mark: "Works in a worktree of its own",
    gh: super::gh::GH_EN,
};

/// Russian.
pub const CHANGES_RU: ChangesStrings = ChangesStrings {
    label: "Изменения",
    tab_diff: "Изменения",
    tab_git: "Git",
    close: "Закрыть (Esc)",
    reload: "Перечитать (R)",
    target_unstaged: "Рабочая копия",
    target_staged: "Индекс",
    loading: "Читаю…",
    no_session: "Откройте сессию, чтобы увидеть её изменения",
    no_changes: "Изменений нет",
    files_truncated: "Дифф слишком большой: показаны не все файлы",
    file_truncated: "Дифф этого файла обрезан",
    binary: "Двоичный файл: принять или отклонить только целиком",
    link: "Ссылка, не читалась",
    empty_file: "Строк для показа нет",
    letters: ["A", "M", "D", "R", "C", "T", "U", "?", "·"],
    mark_accepted: "принято",
    mark_rejected: "отклонено",
    accept_hunk: "Принять кусок (A)",
    reject_hunk: "Отклонить кусок (X дважды)",
    accept_file: "Принять файл (Shift+A)",
    reject_file: "Отклонить файл (Shift+X дважды)",
    unstage_hunk: "Убрать из индекса (A)",
    unstage_file: "Файл из индекса (Shift+A)",
    comment_add: "Комментарий к строке (C)",
    comment_placeholder: "Комментарий к строке… Enter — оставить, Esc — отмена",
    comments_count: "Комментариев: {n}",
    send_comments: "Отправить агенту (Ctrl+Enter)",
    sending: "Отправляю…",
    comment_remove: "Удалить комментарий (Delete)",
    keys_diff: "↑↓ строки · Alt+↑↓ файлы · N/P куски · A принять · X отклонить, дважды · C комментарий · Ctrl+Enter отправить · S индекс",
    changed: "Файл изменился после показа: ничего не применено, дифф перечитан",
    confirm_reject_hunk: "Отклонить кусок? Правка пропадёт из файла. Нажмите X ещё раз",
    confirm_reject_file: "Отклонить весь файл? Его правки пропадут с диска. Нажмите Shift+X ещё раз",
    reject_unstaged_only: "Отклонять можно правки рабочей копии; переключение — S",
    whole_file_only: "Переименованный или двоичный файл — только целиком: Shift+A или Shift+X",
    busy: "Идёт другое изменение",
    sent: "Отправлено агенту: {n}",
    send_unknown: "Ответ не пришёл: комментарии могли уйти. Они остались здесь",
    too_many_comments: "В одном сообщении не больше 100 комментариев",
    comment_too_long: "Комментарий слишком длинный (не больше 8 КБ)",
    committed: "Коммит {oid}",
    empty_message: "Сначала напишите сообщение коммита",
    nothing_staged: "Индекс пуст: сначала примите куски",
    switched: "Ветка {name}",
    branch_created: "Создана ветка {name}",
    switch_dirty: "Не переключилось: в рабочей копии есть несохранённые изменения. Закоммитьте или отклоните их. Git: {detail}",
    agent_working: "Агент сейчас правит эти файлы: дождитесь конца хода",
    git_failed: "Git отказал: {detail}",
    not_a_repository: "Папка сессии — не репозиторий git",
    confirmation_required: "Движок просит подтверждения: ничего не сделано",
    refused: "Не вышло: {reason}",
    branch: "Ветка",
    detached: "HEAD без ветки",
    ahead_behind: "↑{ahead} ↓{behind}",
    status_clean: "Ничего не изменено",
    status_truncated: "Показаны не все пути",
    status_heading: "Состояние: индекс · рабочая копия",
    message_placeholder: "Сообщение коммита (Ctrl+Enter — коммит)",
    commit: "Коммит",
    branches_heading: "Ветки",
    current: "текущая",
    switch: "Переключиться (Enter)",
    new_branch_placeholder: "Имя новой ветки (Enter — создать)",
    create_branch: "Создать",
    dirty_warning: "Есть несохранённые изменения: git может отказать в переключении",
    keys_git: "↑↓ ветки · Enter переключиться · B новая ветка · M сообщение · Ctrl+Enter коммит · V PR · P создать PR · U push",
    no_push: "Push и PR ждут вашего одобрения в «Исходящих»",
    removal_title: "Убрать worktree",
    removal_checking: "Проверяю, что пропадёт…",
    removal_clean: "Несохранённого нет",
    changed_files: "Изменённые файлы: {n}",
    untracked_files: "Неотслеживаемые файлы: {n}",
    unpushed: "Коммиты только в этой ветке: {n}",
    branch_kept: "Ветка {branch} останется: в ней есть коммиты, которых больше нигде нет",
    remove: "Убрать",
    remove_force: "Удалить вместе с файлами",
    confirm_force: "Файлы удалятся безвозвратно. Нажмите ещё раз, чтобы удалить",
    cancel: "Отмена",
    removed: "Worktree убран",
    deferred: "Файл занят: движок доудалит при следующем запуске",
    removal_failed: "Не убрано: {reason}",
    no_worktree: "У этой сессии нет отдельного worktree",
    worktree_row: "{name} — в отдельном worktree",
    worktree_detail: "{path} · новая ветка navak/…",
    worktree_words: "worktree ветка отдельно изолированно",
    worktree_mark: "Работает в отдельном worktree",
    gh: super::gh::GH_RU,
};
