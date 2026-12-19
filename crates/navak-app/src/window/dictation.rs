use gpui_kit::{Context, Entity, Subscription, Window};
use navak_ipc::DictationRequest;

use super::MainWindow;
use crate::composer_view::{ComposerView, dictation::request_id};
use crate::engine::{
    ActionError, Command, PanelOp, PanelReply, PanelRequest, RequestId, SendError,
};

impl MainWindow {
    /// Scripted keystrokes may exercise dictation only against the stand-in engine.
    pub fn with_scripted_input(mut self, scripted: bool) -> Self {
        self.scripted_input = scripted;
        self
    }

    pub(super) fn listen_for_dictation_escape(
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Subscription {
        let handle = window.window_handle();
        let view = cx.entity().downgrade();
        cx.intercept_keystrokes(move |event, window, cx| {
            if window.window_handle() != handle
                || event.keystroke.key != "escape"
                || event.keystroke.modifiers.modified()
            {
                return;
            }
            let Some(main) = view.upgrade() else { return };
            let field = main.read(cx).front_composer();
            if field.update(cx, |field, cx| field.cancel_dictation(cx)) {
                cx.stop_propagation();
            }
        })
    }

    fn recording_field(
        &self,
        request: RequestId,
        cx: &gpui_kit::App,
    ) -> Option<Entity<ComposerView>> {
        self.panes
            .iter()
            .map(|pane| &pane.composer)
            .find(|field| field.read(cx).awaits_dictation(request))
            .cloned()
    }

    pub(crate) fn send_dictation(&mut self, op: DictationRequest, cx: &mut Context<Self>) {
        let request = request_id(op);
        let command = Command::Panel(PanelRequest {
            request,
            op: PanelOp::Dictate(op),
        });
        let bridge = self.bridge.as_ref().filter(|_| self.link_connected());
        match bridge.map(|b| b.send(command)) {
            Some(Ok(())) => {}
            Some(Err(SendError::Full)) if matches!(op, DictationRequest::Cancel { .. }) => {
                // Release still matters after the originating pane is gone.
                let connection = self.voice_connection;
                cx.spawn(async move |main, cx| {
                    cx.background_executor()
                        .timer(std::time::Duration::from_millis(20))
                        .await;
                    let _ = main.update(cx, |main, cx| {
                        if main.voice_connection == connection {
                            main.send_dictation(op, cx);
                        }
                    });
                })
                .detach();
            }
            _ => {
                if let Some(field) = self.recording_field(request, cx) {
                    field.update(cx, |field, cx| field.dictation_failed(cx));
                }
            }
        }
    }

    pub(super) fn dictation_answer(
        &mut self,
        request: RequestId,
        outcome: Result<PanelReply, ActionError>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(field) = self.recording_field(request, cx) else {
            return;
        };
        field.update(cx, |field, cx| match outcome {
            Ok(PanelReply::Dictation(reply)) => field.dictation_answer(request, reply, window, cx),
            _ => field.dictation_failed(cx),
        });
    }
}
