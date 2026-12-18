use super::{
    Attachment, MAX_PNG, Record, Socket,
    adm::{self, Adm, Control, Events},
    dimensions, rfb,
};
use anyhow::{Result, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Write},
    net::Shutdown,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc,
    },
    time::Duration,
};

const FRAME_INTERVAL: Duration = Duration::from_millis(34);
const IDLE_CHECK: Duration = Duration::from_millis(150);
const REMOTE_TIMEOUT: Duration = Duration::from_secs(18);
const KEEPALIVE: Duration = Duration::from_secs(2);

#[derive(Clone)]
pub(crate) enum Route {
    Local(String),
    Attached(Attachment),
    Remote { core: Arc<crate::hc::Core>, peer: String },
}

pub(crate) struct Frame {
    pub width: u16,
    pub height: u16,
    pub pixels: Vec<u8>,
}

impl Frame {
    fn encode(self) -> Result<Value> {
        dimensions(self.width, self.height, true)?;
        let rgb: Vec<_> = self
            .pixels
            .chunks_exact(4)
            .flat_map(|pixel| [pixel[2], pixel[1], pixel[0]])
            .collect();
        let mut out = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut out, self.width.into(), self.height.into());
            encoder.set_color(png::ColorType::Rgb);
            encoder.set_compression(png::Compression::Fast);
            encoder.write_header()?.write_image_data(&rgb)?;
        }
        ensure!(out.len() <= MAX_PNG, "Desktop frame exceeds transport budget");
        Ok(json!({"frame":STANDARD.encode(out)}))
    }

    fn decode(value: &Value) -> Result<Option<Self>> {
        let Some(frame) = value["frame"].as_str() else {
            return Ok(None);
        };
        ensure!(frame.len() <= MAX_PNG.div_ceil(3) * 4, "Oversized desktop frame");
        let bytes = STANDARD.decode(frame)?;
        let mut png = png::Decoder::new(bytes.as_slice()).read_info()?;
        let info = png.info();
        let width = u16::try_from(info.width)?;
        let height = u16::try_from(info.height)?;
        dimensions(width, height, true)?;
        ensure!(
            info.color_type == png::ColorType::Rgb && info.bit_depth == png::BitDepth::Eight,
            "Invalid desktop frame pixel format"
        );
        let mut rgb = vec![0; png.output_buffer_size()];
        let size = png.next_frame(&mut rgb)?.buffer_size();
        let pixels = rgb[..size]
            .chunks_exact(3)
            .flat_map(|pixel| [pixel[2], pixel[1], pixel[0], 255])
            .collect();
        Ok(Some(Self { width, height, pixels }))
    }
}

struct Stream {
    cancel: super::Socket,
    frames: async_channel::Receiver<Frame>,
    errors: mpsc::Receiver<String>,
}

impl Stream {
    fn open(socket: Socket) -> Result<Self> {
        let cancel = socket.try_clone()?;
        let (frames, received) = async_channel::bounded(1);
        let (errors, failure) = mpsc::channel();
        std::thread::Builder::new().name("desktop-rfb".into()).spawn(move || {
            let stream = || -> Result<()> {
                let reader = rfb::Reader::connect(socket.try_clone()?)?;
                socket.set_read_timeout(None)?;
                Self::read(reader, &frames)
            };
            if let Err(error) = stream() {
                let _ = errors.send(format!("Desktop display disconnected: {error:#}"));
            }
        })?;
        Ok(Self {
            cancel,
            frames: received,
            errors: failure,
        })
    }

    fn frame(&self) -> Result<Option<Frame>> {
        if let Ok(err) = self.errors.try_recv() {
            bail!("{err}");
        }
        Ok(self.frames.try_recv().ok())
    }

    fn read(mut rfb: rfb::Reader, frames: &async_channel::Sender<Frame>) -> Result<()> {
        loop {
            let (width, height, pixels) = rfb.next_frame()?;
            if frames
                .force_send(Frame {
                    width,
                    height,
                    pixels: pixels.to_vec(),
                })
                .is_err()
            {
                return Ok(());
            }
            rfb.next_update()?;
        }
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        let _ = self.cancel.shutdown(Shutdown::Both);
    }
}

pub(crate) struct Work {
    pub action: String,
    pub params: Value,
    pub reply: Option<async_channel::Sender<Value>>,
    pub epoch: u64,
}

type Motion = Mutex<Option<(u64, Value)>>;

