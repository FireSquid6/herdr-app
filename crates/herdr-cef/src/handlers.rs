use crate::{
    control,
    engine::{self, Options},
    page::{self, Page},
};
use browser_surface::{ToRenderer, frame::BYTES_PER_PIXEL};
use cef::{rc::Rc as _, *};
use serde_json::json;
use std::sync::Arc;

#[derive(Clone)]
pub struct Startup {
    pub options: Options,
    pub helper: String,
}

pub fn navigable(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    lower == "about:blank" || lower.starts_with("http://") || lower.starts_with("https://")
}

fn displayable(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    navigable(url) || lower == "about:srcdoc" || lower.starts_with("blob:http") || lower.starts_with("data:") || lower.starts_with("chrome-error://")
}

fn cursor_name(cursor: CursorType) -> &'static str {
    let names = [
        (CursorType::HAND, "pointer"),
        (CursorType::IBEAM, "text"),
        (CursorType::VERTICALTEXT, "vertical-text"),
        (CursorType::CROSS, "crosshair"),
        (CursorType::CELL, "crosshair"),
        (CursorType::GRAB, "grab"),
        (CursorType::GRABBING, "grabbing"),
        (CursorType::MOVE, "move"),
        (CursorType::COPY, "copy"),
        (CursorType::ALIAS, "alias"),
        (CursorType::CONTEXTMENU, "context-menu"),
        (CursorType::NOTALLOWED, "not-allowed"),
        (CursorType::NODROP, "no-drop"),
        (CursorType::COLUMNRESIZE, "col-resize"),
        (CursorType::ROWRESIZE, "row-resize"),
        (CursorType::EASTWESTRESIZE, "ew-resize"),
        (CursorType::NORTHSOUTHRESIZE, "ns-resize"),
        (CursorType::NORTHEASTSOUTHWESTRESIZE, "nesw-resize"),
        (CursorType::NORTHWESTSOUTHEASTRESIZE, "nwse-resize"),
        (CursorType::NORTHRESIZE, "n-resize"),
        (CursorType::SOUTHRESIZE, "s-resize"),
        (CursorType::EASTRESIZE, "e-resize"),
        (CursorType::WESTRESIZE, "w-resize"),
        (CursorType::NORTHEASTRESIZE, "nesw-resize"),
        (CursorType::SOUTHWESTRESIZE, "nesw-resize"),
        (CursorType::NORTHWESTRESIZE, "nwse-resize"),
        (CursorType::SOUTHEASTRESIZE, "nwse-resize"),
        (CursorType::NONE, "none"),
    ];
    names.into_iter().find(|(kind, _)| *kind == cursor).map_or("default", |(_, name)| name)
}

wrap_render_handler! {
    struct Pixels { page: Arc<Page> }
    impl RenderHandler {
        fn view_rect(&self, _browser: Option<&mut Browser>, rect: Option<&mut Rect>) {
            let geometry = self.page.geometry();
            if let Some(rect) = rect {
                *rect = Rect { x: 0, y: 0, width: geometry.width as i32, height: geometry.height as i32 };
            }
        }

        fn screen_info(&self, _browser: Option<&mut Browser>, info: Option<&mut ScreenInfo>) -> i32 {
            let geometry = self.page.geometry();
            let Some(info) = info else { return 0 };
            info.device_scale_factor = geometry.scale;
            info.depth = 24;
            info.depth_per_component = 8;
            info.rect = Rect { x: 0, y: 0, width: geometry.width as i32, height: geometry.height as i32 };
            info.available_rect = info.rect.clone();
            1
        }

        fn on_popup_show(&self, browser: Option<&mut Browser>, show: i32) {
            if self.page.popup_shown(show != 0) && let Some(browser) = browser {
                page::repaint(browser.identifier());
            }
        }

        fn on_popup_size(&self, _browser: Option<&mut Browser>, rect: Option<&Rect>) {
            if let Some(rect) = rect {
                self.page.popup_moved(rect);
            }
        }

        fn on_paint(&self, browser: Option<&mut Browser>, kind: PaintElementType, dirty: Option<&[Rect]>, buffer: *const u8, width: i32, height: i32) {
            let (Ok(width), Ok(height)) = (u32::try_from(width), u32::try_from(height)) else { return };
            let Some(layout) = browser_surface::Layout::new(width, height).filter(|_| !buffer.is_null()) else { return };
            let length = width as usize * height as usize * BYTES_PER_PIXEL as usize;
            debug_assert_eq!(layout.slot_len(), Some(length));
            let pixels = unsafe { std::slice::from_raw_parts(buffer, length) };
            if kind == PaintElementType::VIEW {
                self.page.paint(dirty.unwrap_or_default(), pixels, width, height);
            } else if self.page.paint_popup(pixels, width, height) && let Some(browser) = browser {
                page::repaint(browser.identifier());
            }
        }

        fn start_dragging(&self, _browser: Option<&mut Browser>, data: Option<&mut DragData>, allowed: DragOperationsMask, _x: i32, _y: i32) -> i32 {
            i32::from(data.is_some_and(|data| crate::input::begin_drag(&self.page, data, allowed)))
        }

        fn update_drag_cursor(&self, _browser: Option<&mut Browser>, operation: DragOperationsMask) {
            crate::input::drag_effect(&self.page, operation);
        }

        fn on_ime_composition_range_changed(&self, _browser: Option<&mut Browser>, _range: Option<&Range>, bounds: Option<&[Rect]>) {
            self.page.tell(&ToRenderer::Caret { rects: page::rectangles(bounds.unwrap_or_default()) });
        }

        fn on_text_selection_changed(&self, _browser: Option<&mut Browser>, _text: Option<&CefString>, range: Option<&Range>) {
            if let Some(range) = range.filter(|range| range.from != u32::MAX && range.to != u32::MAX) {
                self.page.tell(&ToRenderer::Selection { start: range.from.min(range.to), end: range.from.max(range.to) });
            }
        }
    }
}

