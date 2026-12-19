# Консольный клиент `navak`

Команда `navak` появляется в `PATH` после установки. Она говорит с тем же движком, что и окно, поэтому видит те же
сессии, очередь и «Исходящие». Справка по любой команде: `navak --help`, `navak <команда> --help`.

Общее:

- Почти все команды сами запускают движок, если он не работает. `--no-autostart` отключает это: тогда команда
  завершится ошибкой, пока движок не запущен.
- Сессию называют её идентификатором или любым однозначным началом идентификатора (`ab12`).
- У многих команд есть `--json`: результат печатается как JSON, удобно для скриптов.
- Все примеры ниже используют выдуманные имена проектов.

## Первые команды

```powershell
navak paths                  # где лежат настройки, данные, журналы
navak doctor                 # путь, версия и вход Claude Code; код выхода 1, если CLI не найден или нет входа
navak engine status          # версия, время работы, сессии, лимиты, память
navak sessions               # последние сессии
```

`navak doctor --json` печатает тот же отчёт как JSON.

## Движок

```powershell
navak engine start                  # запустить в фоне, если не запущен
navak engine start --foreground     # в этой консоли, с предупреждениями; Ctrl+C останавливает
navak engine stop                   # корректно остановить, сессии уснут
navak engine status
navak engine autostart on           # запускать при входе в Windows (off, status)
navak engine prepare-update --turn-wait 30   # подготовить замену: новые ходы не начинаются, идущим дают 30 с
navak engine events --count 5       # события движка по одной строке JSON; Ctrl+C останавливает
```

## Сессии

```powershell
navak new --cwd C:\Projects\demo-shop "Найди причину падения теста checkout"
navak new --agent codex --cwd C:\Projects\demo-shop --preset read-only "Опиши структуру проекта"
navak new --cwd C:\Projects\demo-shop --worktree --title "Страница заказов" "Добавь страницу заказов"
navak sessions --project demo-shop --state idle
navak sessions --archived --limit 50
navak summaries --view all --order created      # список как в окне, постранично
navak send ab12 "Теперь добавь тест"
navak send ab12 --attach .\shot.png "Что не так на этом экране?"
navak send ab12 --steer "Остановись на этом файле"
navak attach ab12                    # смотреть сессию и писать ей; Ctrl+C отсоединяет
navak transcript ab12 --limit 20     # расшифровка с конца, страницами
navak watch ab12                     # живые события с номерами; после обрыва пропущенные идут первыми
```

Параметры `new`: `--agent claude|codex`, `--cwd`, `--model`, `--effort low|medium|high|xhigh|max`,
`--mode default|accept-edits|plan|auto|bypass` (Claude Code), `--preset read-only|auto|full-access` (Codex),
`--background`, `--title`, `--mcp-profile`, `--worktree` (с `--slug`, `--base`, `--copy`, `--link`), `--follow` и
`--no-follow`. Если вывод идёт в терминал, ответ на первое сообщение печатается сразу; `--no-follow` вернёт
управление, как только сообщение встало в очередь.

Остальные команды сессий:

| Команда | Что делает |
|---|---|
| `navak interrupt ab12 [--resume-queue]` | Остановить идущий ход; очередь встаёт на паузу, если нет `--resume-queue` |
| `navak queue ab12` | Показать очередь; `navak queue ab12 resume` продолжает паузу |
| `navak queue edit 3 "новый текст"`, `queue move 3 0`, `queue cancel 3`, `queue steer 3` | Править, переставить, снять, вклинить сообщение с номером 3 |
| `navak configure ab12 --model sonnet --effort high --mode plan --mcp-profile web` | Сменить настройки; живая сессия принимает что может сразу, остальное со следующего запуска |
| `navak settings ab12` | Настройки сессии как записаны и как работает процесс |
| `navak models claude`, `navak modes codex` | Модели агента и его режимы разрешений |
| `navak commands ab12 [--all]` | Команды и скиллы сессии, как в меню `/` |
| `navak sleep ab12` | Усыпить: процесс остановить сейчас, разбудит следующее сообщение |
| `navak kill ab12` | Убить процессы сразу, без штатного выхода; очередь на паузе |
| `navak pin ab12`, `unpin` | Закрепить или открепить |
| `navak archive ab12`, `unarchive` | В архив и обратно |
| `navak rename ab12 Новое название`, `navak rename ab12` | Своё название; без названия — вернуть автоматическое |
| `navak read ab12` | Отметить последний законченный ход прочитанным |
| `navak rm ab12` | Забыть сессию в Navak (расшифровка агента остаётся на диске) |
| `navak handoff ab12 --to codex` | Показать сводку для передачи; с `--yes` создаёт новую сессию |
| `navak ps` | Память движка и процессов живых сессий |
| `navak history rescan` | Перечитать историю агентов с диска |