pub(crate) struct Desktop {
    jobs: mpsc::SyncSender<Work>,
    motion: Arc<Motion>,
    visible: Arc<AtomicBool>,
    epoch: Arc<AtomicU64>,
    pub frames: async_channel::Receiver<Frame>,
    pub state: async_channel::Receiver<Value>,
}

fn error(error: anyhow::Error) -> Value {
    json!({"error":format!("{error:#}")})
}

impl Desktop {
    pub fn start(route: Route, record: Record, create: bool) -> Result<Self> {
        let attached = matches!(route, Route::Attached(_));
        let (jobs, incoming) = mpsc::sync_channel(24);
        let (frame, frames) = async_channel::bounded(1);
        let (state, updates) = async_channel::bounded(1);
        let visible = Arc::new(AtomicBool::new(false));
        let epoch = Arc::new(AtomicU64::new(0));
        let look = visible.clone();
        let generation = epoch.clone();
        let motion = Arc::new(Motion::default());
        let pointer = motion.clone();
        std::thread::Builder::new()
            .name("desktop-session".into())
            .spawn(move || {
                let start = Session::open(route, &record, create);
                match start {
                    Ok((session, info)) => {
                        let _ = state.force_send(info);
                        run_session(session, incoming, &frame, &state, &look, &generation, &pointer);
                    }
                    Err(err) => {
                        let _ = state.force_send(connection_error(attached, err));
                    }
                }
            })?;
        Ok(Self {
            jobs,
            motion,
            visible,
            epoch,
            frames,
            state: updates,
        })
    }

    pub fn submit(&self, action: &str, params: Value, reply: Option<async_channel::Sender<Value>>) -> Result<()> {
        let epoch = self.epoch.load(Ordering::Acquire);
        if action == "input.move" && reply.is_none() {
            *self.motion.lock().unwrap() = Some((epoch, params));
            return Ok(());
        }
        if action == "pointer.button" {
            self.motion.lock().unwrap().take();
        }
        self.jobs
            .try_send(Work {
                action: action.to_owned(),
                params,
                reply,
                epoch,
            })
            .map_err(|err| match err {
                mpsc::TrySendError::Full(_) => anyhow::anyhow!("Desktop input queue is busy"),
                mpsc::TrySendError::Disconnected(_) => anyhow::anyhow!("Desktop disconnected; reconnect first"),
            })
    }

    pub fn set_visible(&self, visible: bool) {
        self.visible.store(visible, Ordering::Release);
    }

    pub fn release(&self) {
        // Cancel old work even if the bounded queue is full. The worker releases before accepting a new epoch.
        self.epoch.fetch_add(1, Ordering::AcqRel);
    }
}

fn connection_error(attached: bool, err: anyhow::Error) -> Value {
    if attached {
        json!({"status":"disconnected", "error":format!("External Desktop disconnected: {err:#}")})
    } else {
        error(err)
    }
}

