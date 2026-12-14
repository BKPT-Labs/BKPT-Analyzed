// SPDX-License-Identifier: GPL-3.0-or-later
use crate::{
    applog::LogStore,
    log_view::{self, LogFeedback, LogHost, LogViewState},
    theme::{current_palette, sp, ui_scale},
};
use gpui::{prelude::*, *};

/// Each dock owns its scrolling and tab choice. Windows on the same capture share its messages.
pub struct HostedLog {
    store: Entity<LogStore>,
    ui: LogViewState,
    width: f32,
    measured: f32,
    resize: Option<Task<()>>,
    feedback: Option<String>,
    dismiss: Option<Task<()>>,
    project_dir: Box<dyn Fn() -> Option<std::path::PathBuf>>,
    close: std::rc::Rc<dyn Fn(&mut App)>,
    _observe: Subscription,
}

impl HostedLog {
    pub fn new(
        store: Entity<LogStore>,
        project_dir: impl Fn() -> Option<std::path::PathBuf> + 'static,
        close: impl Fn(&mut App) + 'static,
        cx: &mut Context<Self>,
    ) -> Self {
        let observe = cx.observe(&store, |_, _, cx| cx.notify());
        Self {
            store,
            ui: Default::default(),
            width: 0.,
            measured: 0.,
            resize: None,
            feedback: None,
            dismiss: None,
            project_dir: Box::new(project_dir),
            close: std::rc::Rc::new(close),
            _observe: observe,
        }
    }
}

impl LogHost for HostedLog {
    fn ui(&self) -> &LogViewState {
        &self.ui
    }
    fn ui_mut(&mut self) -> &mut LogViewState {
        &mut self.ui
    }
    fn store<'a>(&'a self, cx: &'a App) -> &'a LogStore {
        self.store.read(cx)
    }
    fn change_store(&mut self, cx: &mut Context<Self>, f: impl FnOnce(&mut LogStore)) {
        self.store.update(cx, |store, cx| {
            f(store);
            cx.notify();
        });
    }
    fn save_dir(&self, _: &App) -> std::path::PathBuf {
        (self.project_dir)().unwrap_or_default()
    }
    fn close_log(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        let close = self.close.clone();
        cx.defer(move |cx| close(cx));
    }
    fn feedback(&mut self, result: LogFeedback, cx: &mut Context<Self>) {
        self.feedback = Some(match result {
            LogFeedback::Copied => "Copied!".into(),
            LogFeedback::Saved(path) => format!("Saved {}", path.display()),
            LogFeedback::SaveFailed(message) => format!("Save log failed: {message}"),
        });
        self.dismiss = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_secs(4))
                .await;
            let _ = this.update(cx, |log, cx| {
                log.feedback = None;
                cx.notify();
            });
        }));
        cx.notify();
    }
}

impl Render for HostedLog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let panel = cx.weak_entity();
        let width = self.width;
        let previous = self.measured;
        let p = current_palette(cx);
        div()
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .child(div().flex_1().min_h_0().when(width > 0., |body| {
                body.child(log_view::render(self, p, width, false, cx))
            }))
            .when_some(self.feedback.clone(), |d, text| {
                d.child(
                    div()
                        .px(sp(8.))
                        .text_size(sp(10.))
                        .text_color(p.text_secondary)
                        .child(text),
                )
            })
            .child(
                canvas(
                    move |bounds, _, cx| {
                        let measured = f32::from(bounds.size.width) / ui_scale();
                        if measured > 0. && (measured - previous).abs() >= 0.5 {
                            cx.defer(move |cx| {
                                let _ = panel.update(cx, |log, cx| {
                                    if (log.measured - measured).abs() < 0.5 {
                                        return;
                                    }
                                    log.measured = measured;
                                    if log.width == 0. {
                                        log.width = measured;
                                        cx.notify();
                                    } else {
                                        // Rewrap retained messages once the user settles the dock width.
                                        log.resize = Some(cx.spawn(async move |this, cx| {
                                            cx.background_executor()
                                                .timer(std::time::Duration::from_millis(80))
                                                .await;
                                            let _ = this.update(cx, |log, cx| {
                                                log.width = log.measured;
                                                cx.notify();
                                            });
                                        }));
                                    }
                                });
                            });
                        }
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .size_full(),
            )
    }
}
