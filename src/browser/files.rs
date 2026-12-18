use super::bridge::Callbacks;
use cef::{rc::Rc as _, *};
use std::{
    fs, io,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    sync::{Arc, MutexGuard, atomic::Ordering},
    time::{Duration, Instant},
};

const INPUT_WINDOW: Duration = Duration::from_secs(3);

#[derive(Default)]
struct Activation {
    origin: Option<(i32, Instant)>,
    upload: bool,
}

impl Activation {
    fn allows(&self, browser: i32, now: Instant) -> bool {
        self.origin.is_some_and(|(owner, at)| {
            browser == owner
                && now
                    .checked_duration_since(at)
                    .is_some_and(|age| age < INPUT_WINDOW)
        })
    }

    fn take(&mut self, browser: i32, now: Instant, upload: bool) -> bool {
        let allowed = self.allows(browser, now) && (!upload || self.upload);
        self.origin = None;
        allowed
    }
}

#[derive(Clone)]
pub(super) enum PromptKind {
    Upload { multiple: bool },
    Download { name: String },
}

pub(super) enum Selection {
    Upload(Vec<PathBuf>),
    Download(PathBuf),
    Canceled,
    Unavailable,
}

// Only BrowserPane creates interactive state. The shared CEF client in both
// kinds of remote worker has none, even when it receives forwarded human input.
#[derive(Default)]
pub(super) struct Files {
    gesture: Activation,
    prompt: Option<Prompt>,
    download: Option<Download>,
    notice: Option<(String, bool)>,
}

struct Prompt {
    ticket: Arc<()>,
    waiting: bool,
    request: Request,
}

enum Request {
    Upload {
        callback: Option<FileDialogCallback>,
        multiple: bool,
    },
    Download {
        callback: BeforeDownloadCallback,
        id: u32,
        name: String,
    },
}

impl Drop for Request {
    fn drop(&mut self) {
        if let Self::Upload {
            callback: Some(callback),
            ..
        } = self
        {
            callback.cancel();
        }
        // Dropping the unused BeforeDownloadCallback cancels the download.
    }
}

struct Download {
    id: u32,
    destination: Destination,
    cancel: Option<DownloadItemCallback>,
    canceled: bool,
}

