# Клавиши Navak

Файл порождается из карты привязок окна (`navak_app::commands::keymap::all_bindings`) тестом
`commands::tests::keys_md_is_current`; руками его не правят. После новой привязки:
`NAVAK_UPDATE_KEYS=1 cargo test -p navak-app --lib keys_md_is_current`. Те же данные показывает экран
«Клавиши» (`Ctrl+/`).

¹ — команда есть в палитре (`Ctrl+K`). ² — `Ctrl+Alt+…`: на раскладках с AltGr (правый `Alt` = `Ctrl+Alt`)
в текстовом поле такое сочетание печатает символ, а не срабатывает; второй путь — палитра, у каждой такой
привязки он есть (проверяет тест `every_ctrl_alt_binding_is_in_the_palette`).

Привязки поля ввода из библиотеки (`gpui_kit::init`: `Ctrl+A`, `Ctrl+Z`, `Ctrl+Alt+↑↓` и др.) здесь не
перечислены: они существуют только в запущенном приложении.

## Везде в окне (`NavakWindow`)

| Клавиши | Действие | Имя действия |
|---|---|---|
| `↓` | Следующая сессия ¹ | `sidebar::SelectNextSession` |
| `↑` | Предыдущая сессия ¹ | `sidebar::SelectPreviousSession` |
| `Home` | Первая сессия ¹ | `sidebar::SelectFirstSession` |
| `End` | Последняя сессия ¹ | `sidebar::SelectLastSession` |
| `←` | Свернуть группу | `sidebar::CollapseGroup` |
| `→` | Развернуть группу | `sidebar::ExpandGroup` |
| `Ctrl+Alt+A` | Следующая сессия, которая ждёт тебя ¹ ² | `sidebar::NextWaitingSession` |
| `Ctrl+F` | Поиск сессий ¹ | `sidebar::FocusSearch` |
| `Ctrl+Alt+P` | Закрепить или открепить сессию ¹ ² | `sidebar::TogglePin` |
| `Ctrl+Shift+A` | В архив или из архива ¹ | `sidebar::ToggleArchive` |
| `Ctrl+Alt+R` | Переименовать сессию ¹ ² | `sidebar::RenameSession` |
| `Ctrl+Alt+G` | Группировать по проекту или по состоянию ¹ ² | `sidebar::ToggleGrouping` |
| `Ctrl+Alt+H` | Показать архив или активные ¹ ² | `sidebar::ToggleArchiveView` |
| `F6` | Следующая область ¹ | `feed::FocusFeed` |
| `Shift+F6` | Предыдущая область ¹ | `composer::FocusPreviousRegion` |
| `F7` | Перейти к запросу агента ¹ | `requests::FocusRequest` |
| `Ctrl+T` | Показать или скрыть список задач ¹ | `tasks::ToggleTasks` |
| `Ctrl+Alt+B` | Показать или скрыть правую панель ¹ ² | `side_panel::TogglePanel` |
| `Ctrl+Alt+M` | Серверы MCP ¹ ² | `side_panel::ShowMcpPanel` |
| `Ctrl+Alt+U` | Ресурсы: память и процессы ¹ ² | `side_panel::ShowResourcesPanel` |
| `Ctrl+Alt+D` | Изменения сессии: дифф, принять, отклонить, комментарии ¹ ² | `changes::ShowChanges` |
| `Ctrl+Alt+C` | Git: ветка, коммит, ветки ¹ ² | `changes::ShowGitPanel` |
| `Ctrl+Alt+V` | Проверить изменения двумя агентами ¹ ² | `review::CheckWithTwoAgents` |
| `Ctrl+Alt+E` | Файлы сессии: дерево и просмотр ¹ ² | `files::ShowFiles` |
| `Ctrl+`` | Терминал сессии: показать или скрыть ¹ | `terminal::ShowTerminal` |
| `Ctrl+Shift+O` | Исходящие: действия, ждущие отправки ¹ | `outbox::ShowOutbox` |
| `Ctrl+Shift+J` | Задачи по расписанию: что и когда запускается ¹ | `schedule::ShowSchedule` |
| `Ctrl+Shift+F` | Поиск по истории сессий ¹ | `history_search::ShowHistorySearch` |
| `Ctrl+Alt+L` | Лимиты ¹ ² | `limits::ShowLimits` |
| `Ctrl+Shift+R` | Правила инструментов ¹ | `rules::ShowRules` |
| `Ctrl+Alt+K` | Скиллы ¹ ² | `knowledge::ShowSkills` |
| `Ctrl+Alt+N` | Память ¹ ² | `knowledge::ShowMemory` |
| `Ctrl+Alt+I` | Инструкции: CLAUDE.md и AGENTS.md ¹ ² | `knowledge::ShowInstructions` |
| `Ctrl+Alt+Y` | Ответы клиентам ¹ ² | `replies::ShowReplies` |
| `Ctrl+,` | Настройки ¹ | `settings::ShowSettings` |
| `Ctrl+Alt+T` | Передать сессию другому агенту ¹ ² | `handoff::HandOff` |
| `Ctrl+K` | Палитра команд | `palette::OpenPalette` |
| `Ctrl+Shift+P` | Палитра команд | `palette::OpenPalette` |
| `Ctrl+/` | Клавиши ¹ | `palette::ShowKeys` |
| `Ctrl+\` | Открыть рядом ¹ | `split::OpenBeside` |
| `Alt+1` | Панель 1 ¹ | `split::FocusPane1` |
| `Alt+2` | Панель 2 ¹ | `split::FocusPane2` |
| `Alt+3` | Панель 3 ¹ | `split::FocusPane3` |
| `Alt+4` | Панель 4 ¹ | `split::FocusPane4` |
| `Ctrl+W` | Закрыть панель ¹ | `split::ClosePane` |
| `Ctrl+Shift+\` | Выйти из разделения ¹ | `split::LeaveSplit` |
| `Ctrl+N` | Новая сессия ¹ | `new_session::StartNewSession` |

## Панель сессий (`SessionSidebar`)

| Клавиши | Действие | Имя действия |
|---|---|---|
| `Esc` | Упорядочить список сейчас | `sidebar::ApplyOrder` |
| `Shift+Backspace` | В архив или из архива ¹ | `sidebar::ToggleArchive` |
| `F2` | Переименовать сессию ¹ | `sidebar::RenameSession` |
| `Enter` | Открыть сессию | `sidebar::OpenSession` |
| `Ctrl+Z` | Отменить архив ¹ | `sidebar::UndoArchive` |
| `Shift+F10` | Меню сессии ¹ | `sidebar::OpenSessionMenu` |
| `Menu` | Меню сессии ¹ | `sidebar::OpenSessionMenu` |

## Поиск сессий (`SidebarSearch > Input`)

| Клавиши | Действие | Имя действия |
|---|---|---|
| `↓` | Следующий результат поиска | `sidebar::SearchNext` |
| `↑` | Предыдущий результат поиска | `sidebar::SearchPrevious` |
| `Enter` | Открыть результат поиска | `sidebar::SearchConfirm` |
| `Esc` | Выйти из поиска | `sidebar::SearchEscape` |

## Переименование сессии (`SidebarRename > Input`)

| Клавиши | Действие | Имя действия |
|---|---|---|
| `Enter` | Сохранить название | `sidebar::RenameConfirm` |
| `Esc` | Оставить прежнее название | `sidebar::RenameCancel` |

## Лента (`SessionFeed`)

| Клавиши | Действие | Имя действия |
|---|---|---|
| `PageUp` | Лента: страница вверх | `feed::FeedPageUp` |
| `PageDown` | Лента: страница вниз | `feed::FeedPageDown` |
| `Home` | Лента: к началу ¹ | `feed::FeedTop` |
| `End` | Лента: к последнему ¹ | `feed::FeedLatest` |
| `↑` | Лента: предыдущая строка | `feed::FeedPrevious` |
| `↓` | Лента: следующая строка | `feed::FeedNext` |
| `Enter` | Лента: раскрыть или свернуть карточку ¹ | `feed::FeedToggle` |
| `Space` | Лента: раскрыть или свернуть карточку ¹ | `feed::FeedToggle` |
| `Esc` | Выйти из ленты | `feed::FeedLeave` |
| `Alt+↑` | Лента: моё предыдущее сообщение ¹ | `feed::FeedPreviousMessage` |
| `Alt+↓` | Лента: моё следующее сообщение ¹ | `feed::FeedNextMessage` |
| `Ctrl+↑` | Лента: предыдущий шаг ¹ | `feed::FeedPreviousStep` |
| `Ctrl+↓` | Лента: следующий шаг ¹ | `feed::FeedNextStep` |
| `Alt+Home` | Лента: начало хода ¹ | `feed::FeedTurnStart` |
| `Ctrl+Shift+C` | Лента: копировать блок ¹ | `feed::FeedCopyBlock` |
| `Ctrl+A` | Лента: выделить всё ¹ | `feed::FeedSelectAll` |
| `Shift+↑` | Лента: расширить выделение вверх | `feed::FeedSelectPrevious` |
| `Shift+↓` | Лента: расширить выделение вниз | `feed::FeedSelectNext` |

## Просмотр картинки (`FeedImageViewer`)

| Клавиши | Действие | Имя действия |
|---|---|---|
| `Esc` | Закрыть картинку | `feed::FeedCloseImage` |
| `Tab` | Обход внутри просмотра картинки | `feed::FeedViewerTab` |
| `Shift+Tab` | Обход внутри просмотра картинки | `feed::FeedViewerTab` |

## Поле ввода (`Composer`)

| Клавиши | Действие | Имя действия |
|---|---|---|
| `Ctrl+Shift+Backspace` | Убрать последнее вложение ¹ | `composer::RemoveLastAttachment` |
| `Ctrl+Shift+G` | Выбрать агента ¹ | `switches::OpenAgentSwitch` |
| `Ctrl+Shift+L` | Выбрать модель ¹ | `switches::OpenModelSwitch` |
| `Ctrl+Shift+E` | Выбрать усилие ¹ | `switches::OpenEffortSwitch` |
| `Ctrl+Shift+M` | Выбрать режим разрешений ¹ | `switches::OpenModeSwitch` |
| `Ctrl+Shift+S` | Выбрать профиль MCP ¹ | `switches::OpenMcpSwitch` |

## Текст поля ввода (`Composer > Input`)

| Клавиши | Действие | Имя действия |
|---|---|---|
| `↑` | Вернуть последнее сообщение из очереди ¹ | `queue::QueueTakeBack` |
| `Ctrl+↑` | Перейти к очереди сообщений ¹ | `queue::QueueFocus` |
| `Ctrl+Shift+Enter` | Продолжить очередь ¹ | `queue::QueueResume` |
| `Alt+Enter` | Enter во время хода: в очередь или в ход ¹ | `queue::ToggleEnterDuringTurn` |

## Очередь сообщений (`QueueDock`)

| Клавиши | Действие | Имя действия |
|---|---|---|
| `↑` | Очередь: карточка выше | `queue::QueuePrevious` |
| `↓` | Очередь: карточка ниже | `queue::QueueNext` |
| `Alt+↑` | Очередь: поднять карточку | `queue::QueueMoveUp` |
| `Alt+↓` | Очередь: опустить карточку | `queue::QueueMoveDown` |
| `Enter` | Очередь: править карточку | `queue::QueueEdit` |
| `F2` | Очередь: править карточку | `queue::QueueEdit` |
| `Delete` | Очередь: удалить карточку | `queue::QueueRemove` |
| `Backspace` | Очередь: удалить карточку | `queue::QueueRemove` |
| `Ctrl+Enter` | Очередь: отправить карточку в ход | `queue::QueueSteer` |
| `Ctrl+Shift+Enter` | Продолжить очередь ¹ | `queue::QueueResume` |
| `Esc` | Очередь: назад в поле | `queue::QueueBack` |

## Меню переключателя (`Switches`)

| Клавиши | Действие | Имя действия |
|---|---|---|
| `Ctrl+Shift+G` | Выбрать агента ¹ | `switches::OpenAgentSwitch` |
| `Ctrl+Shift+L` | Выбрать модель ¹ | `switches::OpenModelSwitch` |
| `Ctrl+Shift+E` | Выбрать усилие ¹ | `switches::OpenEffortSwitch` |
| `Ctrl+Shift+M` | Выбрать режим разрешений ¹ | `switches::OpenModeSwitch` |
| `Ctrl+Shift+S` | Выбрать профиль MCP ¹ | `switches::OpenMcpSwitch` |
| `↓` | Меню: следующая строка | `switches::SwitchNext` |
| `↑` | Меню: предыдущая строка | `switches::SwitchPrevious` |
| `Esc` | Меню: закрыть | `switches::SwitchClose` |

## Список задач (`TaskList`)

| Клавиши | Действие | Имя действия |
|---|---|---|
| `↑` | Задачи: строка выше | `tasks::TasksPrevious` |
| `↓` | Задачи: строка ниже | `tasks::TasksNext` |
| `Enter` | Задачи: к карточке задачи | `tasks::TasksOpenRow` |
| `Space` | Задачи: к карточке задачи | `tasks::TasksOpenRow` |
| `Esc` | Задачи: закрыть список | `tasks::TasksClose` |

## Правая панель (`SidePanel`)

| Клавиши | Действие | Имя действия |
|---|---|---|
| `↓` | Панель: следующая строка | `side_panel::PanelNext` |
| `↑` | Панель: предыдущая строка | `side_panel::PanelPrevious` |
| `→` | Панель: раскрыть строку | `side_panel::PanelOpenRow` |
| `←` | Панель: свернуть строку | `side_panel::PanelCollapseRow` |
| `Enter` | Панель: раскрыть или свернуть строку | `side_panel::PanelToggleRow` |
| `Space` | Панель: раскрыть или свернуть строку | `side_panel::PanelToggleRow` |
| `R` | Перезапустить сервер MCP ¹ | `side_panel::PanelRestart` |
| `S` | Остановить сервер MCP ¹ | `side_panel::PanelStop` |
| `L` | Освободить сервер MCP ¹ | `side_panel::PanelRelease` |
| `I` | Предпросмотр импорта серверов MCP ¹ | `side_panel::PanelPreviewImport` |
| `C` | Открыть подключения MCP ¹ | `side_panel::PanelConnections` |
| `Z` | Усыпить сессию ¹ | `side_panel::PanelSleep` |
| `Delete` | Убить процессы сессии ¹ | `side_panel::PanelKill` |
| `O` | Сортировать ресурсы ¹ | `side_panel::PanelSort` |
| `Esc` | Закрыть панель | `side_panel::PanelClose` |

## Подтверждение «Убить» (`KillConfirm`)

| Клавиши | Действие | Имя действия |
|---|---|---|
| `Tab` | Подтверждение: другая кнопка | `side_panel::ConfirmSwitch` |
| `Shift+Tab` | Подтверждение: другая кнопка | `side_panel::ConfirmSwitch` |
| `←` | Подтверждение: другая кнопка | `side_panel::ConfirmSwitch` |
| `→` | Подтверждение: другая кнопка | `side_panel::ConfirmSwitch` |
| `Enter` | Подтверждение: выбрать | `side_panel::ConfirmChoose` |
| `Space` | Подтверждение: выбрать | `side_panel::ConfirmChoose` |
| `Esc` | Подтверждение: отмена | `side_panel::ConfirmCancel` |

## Предпросмотр импорта MCP (`McpImport`)

| Клавиши | Действие | Имя действия |
|---|---|---|
| `Esc` | Закрыть панель | `side_panel::PanelClose` |

## Подключения MCP (`McpConnectors`)

| Клавиши | Действие | Имя действия |
|---|---|---|
| `Esc` | Закрыть панель | `side_panel::PanelClose` |

## Панель браузера (`BrowserPanel`)

| Клавиши | Действие | Имя действия |
|---|---|---|
| `Esc` | Закрыть панель | `side_panel::PanelClose` |
| `Ctrl+Shift+S` | Выбрать элемент страницы ¹ | `side_panel::PickPreviewElement` |

## Изменения: дифф (`ChangesDiff`)

| Клавиши | Действие | Имя действия |
|---|---|---|
| `↓` | Изменения: строка ниже | `changes::ChangesNext` |
| `↑` | Изменения: строка выше | `changes::ChangesPrevious` |
| `PageDown` | Изменения: страница вниз | `changes::ChangesPageDown` |
| `PageUp` | Изменения: страница вверх | `changes::ChangesPageUp` |
| `Alt+↓` | Изменения: следующий файл | `changes::ChangesNextFile` |
| `Alt+↑` | Изменения: предыдущий файл | `changes::ChangesPreviousFile` |
| `N` | Изменения: следующий кусок | `changes::ChangesNextHunk` |
| `P` | Изменения: предыдущий кусок | `changes::ChangesPreviousHunk` |
| `A` | Изменения: принять кусок | `changes::AcceptHunk` |
| `Shift+A` | Изменения: принять файл | `changes::AcceptFile` |
| `C` | Изменения: комментарий к строке | `changes::CommentLine` |
| `Delete` | Изменения: удалить комментарий | `changes::RemoveComment` |
| `Ctrl+Enter` | Изменения: отправить комментарии агенту | `changes::SendComments` |
| `S` | Изменения: рабочая копия или индекс | `changes::ToggleIndex` |
| `R` | Изменения: перечитать | `changes::ReloadChanges` |
| `Tab` | Изменения: другая вкладка | `changes::OtherTab` |
| `Esc` | Изменения: закрыть панель | `changes::CloseChanges` |

## Git: ветки (`GitBranches`)

| Клавиши | Действие | Имя действия |
|---|---|---|
| `↓` | Git: следующая ветка | `changes::BranchNext` |
| `↑` | Git: предыдущая ветка | `changes::BranchPrevious` |
| `Enter` | Git: переключиться на ветку | `changes::SwitchBranch` |
| `B` | Git: имя новой ветки | `changes::NewBranch` |
| `M` | Git: сообщение коммита | `changes::FocusMessage` |
| `R` | Изменения: перечитать | `changes::ReloadChanges` |
| `Tab` | Изменения: другая вкладка | `changes::OtherTab` |
| `Esc` | Изменения: закрыть панель | `changes::CloseChanges` |
| `V` | Git: посмотреть pull request ¹ | `changes::GhViewPr` |
| `P` | Git: создать pull request ¹ | `changes::GhCreatePr` |
| `U` | Git: push ¹ | `changes::GhPush` |

## Уборка worktree (`WorktreeRemoval`)

| Клавиши | Действие | Имя действия |
|---|---|---|
| `Esc` | Уборка worktree: отмена | `changes::CancelRemoval` |

## Проверка двумя агентами (`TwoAgentCheck`)

| Клавиши | Действие | Имя действия |
|---|---|---|
| `↓` | Проверка: строка ниже | `review::CheckNext` |
| `↑` | Проверка: строка выше | `review::CheckPrevious` |
| `Delete` | Отменить проверку двумя агентами ¹ | `review::CancelCheck` |
| `Esc` | Проверка: назад | `review::CheckBack` |

## Файлы: дерево (`FileTree`)

| Клавиши | Действие | Имя действия |
|---|---|---|
| `↓` | Файлы: строка ниже | `files::FilesNext` |
| `↑` | Файлы: строка выше | `files::FilesPrevious` |
| `PageDown` | Файлы: страница вниз | `files::FilesPageDown` |
| `PageUp` | Файлы: страница вверх | `files::FilesPageUp` |
| `Home` | Файлы: первая строка | `files::FilesFirst` |
| `End` | Файлы: последняя строка | `files::FilesLast` |
| `Ctrl+Enter` | Файлы: открыть во внешнем редакторе | `files::FilesOpenExternal` |
| `Alt+Shift+R` | Файлы: показать в проводнике | `files::FilesReveal` |
| `F5` | Файлы: перечитать узел | `files::FilesReload` |
| `→` | Файлы: открыть папку | `files::FilesExpand` |
| `←` | Файлы: закрыть папку или выше | `files::FilesCollapse` |
| `Enter` | Файлы: открыть | `files::FilesOpen` |
| `Esc` | Файлы: сбросить поиск или закрыть | `files::FilesClose` |

## Файлы: просмотр (`FileViewer`)

| Клавиши | Действие | Имя действия |
|---|---|---|
| `↓` | Файлы: строка ниже | `files::FilesNext` |
| `↑` | Файлы: строка выше | `files::FilesPrevious` |
| `PageDown` | Файлы: страница вниз | `files::FilesPageDown` |
| `PageUp` | Файлы: страница вверх | `files::FilesPageUp` |
| `Home` | Файлы: первая строка | `files::FilesFirst` |
| `End` | Файлы: последняя строка | `files::FilesLast` |
| `Ctrl+Enter` | Файлы: открыть во внешнем редакторе | `files::FilesOpenExternal` |
| `Alt+Shift+R` | Файлы: показать в проводнике | `files::FilesReveal` |
| `F5` | Файлы: перечитать узел | `files::FilesReload` |
| `Esc` | Файлы: к дереву | `files::FilesBack` |

## Терминал (`Terminal`)

| Клавиши | Действие | Имя действия |
|---|---|---|
| `Ctrl+Shift+T` | Новый терминал в папке сессии ¹ | `terminal::NewTerminal` |
| `Ctrl+Shift+W` | Закрыть терминал: его программы завершатся ¹ | `terminal::CloseTerminal` |
| `Ctrl+Shift+C` | Терминал: копировать выделенное | `terminal::TerminalCopy` |
| `Ctrl+V` | Терминал: вставить | `terminal::TerminalPaste` |
| `Ctrl+Shift+V` | Терминал: вставить | `terminal::TerminalPaste` |
| `Shift+INSERT` | Терминал: вставить | `terminal::TerminalPaste` |
| `Ctrl+Shift+M` | Терминал: выделение с клавиатуры | `terminal::TerminalSelectMode` |
| `Shift+PageUp` | Терминал: страница назад | `terminal::TerminalScrollPageUp` |
| `Shift+PageDown` | Терминал: страница вперёд | `terminal::TerminalScrollPageDown` |
| `Ctrl+Shift+Home` | Терминал: самая старая строка | `terminal::TerminalScrollTop` |
| `Ctrl+Shift+End` | Терминал: вниз | `terminal::TerminalScrollBottom` |
| `Ctrl+Shift+PageDown` | Терминал: следующий | `terminal::TerminalNextTab` |
| `Ctrl+Shift+PageUp` | Терминал: предыдущий | `terminal::TerminalPreviousTab` |

## Терминал: выделение с клавиатуры (`TerminalSelect`)

| Клавиши | Действие | Имя действия |
|---|---|---|
| `←` | Выделение: столбец влево | `terminal::MarkLeft` |
| `→` | Выделение: столбец вправо | `terminal::MarkRight` |
| `↑` | Выделение: строка вверх | `terminal::MarkUp` |
| `↓` | Выделение: строка вниз | `terminal::MarkDown` |
| `Home` | Выделение: к началу строки | `terminal::MarkLineStart` |
| `End` | Выделение: к концу строки | `terminal::MarkLineEnd` |
| `PageUp` | Выделение: страница вверх | `terminal::MarkPageUp` |
| `PageDown` | Выделение: страница вниз | `terminal::MarkPageDown` |
| `Enter` | Выделение: копировать и закончить | `terminal::MarkCopy` |
| `Ctrl+C` | Выделение: копировать и закончить | `terminal::MarkCopy` |
| `Esc` | Выделение: закончить | `terminal::MarkEnd` |

## Исходящие (`Outbox`)

| Клавиши | Действие | Имя действия |
|---|---|---|
| `↓` | Исходящие: следующая запись | `outbox::OutboxNext` |
| `↑` | Исходящие: предыдущая запись | `outbox::OutboxPrevious` |
| `E` | Исходящие: править текст | `outbox::OutboxEdit` |
| `Shift+E` | Исходящие: править аргументы вызова как JSON | `outbox::OutboxEditJson` |
| `C` | Исходящие: копировать id отправленного | `outbox::OutboxCopySentId` |
| `Delete` | Исходящие: отклонить | `outbox::OutboxReject` |
| `G` | Исходящие: открыть сессию | `outbox::OutboxOpenSession` |
| `O` | Исходящие: показать или скрыть вывод команды | `outbox::OutboxToggleOutput` |
| `R` | Исходящие: отправить неудавшуюся запись снова | `outbox::OutboxRetry` |
| `Shift+R` | Исходящие: понимаю, что могло уйти, — отправить снова | `outbox::OutboxRetryConfirm` |
| `PageDown` | Исходящие: показать ещё | `outbox::OutboxMore` |
| `Esc` | Исходящие: закрыть | `outbox::OutboxClose` |

## Задачи по расписанию (`Schedule`)

| Клавиши | Действие | Имя действия |
|---|---|---|
| `↓` | Задачи по расписанию: следующая | `schedule::ScheduleNext` |
| `↑` | Задачи по расписанию: предыдущая | `schedule::SchedulePrevious` |
| `N` | Задачи по расписанию: новая задача | `schedule::ScheduleNew` |
| `E` | Задачи по расписанию: изменить | `schedule::ScheduleEdit` |
| `T` | Задачи по расписанию: включить или выключить | `schedule::ScheduleToggle` |
| `R` | Задачи по расписанию: запустить сейчас | `schedule::ScheduleRunNow` |
| `Shift+↓` | Задачи по расписанию: следующий прогон | `schedule::ScheduleRunNext` |
| `Shift+↑` | Задачи по расписанию: предыдущий прогон | `schedule::ScheduleRunPrevious` |
| `G` | Задачи по расписанию: открыть сессию прогона | `schedule::ScheduleOpenRun` |
| `PageDown` | Задачи по расписанию: прогоны раньше | `schedule::ScheduleMoreRuns` |
| `I` | Задачи по расписанию: перенести из Claude Desktop | `schedule::ScheduleImport` |
| `Esc` | Задачи по расписанию: закрыть | `schedule::ScheduleClose` |

## Задача по расписанию: карточка (`ScheduleForm`)

| Клавиши | Действие | Имя действия |
|---|---|---|
| `Ctrl+Enter` | Задачи по расписанию: сохранить задачу | `schedule::ScheduleSave` |
| `Esc` | Задачи по расписанию: выйти без сохранения | `schedule::ScheduleCancel` |

## Задачи по расписанию: из Claude Desktop (`ScheduleImport`)

| Клавиши | Действие | Имя действия |
|---|---|---|
| `↓` | Задачи Claude Desktop: следующая | `schedule::ScheduleImportNext` |
| `↑` | Задачи Claude Desktop: предыдущая | `schedule::ScheduleImportPrevious` |
| `Space` | Задачи Claude Desktop: отметить или снять | `schedule::ScheduleImportPick` |
| `A` | Задачи Claude Desktop: отметить все или ни одной | `schedule::ScheduleImportAll` |
| `Ctrl+Enter` | Задачи Claude Desktop: перенести отмеченные | `schedule::ScheduleImportConfirm` |
| `Esc` | Задачи Claude Desktop: назад | `schedule::ScheduleImportBack` |

## Поиск по истории (`HistorySearch`)

| Клавиши | Действие | Имя действия |
|---|---|---|
| `↓` | Поиск по истории: следующее место | `history_search::HistoryNext` |
| `↑` | Поиск по истории: предыдущее место | `history_search::HistoryPrevious` |
| `PageDown` | Поиск по истории: страница вниз | `history_search::HistoryPageDown` |
| `PageUp` | Поиск по истории: страница вверх | `history_search::HistoryPageUp` |
| `Enter` | Поиск по истории: открыть сессию | `history_search::HistoryOpen` |
| `Esc` | Поиск по истории: закрыть | `history_search::HistoryClose` |
| `Alt+A` | Поиск по истории: фильтр по агенту | `history_search::HistoryFilterAgent` |
| `Alt+P` | Поиск по истории: фильтр по проекту | `history_search::HistoryFilterProject` |
| `Alt+T` | Поиск по истории: фильтр по инструменту | `history_search::HistoryFilterTool` |
| `Alt+D` | Поиск по истории: фильтр по периоду | `history_search::HistoryFilterPeriod` |

## Поиск по истории: поле (`HistorySearch > Input`)

| Клавиши | Действие | Имя действия |
|---|---|---|
| `↓` | Поиск по истории: следующее место | `history_search::HistoryNext` |
| `↑` | Поиск по истории: предыдущее место | `history_search::HistoryPrevious` |
| `PageDown` | Поиск по истории: страница вниз | `history_search::HistoryPageDown` |
| `PageUp` | Поиск по истории: страница вверх | `history_search::HistoryPageUp` |
| `Enter` | Поиск по истории: открыть сессию | `history_search::HistoryOpen` |
| `Esc` | Поиск по истории: закрыть | `history_search::HistoryClose` |
| `Alt+A` | Поиск по истории: фильтр по агенту | `history_search::HistoryFilterAgent` |
| `Alt+P` | Поиск по истории: фильтр по проекту | `history_search::HistoryFilterProject` |
| `Alt+T` | Поиск по истории: фильтр по инструменту | `history_search::HistoryFilterTool` |
| `Alt+D` | Поиск по истории: фильтр по периоду | `history_search::HistoryFilterPeriod` |

## Лимиты подписки (`Limits`)

| Клавиши | Действие | Имя действия |
|---|---|---|
| `Esc` | Лимиты: закрыть | `limits::LimitsClose` |
| `R` | Лимиты: прочитать заново | `limits::LimitsRefresh` |

## Правила инструментов (`Rules`)

| Клавиши | Действие | Имя действия |
|---|---|---|
| `↓` | Правила: следующее | `rules::RulesNext` |
| `↑` | Правила: предыдущее | `rules::RulesPrevious` |
| `N` | Правила: новое правило | `rules::RulesNew` |
| `E` | Правила: изменить | `rules::RulesEdit` |
| `C` | Правила: проверить команду | `rules::RulesToCheck` |
| `Esc` | Правила: закрыть | `rules::RulesClose` |

## Правила инструментов: проверка команды (`RulesCheck`)

| Клавиши | Действие | Имя действия |
|---|---|---|
| `Ctrl+Enter` | Правила: проверить | `rules::RulesRunCheck` |
| `Alt+G` | Правила: агент проверки | `rules::RulesCheckAgent` |
| `Esc` | Правила: назад к списку | `rules::RulesCheckBack` |
| `Tab` | Правила: следующее поле | `rules::RulesNextField` |
| `Shift+Tab` | Правила: предыдущее поле | `rules::RulesPreviousField` |

## Правила инструментов: карточка (`RulesForm`)

| Клавиши | Действие | Имя действия |
|---|---|---|
| `Ctrl+Enter` | Правила: сохранить | `rules::RulesSave` |
| `Esc` | Правила: выйти из карточки | `rules::RulesCancel` |
| `Tab` | Правила: следующее поле | `rules::RulesNextField` |
| `Shift+Tab` | Правила: предыдущее поле | `rules::RulesPreviousField` |
| `Alt+A` | Правила: действие | `rules::RulesCycleAction` |
| `Alt+T` | Правила: к чему | `rules::RulesCycleTarget` |
| `Alt+P` | Правила: шаблон | `rules::RulesCyclePattern` |
| `Alt+X` | Правила: вся команда или первые слова | `rules::RulesCycleExact` |
| `Alt+W` | Правила: где | `rules::RulesCycleScope` |

## Скиллы (`KnowledgeSkills`)

| Клавиши | Действие | Имя действия |
|---|---|---|
| `Esc` | Скиллы, память, инструкции: закрыть или назад | `knowledge::KnowledgeClose` |
| `↓` | Скиллы, память: следующая строка | `knowledge::KnowledgeNext` |
| `↑` | Скиллы, память: предыдущая строка | `knowledge::KnowledgePrevious` |
| `Enter` | Скиллы, память: найти или открыть | `knowledge::KnowledgeEnter` |
| `Tab` | Скиллы: установленные или каталог | `knowledge::KnowledgeTab` |
| `Space` | Скиллы: включить или выключить | `knowledge::SkillsToggle` |
| `Alt+T` | Скиллы: включить или выключить | `knowledge::SkillsToggle` |
| `Alt+G` | Скиллы: установить другому агенту | `knowledge::SkillsAgent` |
| `Alt+P` | Скиллы: личная папка или проект | `knowledge::SkillsScope` |
| `Alt+A` | Скиллы: принять находки проверки | `knowledge::SkillsAccept` |
| `Ctrl+Enter` | Скиллы: установить | `knowledge::SkillsInstall` |

## Память (`KnowledgeMemory`)

| Клавиши | Действие | Имя действия |
|---|---|---|
| `Esc` | Скиллы, память, инструкции: закрыть или назад | `knowledge::KnowledgeClose` |
| `↓` | Скиллы, память: следующая строка | `knowledge::KnowledgeNext` |
| `↑` | Скиллы, память: предыдущая строка | `knowledge::KnowledgePrevious` |
| `Enter` | Скиллы, память: найти или открыть | `knowledge::KnowledgeEnter` |
| `Alt+N` | Память: быстрая заметка | `knowledge::MemoryQuickNote` |
| `Ctrl+Enter` | Память: сохранить заметку | `knowledge::MemorySave` |

## Скиллы, память: поле поиска (`KnowledgeSearch > Input`)

| Клавиши | Действие | Имя действия |
|---|---|---|
| `Esc` | Скиллы, память, инструкции: закрыть или назад | `knowledge::KnowledgeClose` |
| `↓` | Скиллы, память: следующая строка | `knowledge::KnowledgeNext` |
| `↑` | Скиллы, память: предыдущая строка | `knowledge::KnowledgePrevious` |
| `Enter` | Скиллы, память: найти или открыть | `knowledge::KnowledgeEnter` |
| `Tab` | Скиллы: установленные или каталог | `knowledge::KnowledgeTab` |

## Инструкции (`KnowledgeInstructions`)

| Клавиши | Действие | Имя действия |
|---|---|---|
| `Esc` | Скиллы, память, инструкции: закрыть или назад | `knowledge::KnowledgeClose` |
| `Ctrl+S` | Инструкции: сохранить | `knowledge::InstructionsSave` |
| `Ctrl+R` | Инструкции: прочитать заново | `knowledge::InstructionsReload` |
| `Alt+F` | Инструкции: другой файл | `knowledge::InstructionsSwitchFile` |
| `Alt+G` | Инструкции: проект или общий | `knowledge::InstructionsSwitchPlace` |

## Память, инструкции: текст (`KnowledgeText > Input`)

| Клавиши | Действие | Имя действия |
|---|---|---|
| `Esc` | Скиллы, память, инструкции: закрыть или назад | `knowledge::KnowledgeClose` |
| `Ctrl+S` | Инструкции: сохранить | `knowledge::InstructionsSave` |
| `Ctrl+R` | Инструкции: прочитать заново | `knowledge::InstructionsReload` |
| `Alt+F` | Инструкции: другой файл | `knowledge::InstructionsSwitchFile` |
| `Alt+G` | Инструкции: проект или общий | `knowledge::InstructionsSwitchPlace` |

## Ответы клиентам (`Replies`)

| Клавиши | Действие | Имя действия |
|---|---|---|
| `↓` | Ответы: следующий | `replies::RepliesNext` |
| `↑` | Ответы: предыдущий | `replies::RepliesPrevious` |
| `F` | Ответы: факты проверены | `replies::RepliesCheckFacts` |
| `R` | Ответы: вычитано | `replies::RepliesProofread` |
| `E` | Ответы: править текст | `replies::RepliesEdit` |
| `A` | Ответы: одобрить | `replies::RepliesApprove` |
| `N` | Ответы: новый ответ | `replies::RepliesNew` |
| `O` | Ответы: открыть «Исходящие» | `replies::RepliesOpenOutbox` |
| `Esc` | Ответы: закрыть | `replies::RepliesClose` |

## Ответы клиентам: форма (`RepliesForm`)

| Клавиши | Действие | Имя действия |
|---|---|---|
| `Ctrl+Enter` | Ответы: сохранить | `replies::RepliesSave` |
| `Esc` | Ответы: отмена | `replies::RepliesCancel` |
| `Tab` | Ответы: следующее поле | `replies::RepliesNextField` |
| `Shift+Tab` | Ответы: предыдущее поле | `replies::RepliesPreviousField` |

## Настройки (`Settings`)

| Клавиши | Действие | Имя действия |
|---|---|---|
| `Esc` | Закрыть настройки | `settings::CloseSettings` |
| `↑` | Предыдущий раздел или параметр | `settings::SettingsUp` |
| `↓` | Следующий раздел или параметр | `settings::SettingsDown` |
| `→` | К параметрам раздела | `settings::SettingsInto` |
| `Tab` | К параметрам раздела | `settings::SettingsInto` |
| `←` | К списку разделов | `settings::SettingsBack` |
| `Shift+Tab` | К списку разделов | `settings::SettingsBack` |
| `Enter` | Применить параметр | `settings::SettingsApply` |
| `Space` | Применить параметр | `settings::SettingsApply` |
| `Ctrl+Tab` | Следующий раздел настроек | `settings::SettingsNextSection` |
| `Ctrl+PageDown` | Следующий раздел настроек | `settings::SettingsNextSection` |
| `Ctrl+Shift+Tab` | Предыдущий раздел настроек | `settings::SettingsPreviousSection` |
| `Ctrl+PageUp` | Предыдущий раздел настроек | `settings::SettingsPreviousSection` |

## Поле токена Telegram (`TelegramTokenField`)

| Клавиши | Действие | Имя действия |
|---|---|---|
| `Tab` | Следующий раздел или параметр | `settings::SettingsDown` |
| `Shift+Tab` | К списку разделов | `settings::SettingsBack` |

## Модель расшифровки голосовых в Telegram (`TelegramVoiceModelField`)

| Клавиши | Действие | Имя действия |
|---|---|---|
| `Tab` | Следующий раздел или параметр | `settings::SettingsDown` |
| `Shift+Tab` | К списку разделов | `settings::SettingsBack` |

## Передача сессии (`HandoffDialog`)

| Клавиши | Действие | Имя действия |
|---|---|---|
| `Esc` | Передача: отмена | `handoff::HandoffCancel` |

## Экран клавиш (`KeysScreen`)

| Клавиши | Действие | Имя действия |
|---|---|---|
| `Esc` | Закрыть экран клавиш | `palette::CloseKeys` |
| `↑` | Экран клавиш: выше | `palette::KeysPrevious` |
| `↓` | Экран клавиш: ниже | `palette::KeysNext` |

## Обход окна клавишами

`F6` — следующая область, `Shift+F6` — предыдущая: панель сессий → лента → поле ввода → правая панель
(если открыта) → строка состояния → панель сессий. Поле пропускается, когда сессия не открыта. В каждой
области фокус виден; `Esc` из ленты, поиска, переименования, правой панели, палитры и экрана клавиш
возвращает фокус, ловушек нет.

## Терминал: какие клавиши окна остаются окну

Пока фокус в сетке терминала (`TerminalGrid`), каждая клавиша уходит в оболочку, привязки окна тоже
(`Ctrl+Alt+…`, `Ctrl+Shift+…`, `Esc`, `F1`–`F12`). Окну остаются привязки самого терминала (контекст
`Terminal` выше) и те, что в таблице ниже: палитра, смена области и выход из терминала. Список задан в
`terminal::keys::WINDOW_ACTIONS_IN_TERMINAL`, перехват — в `terminal_view` (перехватчик нажатий GPUI).

- `Ctrl+C` при выделении копирует его, без выделения уходит в оболочку (прерывание). `Ctrl+Shift+C`
  копирует всегда.
- Буквы в любой раскладке уходят как напечатаны; `Ctrl+буква` — управляющий символ латинской буквы той же
  клавиши; `Alt+клавиша` — `Esc` и символ; `AltGr` печатает свой символ.
- Вопрос о многострочной вставке и об открытии адреса: `Enter` — да, `Esc` — нет, остальные клавиши ждут.

| Клавиши | Действие | Имя действия |
|---|---|---|
| `Ctrl+K`, `Ctrl+Shift+P` | Палитра команд | `palette::OpenPalette` |
| `F6` | Следующая область | `feed::FocusFeed` |
| `Shift+F6` | Предыдущая область | `composer::FocusPreviousRegion` |
| `Ctrl+`` | Терминал сессии: показать или скрыть | `terminal::ShowTerminal` |