fn run_session(
    mut session: Session,
    incoming: mpsc::Receiver<Work>,
    frames: &async_channel::Sender<Frame>,
    state: &async_channel::Sender<Value>,
    visible: &AtomicBool,
    generation: &AtomicU64,
    motion: &Motion,
) {
    let attached = matches!(session, Session::Attached(_));
    let mut displayed = false;
    let mut attempted = false;
    let mut last = std::time::Instant::now();
    let mut epoch = 0;
    loop {
        let job = match incoming.recv_timeout(if displayed { FRAME_INTERVAL } else { IDLE_CHECK }) {
            Ok(job) => Some(job),
            Err(mpsc::RecvTimeoutError::Timeout) => None,
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        };
        let next = generation.load(Ordering::Acquire);
        if next != epoch {
            if let Err(err) = session.perform("release", &Value::Null) {
                let _ = state.force_send(connection_error(attached, err));
                break;
            }
            epoch = next;
        }
        if let Some(Work {
            action,
            params,
            reply,
            epoch: requested,
        }) = job
        {
            if next != requested && action != "info" {
                if let Some(reply) = reply {
                    let _ = reply.try_send(json!({"error":"Desktop control changed before delivery"}));
                }
                continue;
            }
            let result = session.perform(&action, &params).unwrap_or_else(|err| {
                connection_error(attached && action == "reconnect", err)
            });
            let closed = action == "close" && result["ok"] == true;
            if matches!(action.as_str(), "resize" | "restart" | "reconnect") && result.get("error").is_none() {
                attempted = false;
            }
            if attached && action == "reconnect" {
                displayed = false;
                attempted = result.get("error").is_some();
            }
            if matches!(action.as_str(), "resize" | "restart" | "close" | "reconnect" | "info") {
                let _ = state.force_send(result.clone());
            } else if reply.is_none()
                && let Some(error) = result["error"].as_str()
            {
                let _ = state.force_send(json!({"input_error":error}));
            }
            if let Some(reply) = reply {
                let _ = reply.try_send(result);
            }
            if closed {
                break;
            }
        }
        let pending_motion = motion.lock().unwrap().take();
        if let Some((requested, params)) = pending_motion
            && requested == generation.load(Ordering::Acquire)
            && requested == epoch
        {
            if let Err(err) = session.perform("input.move", &params) {
                let _ = state.force_send(json!({"input_error":format!("{err:#}")}));
            }
        }
        let shown = visible.load(Ordering::Acquire);
        // A failed external display waits for Reconnect, including across tab switches.
        if !shown && (!attached || displayed) {
            attempted = false;
        }
        if (!shown && displayed) || (shown && !attempted) {
            attempted = shown;
            match session.show(shown) {
                Ok(()) => displayed = shown,
                Err(err) => {
                    let _ = state.force_send(connection_error(attached, err));
                    displayed = false;
                }
            }
        }
        if displayed {
            match session.frame() {
                Ok(Some(frame)) => {
                    let _ = frames.force_send(frame);
                }
                Ok(None) => {}
                Err(err) => {
                    let _ = session.show(false);
                    let _ = state.force_send(connection_error(attached, err));
                    displayed = false;
                }
            }
            last = std::time::Instant::now();
        } else if last.elapsed() >= KEEPALIVE {
            if let Session::Remote(remote) = &session {
                if let Err(err) = remote.exchange("poll", "heartbeat", Value::Null) {
                    let _ = state.force_send(error(err));
                    break;
                }
            }
            last = std::time::Instant::now();
        }
    }
}

struct Local {
    adm: Adm,
    stream: Option<Stream>,
    control: Option<Control>,
    events: Option<Events>,
}

impl Local {
    fn show(&mut self, show: bool) -> Result<()> {
        if show && self.stream.is_none() {
            self.stream = Some(Stream::open(self.adm.stream()?)?);
        }
        if !show {
            self.stream.take();
        }
        Ok(())
    }

    fn frame(&self) -> Result<Option<Frame>> {
        let Some(stream) = &self.stream else { return Ok(None) };
        stream.frame()
    }

    fn perform(&mut self, action: &str, params: &Value) -> Result<Value> {
        match action {
            "release" => {
                self.events.take();
                self.adm.perform(action, params, &mut self.control)
            }
            "window.events" => {
                if self.events.as_ref().is_none_or(|events| events.read.is_closed()) {
                    self.events = Some(self.adm.events()?);
                }
                let events = &self.events.as_ref().unwrap().read;
                Ok(json!({"events":std::iter::from_fn(|| events.try_recv().ok()).take(64).collect::<Vec<_>>()}))
            }
            "reconnect" => {
                self.stream.take();
                self.adm.info()
            }
            "close" => {
                self.stream.take();
                self.control.take();
                self.adm.destroy()?;
                Ok(json!({"ok":true}))
            }
            "resize" | "restart" => {
                let (width, height) = adm::size(params)?;
                dimensions(width, height, false)?;
                let shown = self.stream.take().is_some();
                let result = if action == "restart" {
                    self.control.take();
                    self.adm.destroy().and_then(|()| self.adm.create(width, height))
                } else {
                    self.adm.perform(action, params, &mut self.control)
                };
                if result.is_ok() {
                    self.show(shown)?;
                }
                result
            }
            _ => self.adm.perform(action, params, &mut self.control),
        }
    }
}

struct Attached {
    target: Attachment,
    adm: Adm,
    stream: Option<Stream>,
    control: Option<Control>,
    can_control: bool,
}

impl Attached {
    fn show(&mut self, show: bool) -> Result<()> {
        if !show {
            self.control.take();
            self.stream.take();
        } else if self.stream.is_none() {
            self.target.verify()?;
            let socket = self.adm.stream()?;
            self.target.verify()?;
            self.stream = Some(Stream::open(socket)?);
        }
        Ok(())
    }

    fn perform(&mut self, action: &str, params: &Value) -> Result<Value> {
        match action {
            "release" => {
                // ADM releases this connection's held input on disconnect.
                self.control.take();
                Ok(json!({"ok":true}))
            }
            "reconnect" => {
                self.show(false)?;
                let info = self.target.info(&self.adm)?;
                self.can_control = attachment_control(&info);
                Ok(info)
            }
            op if adm::interactive(op) || op == "pointer.button" => self.input(op, params),
            _ => bail!("This operation is unavailable on an external ADM session"),
        }
    }

