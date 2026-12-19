# Share appearance settings between computers

Two Windows installations can exchange their appearance settings. Each engine needs its own HTTPS address. Both computers must be able to reach the other's address and trust its certificate. Theme sharing requires IPC 1.64 or newer. Sharing the accent and neutral tint also requires IPC 1.66 or newer in both windows and engines.

1. On each computer, open **Настройки → Устройства → Настроить обмен оформлением** (Settings → Devices → Set up appearance sharing).
2. Choose the same scope on both computers. **Только тема** shares the theme. **Тема, акцент и оттенок** also shares the accent and neutral tint. Check your installation ID and HTTPS address. Choose **Скопировать своё приглашение** to copy your invitation and exchange invitations. They expire after five minutes.
3. On each computer, choose **Вставить чужое приглашение**. Compare the scope, both addresses and the entire fingerprint displayed in both windows. If they match, choose **Отпечатки совпадают — связать** on each computer.
4. Once the status is **Подключено** (Connected), change a shared appearance setting. The other window applies it on the next exchange. The engine retries after a temporary disconnection.

The scope is displayed next to each connection. Existing theme-only links keep their original scope. To add colours, remove the link on both computers and create a new one with the broader scope.

Changes include the timestamp and the ID of the installation that made them. A linked computer can pass a change on with the original ID. Accent and tint travel only across links where both owners agreed to share colours. Choosing a system theme or accent tells each computer to use its own Windows setting.

To stop sharing, select the computer, choose **Разорвать связь** and confirm. Each computer keeps the appearance already applied. If the status says **Нужно связать заново**, remove the old link from both computers and exchange new invitations.