impl Callbacks {
    fn file_state(&self) -> Option<MutexGuard<'_, Files>> {
        self.files.as_ref()?.lock().ok()
    }

    fn visible_file_owner(&self) -> bool {
        !self.hidden.load(Ordering::Acquire)
            && !self.certificate_blocked()
            && !self.closing.load(Ordering::Acquire)
            && !self.closed.load(Ordering::Acquire)
    }

    pub(super) fn file_gesture(&self, browser: i32, at: Instant) {
        if self.visible_file_owner()
            && let Some(mut state) = self.file_state()
        {
            state.gesture = Activation {
                origin: Some((browser, at)),
                upload: true,
            };
        }
    }

    pub(super) fn forget_file_gesture(&self) {
        if let Some(mut state) = self.file_state() {
            state.gesture.origin = None;
        }
    }

    // The chooser belongs to its initiating document, not a later one in the
    // same tab. CEF doesn't expose the initiating frame in OnFileDialog.
    pub(super) fn invalidate_upload(&self) {
        let prompt = self.file_state().and_then(|mut state| {
            state.gesture.upload = false;
            if matches!(state.prompt.as_ref()?.request, Request::Upload { .. }) {
                state.prompt.take()
            } else {
                None
            }
        });
        drop(prompt);
    }

    pub(super) fn abandon_file_prompt(&self) {
        self.forget_file_gesture();
        let prompt = self.file_state().and_then(|mut state| state.prompt.take());
        drop(prompt);
    }

    pub(super) fn close_files(&self) {
        self.abandon_file_prompt();
        // Keep the staging directory attached to the CEF handler until its
        // terminal update or destruction; cancellation can complete asynchronously.
        self.cancel_download();
    }

    fn offer(&self, browser: i32, request: Request, now: Instant) {
        if !self.visible_file_owner() {
            return;
        }
        let Some(mut state) = self.file_state() else {
            return;
        };
        let upload = matches!(request, Request::Upload { .. });
        if state.prompt.is_some()
            || state.download.is_some()
            || !state.gesture.take(browser, now, upload)
        {
            return;
        }
        state.notice = None;
        state.prompt = Some(Prompt {
            ticket: Arc::new(()),
            waiting: true,
            request,
        });
    }

    pub(super) fn file_prompt(&self) -> Option<(Arc<()>, PromptKind)> {
        let mut state = self.file_state()?;
        let prompt = state.prompt.as_mut()?;
        if !self.visible_file_owner() || !prompt.waiting {
            return None;
        }
        prompt.waiting = false;
        let kind = match &prompt.request {
            Request::Upload { multiple, .. } => PromptKind::Upload {
                multiple: *multiple,
            },
            Request::Download { name, .. } => PromptKind::Download { name: name.clone() },
        };
        Some((prompt.ticket.clone(), kind))
    }

    pub(super) fn finish_file_prompt(&self, ticket: &Arc<()>, selection: Selection) {
        let Some(mut prompt) = self.file_state().and_then(|mut state| {
            let current = state.prompt.as_ref()?;
            if self.visible_file_owner() && Arc::ptr_eq(ticket, &current.ticket) {
                state.prompt.take()
            } else {
                None
            }
        }) else {
            return;
        };
        match (&mut prompt.request, selection) {
            (Request::Upload { callback, multiple }, Selection::Upload(paths)) => {
                if let Some(mut paths) = upload_paths(paths, *multiple) {
                    if let Some(callback) = callback.take() {
                        callback.cont(Some(&mut paths));
                    }
                } else {
                    self.file_notice(
                        "Choose a regular local file (not a folder or special file).",
                        false,
                    );
                }
            }
            (Request::Download { id, callback, .. }, Selection::Download(path)) => {
                self.start_download(*id, callback, path);
            }
            (_, Selection::Unavailable) => {
                self.file_notice("Local file chooser unavailable.", false)
            }
            (Request::Download { .. }, Selection::Canceled) => {
                self.file_notice("Download canceled.", false)
            }
            _ => {}
        }
    }

    fn start_download(&self, id: u32, callback: &BeforeDownloadCallback, path: PathBuf) {
        let destination = match Destination::prepare(&path) {
            Ok(destination) => destination,
            Err(error) => {
                self.file_notice(destination_error(&error), false);
                return;
            }
        };
        let Some(cef_path) = destination.staged.to_str().map(CefString::from) else {
            self.file_notice("Download destination must have a UTF-8 path.", false);
            return;
        };
        if let Some(mut state) = self.file_state() {
            state.download = Some(Download {
                id,
                destination,
                cancel: None,
                canceled: false,
            });
            state.notice = Some(("Starting download…".into(), true));
        } else {
            return;
        }
        callback.cont(Some(&cef_path), 0);
    }

    fn file_notice(&self, text: impl Into<String>, can_cancel: bool) {
        if let Some(mut state) = self.file_state() {
            state.notice = Some((text.into(), can_cancel));
        }
    }

    pub(super) fn download_notice(&self) -> Option<(String, bool)> {
        self.file_state()?.notice.clone()
    }

    pub(super) fn cancel_download(&self) {
        let callback = self.file_state().and_then(|mut state| {
            let download = state.download.as_mut()?;
            download.canceled = true;
            let callback = download.cancel.take();
            state.notice = Some(("Canceling download…".into(), false));
            callback
        });
        if let Some(callback) = callback {
            callback.cancel();
        }
    }

    fn download_updated(&self, item: &DownloadItem, callback: Option<&mut DownloadItemCallback>) {
        let Some(mut state) = self.file_state() else {
            return;
        };
        let Some(download) = state
            .download
            .as_mut()
            .filter(|active| active.id == item.id())
        else {
            if matches!(state.prompt.as_ref().map(|prompt| &prompt.request),
                Some(Request::Download { id, .. }) if *id == item.id())
                && (item.is_canceled() == 1 || item.is_interrupted() == 1)
            {
                let prompt = state.prompt.take();
                drop(state);
                drop(prompt);
                self.file_notice("Download interrupted before saving.", false);
            }
            return;
        };
        if item.is_in_progress() == 1 {
            if download.canceled {
                drop(state);
                if let Some(callback) = callback {
                    callback.cancel();
                }
                return;
            }
            download.cancel = callback.map(|callback| callback.clone());
            let percent = item.percent_complete();
            let text = if (0..=100).contains(&percent) {
                format!("Downloading… {percent}%")
            } else {
                format!("Downloading… {} bytes", item.received_bytes().max(0))
            };
            state.notice = Some((text, true));
            return;
        }
        let download = state.download.take().unwrap();
        drop(state);
        let message = if download.canceled {
            "Download canceled."
        } else if item.is_complete() == 1
            && !self.closing.load(Ordering::Acquire)
            && !self.closed.load(Ordering::Acquire)
        {
            let path = CefString::from(&item.full_path()).to_string();
            match download.destination.publish(Path::new(&path)) {
                Ok(()) => "Download saved.",
                Err(error) => destination_error(&error),
            }
        } else {
            "Download interrupted. No file was saved."
        };
        self.file_notice(message, false);
    }
}

