//! Local consent belongs to a full profile id, never to a layout or a mod.
use super::*;
use std::{fs, io};

pub(super) enum Access {
    Allowed,
    Review,
    Cancelled,
    Error(String),
    Remote,
}

fn profile(workspace: &str) -> PathBuf {
    crate::browser::profile_path(&file("browser-profiles"), workspace)
}

// Keep a fallback outside the profile directory if it becomes read-only.
fn revocation(workspace: &str) -> PathBuf {
    crate::browser::profile_path(&mods::app_dir(), workspace).with_extension("browser-revoked")
}

fn remove_if_present(path: PathBuf) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

fn local_access(workspace: &str, core: &str, confirmed: bool) -> io::Result<Access> {
    let path = profile(workspace);
    let marker = path.with_extension("owner");
    fs::create_dir_all(file("browser-profiles"))?;
    if marker.is_symlink() || path.is_symlink() {
        return Err(io::Error::other("Invalid browser profile link"));
    }
    let active = crate::browser::active_profile_path(&file("browser-profiles"), workspace)?;
    let existing = match fs::create_dir(&active) {
        Ok(()) => false,
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists && active.is_dir() => true,
        Err(e) => return Err(e),
    };
    if existing && !confirmed {
        if revocation(workspace).try_exists()? { return Ok(Access::Review); }
        return match fs::read(&marker) {
            Ok(id) if !core.is_empty() && id == core.as_bytes() => Ok(Access::Allowed),
            Ok(_) => Ok(Access::Review),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Access::Review),
            Err(e) => Err(e),
        };
    }
    crate::persist::write_atomic(&marker, core)?;
    remove_if_present(revocation(workspace))?;
    Ok(Access::Allowed)
}

pub(super) fn core_id(core: &Core) -> &str {
    core.hello["core"]["id"].as_str().unwrap_or_default()
}

pub(super) fn note_remote_profile(profiles: &mut HashMap<String, Rc<Access>>, workspace: &str) {
    if matches!(profiles.get(workspace).map(Rc::as_ref), Some(Access::Remote)) {
        return;
    }
    // A remote route never opens the profile. Revoke any old local approval
    // even when the incoming document's browser tabs are all hidden.
    let access = match remove_if_present(profile(workspace).with_extension("owner")) {
        Ok(()) => Access::Remote,
        Err(error) => match fs::File::create_new(revocation(workspace)) {
            Ok(_) => Access::Remote,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Access::Remote,
            Err(e) => Access::Error(format!("Cannot revoke previous profile: {error}; {e}")),
        },
    };
    profiles.insert(workspace.into(), Rc::new(access));
}

impl AppWindow {
    pub(super) fn remote_profile(&self, workspace: &str) -> bool {
        self.model.spaces.iter().any(|s| s.id == workspace && s.machine.is_some())
    }

    pub(super) fn local_browser_allowed(&mut self, workspace: &str) -> bool {
        if self.require_document(None).is_err() || self.remote_profile(workspace) || crate::browser::profile_clearing(workspace) {
            return false;
        }
        if let Some(current) = self.browser_profiles.get(workspace)
            && !matches!(current.as_ref(), Access::Remote)
        {
            return matches!(current.as_ref(), Access::Allowed);
        }
        let access = local_access(workspace, core_id(&self.core), false)
            .unwrap_or_else(|e| Access::Error(e.to_string()));
        let allowed = matches!(access, Access::Allowed);
        self.browser_profiles.insert(workspace.into(), Rc::new(access));
        allowed
    }

    pub(super) fn choose_profile(
        &mut self,
        workspace: &str,
        pane: &str,
        prompt: &Rc<Access>,
        reuse: bool,
        cx: &mut Context<Self>,
    ) {
        if !self.browser_profiles.get(workspace).is_some_and(|current| Rc::ptr_eq(current, prompt))
            || self.remote_profile(workspace)
            || self.require_document(None).is_err()
            || !self.shows_tab()
            || !self.model.active_space().is_some_and(|s| s.id == workspace && s.machine.is_none())
            || !self.model.active_tab().is_some_and(|t| {
                t.shown()
                    .visible_blocks()
                    .iter()
                    .any(|n| n.id == pane && matches!(n.content(), Some(Content::Browser { .. })))
            })
        {
            return;
        }
        let next = match prompt.as_ref() {
            Access::Review if reuse => {
                local_access(workspace, core_id(&self.core), true)
                    .unwrap_or_else(|e| Access::Error(e.to_string()))
            }
            Access::Review => Access::Cancelled,
            Access::Cancelled | Access::Error(_) => Access::Review,
            _ => return,
        };
        self.browser_profiles.insert(workspace.into(), Rc::new(next));
        cx.notify();
    }

    pub(super) fn profile_notice(&self, pane: &str, cx: &mut Context<Self>) -> Option<AnyElement> {
        let space = self.model.space_of(pane)?;
        if space.machine.is_some() || self.browsers.contains_key(pane) {
            return None;
        }
        let panel = div()
            .id(SharedString::from(format!("browser-profile-{pane}")))
            .size_full()
            .overflow_y_scroll()
            .p_4()
            .flex()
            .flex_col()
            .gap_2()
            .text_color(c("foreground"));
        if self.require_document(None).is_err() {
            return Some(panel.child("Waiting for the local machine layout.").into_any_element());
        }
        if crate::browser::profile_clearing(&space.id) {
            return Some(panel.child("Clearing workspace browser data…").into_any_element());
        }
        let prompt = self.browser_profiles.get(&space.id)?;
        let button = |label: &'static str, reuse| {
            let (workspace, pane, prompt) = (space.id.clone(), pane.to_owned(), prompt.clone());
            div()
                .id(label)
                .flex_none()
                .p_2()
                .rounded_md()
                .bg(c("raised"))
                .cursor_pointer()
                .hover(|style| style.bg(c("border")))
                .child(label)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.choose_profile(&workspace, &pane, &prompt, reuse, cx)
                }))
        };
        Some(match prompt.as_ref() {
            Access::Allowed => return None,
            Access::Remote => panel.child("Browser blocked: conflicting workspace machines."),
            Access::Error(error) => panel.child(format!("Browser profile blocked: {error}"))
                .child(button("Retry profile review", false)),
            Access::Cancelled => panel.child("Browser profile reuse cancelled. Pages remain closed.")
                .child(button("Review site data reuse", false)),
            Access::Review => panel.child(
                "This workspace's machine changed or its previous machine is unknown. \
                Reusing stored site data may expose cookies, including localhost cookies, \
                to different services on this machine. Allow reuse for all browser tabs in this workspace?"
            )
                .child(button("Cancel", false))
                .child(button("Reuse site data", true)),
        }.into_any_element())
    }
}