## Перекрытия: окно и область внутри

Сочетание привязано на всём окне (`NavakWindow`) и в области внутри него. Пока фокус в этой
области, срабатывает её привязка (более глубокий контекст), иначе — оконная. Так задумано: стрелки окна
двигают выбор в панели сессий, когда фокус нигде.

| Клавиши | На всём окне | Внутри | Там побеждает |
|---|---|---|---|
| `↓` | `sidebar::SelectNextSession` | Поиск сессий (`SidebarSearch > Input`) | `sidebar::SearchNext` |
| `↓` | `sidebar::SelectNextSession` | Лента (`SessionFeed`) | `feed::FeedNext` |
| `↓` | `sidebar::SelectNextSession` | Очередь сообщений (`QueueDock`) | `queue::QueueNext` |
| `↓` | `sidebar::SelectNextSession` | Меню переключателя (`Switches`) | `switches::SwitchNext` |
| `↓` | `sidebar::SelectNextSession` | Список задач (`TaskList`) | `tasks::TasksNext` |
| `↓` | `sidebar::SelectNextSession` | Правая панель (`SidePanel`) | `side_panel::PanelNext` |
| `↓` | `sidebar::SelectNextSession` | Изменения: дифф (`ChangesDiff`) | `changes::ChangesNext` |
| `↓` | `sidebar::SelectNextSession` | Git: ветки (`GitBranches`) | `changes::BranchNext` |
| `↓` | `sidebar::SelectNextSession` | Проверка двумя агентами (`TwoAgentCheck`) | `review::CheckNext` |
| `↓` | `sidebar::SelectNextSession` | Файлы: дерево (`FileTree`) | `files::FilesNext` |
| `↓` | `sidebar::SelectNextSession` | Файлы: просмотр (`FileViewer`) | `files::FilesNext` |
| `↓` | `sidebar::SelectNextSession` | Терминал: выделение с клавиатуры (`TerminalSelect`) | `terminal::MarkDown` |
| `↓` | `sidebar::SelectNextSession` | Исходящие (`Outbox`) | `outbox::OutboxNext` |
| `↓` | `sidebar::SelectNextSession` | Задачи по расписанию (`Schedule`) | `schedule::ScheduleNext` |
| `↓` | `sidebar::SelectNextSession` | Задачи по расписанию: из Claude Desktop (`ScheduleImport`) | `schedule::ScheduleImportNext` |
| `↓` | `sidebar::SelectNextSession` | Поиск по истории (`HistorySearch`) | `history_search::HistoryNext` |
| `↓` | `sidebar::SelectNextSession` | Поиск по истории: поле (`HistorySearch > Input`) | `history_search::HistoryNext` |
| `↓` | `sidebar::SelectNextSession` | Правила инструментов (`Rules`) | `rules::RulesNext` |
| `↓` | `sidebar::SelectNextSession` | Скиллы (`KnowledgeSkills`) | `knowledge::KnowledgeNext` |
| `↓` | `sidebar::SelectNextSession` | Память (`KnowledgeMemory`) | `knowledge::KnowledgeNext` |
| `↓` | `sidebar::SelectNextSession` | Скиллы, память: поле поиска (`KnowledgeSearch > Input`) | `knowledge::KnowledgeNext` |
| `↓` | `sidebar::SelectNextSession` | Ответы клиентам (`Replies`) | `replies::RepliesNext` |
| `↓` | `sidebar::SelectNextSession` | Настройки (`Settings`) | `settings::SettingsDown` |
| `↓` | `sidebar::SelectNextSession` | Экран клавиш (`KeysScreen`) | `palette::KeysNext` |
| `↑` | `sidebar::SelectPreviousSession` | Поиск сессий (`SidebarSearch > Input`) | `sidebar::SearchPrevious` |
| `↑` | `sidebar::SelectPreviousSession` | Лента (`SessionFeed`) | `feed::FeedPrevious` |
| `↑` | `sidebar::SelectPreviousSession` | Текст поля ввода (`Composer > Input`) | `queue::QueueTakeBack` |
| `↑` | `sidebar::SelectPreviousSession` | Очередь сообщений (`QueueDock`) | `queue::QueuePrevious` |
| `↑` | `sidebar::SelectPreviousSession` | Меню переключателя (`Switches`) | `switches::SwitchPrevious` |
| `↑` | `sidebar::SelectPreviousSession` | Список задач (`TaskList`) | `tasks::TasksPrevious` |
| `↑` | `sidebar::SelectPreviousSession` | Правая панель (`SidePanel`) | `side_panel::PanelPrevious` |
| `↑` | `sidebar::SelectPreviousSession` | Изменения: дифф (`ChangesDiff`) | `changes::ChangesPrevious` |
| `↑` | `sidebar::SelectPreviousSession` | Git: ветки (`GitBranches`) | `changes::BranchPrevious` |
| `↑` | `sidebar::SelectPreviousSession` | Проверка двумя агентами (`TwoAgentCheck`) | `review::CheckPrevious` |
| `↑` | `sidebar::SelectPreviousSession` | Файлы: дерево (`FileTree`) | `files::FilesPrevious` |
| `↑` | `sidebar::SelectPreviousSession` | Файлы: просмотр (`FileViewer`) | `files::FilesPrevious` |
| `↑` | `sidebar::SelectPreviousSession` | Терминал: выделение с клавиатуры (`TerminalSelect`) | `terminal::MarkUp` |
| `↑` | `sidebar::SelectPreviousSession` | Исходящие (`Outbox`) | `outbox::OutboxPrevious` |
| `↑` | `sidebar::SelectPreviousSession` | Задачи по расписанию (`Schedule`) | `schedule::SchedulePrevious` |
| `↑` | `sidebar::SelectPreviousSession` | Задачи по расписанию: из Claude Desktop (`ScheduleImport`) | `schedule::ScheduleImportPrevious` |
| `↑` | `sidebar::SelectPreviousSession` | Поиск по истории (`HistorySearch`) | `history_search::HistoryPrevious` |
| `↑` | `sidebar::SelectPreviousSession` | Поиск по истории: поле (`HistorySearch > Input`) | `history_search::HistoryPrevious` |
| `↑` | `sidebar::SelectPreviousSession` | Правила инструментов (`Rules`) | `rules::RulesPrevious` |
| `↑` | `sidebar::SelectPreviousSession` | Скиллы (`KnowledgeSkills`) | `knowledge::KnowledgePrevious` |
| `↑` | `sidebar::SelectPreviousSession` | Память (`KnowledgeMemory`) | `knowledge::KnowledgePrevious` |
| `↑` | `sidebar::SelectPreviousSession` | Скиллы, память: поле поиска (`KnowledgeSearch > Input`) | `knowledge::KnowledgePrevious` |
| `↑` | `sidebar::SelectPreviousSession` | Ответы клиентам (`Replies`) | `replies::RepliesPrevious` |
| `↑` | `sidebar::SelectPreviousSession` | Настройки (`Settings`) | `settings::SettingsUp` |
| `↑` | `sidebar::SelectPreviousSession` | Экран клавиш (`KeysScreen`) | `palette::KeysPrevious` |
| `Home` | `sidebar::SelectFirstSession` | Лента (`SessionFeed`) | `feed::FeedTop` |
| `Home` | `sidebar::SelectFirstSession` | Файлы: дерево (`FileTree`) | `files::FilesFirst` |
| `Home` | `sidebar::SelectFirstSession` | Файлы: просмотр (`FileViewer`) | `files::FilesFirst` |
| `Home` | `sidebar::SelectFirstSession` | Терминал: выделение с клавиатуры (`TerminalSelect`) | `terminal::MarkLineStart` |
| `End` | `sidebar::SelectLastSession` | Лента (`SessionFeed`) | `feed::FeedLatest` |
| `End` | `sidebar::SelectLastSession` | Файлы: дерево (`FileTree`) | `files::FilesLast` |
| `End` | `sidebar::SelectLastSession` | Файлы: просмотр (`FileViewer`) | `files::FilesLast` |
| `End` | `sidebar::SelectLastSession` | Терминал: выделение с клавиатуры (`TerminalSelect`) | `terminal::MarkLineEnd` |
| `←` | `sidebar::CollapseGroup` | Правая панель (`SidePanel`) | `side_panel::PanelCollapseRow` |
| `←` | `sidebar::CollapseGroup` | Подтверждение «Убить» (`KillConfirm`) | `side_panel::ConfirmSwitch` |
| `←` | `sidebar::CollapseGroup` | Файлы: дерево (`FileTree`) | `files::FilesCollapse` |
| `←` | `sidebar::CollapseGroup` | Терминал: выделение с клавиатуры (`TerminalSelect`) | `terminal::MarkLeft` |
| `←` | `sidebar::CollapseGroup` | Настройки (`Settings`) | `settings::SettingsBack` |
| `→` | `sidebar::ExpandGroup` | Правая панель (`SidePanel`) | `side_panel::PanelOpenRow` |
| `→` | `sidebar::ExpandGroup` | Подтверждение «Убить» (`KillConfirm`) | `side_panel::ConfirmSwitch` |
| `→` | `sidebar::ExpandGroup` | Файлы: дерево (`FileTree`) | `files::FilesExpand` |
| `→` | `sidebar::ExpandGroup` | Терминал: выделение с клавиатуры (`TerminalSelect`) | `terminal::MarkRight` |
| `→` | `sidebar::ExpandGroup` | Настройки (`Settings`) | `settings::SettingsInto` |