wrap_dialog_handler! {
    pub(super) struct Dialogs { shared: Arc<Callbacks> }
    impl DialogHandler {
        fn on_file_dialog(&self, browser: Option<&mut Browser>, mode: FileDialogMode,
            _title: Option<&CefString>, _path: Option<&CefString>, _filters: Option<&mut CefStringList>,
            _extensions: Option<&mut CefStringList>, _descriptions: Option<&mut CefStringList>,
            callback: Option<&mut FileDialogCallback>) -> i32 {
            let Some(callback) = callback else { return 1; };
            let supported = matches!(mode, FileDialogMode::OPEN | FileDialogMode::OPEN_MULTIPLE);
            let Some(browser) = browser.filter(|_| supported) else {
                callback.cancel();
                return 1;
            };
            self.shared.offer(browser.identifier(), Request::Upload {
                callback: Some(callback.clone()),
                multiple: mode == FileDialogMode::OPEN_MULTIPLE,
            }, Instant::now());
            1
        }
    }
}

wrap_download_handler! {
    pub(super) struct Downloads { shared: Arc<Callbacks> }
    impl DownloadHandler {
        fn can_download(&self, browser: Option<&mut Browser>, url: Option<&CefString>,
            _method: Option<&CefString>) -> i32 {
            let (Some(browser), Some(url), Some(state)) = (browser, url, self.shared.file_state())
                else { return 0; };
            i32::from(self.shared.visible_file_owner()
                && state.prompt.is_none() && state.download.is_none()
                && state.gesture.allows(browser.identifier(), Instant::now())
                && super::policy::allowed_resource(&url.to_string()))
        }
        fn on_before_download(&self, browser: Option<&mut Browser>, item: Option<&mut DownloadItem>,
            name: Option<&CefString>, callback: Option<&mut BeforeDownloadCallback>) -> i32 {
            if let (Some(browser), Some(item), Some(callback)) = (browser, item, callback)
                && item.is_valid() == 1
                && super::policy::allowed_resource(&CefString::from(&item.url()).to_string()) {
                let name = suggested_name(&name.map(ToString::to_string).unwrap_or_default());
                self.shared.offer(browser.identifier(), Request::Download {
                    id: item.id(), name, callback: callback.clone(),
                }, Instant::now());
            }
            1
        }
        fn on_download_updated(&self, _browser: Option<&mut Browser>, item: Option<&mut DownloadItem>,
            callback: Option<&mut DownloadItemCallback>) {
            if let Some(item) = item.filter(|item| item.is_valid() == 1) {
                self.shared.download_updated(item, callback);
            }
        }
    }
}

fn upload_paths(paths: Vec<PathBuf>, multiple: bool) -> Option<CefStringList> {
    if paths.is_empty() || (!multiple && paths.len() != 1) {
        return None;
    }
    let mut selected = CefStringList::new();
    for path in paths {
        let text = path.to_str()?;
        if !path.is_absolute() || !fs::metadata(&path).ok()?.is_file() {
            return None;
        }
        if !selected.append(text) {
            return None;
        }
    }
    Some(selected)
}

