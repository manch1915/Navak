//! The window's whole key map in one place: every module's bindings
//! ([`all_bindings`]), the table the keys screen shows ([`rows`]),
//! `docs/KEYS.md` made from it ([`markdown`]), and the conflict check
//! ([`clashes`]): two bindings of the same keys to different actions where
//! one context contains the other (`is_superset`), so which one runs
//! depends on registration order rather than on focus.

use gpui_kit::{App, KeyBinding, KeyBindingContextPredicate, Modifiers};

use super::{CloseKeys, KEYS_CONTEXT, KeysNext, KeysPrevious, OpenPalette, ShowKeys};
use crate::i18n::Strings;
use crate::sidebar::WINDOW_CONTEXT;

/// The palette's key, as in Linear, Raycast and Claude Desktop.
pub const PALETTE_KEYS: &str = "ctrl-k";
/// The second key of the palette, as in VS Code and Zed.
pub const PALETTE_KEYS_ALT: &str = "ctrl-shift-p";
/// The keys screen, as in Claude Desktop.
pub const KEYS_SCREEN_KEYS: &str = "ctrl-/";

/// Registers the palette's own keys. Call once after `gpui_kit::init`.
pub fn bind_keys(cx: &mut App) {
    cx.bind_keys(bindings());
}

/// The palette's and the keys screen's bindings.
pub fn bindings() -> Vec<KeyBinding> {
    vec![
        KeyBinding::new(PALETTE_KEYS, OpenPalette, Some(WINDOW_CONTEXT)),
        KeyBinding::new(PALETTE_KEYS_ALT, OpenPalette, Some(WINDOW_CONTEXT)),
        KeyBinding::new(KEYS_SCREEN_KEYS, ShowKeys, Some(WINDOW_CONTEXT)),
        KeyBinding::new("escape", CloseKeys, Some(KEYS_CONTEXT)),
        KeyBinding::new("up", KeysPrevious, Some(KEYS_CONTEXT)),
        KeyBinding::new("down", KeysNext, Some(KEYS_CONTEXT)),
    ]
}

/// Every binding the window registers, in the order `main` registers
/// them. The text input's own bindings (`gpui_kit::init`) are not here:
/// they exist only inside a running application.
pub fn all_bindings() -> Vec<KeyBinding> {
    let mut all = crate::sidebar::bindings();
    all.extend(crate::sidebar::search::bindings());
    all.extend(crate::sidebar::session_actions::bindings());
    all.extend(crate::feed_view::bindings());
    all.extend(crate::composer_view::bindings());
    all.extend(crate::queue_view::bindings());
    all.push(KeyBinding::new(
        crate::requests::keys::TO_CARD,
        crate::requests_view::FocusRequest,
        Some(WINDOW_CONTEXT),
    ));
    all.extend(crate::switches_view::bindings());
    all.extend(crate::tasks_view::bindings());
    all.extend(crate::side_panel::view::bindings());
    all.extend(crate::changes_view::bindings());
    all.extend(crate::files_view::bindings());
    all.extend(crate::terminal_view::bindings());
    all.extend(crate::outbox::view::bindings());
    all.extend(crate::schedule::view::bindings());
    all.extend(crate::history_search::view::bindings());
    all.extend(crate::limits::view::bindings());
    all.extend(crate::rules::view::bindings());
    all.extend(crate::knowledge::view::bindings());
    all.extend(crate::replies::view::bindings());
    all.extend(crate::settings_view::bindings());
    all.extend(crate::handoff::view::bindings());
    all.extend(bindings());
    all.extend(crate::split::bindings());
    all.extend(crate::new_session::view::bindings());
    all
}

/// One line of the key table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyRow {
    /// The keys as the user reads them: `Ctrl+Alt+P`.
    pub keys: String,
    /// The binding's context as GPUI writes it; empty for none.
    pub context: String,
    /// The action's name.
    pub action: &'static str,
    /// `Ctrl+Alt+…`: on layouts with AltGr the text field types instead.
    pub altgr: bool,
}

/// The table of `bindings`, grouped by context in the order contexts first
/// appear, bindings in registration order within one.
pub fn rows(bindings: &[KeyBinding]) -> Vec<KeyRow> {
    let mut rows: Vec<KeyRow> = bindings
        .iter()
        .map(|binding| KeyRow {
            keys: keys_text(binding),
            context: context_text(binding),
            action: binding.action().name(),
            altgr: is_ctrl_alt(binding),
        })
        .collect();
    let mut order: Vec<String> = Vec::new();
    for row in &rows {
        if !order.contains(&row.context) {
            order.push(row.context.clone());
        }
    }
    // A stable sort keeps registration order inside a context.
    rows.sort_by_key(|row| order.iter().position(|c| *c == row.context));
    rows
}

/// Whether the first keystroke holds `Ctrl` and `Alt`.
pub fn is_ctrl_alt(binding: &KeyBinding) -> bool {
    binding
        .keystrokes()
        .first()
        .is_some_and(|stroke| stroke.modifiers().control && stroke.modifiers().alt)
}