## Конфликты

Детектор (`commands::keymap::clashes`, `is_superset` контекстов) конфликтов не находит, исключений нет.

### Разбор конфликтов из ресерча 03.12.2026

1. `Esc` в нескольких местах разведён контекстами, приоритет — по глубине фокуса: палитра (`Palette`,
   библиотечный `Cancel`: первый `Esc` чистит запрос, второй закрывает и возвращает фокус) → экран клавиш →
   подтверждение «Убить» → карточка запроса → просмотр картинки → поиск и переименование → меню
   переключателя и список задач → очередь → остановка хода из поля → выход из ленты → панель сессий.
   Пересечений по `is_superset` нет.
2. `Enter` (панель, поиск, переименование, лента, очередь, задачи, поле ввода) разведён так же: одна
   область в фокусе — одна привязка.
3. Цифры и буквы без модификаторов окно не привязывает; у правой панели буквы действуют только в
   контексте `SidePanel`.
4. `Ctrl+Alt+…` — см. ² выше; `Ctrl+Alt+↑↓` окно не занимает (их держит поле ввода).
5. `Ctrl+K` (палитра) и `Ctrl+Shift+P` (второй вход) заняты; `Ctrl+/` — экран клавиш. Аккордов
   `Ctrl+K Ctrl+…` нет и не будет.
6. `Ctrl+F` на окне — поиск сессий; у текстового поля библиотека держит свой `Ctrl+F` (поиск редактора),
   работает ли он в нашем поле ввода, не проверялось.
7. Стрелки на корне окна — раздел «Перекрытия» выше.
8. `Ctrl+Z` в панели сессий (отменить архив) и в поле ввода (отмена ввода) разведены фокусом.
9. `Ctrl+Shift+A` и `Ctrl+Shift+…` у переключателей: при смене раскладки по `Ctrl+Shift` нажатие одних
   модификаторов ничего не делает; одинокий `Alt` и `Alt+Shift` на Windows 10 владельца не проверены.
