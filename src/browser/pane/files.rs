use super::BrowserPane;
use crate::browser::files::{PromptKind, Selection};
use cef::ImplBrowser;
use gpui::{prelude::*, *};
use std::{path::PathBuf, sync::Arc, time::Instant};

impl BrowserPane {
    pub(super) fn arm_files(&self, window: &Window) {
        if self.visible
            && window.is_window_active()
            && self.page_focus.is_focused(window)
            && let Some(browser) = &self.browser
        {
            self.shared
                .file_gesture(browser.identifier(), Instant::now());
        }
    }

    pub(super) fn tick_files(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let notice = self.shared.download_notice();
        if notice != self.file_notice {
            self.file_notice = notice;
            cx.notify();
        }
        if self.file_prompt_open {
            return;
        }
        let Some((ticket, kind)) = self.shared.file_prompt() else {
            return;
        };
        if !window.is_window_active() || !self.page_focus.is_focused(window) {
            self.shared.abandon_file_prompt();
            return;
        }

        self.file_prompt_open = true;
        let owner = Arc::downgrade(&self.shared);
        let selection = match kind {
            PromptKind::Upload { multiple } => {
                let response = cx.prompt_for_paths(PathPromptOptions {
                    files: true,
                    directories: false,
                    multiple,
                    prompt: Some("Upload from this computer".into()),
                });
                cx.foreground_executor().spawn(async move {
                    match response.await {
                        Ok(Ok(Some(paths))) => Selection::Upload(paths),
                        Ok(Ok(None)) => Selection::Canceled,
                        _ => Selection::Unavailable,
                    }
                })
            }
            PromptKind::Download { name } => {
                let directory = std::env::var_os("HOME")
                    .map(PathBuf::from)
                    .unwrap_or_else(crate::mods::app_dir);
                let response = cx.prompt_for_new_path(&directory, Some(&name));
                cx.foreground_executor().spawn(async move {
                    match response.await {
                        Ok(Ok(Some(path))) => Selection::Download(path),
                        Ok(Ok(None)) => Selection::Canceled,
                        _ => Selection::Unavailable,
                    }
                })
            }
        };
        cx.spawn_in(window, async move |pane, cx| {
            let selection = selection.await;
            let _ = pane.update_in(cx, |pane, _, _| {
                pane.file_prompt_open = false;
                if !pane.closed
                    && pane.visible
                    && let Some(owner) = owner.upgrade()
                    && Arc::ptr_eq(&owner, &pane.shared)
                {
                    owner.finish_file_prompt(&ticket, selection);
                }
            });
        })
        .detach();
    }

    pub(super) fn file_bar(&self, cx: &Context<Self>) -> Option<impl IntoElement> {
        let (message, cancel) = self.file_notice.as_ref()?;
        Some(
            div()
                .flex()
                .items_center()
                .gap_3()
                .px_3()
                .py_1()
                .text_sm()
                .bg(rgb(0x282830))
                .text_color(rgb(0xf2f2f8))
                .child(message.clone())
                .when(*cancel, |bar| {
                    bar.child(
                        div()
                            .id("cancel-download")
                            .tab_index(0)
                            .cursor_pointer()
                            .px_2()
                            .rounded_sm()
                            .bg(rgb(0x484852))
                            .hover(|button| button.bg(rgb(0x5e5e6a)))
                            .child("Cancel download")
                            .on_click(cx.listener(|pane, _, _, _| {
                                pane.shared.cancel_download();
                            })),
                    )
                }),
        )
    }
}
