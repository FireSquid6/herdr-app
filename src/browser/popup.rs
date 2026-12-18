//! CEF UI-thread handoff from new-window callbacks to the original browser pane.
use super::bridge::Callbacks;
use cef::{Browser, Frame, ImplBrowser, ImplBrowserHost, ImplFrame, WindowOpenDisposition};
use std::{
    cell::RefCell,
    collections::HashMap,
    sync::{Arc, Weak, atomic::Ordering},
};

thread_local! {
    static PENDING: RefCell<HashMap<i32, Request>> = RefCell::new(HashMap::new());
    static REJECTED: RefCell<Vec<NativePage>> = const { RefCell::new(Vec::new()) };
}

pub struct NativePage {
    pub browser: Browser,
    pub shared: Arc<Callbacks>,
}

pub enum Page {
    Link,
    Creating(i32),
    Native(NativePage),
}

pub struct Request {
    owner: Weak<Callbacks>,
    generation: u64,
    frame: Frame,
    pub url: String,
    pub background: bool,
    pub page: Page,
}

pub fn allowed_url(url: &str) -> bool {
    url == "about:blank" || super::web_origin(url).is_ok()
}

fn background(disposition: WindowOpenDisposition) -> Option<bool> {
    match disposition {
        WindowOpenDisposition::NEW_BACKGROUND_TAB => Some(true),
        WindowOpenDisposition::NEW_FOREGROUND_TAB
        | WindowOpenDisposition::NEW_POPUP
        | WindowOpenDisposition::NEW_WINDOW => Some(false),
        _ => None,
    }
}

fn live_source(owner: &Callbacks, generation: u64) -> bool {
    owner.popup_workspace.is_some()
        && !owner.hidden.load(Ordering::Acquire)
        && !owner.closing.load(Ordering::Acquire)
        && !owner.closed.load(Ordering::Acquire)
        && owner.editing_generation.load(Ordering::Acquire) == generation
}

impl Request {
    fn live(&self) -> bool {
        self.owner
            .upgrade()
            .is_some_and(|owner| live_source(&owner, self.generation))
            && self.frame.is_valid() != 0
    }

    fn ready(&self) -> bool {
        !matches!(self.page, Page::Creating(_))
    }
}

pub fn enqueue(
    owner: &Arc<Callbacks>,
    browser: &Browser,
    frame: &Frame,
    url: &str,
    disposition: WindowOpenDisposition,
    gesture: i32,
    page: Page,
) -> bool {
    let generation = owner.editing_generation.load(Ordering::Acquire);
    let Some(background) = background(disposition) else {
        return false;
    };
    if gesture == 0 || !live_source(owner, generation) || frame.is_valid() == 0 || !allowed_url(url)
    {
        return false;
    }
    PENDING.with_borrow_mut(|pending| {
        // Bound work from a single gesture/source while the pane reconciles.
        let std::collections::hash_map::Entry::Vacant(entry) = pending.entry(browser.identifier())
        else {
            return false;
        };
        entry.insert(Request {
            owner: Arc::downgrade(owner),
            generation,
            frame: frame.clone(),
            url: url.into(),
            background,
            page,
        });
        true
    })
}

pub fn created(opener: i32, popup: i32, page: NativePage) {
    let rejected = PENDING.with_borrow_mut(|pending| {
        let request = pending.get_mut(&opener);
        if let Some(request) = request.filter(|request| {
            matches!(request.page, Page::Creating(id) if id == popup) && request.live()
        }) {
            request.page = Page::Native(page);
            None
        } else {
            Some(page)
        }
    });
    if let Some(page) = rejected {
        page.shared.closing.store(true, Ordering::Release);
        // Don't destroy the browser from inside its own creation callback.
        REJECTED.with_borrow_mut(|rejected| rejected.push(page));
    }
}

pub fn aborted(opener: i32, popup: i32) {
    PENDING.with_borrow_mut(|pending| {
        if pending
            .get(&opener)
            .is_some_and(|request| matches!(request.page, Page::Creating(id) if id == popup))
        {
            pending.remove(&opener);
        }
    });
}

pub fn ready(browser: &Browser) -> bool {
    PENDING.with_borrow(|pending| {
        pending
            .get(&browser.identifier())
            .is_some_and(Request::ready)
    })
}

pub fn take(browser: &Browser) -> Option<Request> {
    let request = PENDING.with_borrow_mut(|pending| {
        let id = browser.identifier();
        if !pending.get(&id).is_some_and(Request::ready) {
            return None;
        }
        pending.remove(&id)
    })?;
    if request.live() {
        return Some(request);
    }
    discard(request);
    None
}

pub fn prune() {
    let stale = PENDING.with_borrow_mut(|pending| {
        pending
            .extract_if(|_, request| !request.live())
            .map(|(_, request)| request)
            .collect::<Vec<_>>()
    });
    for request in stale {
        discard(request);
    }
    for page in REJECTED.take() {
        close(page);
    }
}

pub fn discard(request: Request) {
    if let Page::Native(page) = request.page {
        close(page);
    }
}

fn close(page: NativePage) {
    if page.shared.closed.load(Ordering::Acquire) {
        return;
    }
    page.shared.closing.store(true, Ordering::Release);
    if let Some(host) = page.browser.host() {
        host.close_browser(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn popup_destinations_are_web_only_and_never_search_terms() {
        for url in [
            "about:blank",
            "http://127.0.0.1:8000/a",
            "https://example.test/path",
        ] {
            assert!(allowed_url(url), "{url}");
        }
        for url in [
            "",
            "about:blank#other",
            "mailto:user@example.test",
            "file:///tmp/private",
            "javascript:alert(1)",
            "https://user:secret@example.test",
            "https://",
            "http://a\\b",
        ] {
            assert!(!allowed_url(url), "{url}");
        }
    }

    #[test]
    fn popup_disposition_and_source_revocation() {
        assert_eq!(
            background(WindowOpenDisposition::NEW_BACKGROUND_TAB),
            Some(true)
        );
        assert_eq!(
            background(WindowOpenDisposition::NEW_FOREGROUND_TAB),
            Some(false)
        );
        assert_eq!(background(WindowOpenDisposition::NEW_POPUP), Some(false));
        assert_eq!(background(WindowOpenDisposition::CURRENT_TAB), None);
        assert!(!live_source(&Callbacks::default(), 0)); // worker
        let owner = Callbacks::page(Some("local".into()), false, None);
        assert!(live_source(&owner, 0));
        owner.invalidate_editing();
        assert!(!live_source(&owner, 0));
        assert!(live_source(&owner, 1));
        for flag in [&owner.hidden, &owner.closing, &owner.closed] {
            flag.store(true, Ordering::Release);
            assert!(!live_source(&owner, 1));
            flag.store(false, Ordering::Release);
        }
    }
}