wrap_display_handler! {
    struct Display { page: Arc<Page> }
    impl DisplayHandler {
        fn on_cursor_change(&self, _browser: Option<&mut Browser>, _cursor: ::std::os::raw::c_ulong, kind: CursorType, _custom: Option<&CursorInfo>) -> i32 {
            self.page.tell(&ToRenderer::Cursor { cursor: cursor_name(kind).to_owned() });
            1
        }

        fn on_tooltip(&self, _browser: Option<&mut Browser>, _text: Option<&mut CefString>) -> i32 {
            1
        }
    }
}

wrap_life_span_handler! {
    struct Lifetime { page: Arc<Page> }
    impl LifeSpanHandler {
        fn on_before_popup(&self, _browser: Option<&mut Browser>, _frame: Option<&mut Frame>, _id: i32,
            url: Option<&CefString>, _name: Option<&CefString>, _disposition: WindowOpenDisposition, gesture: i32,
            _features: Option<&PopupFeatures>, window: Option<&mut WindowInfo>, client: Option<&mut Option<Client>>,
            settings: Option<&mut BrowserSettings>, _extra: Option<&mut Option<DictionaryValue>>, _no_javascript: Option<&mut i32>) -> i32 {
            let url = url.map(ToString::to_string).unwrap_or_default();
            let (Some(window), Some(client), Some(settings)) = (window, client, settings) else { return 1 };
            if gesture == 0 || !(url.is_empty() || displayable(&url)) {
                return 1;
            }
            *window = WindowInfo::default().set_as_windowless(0);
            *settings = page_settings();
            *client = Some(page_client(Arc::new(Page::default())));
            0
        }

        fn on_after_created(&self, browser: Option<&mut Browser>) {
            if let Some(browser) = browser {
                page::created(self.page.clone(), browser);
            }
        }

        fn do_close(&self, _browser: Option<&mut Browser>) -> i32 {
            0
        }

        fn on_before_close(&self, browser: Option<&mut Browser>) {
            if let Some(browser) = browser {
                page::closed(browser.identifier());
            }
        }
    }
}

wrap_permission_handler! {
    struct Permissions {}
    impl PermissionHandler {
        fn on_request_media_access_permission(&self, _browser: Option<&mut Browser>, _frame: Option<&mut Frame>, _origin: Option<&CefString>, _requested: u32, callback: Option<&mut MediaAccessCallback>) -> i32 {
            if let Some(callback) = callback {
                callback.cancel();
            }
            1
        }

        fn on_show_permission_prompt(&self, _browser: Option<&mut Browser>, _id: u64, _origin: Option<&CefString>, _requested: u32, callback: Option<&mut PermissionPromptCallback>) -> i32 {
            if let Some(callback) = callback {
                callback.cont(PermissionRequestResult::DENY);
            }
            1
        }
    }
}