    fn input(&mut self, action: &str, params: &Value) -> Result<Value> {
        ensure!(
            self.can_control && self.stream.as_ref().is_some_and(|stream| !stream.frames.is_closed()),
            "External Desktop control requires a live display and held-input support"
        );
        if self.control.is_none() {
            self.target.verify()?;
            let control = self.adm.control()?;
            self.target.verify()?;
            self.control = Some(control);
        }
        self.adm.perform(action, params, &mut self.control)
    }
}

#[cfg(target_os = "linux")]
#[test]
fn external_desktop_releases_by_disconnect_and_refuses_lifecycle_and_clipboard() {
    use std::{io::Read as _, os::unix::fs::DirBuilderExt as _};
    let id = format!("n-attach-{}", &super::secret().unwrap()[..16]);
    let directory = crate::test_tmp().join(&id);
    std::fs::DirBuilder::new().mode(0o700).create(&directory).unwrap();
    let target = Attachment::bind(id, directory.clone()).unwrap();
    let (local, mut peer) = Socket::pair().unwrap();
    peer.set_nonblocking(true).unwrap();
    let mut attached = Attached {
        adm: target.adm(),
        target,
        stream: None,
        control: Some(Control::from_socket(local)),
        can_control: true,
    };
    for op in ["close", "restart", "resize", "exec", "clipboard.read", "clipboard.write", "input.key"] {
        assert!(attached.perform(op, &Value::Null).is_err(), "accepted {op}");
    }
    assert_eq!(peer.read(&mut [0]).unwrap_err().kind(), std::io::ErrorKind::WouldBlock);
    assert_eq!(attached.perform("release", &Value::Null).unwrap()["ok"], true);
    assert_eq!(peer.read(&mut [0]).unwrap(), 0);
    std::fs::remove_dir(directory).unwrap();
}

#[test]
fn external_desktop_requires_all_control_capabilities() {
    let mut info = json!({"capabilities":{"control":true,"heldInput":true,"input":true}});
    assert!(attachment_control(&info));
    for feature in ["control", "heldInput", "input"] {
        info["capabilities"][feature] = json!(false);
        assert!(!attachment_control(&info), "accepted missing {feature}");
        info["capabilities"][feature] = json!(true);
    }
}

pub(crate) fn attachment_control(info: &Value) -> bool {
    let caps = &info["capabilities"];
    caps["control"] == true && caps["heldInput"] == true && caps["input"] == true
}

struct Remote {
    core: Arc<crate::hc::Core>,
    peer: String,
    session: String,
    established: bool,
}

impl Remote {
    fn exchange(&self, op: &str, action: &str, params: Value) -> Result<Value> {
        let result = self.core.call_timeout(
            "desktop.exchange",
            json!({"on":self.peer,"session":self.session,
            "request":{"op":op,"action":action,"params":params}}),
            REMOTE_TIMEOUT,
        )?;
        if let Some(error) = result["error"].as_str() {
            bail!("{error}");
        }
        Ok(result)
    }
}

impl Drop for Remote {
    fn drop(&mut self) {
        if self.established
            && let Err(error) = self.exchange("close", "disconnect", Value::Null)
        {
            tracing::debug!(%error, "Paired desktop lease ended");
        }
    }
}

enum Session {
    Local(Local),
    Attached(Attached),
    Remote(Remote),
}

impl Session {
    fn open(route: Route, record: &Record, create: bool) -> Result<(Self, Value)> {
        let size = json!({"width":record.width,"height":record.height});
        match route {
            Route::Local(namespace) => {
                let adm = Adm::new(&namespace, &record.id, false)?;
                let info = if create {
                    adm.create(record.width, record.height)?
                } else {
                    adm.info().unwrap_or_else(error)
                };
                Ok((
                    Self::Local(Local {
                        adm,
                        stream: None,
                        control: None,
                        events: None,
                    }),
                    info,
                ))
            }
            Route::Attached(target) => {
                ensure!(!create, "Cannot create an external ADM session");
                let adm = target.adm();
                let info = target.info(&adm)?;
                Ok((
                    Self::Attached(Attached {
                        target,
                        adm,
                        stream: None,
                        control: None,
                        can_control: attachment_control(&info),
                    }),
                    info,
                ))
            }
            Route::Remote { core, peer } => {
                let mut remote = Remote {
                    core,
                    peer,
                    session: record.id.clone(),
                    established: false,
                };
                // A reconnect never creates or adopts through a search.
                let action = if create { "create" } else { "resume" };
                let attempt = remote.exchange("open", action, size.clone());
                let info = match attempt {
                    Err(err) if !create && crate::hc::error_kind(&err) == Some("conflict") => {
                        // A crashed app can leave its previous lease alive briefly. The paired
                        // core checks owner plus secret before closing that lease, not ADM.
                        remote.exchange("close", "disconnect", Value::Null)?;
                        remote.exchange("open", action, size)?
                    }
                    result => result?,
                };
                remote.established = true;
                Ok((Self::Remote(remote), info))
            }
        }
    }

