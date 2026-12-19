//! The owner's Telegram settings: a masked token field, service switch and local pairing.

use std::time::Duration;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Escape, Input, InputEvent, InputState};
use gpui_kit::component::{Disableable as _, Icon, IconName, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, AppContext as _, ClipboardItem, Context, Entity, EventEmitter,
    InteractiveElement as _, IntoElement, KeyBinding, NoAction, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, Subscription, Task, Window, div,
};
use navak_core::provider::{Compat, ProviderId, ProviderKind};
use navak_ipc::{
    ProviderInfo, SecretValue, TelegramPairing, TelegramSettings, TelegramStatus,
    TelegramVoiceRoute,
};

use super::section::{Section, SectionCx, group, row_button, segment, switch};
use super::strings::SettingsStrings;
use super::{SettingsBack, SettingsDown, SettingsView};
use crate::engine::{ActionError, Command, PanelOp, PanelReply, PanelRequest, RequestId};
use crate::theme::{TextRoleStyle as _, px_rems};
use crate::ui::ButtonKind;
use crate::window::MainWindow;

const TOKEN_FIELD: &str = "TelegramTokenField";
const VOICE_FIELD: &str = "TelegramVoiceModelField";

pub(super) fn bindings() -> Vec<KeyBinding> {
    [TOKEN_FIELD, VOICE_FIELD]
        .into_iter()
        .flat_map(|field| {
            [
                KeyBinding::new("tab", SettingsDown, Some(field)),
                KeyBinding::new("shift-tab", SettingsBack, Some(field)),
            ]
        })
        .collect()
}

/// Let the text input handle editing keys while the enclosing settings screen has focus.
pub(super) fn bind_editing_keys(cx: &mut App) {
    for field in [TOKEN_FIELD, VOICE_FIELD] {
        cx.bind_keys(
            ["space", "enter", "up", "down", "left", "right"]
                .map(|key| KeyBinding::new(key, NoAction, Some(field))),
        );
    }
}

pub(crate) const REQUESTS: u64 =
    (crate::resources::COMPAT_REQUESTS + crate::side_panel::cards::CARDS_REQUESTS) / 2;
pub(crate) fn owns(id: RequestId) -> bool {
    (REQUESTS..super::devices::REQUESTS).contains(&id.0)
}

/// Localized row and action labels.
#[derive(Debug)]
pub struct Labels {
    hint: &'static str,
    token: &'static str,
    token_saved: &'static str,
    edit_token: &'static str,
    save: &'static str,
    bot: &'static str,
    disable_hint: &'static str,
    code: &'static str,
    new_code: &'static str,
    pairing: &'static str,
    copy: &'static str,
    confirm: &'static str,
    reject: &'static str,
    unlink: &'static str,
    offline: &'static str,
    failed: &'static str,
    candidate: &'static str,
    linked: &'static str,
    ignored: &'static str,
    help: &'static str,
    instructions: &'static str,
    voice: &'static str,
    configure: &'static str,
    provider: &'static str,
    destination: &'static str,
    model: &'static str,
    enable_voice: &'static str,
    disable_voice: &'static str,
    cancel: &'static str,
    no_provider: &'static str,
    voice_failed: &'static str,
}
pub(super) const EN: Labels = Labels {
    hint: "Connect a private chat to Navak.",
    token: "Bot token",
    token_saved: "Saved",
    edit_token: "Change bot token",
    save: "Save",
    bot: "Bot",
    disable_hint: "Turning off the bot also clears the account link.",
    code: "Get pairing code",
    new_code: "New code",
    pairing: "Pairing",
    copy: "Copy link",
    confirm: "Link account",
    reject: "Not me",
    unlink: "Unlink",
    offline: "Offline",
    failed: "The engine could not complete the request.",
    candidate: "Account requesting access",
    linked: "Linked account",
    ignored: "Untrusted updates",
    help: "Connection help",
    voice: "Voice messages",
    configure: "Configure",
    provider: "Provider",
    destination: "Audio destination",
    model: "Transcription model",
    enable_voice: "Enable",
    disable_voice: "Turn off",
    cancel: "Cancel",
    no_provider: "Add an OpenAI-compatible provider with an API key in Providers. Use HTTPS or a local loopback address.",
    voice_failed: "Could not enable or update voice messages. Check the private chat and provider.",
    instructions: "Get a bot token from @BotFather and save it here. Open the pairing link or send the code to your bot in a private chat. Check the account before linking it. To replace the token, use /revoke in @BotFather.",
};
pub(super) const RU: Labels = Labels {
    hint: "Подключите личный чат к Navak.",
    token: "Токен бота",
    token_saved: "Сохранён",
    edit_token: "Изменить токен бота",
    save: "Сохранить",
    bot: "Бот",
    disable_hint: "При выключении бота привязка аккаунта сбрасывается.",
    code: "Получить код",
    new_code: "Новый код",
    pairing: "Привязка",
    copy: "Скопировать ссылку",
    confirm: "Привязать аккаунт",
    reject: "Не я",
    unlink: "Отвязать",
    offline: "Нет соединения",
    failed: "Движок не смог выполнить запрос.",
    candidate: "Запрос на привязку",
    linked: "Привязанный аккаунт",
    ignored: "Попытки посторонних",
    help: "Помощь с подключением",
    voice: "Голосовые",
    configure: "Настроить",
    provider: "Провайдер",
    destination: "Куда отправляются записи",
    model: "Модель распознавания",
    enable_voice: "Включить",
    disable_voice: "Выключить",
    cancel: "Отмена",
    no_provider: "Добавьте OpenAI-совместимого провайдера с API-ключом в разделе «Провайдеры». Подойдёт HTTPS или адрес на этом компьютере.",
    voice_failed: "Не удалось изменить настройки голосовых. Проверьте личный чат и провайдера.",
    instructions: "Получите токен в @BotFather и сохраните его здесь. Откройте ссылку привязки или отправьте код боту в личном чате. Проверьте аккаунт перед привязкой. Чтобы заменить токен, используйте /revoke в @BotFather.",
};