wrap_dialog_handler! {
    struct Files {}
    impl DialogHandler {
        fn on_file_dialog(&self, _browser: Option<&mut Browser>, _mode: FileDialogMode, _title: Option<&CefString>, _path: Option<&CefString>,
            _filters: Option<&mut CefStringList>, _extensions: Option<&mut CefStringList>, _descriptions: Option<&mut CefStringList>, callback: Option<&mut FileDialogCallback>) -> i32 {
            if let Some(callback) = callback {
                callback.cancel();
            }
            1
        }
    }
}

wrap_jsdialog_handler! {
    struct Dialogs { page: Arc<Page> }
    impl JsdialogHandler {
        fn on_jsdialog(&self, _browser: Option<&mut Browser>, _origin: Option<&CefString>, _kind: JsdialogType, _text: Option<&CefString>, _default: Option<&CefString>, callback: Option<&mut JsdialogCallback>, _suppress: Option<&mut i32>) -> i32 {
            self.page.hold_dialog(callback.cloned());
            1
        }

        fn on_before_unload_dialog(&self, _browser: Option<&mut Browser>, _text: Option<&CefString>, _reload: i32, callback: Option<&mut JsdialogCallback>) -> i32 {
            self.page.hold_dialog(callback.cloned());
            1
        }

        fn on_reset_dialog_state(&self, _browser: Option<&mut Browser>) {
            self.page.hold_dialog(None);
        }

        fn on_dialog_closed(&self, _browser: Option<&mut Browser>) {
            self.page.hold_dialog(None);
        }
    }
}

wrap_download_handler! {
    struct Downloads {}
    impl DownloadHandler {
        fn can_download(&self, _browser: Option<&mut Browser>, _url: Option<&CefString>, _method: Option<&CefString>) -> i32 {
            0
        }
    }
}

wrap_context_menu_handler! {
    struct Menus {}
    impl ContextMenuHandler {
        fn on_before_context_menu(&self, _browser: Option<&mut Browser>, _frame: Option<&mut Frame>, _params: Option<&mut ContextMenuParams>, model: Option<&mut MenuModel>) {
            if let Some(model) = model {
                model.clear();
            }
        }

        fn run_context_menu(&self, _browser: Option<&mut Browser>, _frame: Option<&mut Frame>, _params: Option<&mut ContextMenuParams>, _model: Option<&mut MenuModel>, callback: Option<&mut RunContextMenuCallback>) -> i32 {
            if let Some(callback) = callback {
                callback.cancel();
            }
            1
        }

        fn run_quick_menu(&self, _browser: Option<&mut Browser>, _frame: Option<&mut Frame>, _location: Option<&Point>, _size: Option<&Size>, _flags: QuickMenuEditStateFlags, callback: Option<&mut RunQuickMenuCallback>) -> i32 {
            if let Some(callback) = callback {
                callback.cancel();
            }
            1
        }
    }
}

wrap_resource_request_handler! {
    struct Resources {}
    impl ResourceRequestHandler {
        fn on_before_resource_load(&self, _browser: Option<&mut Browser>, _frame: Option<&mut Frame>, _request: Option<&mut Request>, _callback: Option<&mut Callback>) -> ReturnValue {
            ReturnValue::CONTINUE
        }

        fn on_protocol_execution(&self, _browser: Option<&mut Browser>, _frame: Option<&mut Frame>, _request: Option<&mut Request>, allow: Option<&mut i32>) {
            if let Some(allow) = allow {
                *allow = 0;
            }
        }
    }
}

wrap_request_handler! {
    struct Requests {}
    impl RequestHandler {
        fn on_before_browse(&self, _browser: Option<&mut Browser>, _frame: Option<&mut Frame>, request: Option<&mut Request>, _gesture: i32, _redirect: i32) -> i32 {
            let url = request.map(|request| CefString::from(&request.url()).to_string()).unwrap_or_default();
            i32::from(!displayable(&url))
        }

        fn resource_request_handler(&self, _browser: Option<&mut Browser>, _frame: Option<&mut Frame>, _request: Option<&mut Request>, _navigation: i32, _download: i32, _initiator: Option<&CefString>, _disable: Option<&mut i32>) -> Option<ResourceRequestHandler> {
            Some(Resources::new())
        }

        fn on_certificate_error(&self, _browser: Option<&mut Browser>, _code: Errorcode, _url: Option<&CefString>, _info: Option<&mut Sslinfo>, callback: Option<&mut Callback>) -> i32 {
            if let Some(callback) = callback {
                callback.cancel();
            }
            1
        }

        fn on_render_process_terminated(&self, browser: Option<&mut Browser>, _status: TerminationStatus, _code: i32, _text: Option<&CefString>) {
            if let Some(browser) = browser {
                page::crashed(browser.identifier());
            }
        }
    }
}