    fn show(&mut self, show: bool) -> Result<()> {
        match self {
            Self::Local(local) => local.show(show),
            Self::Attached(attached) => attached.show(show),
            Self::Remote(remote) => remote.exchange("poll", "visible", json!({"show":show})).map(|_| ()),
        }
    }

    fn frame(&self) -> Result<Option<Frame>> {
        match self {
            Self::Local(local) => local.frame(),
            Self::Attached(attached) => attached.stream.as_ref().map_or(Ok(None), Stream::frame),
            Self::Remote(remote) => Frame::decode(&remote.exchange("poll", "frame", Value::Null)?),
        }
    }

    fn perform(&mut self, action: &str, params: &Value) -> Result<Value> {
        match self {
            Self::Local(local) => local.perform(action, params),
            Self::Attached(attached) => attached.perform(action, params),
            Self::Remote(remote) => remote.exchange("poll", action, params.clone()),
        }
    }
}

/// Paired workers get one authenticated namespace and one session from core; nothing in the request can change these.
pub(crate) fn run_worker() -> Result<()> {
    let namespace = std::env::var("HERDR_DESKTOP_NAMESPACE")?;
    let session = std::env::var("HERDR_DESKTOP_SESSION")?;
    let adm = Adm::new(&format!("paired:{namespace}"), &session, true)?;
    let mut worker = Local {
        adm,
        stream: None,
        control: None,
        events: None,
    };
    let mut input = BufReader::new(std::io::stdin().lock());
    let mut output = std::io::stdout().lock();
    let mut connected = false;
    while !input.fill_buf()?.is_empty() {
        let request = adm::message(&mut input)?;
        let op = request["op"].as_str().unwrap_or_default();
        let action = request["action"].as_str().unwrap_or_default();
        let params = &request["params"];
        if op == "close" {
            let released = worker.perform("release", &Value::Null).unwrap_or_else(error);
            writeln!(output, "{released}")?;
            output.flush()?;
            break;
        }
        let reply = match (connected, op, action) {
            (false, "open", "resume") => {
                connected = true;
                Ok(worker
                    .adm
                    .info()
                    .unwrap_or_else(|err| json!({"status":"unavailable","reason":format!("{err:#}")})))
            }
            (false, "open", "create") => {
                connected = true;
                adm::size(params).and_then(|(width, height)| worker.adm.create(width, height))
            }
            (true, "poll", "visible") => worker.show(params["show"] == true).map(|()| json!({"ok":true})),
            (true, "poll", "heartbeat") => Ok(json!({"ok":true})),
            (true, "poll", "frame") => worker
                .frame()
                .and_then(|frame| frame.map_or(Ok(json!({})), Frame::encode)),
            (true, "poll", "restart" | "resize") => adm::size(params)
                .and_then(|(width, height)| dimensions(width, height, true))
                .and_then(|()| worker.perform(action, params)),
            (true, "poll", action) => worker.perform(action, params),
            _ => Err(anyhow::anyhow!("Invalid desktop worker request")),
        };
        writeln!(output, "{}", reply.unwrap_or_else(error))?;
        output.flush()?;
    }
    Ok(())
}

#[test]
fn remote_frame_round_trip_preserves_colors_and_bounds() {
    let frame = Frame {
        width: 2,
        height: 1,
        pixels: vec![10, 20, 30, 255, 40, 50, 60, 255],
    };
    let expected = frame.pixels.clone();
    let frame = Frame::decode(&frame.encode().unwrap()).unwrap().unwrap();
    assert_eq!((frame.width, frame.height, frame.pixels), (2, 1, expected));
    assert!(
        Frame {
            width: 4096,
            height: 4096,
            pixels: vec![]
        }
        .encode()
        .is_err()
    );
}