fn context_text(binding: &KeyBinding) -> String {
    binding
        .predicate()
        .map_or_else(String::new, |predicate| predicate.to_string())
}

/// The keys of `binding` as the user reads them, strokes separated by a
/// space.
pub fn keys_text(binding: &KeyBinding) -> String {
    binding
        .keystrokes()
        .iter()
        .map(|stroke| stroke_text(stroke.modifiers(), stroke.key()))
        .collect::<Vec<_>>()
        .join(" ")
}

fn stroke_text(modifiers: &Modifiers, key: &str) -> String {
    let mut parts: Vec<String> = Vec::new();
    if modifiers.control {
        parts.push("Ctrl".to_owned());
    }
    if modifiers.alt {
        parts.push("Alt".to_owned());
    }
    if modifiers.shift {
        parts.push("Shift".to_owned());
    }
    if modifiers.platform {
        parts.push("Win".to_owned());
    }
    parts.push(key_name(key));
    parts.join("+")
}

fn key_name(key: &str) -> String {
    match key {
        "up" => "↑".to_owned(),
        "down" => "↓".to_owned(),
        "left" => "←".to_owned(),
        "right" => "→".to_owned(),
        "escape" => "Esc".to_owned(),
        "enter" => "Enter".to_owned(),
        "space" => "Space".to_owned(),
        "tab" => "Tab".to_owned(),
        "backspace" => "Backspace".to_owned(),
        "delete" => "Delete".to_owned(),
        "home" => "Home".to_owned(),
        "end" => "End".to_owned(),
        "pageup" => "PageUp".to_owned(),
        "pagedown" => "PageDown".to_owned(),
        "menu" => "Menu".to_owned(),
        other if other.len() > 1 && other.starts_with('f') => other.to_uppercase(),
        other => other.to_uppercase(),
    }
}