wrap_client! {
    struct PageClient {
        pixels: RenderHandler,
        display: DisplayHandler,
        lifetime: LifeSpanHandler,
        permissions: PermissionHandler,
        files: DialogHandler,
        dialogs: JsdialogHandler,
        downloads: DownloadHandler,
        menus: ContextMenuHandler,
        requests: RequestHandler,
    }
    impl Client {
        fn render_handler(&self) -> Option<RenderHandler> { Some(self.pixels.clone()) }
        fn display_handler(&self) -> Option<DisplayHandler> { Some(self.display.clone()) }
        fn life_span_handler(&self) -> Option<LifeSpanHandler> { Some(self.lifetime.clone()) }
        fn permission_handler(&self) -> Option<PermissionHandler> { Some(self.permissions.clone()) }
        fn dialog_handler(&self) -> Option<DialogHandler> { Some(self.files.clone()) }
        fn jsdialog_handler(&self) -> Option<JsdialogHandler> { Some(self.dialogs.clone()) }
        fn download_handler(&self) -> Option<DownloadHandler> { Some(self.downloads.clone()) }
        fn context_menu_handler(&self) -> Option<ContextMenuHandler> { Some(self.menus.clone()) }
        fn request_handler(&self) -> Option<RequestHandler> { Some(self.requests.clone()) }
    }
}

fn page_client(page: Arc<Page>) -> Client {
    PageClient::new(
        Pixels::new(page.clone()),
        Display::new(page.clone()),
        Lifetime::new(page.clone()),
        Permissions::new(),
        Files::new(),
        Dialogs::new(page),
        Downloads::new(),
        Menus::new(),
        Requests::new(),
    )
}

fn page_settings() -> BrowserSettings {
    BrowserSettings {
        windowless_frame_rate: 60,
        javascript_access_clipboard: State::DISABLED,
        javascript_dom_paste: State::DISABLED,
        background_color: 0xffff_ffff,
        ..Default::default()
    }
}

pub fn open(page: Arc<Page>, url: &str) -> Option<Browser> {
    browser_host_create_browser_sync(
        Some(&WindowInfo::default().set_as_windowless(0)),
        Some(&mut page_client(page)),
        Some(&url.into()),
        Some(&page_settings()),
        None,
        None,
    )
}

wrap_browser_process_handler! {
    struct Process { startup: Startup }
    impl BrowserProcessHandler {
        fn on_context_initialized(&self) {
            if let Err(error) = engine::check_preferences() {
                eprintln!("herdr-cef: {error}");
                control::say(&json!({ "event": "failed", "reason": error }));
                return page::stop();
            }
            let Startup { options, helper } = self.startup.clone();
            page::create("about:blank", move |target| match target {
                Ok(target) => control::say(&json!({ "event": "ready", "port": options.port, "helper": helper, "target": target })),
                Err(error) => {
                    control::say(&json!({ "event": "failed", "reason": error }));
                    page::stop();
                }
            });
        }
    }
}

wrap_app! {
    struct Application { startup: Option<Startup> }
    impl App {
        fn browser_process_handler(&self) -> Option<BrowserProcessHandler> {
            self.startup.clone().map(Process::new)
        }

        fn on_before_command_line_processing(&self, kind: Option<&CefString>, command: Option<&mut CommandLine>) {
            let main = kind.is_none_or(|kind| kind.to_string().is_empty());
            if let (Some(startup), Some(command), true) = (&self.startup, command, main) {
                engine::apply_switches(&startup.options, command);
            }
        }
    }
}

pub fn application(startup: Option<Startup>) -> App {
    Application::new(startup)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pages_cannot_leave_the_web() {
        for url in ["https://example.com", "HTTP://localhost:3000/a", "about:blank"] {
            assert!(navigable(url) && displayable(url), "{url}");
        }
        for url in ["file:///etc/passwd", "chrome://settings", "javascript:alert(1)", "devtools://x", "view-source:https://a", "ftp://a", "blob:file:///a", ""] {
            assert!(!navigable(url) && !displayable(url), "{url}");
        }
        assert!(!navigable("data:text/html,x") && displayable("data:text/html,x"));
    }
}