fn suggested_name(raw: &str) -> String {
    let leaf = raw.rsplit(['/', '\\']).next().unwrap_or_default();
    let name: String = leaf
        .trim_matches(['.', ' '])
        .chars()
        .filter(|c| {
            !c.is_control() && !matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
        .scan(0, |bytes, c| {
            *bytes += c.len_utf8();
            (*bytes <= 120).then_some(c)
        })
        .collect();
    let name = name.trim_matches(['.', ' ']);
    if name.is_empty() {
        "download".into()
    } else {
        name.into()
    }
}

struct Destination {
    _directory: tempfile::TempDir,
    staged: PathBuf,
    selected: PathBuf,
}

impl Destination {
    fn prepare(path: &Path) -> io::Result<Self> {
        let invalid =
            || io::Error::new(io::ErrorKind::InvalidInput, "invalid download destination");
        let raw_path = path.as_os_str().as_encoded_bytes();
        if raw_path.ends_with(b"/") || raw_path.ends_with(b"/.") {
            return Err(invalid());
        }
        let parent = path
            .parent()
            .filter(|_| path.is_absolute())
            .ok_or_else(invalid)?
            .canonicalize()?;
        let name = path.file_name().ok_or_else(invalid)?;
        let selected = parent.join(name);
        match selected.symlink_metadata() {
            Ok(_) => return Err(io::ErrorKind::AlreadyExists.into()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        // Stage on the destination filesystem so publication is a single
        // no-clobber operation and an incomplete file never uses the final name.
        let directory = tempfile::Builder::new()
            .prefix(".herdr-download-")
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir_in(parent)?;
        Ok(Self {
            staged: directory.path().join(name),
            _directory: directory,
            selected,
        })
    }

    fn publish(&self, reported_path: &Path) -> io::Result<()> {
        if reported_path != self.staged || !self.staged.symlink_metadata()?.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "unexpected completed file",
            ));
        }
        fs::set_permissions(&self.staged, fs::Permissions::from_mode(0o600))?;
        fs::hard_link(&self.staged, &self.selected)
    }
}

fn destination_error(error: &io::Error) -> &'static str {
    match error.kind() {
        io::ErrorKind::AlreadyExists => {
            "Download not saved: choose a new filename; existing files are never replaced."
        }
        _ => "Download not saved: the local destination is unavailable or unsupported.",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grant(shared: &Callbacks) {
        let at = Instant::now();
        shared.file_gesture(7, at);
        shared.offer(
            7,
            Request::Upload {
                callback: None,
                multiple: true,
            },
            at,
        );
    }

    #[test]
    fn input_is_single_use_browser_owned_and_expires() {
        let now = Instant::now();
        let armed = || Activation {
            origin: Some((7, now)),
            upload: true,
        };
        assert!(!armed().allows(8, now));
        assert!(!armed().allows(7, now + INPUT_WINDOW));
        let mut activation = armed();
        assert!(activation.take(7, now, true));
        assert!(!activation.take(7, now, false));
        let mut activation = armed();
        activation.upload = false;
        assert!(!activation.take(7, now, true));
    }

    #[test]
    fn worker_and_remote_pane_cannot_create_prompts() {
        for shared in [&Callbacks::default(), Callbacks::page(None, false, None).as_ref()] {
            grant(shared);
            assert!(shared.file_prompt().is_none());
        }
    }

    #[test]
    fn upload_reply_cannot_replace_a_new_request_after_owner_changes() {
        let shared = Callbacks::page(Some("local".into()), false, None);
        for invalidate in [Callbacks::invalidate_upload, Callbacks::abandon_file_prompt] {
            grant(&shared);
            let (old, _) = shared.file_prompt().unwrap();
            invalidate(&shared);
            grant(&shared);
            let (current, _) = shared.file_prompt().unwrap();
            shared.finish_file_prompt(&old, Selection::Canceled);
            assert!(Arc::ptr_eq(
                &shared.file_state().unwrap().prompt.as_ref().unwrap().ticket,
                &current
            ));
            shared.finish_file_prompt(&current, Selection::Canceled);
            assert!(shared.file_state().unwrap().prompt.is_none());
        }
        grant(&shared);
        let (late, _) = shared.file_prompt().unwrap();
        shared.closing.store(true, Ordering::Release);
        shared.close_files();
        shared.finish_file_prompt(&late, Selection::Upload(vec!["/must-not-send".into()]));
        grant(&shared);
        assert!(shared.file_state().unwrap().prompt.is_none());
    }

    #[test]
    fn upload_paths_are_local_regular_files_and_honor_cardinality() {
        let dir = tempfile::tempdir().unwrap();
        let first = dir.path().join("first.txt");
        let second = dir.path().join("second.txt");
        fs::write(&first, b"owned upload one").unwrap();
        fs::write(&second, b"owned upload two").unwrap();
        let paths = vec![first.clone(), second.clone()];
        assert!(upload_paths(paths.clone(), false).is_none());
        assert!(upload_paths(vec![dir.path().into()], true).is_none());
        assert!(upload_paths(vec!["relative.txt".into()], true).is_none());
        let selected: Vec<_> = upload_paths(paths, true).unwrap().into_iter().collect();
        assert_eq!(
            selected,
            vec![first.to_str().unwrap(), second.to_str().unwrap()]
        );
    }

    #[test]
    fn suggestion_cannot_be_a_path_or_hide_direction_changes() {
        assert_eq!(suggested_name("../other\\report.txt"), "report.txt");
        assert_eq!(suggested_name(".\u{202e}\n."), "download");
        assert!(suggested_name(&"😀".repeat(100)).len() <= 120);
    }

    #[test]
    fn completed_download_publishes_only_its_staged_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("download.txt");
        let destination = Destination::prepare(&path).unwrap();
        fs::write(&destination.staged, b"owned download bytes").unwrap();
        assert!(!path.exists());
        assert!(destination.publish(&path).is_err());
        destination.publish(&destination.staged).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"owned download bytes");
        let stage = destination.staged.clone();
        drop(destination);
        assert!(!stage.parent().unwrap().exists());
    }

    #[test]
    fn download_rejects_invalid_paths_and_never_replaces_an_existing_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("download.txt");
        assert!(Destination::prepare(&dir.path().join("missing/file")).is_err());
        assert!(Destination::prepare(Path::new("relative.txt")).is_err());
        assert!(Destination::prepare(&dir.path().join("not-a-file/.")).is_err());
        let destination = Destination::prepare(&path).unwrap();
        fs::write(&destination.staged, b"must not replace").unwrap();
        fs::write(&path, b"keep these bytes").unwrap();
        assert_eq!(
            destination.publish(&destination.staged).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(fs::read(&path).unwrap(), b"keep these bytes");
        assert!(
            matches!(Destination::prepare(&path), Err(error) if error.kind() == io::ErrorKind::AlreadyExists)
        );
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(dir.path().join("nonexistent"), &link).unwrap();
        assert!(
            matches!(Destination::prepare(&link), Err(error) if error.kind() == io::ErrorKind::AlreadyExists)
        );
    }

    #[test]
    fn close_cancels_even_before_cef_provides_a_cancel_callback() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("download.txt");
        let shared = Callbacks::page(Some("local".into()), false, None);
        let destination = Destination::prepare(&path).unwrap();
        fs::write(&destination.staged, b"partially downloaded").unwrap();
        shared.file_state().unwrap().download = Some(Download {
            id: 1,
            destination,
            cancel: None,
            canceled: false,
        });
        shared.closing.store(true, Ordering::Release);
        shared.close_files();
        assert!(
            shared
                .file_state()
                .unwrap()
                .download
                .as_ref()
                .unwrap()
                .canceled
        );
        assert!(!path.exists());
        drop(shared);
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn dropping_an_unpublished_download_cleans_up_partial_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("download.txt");
        let destination = Destination::prepare(&path).unwrap();
        fs::write(destination.staged.with_extension("crdownload"), b"partial").unwrap();
        drop(destination);
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
    }
}