/// Two bindings of the same keys to different actions, one context
/// containing the other.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Clash {
    /// The keys.
    pub keys: String,
    /// The first binding's context and action.
    pub first: (String, &'static str),
    /// The second's.
    pub second: (String, &'static str),
}

/// A clash the window accepts, and why. The pair is unordered.
#[derive(Clone, Copy, Debug)]
pub struct Exception {
    /// The keys as [`keys_text`] writes them.
    pub keys: &'static str,
    /// One action.
    pub a: &'static str,
    /// The other.
    pub b: &'static str,
    /// Why both may stay.
    pub reason: &'static str,
}

/// Clashes the window accepts. Empty: every clash the check finds must be
/// resolved, or added here with its reason.
pub const EXCEPTIONS: &[Exception] = &[];

fn contains(
    outer: Option<&KeyBindingContextPredicate>,
    inner: Option<&KeyBindingContextPredicate>,
) -> bool {
    match (outer, inner) {
        // No context applies everywhere: it contains every other.
        (None, _) => true,
        (Some(_), None) => false,
        (Some(outer), Some(inner)) => outer.is_superset(inner),
    }
}

/// The clashes among `bindings`, each pair once, exceptions left out.
pub fn clashes(bindings: &[KeyBinding]) -> Vec<Clash> {
    let mut found = Vec::new();
    for (i, first) in bindings.iter().enumerate() {
        for second in &bindings[i + 1..] {
            if first.keystrokes() != second.keystrokes()
                || first.action().name() == second.action().name()
            {
                continue;
            }
            let p = first.predicate();
            let q = second.predicate();
            if !(contains(p.as_deref(), q.as_deref()) || contains(q.as_deref(), p.as_deref())) {
                continue;
            }
            let clash = Clash {
                keys: keys_text(first),
                first: (context_text(first), first.action().name()),
                second: (context_text(second), second.action().name()),
            };
            let excepted = EXCEPTIONS.iter().any(|exception| {
                exception.keys == clash.keys
                    && ((exception.a == clash.first.1 && exception.b == clash.second.1)
                        || (exception.a == clash.second.1 && exception.b == clash.first.1))
            });
            if !excepted {
                found.push(clash);
            }
        }
    }
    found
}

/// Keys bound both on the whole window and in a context inside it: the
/// inner binding wins while focus is inside, the window's elsewhere. Not a
/// conflict, but the table names them so nobody is surprised.
pub fn shadows(bindings: &[KeyBinding]) -> Vec<(String, &'static str, String, &'static str)> {
    let mut found = Vec::new();
    for outer in bindings
        .iter()
        .filter(|binding| context_text(binding) == WINDOW_CONTEXT)
    {
        for inner in bindings.iter().filter(|binding| {
            context_text(binding) != WINDOW_CONTEXT
                && binding.keystrokes() == outer.keystrokes()
                && binding.action().name() != outer.action().name()
        }) {
            found.push((
                keys_text(outer),
                outer.action().name(),
                context_text(inner),
                inner.action().name(),
            ));
        }
    }
    found
}

/// The heading of a context in the language of `strings`.
pub fn context_name(strings: &Strings, context: &str) -> String {
    strings
        .palette
        .contexts
        .iter()
        .find(|(id, _)| *id == context)
        .map_or_else(|| context.to_owned(), |(_, name)| (*name).to_owned())
}

/// `docs/KEYS.md`, in Russian, made from `bindings`.
pub fn markdown(strings: &Strings, bindings: &[KeyBinding]) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    out.push_str(HEADER);
    let rows = rows(bindings);
    let mut current: Option<&str> = None;
    for row in &rows {
        if current != Some(row.context.as_str()) {
            current = Some(row.context.as_str());
            let _ = write!(
                out,
                "\n## {} (`{}`)\n\n| Клавиши | Действие | Имя действия |\n|---|---|---|\n",
                context_name(strings, &row.context),
                row.context
            );
        }
        let (title, _) = super::text_of(strings, row.action);
        let mark = if row.altgr { " ²" } else { "" };
        let palette = if super::spec_of(row.action).is_some() {
            " ¹"
        } else {
            ""
        };
        let _ = writeln!(
            out,
            "| `{}` | {title}{palette}{mark} | `{}` |",
            row.keys, row.action
        );
    }
    out.push_str(NOTES);
    out.push_str(TERMINAL_NOTES);
    for action in crate::terminal::keys::WINDOW_ACTIONS_IN_TERMINAL {
        let keys: Vec<String> = bindings
            .iter()
            .filter(|binding| binding.action().name() == action)
            .map(|binding| format!("`{}`", keys_text(binding)))
            .collect();
        let (title, _) = super::text_of(strings, action);
        let _ = writeln!(out, "| {} | {title} | `{action}` |", keys.join(", "));
    }
    out.push_str("\n## Перекрытия: окно и область внутри\n\n");
    out.push_str(SHADOWS_INTRO);
    out.push_str("| Клавиши | На всём окне | Внутри | Там побеждает |\n|---|---|---|---|\n");
    for (keys, outer, context, inner) in shadows(bindings) {
        let _ = writeln!(
            out,
            "| `{keys}` | `{outer}` | {} (`{context}`) | `{inner}` |",
            context_name(strings, &context)
        );
    }
    out.push_str("\n## Конфликты\n\n");
    let clashes = clashes(bindings);
    if clashes.is_empty() && EXCEPTIONS.is_empty() {
        out.push_str(
            "Детектор (`commands::keymap::clashes`, `is_superset` контекстов) конфликтов не находит, \
             исключений нет.\n",
        );
    }
    for clash in &clashes {
        let _ = writeln!(
            out,
            "- `{}`: `{}` в `{}` и `{}` в `{}`",
            clash.keys, clash.first.1, clash.first.0, clash.second.1, clash.second.0
        );
    }
    for exception in EXCEPTIONS {
        let _ = writeln!(
            out,
            "- исключение `{}`: `{}` и `{}` — {}",
            exception.keys, exception.a, exception.b, exception.reason
        );
    }
    out.push_str(RESOLVED);
    out
}

const HEADER: &str = "# Клавиши Navak

Файл порождается из карты привязок окна (`navak_app::commands::keymap::all_bindings`) тестом
`commands::tests::keys_md_is_current`; руками его не правят. После новой привязки:
`NAVAK_UPDATE_KEYS=1 cargo test -p navak-app --lib keys_md_is_current`. Те же данные показывает экран
«Клавиши» (`Ctrl+/`).

¹ — команда есть в палитре (`Ctrl+K`). ² — `Ctrl+Alt+…`: на раскладках с AltGr (правый `Alt` = `Ctrl+Alt`)
в текстовом поле такое сочетание печатает символ, а не срабатывает; второй путь — палитра, у каждой такой
привязки он есть (проверяет тест `every_ctrl_alt_binding_is_in_the_palette`).

Привязки поля ввода из библиотеки (`gpui_kit::init`: `Ctrl+A`, `Ctrl+Z`, `Ctrl+Alt+↑↓` и др.) здесь не
перечислены: они существуют только в запущенном приложении.
";

const NOTES: &str = "
## Обход окна клавишами

`F6` — следующая область, `Shift+F6` — предыдущая: панель сессий → лента → поле ввода → правая панель
(если открыта) → строка состояния → панель сессий. Поле пропускается, когда сессия не открыта. В каждой
области фокус виден; `Esc` из ленты, поиска, переименования, правой панели, палитры и экрана клавиш
возвращает фокус, ловушек нет.
";

const TERMINAL_NOTES: &str = "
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
";

const SHADOWS_INTRO: &str = "Сочетание привязано на всём окне (`NavakWindow`) и в области внутри него. Пока фокус в этой
области, срабатывает её привязка (более глубокий контекст), иначе — оконная. Так задумано: стрелки окна
двигают выбор в панели сессий, когда фокус нигде.

";

const RESOLVED: &str = "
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
";