#[derive(Clone, Debug, PartialEq, Eq)]
enum Action {
    EditToken,
    Field,
    Save,
    CancelToken,
    Enable,
    Disable,
    Code,
    Copy,
    Confirm(i64),
    Reject(i64),
    Unlink(i64),
    VoiceOpen(VoiceLink),
    VoicePick(RequestId, usize),
    VoiceModel(VoiceLink),
    VoiceSave(VoiceLink, RequestId, usize),
    VoiceClose(VoiceLink),
    VoiceOff(VoiceLink),
    Help,
}

#[derive(Clone, PartialEq, Eq)]
struct VoiceTarget {
    provider: ProviderId,
    revision: u64,
    key_version: String,
    base_url: String,
}

impl VoiceTarget {
    fn from_info(info: ProviderInfo) -> Option<(String, Self)> {
        if info.kind != ProviderKind::Custom
            || info.compat != Some(Compat::OpenAiResponses)
            || !info.has_key
            || info.revision == 0
        {
            return None;
        }
        let key_version = info
            .key_version
            .filter(|version| !version.trim().is_empty())?;
        let base_url = info.base_url?;
        navak_ipc::protocol::providers::refuse_secret_in_address(&base_url).ok()?;
        if !(base_url.starts_with("https://")
            || base_url
                .strip_prefix("http://")
                .is_some_and(crate::providers::is_this_computer))
        {
            return None;
        }
        Some((
            info.name,
            Self {
                provider: info.id,
                revision: info.revision,
                key_version,
                base_url,
            },
        ))
    }

    fn route(&self, model: &str) -> Option<TelegramVoiceRoute> {
        let model = model.trim();
        (!model.is_empty()).then(|| TelegramVoiceRoute {
            provider: self.provider.clone(),
            revision: self.revision,
            key_version: self.key_version.clone(),
            base_url: self.base_url.clone(),
            model: model.to_owned(),
        })
    }
}

struct VoiceDraft {
    link: VoiceLink,
    list: RequestId,
    targets: Vec<(String, VoiceTarget)>,
    selected: Option<VoiceTarget>,
    loading: bool,
    failed: bool,
}