`navak chat` — отдельный режим: прямой разговор с Claude Code без движка (`--cwd`, `--model`, `--effort`, `--mode`,
`--resume <id>` с `--fork`, `--no-mcp`, `--no-settings`).

## Запросы агента

```powershell
navak requests                          # что ждёт вашего ответа
navak request-input <запрос>            # весь вход вызова как JSON
navak answer <запрос> --allow
navak answer <запрос> --allow-session
navak answer <запрос> --deny --message "Не трогай миграции"
navak answer <запрос> --cancel          # отказать и остановить ход
navak answer <запрос> --allow --remember project
```

Для вопросов агента: `--answer "ВОПРОС=ВАРИАНТ"` (можно повторять) или `--answers-json`. Для планов `--allow`
утверждает план.

## Правила и «Исходящие»

```powershell
navak rules list
navak rules save .\my-rules.toml
navak rules test --command "git push origin main"
navak rules test --agent codex --command "cargo build" --session ab12
navak rules delete <id-правила>

navak outbox list --state pending
navak outbox show <id>
navak outbox approve <id>                        # только показать
navak outbox approve <id> --yes --revision 2     # одобрить ровно ту редакцию, которую вы видели
navak outbox reject <id>
navak outbox retry <id> --yes --may-have-left    # отправить неудавшуюся запись снова
```

См. [permissions-and-outbox.md](permissions-and-outbox.md).

## Код, файлы, терминал, проверка

```powershell
navak git status ab12
navak git diff ab12 --staged
navak git apply ab12 src/cart.rs --hunk 2 --action stage
navak git apply ab12 src/cart.rs --action discard --yes
navak git commit ab12 -m "fix: cart total"
navak git branches ab12
navak git switch ab12 feature/orders
navak git branch ab12 feature/refund --start main

navak files list ab12 src
navak files read ab12 src/cart.rs --page
navak files watch ab12 src

navak term open ab12 --shell powershell
navak term input <терминал> "dir"
navak term show <терминал> --history 50
navak term close <терминал>

navak worktree list
navak worktree create C:\Projects\demo-shop --slug refunds
navak worktree remove C:\Projects\demo-shop-wt1 --dry-run

navak review ab12                        # оценка расхода
navak review ab12 --yes --first codex    # запуск
```

`navak git` ничего не отправляет на удалённый сервер: ни push, ни pull request.

## Расписание, поиск, лимиты, MCP, провайдеры

```powershell
navak schedule list
navak schedule add --name "Утренний отчёт" --cron "0 9 * * 1-5" --zone Asia/Yerevan --cwd C:\Projects\demo-shop --prompt "Сделай отчёт" --off
navak schedule enable 1
navak schedule run 1
navak schedule runs --task 1 --limit 5
navak schedule import                # показать задачи Claude Desktop; --yes перенести выключенными

navak search "ошибка сборки" --agent codex --from 2026-11-01 --limit 10
navak search --status
navak search --rebuild

navak limits

navak mcp status
navak mcp profiles
navak mcp logs --server docs --failures -n 10
navak mcp reload
navak mcp import --dry-run
navak mcp import-claude --dry-run          # все серверы Claude Code и Codex: сначала список, без --dry-run — импорт
navak mcp secret set github GITHUB_TOKEN     # значение запрашивается скрытно
navak mcp secret ls

navak providers list
```

Остальные команды провайдеров описаны в [providers.md](providers.md); подробности по MCP — в
[automation.md](automation.md).

## Коды выхода и безопасность

- Ошибка печатается в стандартный поток ошибок, код выхода — ненулевой.
- Значения секретов команды не принимают аргументами. Ключи провайдеров и значения секретов MCP читаются из
  скрытого запроса или со стандартного ввода.
- Ctrl+C в `navak chat` и `navak attach` в настоящей консоли и скрытый ввод секрета в ней не проверялись: проверку прошёл ввод через перенаправление.
