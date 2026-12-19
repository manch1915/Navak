# Автозапуск движка в Linux

Команда `navak-engine --foreground`
отвечает на `hello`, `engine.status`, `projects.list` и `sessions.list` через локальный Unix-сокет. CI проверяет описание службы с подставным исполняемым файлом.

Команда `navak paths` показывает активные пути и адрес сокета. Команда `navak engine status` выводит PID и время работы, а с `--json` возвращает структурированный ответ. При остановленном движке она завершится с кодом 3. Консоль сверяет UID и PID через ядро Linux.

Команда `navak sessions` выводит последние 20 сессий из локальной базы SQLite. Например, `navak sessions --project example --limit 5 --json` вернёт страницу с общим числом совпадений. Параметры перечислены в `navak sessions --help`. При отсутствии базы список пуст. При остановленном движке команда завершится с кодом 3.

## Служба systemd

Поместите собранный для Linux исполняемый файл в `~/.local/bin/navak-engine`. Установите описание службы из корня репозитория.

```sh
install -Dm644 assets/linux/navak-engine.service "${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user/navak-engine.service"
systemctl --user daemon-reload
```

Следующая команда запускает движок и включает автозапуск при входе.

```sh
systemctl --user enable --now navak-engine.service
```

Остановить движок и выключить автозапуск можно одной командой.

```sh
systemctl --user disable --now navak-engine.service
```

## Вход в графический сеанс

Для запуска средствами рабочего стола выберите запись XDG. Каталог с `navak-engine` должен входить в `PATH` графического сеанса. Если служба systemd уже включена, для перехода на XDG сначала отключите её командой выше.

```sh
install -Dm644 assets/linux/navak-engine.desktop "${XDG_CONFIG_HOME:-$HOME/.config}/autostart/navak-engine.desktop"
```

После следующего входа выполните `navak engine status`. Чтобы отключить запуск при входе, выключите «Движок Navak» в настройках автозапуска рабочего стола. В файле записи этому соответствует `Hidden=true` в секции `[Desktop Entry]`.

Для локальной проверки понадобятся `dex`, `desktop-file-validate` и оба собранных бинарника. Из корня репозитория выполните `sh scripts/verify-linux-autostart.sh target/debug`. Сценарий создаёт временный профиль и проверяет повторный запуск и отключение. Эта команда включена в задание CI для Ubuntu 24.04.