impl VoiceDraft {
    fn selected_index(&self) -> Option<usize> {
        self.targets
            .iter()
            .position(|(_, target)| self.selected.as_ref() == Some(target))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct VoiceLink {
    user: i64,
    id: String,
}

fn voice_link(status: Option<&TelegramStatus>) -> Option<VoiceLink> {
    let status = status.filter(|s| s.running)?;
    let TelegramPairing::Linked { user_id } = status.pairing else {
        return None;
    };
    let id = status
        .voice_link
        .as_ref()
        .filter(|id| !id.trim().is_empty())?;
    Some(VoiceLink {
        user: user_id,
        id: id.clone(),
    })
}

fn token_actions(has_token: Option<bool>, replacing: bool, value: &str) -> Vec<Action> {
    match has_token {
        None => Vec::new(),
        Some(true) if !replacing => vec![Action::EditToken],
        Some(stored) => {
            let mut actions = vec![Action::Field];
            if !value.trim().is_empty() {
                actions.push(Action::Save);
            }
            if stored {
                actions.push(Action::CancelToken);
            }
            actions
        }
    }
}

fn service_actions(
    status: Option<&TelegramStatus>,
    draft: Option<&VoiceDraft>,
    has_model: bool,
) -> Vec<Action> {
    let mut actions = Vec::new();
    if let Some(status) = status {
        if status.enabled {
            actions.push(Action::Disable);
        } else if status.has_token {
            actions.push(Action::Enable);
        }
        if status.running {
            match status.pairing {
                TelegramPairing::Unlinked | TelegramPairing::Waiting => {
                    actions.push(Action::Code);
                    if status.code.is_some() && status.link.is_some() {
                        actions.push(Action::Copy);
                    }
                }
                TelegramPairing::Candidate { user_id, .. } => {
                    actions.extend([Action::Confirm(user_id), Action::Reject(user_id)])
                }
                TelegramPairing::Linked { user_id } => actions.push(Action::Unlink(user_id)),
            }
        }
        if let Some(link) = voice_link(Some(status)) {
            if let Some(draft) = draft.filter(|d| d.link == link) {
                actions.extend((0..draft.targets.len()).map(|i| Action::VoicePick(draft.list, i)));
                if !draft.targets.is_empty() {
                    actions.push(Action::VoiceModel(link.clone()));
                    if let Some(i) = draft.selected_index().filter(|_| has_model) {
                        actions.push(Action::VoiceSave(link.clone(), draft.list, i));
                    }
                }
                actions.push(Action::VoiceClose(link.clone()));
            } else {
                actions.push(Action::VoiceOpen(link.clone()));
            }
            if status.voice.is_some() {
                actions.push(Action::VoiceOff(link));
            }
        }
    }
    actions.push(Action::Help);
    actions
}

/// Current status and the masked input of this window, updated by its bridge.
pub struct Page {
    input: Entity<InputState>,
    replacing_token: bool,
    model: Entity<InputState>,
    draft: Option<VoiceDraft>,
    writing_voice: bool,
    voice_failed: Option<VoiceLink>,
    status: Option<TelegramStatus>,
    pending: Option<RequestId>,
    reading: bool,
    seq: u64,
    failed: bool,
    visible: bool,
    help: bool,
}

impl EventEmitter<PanelRequest> for Page {}

impl Page {
    /// Prepares the offscreen stand-in's unsaved consent form through its usual controls.
    fn prepare_voice_shot(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<usize> {
        let status = self.status.as_ref()?;
        let link = voice_link(Some(status))?;
        if link.id != "settings-voice-fixture" || status.voice.is_some() {
            return None;
        }
        let Some(draft) = self.draft.as_ref() else {
            self.activate(Action::VoiceOpen(link), window, cx);
            return None;
        };
        let i = draft.targets.iter().position(|(_, t)| {
            t.provider.as_str() == "p-speech-studio"
                && t.base_url == "https://speech.example.test/v1"
        })?;
        let list = draft.list;
        self.activate(Action::VoicePick(list, i), window, cx);
        self.model
            .update(cx, |input, cx| input.set_value("whisper-1", window, cx));
        let consent = Action::VoiceSave(link, list, i);
        self.actions(cx).iter().position(|a| a == &consent)
    }

    fn actions(&self, cx: &App) -> Vec<Action> {
        let mut actions = token_actions(
            self.status.as_ref().map(|s| s.has_token),
            self.replacing_token,
            &self.input.read(cx).value(),
        );
        actions.extend(service_actions(
            self.status.as_ref(),
            self.draft.as_ref(),
            !self.model.read(cx).value().trim().is_empty(),
        ));
        actions
    }

    fn clear_token_draft(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.replacing_token = false;
        self.input
            .update(cx, |input, cx| input.set_value("", window, cx));
    }

    fn request_id(&mut self) -> RequestId {
        self.seq += 1;
        RequestId(REQUESTS + self.seq)
    }

    fn writing(&self) -> bool {
        self.pending.is_some() && !self.reading
    }

    fn load_voice_providers(&mut self, cx: &mut Context<Self>) {
        let request = self.request_id();
        if let Some(draft) = self.draft.as_mut() {
            draft.list = request;
            draft.targets.clear();
            draft.loading = true;
            draft.failed = false;
            cx.emit(PanelRequest {
                request,
                op: PanelOp::ProvidersList,
            });
            cx.notify();
        }
    }

    pub(crate) fn providers_changed(&mut self, event: &navak_ipc::Event, cx: &mut Context<Self>) {
        if self.visible
            && self.draft.is_some()
            && matches!(
                event,
                navak_ipc::Event::ProvidersChanged { .. }
                    | navak_ipc::Event::ProvidersRemoved { .. }
            )
        {
            self.load_voice_providers(cx);
        }
    }

    fn ask(&mut self, action: TelegramSettings, cx: &mut Context<Self>) {
        let read = action == TelegramSettings::Status;
        if self.pending.is_some() && (read || !self.reading) {
            return;
        }
        let request = self.request_id();
        self.writing_voice = matches!(action, TelegramSettings::SetVoice { .. });
        self.pending = Some(request);
        self.reading = read;
        self.failed = false;
        cx.emit(PanelRequest {
            request,
            op: PanelOp::Telegram(action),
        });
        cx.notify();
    }

    pub(crate) fn answer(
        &mut self,
        request: RequestId,
        result: Result<PanelReply, ActionError>,
        cx: &mut Context<Self>,
    ) {
        if let Some(draft) = self
            .draft
            .as_mut()
            .filter(|d| d.list == request && d.loading)
        {
            draft.loading = false;
            match result {
                Ok(PanelReply::Providers(list)) => {
                    draft.targets = list
                        .providers
                        .into_iter()
                        .filter_map(VoiceTarget::from_info)
                        .collect();
                    if draft.selected_index().is_none() {
                        draft.selected = None;
                    }
                }
                _ => draft.failed = true,
            }
            cx.notify();
            return;
        }
        if self.pending != Some(request) {
            return;
        }
        self.pending = None;
        let voice = std::mem::take(&mut self.writing_voice);
        if let Ok(PanelReply::Telegram(status)) = result {
            let mut status = *status;
            if !self.visible {
                status.code = None;
                status.link = None;
            } else if status.pairing == TelegramPairing::Waiting
                && status.code.is_none()
                && let Some(old) = &mut self.status
            {
                status.code = old.code.take();
                status.link = old.link.take();
            }
            if voice
                || self
                    .draft
                    .as_ref()
                    .is_some_and(|d| Some(&d.link) != voice_link(Some(&status)).as_ref())
            {
                self.draft = None;
            }
            if voice || self.voice_failed != voice_link(Some(&status)) {
                self.voice_failed = None;
            }
            self.status = Some(status);
        } else if voice {
            self.voice_failed = voice_link(self.status.as_ref());
            self.status = None;
            self.ask(TelegramSettings::Status, cx);
            if let Some(draft) = self.draft.as_mut() {
                draft.selected = None;
                self.load_voice_providers(cx);
            }
        } else {
            self.failed = true;
            self.status = None;
        }
        cx.notify();
    }

    fn activate(&mut self, action: Action, window: &mut Window, cx: &mut Context<Self>) {
        if self.writing() && action != Action::CancelToken {
            return;
        }
        let action = match action {
            Action::EditToken => {
                self.clear_token_draft(window, cx);
                self.replacing_token = true;
                self.input.update(cx, |input, cx| input.focus(window, cx));
                cx.notify();
                return;
            }
            Action::CancelToken => {
                self.clear_token_draft(window, cx);
                cx.notify();
                return;
            }
            Action::Help => {
                self.help = !self.help;
                cx.notify();
                return;
            }
            Action::Field => {
                self.input.update(cx, |input, cx| input.focus(window, cx));
                return;
            }
            Action::Copy => {
                if let Some(link) = self.status.as_ref().and_then(|s| s.link.as_ref()) {
                    cx.write_to_clipboard(ClipboardItem::new_string(link.expose().to_owned()));
                }
                return;
            }
            Action::Save => {
                let token = self.input.read(cx).value().to_string();
                if token.trim().is_empty() {
                    return;
                }
                self.clear_token_draft(window, cx);
                TelegramSettings::SetToken {
                    token: SecretValue::new(token),
                }
            }
            Action::Enable => TelegramSettings::SetEnabled { enabled: true },
            Action::Disable => TelegramSettings::SetEnabled { enabled: false },
            Action::Code => TelegramSettings::IssueCode,
            Action::Confirm(user_id) => TelegramSettings::Confirm { user_id },
            Action::Reject(_) => TelegramSettings::Reject,
            Action::Unlink(_) => TelegramSettings::Unlink,
            Action::VoiceOpen(link) if voice_link(self.status.as_ref()).as_ref() == Some(&link) => {
                let route = self.status.as_ref().and_then(|s| s.voice.as_ref());
                let model = route.map_or("", |r| r.model.as_str());
                self.model.update(cx, |input, cx| {
                    input.set_value(model.to_owned(), window, cx)
                });
                self.draft = Some(VoiceDraft {
                    link,
                    list: RequestId(0),
                    targets: Vec::new(),
                    selected: route.map(|r| VoiceTarget {
                        provider: r.provider.clone(),
                        revision: r.revision,
                        key_version: r.key_version.clone(),
                        base_url: r.base_url.clone(),
                    }),
                    loading: true,
                    failed: false,
                });
                self.voice_failed = None;
                self.load_voice_providers(cx);
                return;
            }
            Action::VoicePick(list, i) => {
                if let Some(d) = self.draft.as_mut().filter(|d| {
                    d.list == list && Some(&d.link) == voice_link(self.status.as_ref()).as_ref()
                }) && let Some((_, target)) = d.targets.get(i)
                {
                    d.selected = Some(target.clone());
                    cx.notify();
                }
                return;
            }
            Action::VoiceModel(link)
                if voice_link(self.status.as_ref()).as_ref() == Some(&link) =>
            {
                self.model.update(cx, |input, cx| input.focus(window, cx));
                return;
            }
            Action::VoiceSave(link, list, i) => {
                let Some(d) = self.draft.as_ref().filter(|d| {
                    d.list == list
                        && d.selected_index() == Some(i)
                        && d.link == link
                        && Some(&link) == voice_link(self.status.as_ref()).as_ref()
                }) else {
                    return;
                };
                let Some(route) = d.targets[i].1.route(&self.model.read(cx).value()) else {
                    return;
                };
                TelegramSettings::SetVoice {
                    user_id: link.user,
                    link_id: link.id,
                    route: Some(route),
                }
            }
            Action::VoiceClose(link)
                if voice_link(self.status.as_ref()).as_ref() == Some(&link) =>
            {
                self.draft = None;
                self.voice_failed = None;
                cx.notify();
                return;
            }
            Action::VoiceOff(link) if voice_link(self.status.as_ref()).as_ref() == Some(&link) => {
                TelegramSettings::SetVoice {
                    user_id: link.user,
                    link_id: link.id,
                    route: None,
                }
            }
            Action::VoiceOpen(_)
            | Action::VoiceClose(_)
            | Action::VoiceModel(_)
            | Action::VoiceOff(_) => return,
        };
        self.ask(action, cx);
    }
}

pub(crate) fn attach(
    window: &mut Window,
    cx: &mut Context<MainWindow>,
) -> (Entity<Page>, Subscription) {
    let page = cx.new(|cx| {
        let input = cx.new(|cx| InputState::new(window, cx).masked(true));
        let model = cx.new(|cx| InputState::new(window, cx).placeholder("whisper-1"));
        cx.subscribe(&model, |_: &mut Page, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        })
        .detach();
        Page {
            input,
            replacing_token: false,
            model,
            draft: None,
            writing_voice: false,
            voice_failed: None,
            status: None,
            pending: None,
            reading: false,
            seq: 0,
            failed: false,
            visible: false,
            help: false,
        }
    });
    let subscription = cx.subscribe(&page, |this, page, request: &PanelRequest, cx| {
        if !this.send_command(Command::Panel(request.clone())) {
            let id = request.request;
            cx.defer(move |cx| {
                page.update(cx, |page, cx| {
                    page.answer(id, Err(ActionError::Unavailable), cx)
                })
            });
        }
    });
    (page, subscription)
}

pub(super) struct TelegramSection {
    page: Entity<Page>,
    watch: Option<Subscription>,
    token_keys: Option<Subscription>,
    poll: Option<Task<()>>,
}
impl TelegramSection {
    pub(super) fn new(page: Entity<Page>) -> Self {
        Self {
            page,
            watch: None,
            token_keys: None,
            poll: None,
        }
    }
}

impl Section for TelegramSection {
    fn id(&self) -> &'static str {
        "telegram"
    }
    fn icon(&self) -> Icon {
        Icon::new(gpui_kit::assets::IconName::Send)
    }
    fn title(&self, _: &SettingsStrings) -> &'static str {
        "Telegram"
    }
    fn hint(&self, s: &SettingsStrings) -> &'static str {
        s.telegram.hint
    }
    fn options(&self, cx: &App) -> usize {
        self.page.read(cx).actions(cx).len()
    }
    fn activate(&mut self, index: usize, window: &mut Window, cx: &mut Context<SettingsView>) {
        let page = self.page.read(cx);
        let Some(action) = page.actions(cx).get(index).cloned() else {
            return;
        };
        if action == Action::CancelToken || (action == Action::Save && !page.writing()) {
            let page = self.page.clone();
            cx.defer_in(window, move |settings, window, cx| {
                if page.read(cx).visible {
                    settings.focus.focus(window, cx);
                    settings.cursor.point(0, settings.options(cx));
                    cx.notify();
                }
            });
        }
        self.page
            .update(cx, |page, cx| page.activate(action, window, cx));
    }
    fn shown(&mut self, window: &mut Window, cx: &mut Context<SettingsView>) {
        let page = self.page.clone();
        let input = page.read(cx).input.clone();
        self.token_keys = Some(cx.subscribe_in(
            &input,
            window,
            move |settings, _, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                } else if matches!(event, InputEvent::PressEnter { .. })
                    && let Some(i) = page
                        .read(cx)
                        .actions(cx)
                        .iter()
                        .position(|a| *a == Action::Save)
                {
                    settings.activate_option(i, window, cx);
                }
            },
        ));
        let scene = (std::env::var("NAVAK_TEST_OFFSCREEN").as_deref() == Ok("1"))
            .then(|| std::env::var("NAVAK_TEST_TELEGRAM_SCENE").ok())
            .flatten();
        self.watch = Some(match scene.as_deref() {
            Some("candidate") => {
                let mut ready = false;
                cx.observe(&self.page, move |_, page, cx| {
                    if !ready
                        && matches!(
                            page.read(cx).status.as_ref().map(|s| &s.pairing),
                            Some(TelegramPairing::Candidate { user_id: 10001, .. })
                        )
                    {
                        ready = true;
                        println!("TELEGRAM candidate ready");
                    }
                    cx.notify();
                })
            }
            Some("voice") => {
                let mut ready = false;
                cx.observe_in(&self.page, window, move |settings, page, window, cx| {
                    if !ready
                        && let Some(index) =
                            page.update(cx, |page, cx| page.prepare_voice_shot(window, cx))
                    {
                        ready = true;
                        settings
                            .cursor
                            .point(index, page.read(cx).actions(cx).len());
                        settings.scroll.scroll_to_bottom();
                        println!("TELEGRAM voice-form ready");
                    }
                    cx.notify();
                })
            }
            _ => cx.observe(&self.page, |_, _, cx| cx.notify()),
        });
        self.page.update(cx, |page, cx| {
            page.visible = true;
            page.ask(TelegramSettings::Status, cx);
        });
        let page = self.page.downgrade();
        self.poll = Some(cx.spawn(async move |_, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(2)).await;
                if page
                    .update(cx, |page, cx| {
                        if page.visible && page.status.as_ref().is_none_or(|s| s.enabled) {
                            page.ask(TelegramSettings::Status, cx);
                        }
                    })
                    .is_err()
                {
                    break;
                }
            }
        }));
    }
    fn hidden(&mut self, window: &mut Window, cx: &mut Context<SettingsView>) {
        self.watch = None;
        self.token_keys = None;
        self.poll = None;
        self.page.update(cx, |page, cx| {
            page.visible = false;
            page.help = false;
            page.draft = None;
            page.voice_failed = None;
            page.status = None;
            page.clear_token_draft(window, cx);
        });
    }
    fn render(
        &mut self,
        scx: &SectionCx,
        _: &mut Window,
        cx: &mut Context<SettingsView>,
    ) -> AnyElement {
        let page = self.page.read(cx);
        let status = page.status.as_ref();
        let s = &scx.strings.settings.telegram;
        let t = scx.tokens;
        let options = page.actions(cx);
        let index = |action: &Action| options.iter().position(|a| a == action);
        let click = |i: usize, action| {
            let page = self.page.clone();
            cx.listener(move |this, _: &gpui_kit::ClickEvent, window, cx| {
                // A poll may replace the account after this control was drawn.
                if page.read(cx).actions(cx).get(i) == Some(&action) {
                    this.activate_option(i, window, cx);
                }
            })
        };
        let button = |action, label: &'static str, kind| {
            index(&action).map(|i| {
                row_button(t, ("telegram-action", i), kind, label, scx.focused(i))
                    .on_click(click(i, action))
            })
        };
        let cell = || {
            v_flex()
                .w_full()
                .min_w_0()
                .gap(px_rems(6))
                .px(px_rems(12))
                .py(px_rems(8))
        };
        let line = || {
            h_flex()
                .w_full()
                .min_w_0()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px_rems(6))
        };
        let label = |text: &'static str| {
            div()
                .text_role(t.font.strong)
                .text_color(t.text.primary)
                .child(text)
        };
        let mut token = cell();
        if let Some(i) = index(&Action::Field) {
            let cancel_page = self.page.clone();
            let field = div()
                .key_context(TOKEN_FIELD)
                .flex_1()
                .min_w_0()
                .rounded(t.radius.md)
                .when(scx.focused(i), |b| {
                    b.border_1().border_color(t.border.focus)
                })
                .child(Input::new(&page.input).disabled(page.writing()))
                .on_action(cx.listener(move |this, _: &SettingsDown, window, cx| {
                    this.focus.focus(window, cx);
                    this.cursor.point(i + 1, this.options(cx));
                    cx.notify();
                }))
                .on_action(cx.listener(|this, _: &SettingsBack, window, cx| {
                    this.focus.focus(window, cx);
                    this.cursor.leave();
                    cx.notify();
                }))
                .on_action(cx.listener(move |this, _: &Escape, window, cx| {
                    let options = cancel_page.read(cx).actions(cx);
                    if let Some(i) = options.iter().position(|a| *a == Action::CancelToken) {
                        this.activate_option(i, window, cx);
                    } else {
                        this.close(window, cx);
                    }
                }));
            let save = index(&Action::Save);
            token = token.child(label(s.token)).child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .gap(px_rems(8))
                    .items_center()
                    .child(field)
                    .child(
                        div()
                            .rounded(t.radius.md)
                            .when(save.is_some_and(|i| scx.focused(i)), |b| {
                                b.border_1().border_color(t.border.focus)
                            })
                            .child(
                                Button::new("telegram-save-token")
                                    .small()
                                    .outline()
                                    .label(s.save)
                                    .disabled(save.is_none() || page.writing())
                                    .when_some(save, |b, i| b.on_click(click(i, Action::Save))),
                            ),
                    )
                    .children(button(Action::CancelToken, s.cancel, ButtonKind::Ghost)),
            );
        } else {
            let edit = index(&Action::EditToken);
            token = token.child(
                line().child(label(s.token)).child(
                    h_flex()
                        .gap(px_rems(6))
                        .items_center()
                        .text_role(t.font.body)
                        .text_color(t.text.secondary)
                        .child(if edit.is_some() {
                            s.token_saved
                        } else if page.failed {
                            s.offline
                        } else {
                            scx.strings.settings.reading
                        })
                        .children(edit.map(|i| {
                            div()
                                .rounded(t.radius.icon)
                                .when(scx.focused(i), |b| {
                                    b.border_1().border_color(t.border.focus)
                                })
                                .child(
                                    Button::new("telegram-edit-token")
                                        .ghost()
                                        .small()
                                        .icon(gpui_kit::assets::IconName::SquarePen)
                                        .disabled(page.writing())
                                        .accessibility_label(s.edit_token)
                                        .tooltip(s.edit_token)
                                        .on_click(click(i, Action::EditToken)),
                                )
                        })),
                ),
            );
        }
        let mut rows = vec![token.into_any_element()];
        if let Some(state) = status {
            let toggle = if state.enabled {
                Action::Disable
            } else {
                Action::Enable
            };
            let i = index(&toggle);
            let words = if state.enabled && !state.running {
                s.offline
            } else if state.enabled {
                scx.strings.settings.on
            } else {
                scx.strings.settings.off
            };
            let control = switch(
                t,
                "telegram-switch",
                state.enabled,
                words,
                i.is_some(),
                i.is_some_and(|i| scx.focused(i)),
            )
            .when_some(i, |control, i| control.on_click(click(i, toggle)));
            rows.push(
                cell()
                    .child(line().child(label(s.bot)).child(control))
                    .when(
                        state.enabled
                            && (!state.running
                                || matches!(state.pairing, TelegramPairing::Linked { .. })),
                        |cell| {
                            cell.child(
                                div()
                                    .text_role(t.font.caption)
                                    .text_color(t.text.secondary)
                                    .child(s.disable_hint),
                            )
                        },
                    )
                    .into_any_element(),
            );
        }
        if let Some(state) = status.filter(|state| state.running) {
            let pairing = match &state.pairing {
                TelegramPairing::Waiting | TelegramPairing::Unlinked => {
                    let mut pairing = line();
                    if let Some(code) = &state.code {
                        pairing = pairing.children(button(
                            Action::Code,
                            s.new_code,
                            ButtonKind::Secondary,
                        ));
                        let code = div()
                            .text_role(t.font.code)
                            .text_color(t.text.primary)
                            .bg(t.surface.well)
                            .rounded(t.radius.md)
                            .px(px_rems(8))
                            .py(px_rems(3))
                            .child(code.expose().to_owned());
                        pairing.child(
                            h_flex()
                                .items_center()
                                .gap(px_rems(4))
                                .child(code)
                                .children(index(&Action::Copy).map(|i| {
                                    div()
                                        .rounded(t.radius.icon)
                                        .when(scx.focused(i), |b| {
                                            b.border_1().border_color(t.border.focus)
                                        })
                                        .child(
                                            Button::new(("telegram-action", i))
                                                .ghost()
                                                .small()
                                                .icon(IconName::Copy)
                                                .accessibility_label(s.copy)
                                                .tooltip(s.copy)
                                                .on_click(click(i, Action::Copy)),
                                        )
                                })),
                        )
                    } else {
                        pairing.child(label(s.pairing)).children(button(
                            Action::Code,
                            s.code,
                            ButtonKind::Secondary,
                        ))
                    }
                }
                TelegramPairing::Candidate {
                    user_id,
                    name,
                    username,
                } => {
                    let mut identity = crate::requests::display::label(name, 60);
                    if let Some(username) = username {
                        identity.push_str(&format!(
                            " @{}",
                            crate::requests::display::label(username, 36)
                        ));
                    }
                    v_flex()
                        .min_w_0()
                        .gap(px_rems(4))
                        .child(label(s.candidate))
                        .child(
                            div()
                                .text_role(t.font.body)
                                .text_color(t.text.primary)
                                .child(identity),
                        )
                        .child(
                            div()
                                .text_role(t.font.code)
                                .text_color(t.text.secondary)
                                .child(format!("ID {user_id}")),
                        )
                        .child(
                            h_flex()
                                .flex_wrap()
                                .gap(px_rems(6))
                                .children(button(
                                    Action::Confirm(*user_id),
                                    s.confirm,
                                    ButtonKind::Secondary,
                                ))
                                .children(button(
                                    Action::Reject(*user_id),
                                    s.reject,
                                    ButtonKind::Ghost,
                                )),
                        )
                }
                TelegramPairing::Linked { user_id } => line()
                    .child(
                        v_flex().gap(px_rems(2)).child(label(s.linked)).child(
                            div()
                                .text_role(t.font.code)
                                .text_color(t.text.secondary)
                                .child(format!("ID {user_id}")),
                        ),
                    )
                    .children(button(
                        Action::Unlink(*user_id),
                        s.unlink,
                        ButtonKind::Secondary,
                    )),
            };
            rows.push(cell().child(pairing).into_any_element());
        }
        if let Some(link) = voice_link(status) {
            let saved = status.and_then(|s| s.voice.as_ref());
            let mut voice = cell().child(
                line().child(label(s.voice)).child(
                    div()
                        .text_role(t.font.body)
                        .text_color(t.text.secondary)
                        .child(if saved.is_some() {
                            scx.strings.settings.on
                        } else {
                            scx.strings.settings.off
                        }),
                ),
            );
            let note = |text: String| {
                div()
                    .min_w_0()
                    .text_role(t.font.caption)
                    .text_color(t.text.secondary)
                    .child(text)
            };
            if let Some(saved) = saved {
                voice = voice.child(note(format!("{} · {}", saved.base_url, saved.model)));
            }
            if let Some(draft) = page.draft.as_ref().filter(|d| d.link == link) {
                if draft.loading {
                    voice = voice.child(note(scx.strings.settings.reading.into()));
                } else if draft.failed {
                    voice = voice.child(note(s.failed.into()));
                } else if draft.targets.is_empty() {
                    voice = voice.child(note(s.no_provider.into()));
                } else {
                    let mut providers = h_flex().flex_wrap().gap(px_rems(4));
                    for (n, (name, target)) in draft.targets.iter().enumerate() {
                        let action = Action::VoicePick(draft.list, n);
                        if let Some(i) = index(&action) {
                            providers = providers.child(
                                segment(
                                    t,
                                    ("telegram-action", i),
                                    crate::requests::display::label(name, 64),
                                    None,
                                    draft.selected.as_ref() == Some(target),
                                    scx.focused(i),
                                )
                                .on_click(click(i, action)),
                            );
                        }
                    }
                    voice = voice.child(label(s.provider)).child(providers);
                    if let Some(i) = draft.selected_index() {
                        voice = voice.child(note(format!(
                            "{} · {}/audio/transcriptions",
                            s.destination,
                            draft.targets[i].1.base_url.trim_end_matches('/')
                        )));
                    }
                    let field_index = index(&Action::VoiceModel(link.clone()));
                    let field = div()
                        .key_context(VOICE_FIELD)
                        .min_w_0()
                        .rounded(t.radius.md)
                        .when(field_index.is_some_and(|i| scx.focused(i)), |f| {
                            f.border_1().border_color(t.border.focus)
                        })
                        .child(Input::new(&page.model))
                        .on_action(cx.listener(move |this, _: &SettingsDown, window, cx| {
                            this.focus.focus(window, cx);
                            let count = this.options(cx);
                            if let Some(i) = field_index {
                                this.cursor.point(i + 1, count);
                            }
                            cx.notify();
                        }))
                        .on_action(cx.listener(move |this, _: &SettingsBack, window, cx| {
                            this.focus.focus(window, cx);
                            let count = this.options(cx);
                            if let Some(i) = field_index {
                                this.cursor.point(i.saturating_sub(1), count);
                            }
                            cx.notify();
                        }));
                    voice = voice.child(label(s.model)).child(field);
                }
                let save = draft.selected_index().and_then(|i| {
                    button(
                        Action::VoiceSave(link.clone(), draft.list, i),
                        if saved.is_some() {
                            s.save
                        } else {
                            s.enable_voice
                        },
                        ButtonKind::Secondary,
                    )
                });
                voice = voice.child(
                    h_flex()
                        .flex_wrap()
                        .gap(px_rems(6))
                        .children(save)
                        .children(button(
                            Action::VoiceClose(link.clone()),
                            s.cancel,
                            ButtonKind::Ghost,
                        ))
                        .children(button(
                            Action::VoiceOff(link.clone()),
                            s.disable_voice,
                            ButtonKind::Secondary,
                        )),
                );
            } else {
                voice = voice.child(
                    h_flex()
                        .flex_wrap()
                        .gap(px_rems(6))
                        .children(button(
                            Action::VoiceOpen(link.clone()),
                            s.configure,
                            ButtonKind::Secondary,
                        ))
                        .children(button(
                            Action::VoiceOff(link.clone()),
                            s.disable_voice,
                            ButtonKind::Ghost,
                        )),
                );
            }
            if page.voice_failed.as_ref() == Some(&link) {
                voice = voice.child(
                    div()
                        .text_role(t.font.caption)
                        .text_color(t.attention.text)
                        .child(s.voice_failed),
                );
            }
            rows.push(voice.into_any_element());
        }
        v_flex()
            .gap(px_rems(8))
            .child(group(t, rows))
            .children(status.filter(|state| state.ignored > 0).map(|state| {
                div()
                    .text_role(t.font.caption)
                    .text_color(t.text.secondary)
                    .child(format!("{} · {}", s.ignored, state.ignored))
            }))
            .children(page.failed.then(|| {
                div()
                    .text_role(t.font.body)
                    .text_color(t.attention.text)
                    .child(s.failed)
            }))
            .child(
                h_flex().children(button(Action::Help, s.help, ButtonKind::Ghost).map(|b| {
                    b.child(crate::ui::icon(
                        if page.help {
                            IconName::ChevronDown
                        } else {
                            IconName::ChevronRight
                        },
                        14,
                        t.text.secondary,
                    ))
                })),
            )
            .children(page.help.then(|| {
                div()
                    .text_role(t.font.body)
                    .text_color(t.text.secondary)
                    .child(s.instructions)
            }))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_replacement_requires_opening_the_editor_and_entering_a_value() {
        assert!(token_actions(None, false, "").is_empty());
        assert_eq!(token_actions(Some(false), false, ""), [Action::Field]);
        assert_eq!(
            token_actions(Some(false), false, "fixture"),
            [Action::Field, Action::Save]
        );
        assert_eq!(
            token_actions(Some(true), false, "fixture"),
            [Action::EditToken]
        );
        assert_eq!(
            token_actions(Some(true), true, "  "),
            [Action::Field, Action::CancelToken]
        );
        assert_eq!(
            token_actions(Some(true), true, "fixture"),
            [Action::Field, Action::Save, Action::CancelToken]
        );
    }

    #[test]
    fn only_a_waiting_candidate_can_be_explicitly_linked() {
        let mut status = TelegramStatus {
            enabled: true,
            has_token: true,
            running: true,
            ignored: 0,
            pairing: TelegramPairing::Waiting,
            code: None,
            link: None,
            voice_link: None,
            voice: None,
        };
        assert!(!service_actions(Some(&status), None, false).contains(&Action::Confirm(42)));
        status.pairing = TelegramPairing::Candidate {
            user_id: 42,
            name: "test".into(),
            username: None,
        };
        assert!(service_actions(Some(&status), None, false).contains(&Action::Confirm(42)));
        let shown = service_actions(Some(&status), None, false);
        status.pairing = TelegramPairing::Candidate {
            user_id: 7,
            name: "second".into(),
            username: None,
        };
        let refreshed = service_actions(Some(&status), None, false);
        for action in [Action::Confirm(42), Action::Reject(42)] {
            let index = shown.iter().position(|a| a == &action).unwrap();
            assert_ne!(refreshed.get(index), Some(&action));
        }
        status.running = false;
        assert!(!service_actions(Some(&status), None, false).contains(&Action::Confirm(7)));
    }

    #[test]
    fn copy_follows_issue_code_only_when_the_visible_code_has_a_link() {
        let mut status = TelegramStatus {
            enabled: true,
            has_token: true,
            running: true,
            ignored: 0,
            pairing: TelegramPairing::Waiting,
            code: Some(SecretValue::new("EXAMPLE1")),
            link: None,
            voice_link: None,
            voice: None,
        };
        assert!(!service_actions(Some(&status), None, false).contains(&Action::Copy));
        status.link = Some(SecretValue::new("fixture-link"));
        assert_eq!(
            service_actions(Some(&status), None, false),
            [Action::Disable, Action::Code, Action::Copy, Action::Help]
        );
        status.code = None;
        assert!(!service_actions(Some(&status), None, false).contains(&Action::Copy));
    }

    #[test]
    fn voice_targets_require_a_custom_key_and_an_allowed_recording_destination() {
        let info: ProviderInfo = serde_json::from_value(serde_json::json!({
            "id": "p-fixture", "name": "Fixture", "kind": "custom", "runtime": "codex",
            "compat": "openai_responses", "base_url": "https://speech.example.test/v1", "has_key": true,
            "key_version": "0000000000000017",
            "state": {"status": "connected"}, "revision": 3, "default_model": "chat-only"
        })).unwrap();
        let (name, target) = VoiceTarget::from_info(info.clone()).unwrap();
        assert_eq!(name, "Fixture");
        assert_eq!(target.key_version, "0000000000000017");
        assert!(target.route("").is_none());
        for version in [None, Some(String::new()), Some(" ".to_owned())] {
            let mut unversioned = info.clone();
            unversioned.key_version = version;
            assert!(VoiceTarget::from_info(unversioned).is_none());
        }
        for address in [
            "http://192.168.1.1/v1",
            "https://user@example.test/v1",
            "https://example.test/v1?access=test",
        ] {
            let mut other = info.clone();
            other.base_url = Some(address.into());
            assert!(VoiceTarget::from_info(other).is_none());
        }
        let mut local = info.clone();
        local.base_url = Some("http://127.0.0.1:8181/v1".into());
        assert!(VoiceTarget::from_info(local).is_some());
        let mut other = info.clone();
        other.compat = Some(Compat::Anthropic);
        assert!(VoiceTarget::from_info(other).is_none());
        let mut other = info.clone();
        other.kind = ProviderKind::Builtin;
        assert!(VoiceTarget::from_info(other).is_none());
        let mut no_key = info;
        no_key.has_key = false;
        assert!(VoiceTarget::from_info(no_key).is_none());
    }

    #[test]
    fn voice_save_requires_the_linked_owner_and_the_displayed_provider_revision() {
        let mut status = TelegramStatus {
            enabled: true,
            has_token: true,
            running: true,
            ignored: 0,
            pairing: TelegramPairing::Linked { user_id: 17 },
            code: None,
            link: None,
            voice_link: Some("first-link".into()),
            voice: None,
        };
        let target = VoiceTarget {
            provider: ProviderId::parse("p-studio").unwrap(),
            revision: 3,
            key_version: "0000000000000017".to_owned(),
            base_url: "https://speech.example.test/api/v1".into(),
        };
        let list = RequestId(10);
        let link = voice_link(Some(&status)).unwrap();
        let save = Action::VoiceSave(link.clone(), list, 0);
        let mut draft = VoiceDraft {
            link: link.clone(),
            list,
            targets: vec![("Studio".into(), target.clone())],
            selected: Some(target.clone()),
            loading: false,
            failed: false,
        };
        let route = target.route(" my-speech-model ").unwrap();
        assert_eq!(route.key_version, target.key_version);
        assert_eq!(
            (route.revision, route.base_url, route.model),
            (3, target.base_url.clone(), "my-speech-model".to_owned())
        );
        assert!(target.route(" ").is_none());
        assert!(service_actions(Some(&status), Some(&draft), true).contains(&save));
        assert!(!service_actions(Some(&status), Some(&draft), false).contains(&save));
        status.pairing = TelegramPairing::Linked { user_id: 21 };
        assert!(!service_actions(Some(&status), Some(&draft), true).contains(&save));
        status.pairing = TelegramPairing::Linked { user_id: 17 };
        status.voice = target.route("my-speech-model");
        let off = Action::VoiceOff(link.clone());
        assert!(service_actions(Some(&status), None, false).contains(&off));
        status.voice_link = Some("second-link".into());
        let relinked = service_actions(Some(&status), Some(&draft), true);
        assert!(!relinked.contains(&save));
        assert!(!relinked.contains(&off));
        assert!(relinked.contains(&Action::VoiceOff(voice_link(Some(&status)).unwrap())));
        status.voice_link = None;
        assert!(!service_actions(Some(&status), Some(&draft), true).contains(&save));
        status.voice_link = Some(link.id);
        draft.targets[0].1.key_version = "0000000000000018".to_owned();
        assert!(!service_actions(Some(&status), Some(&draft), true).contains(&save));
        draft.selected = Some(draft.targets[0].1.clone());
        assert!(service_actions(Some(&status), Some(&draft), true).contains(&save));
        draft.targets[0].1.revision += 1;
        assert!(!service_actions(Some(&status), Some(&draft), true).contains(&save));
    }
}
