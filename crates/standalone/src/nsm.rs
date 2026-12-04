use crate::project;
use repeat_after_me::Shared;
use rosc::{OscMessage, OscPacket, OscType};
use std::collections::VecDeque;
use std::io;
use std::net::{SocketAddr, ToSocketAddrs, UdpSocket};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

const ANNOUNCE: &str = "/nsm/server/announce";
const OPEN: &str = "/nsm/client/open";
const SAVE: &str = "/nsm/client/save";
pub const ERR_GENERAL: i32 = -1;
pub const ERR_NOT_NOW: i32 = -8;
pub const ERR_BAD_PROJECT: i32 = -9;
pub const ERR_CREATE_FAILED: i32 = -10;

#[derive(Debug)]
pub struct OpenRequest {
    pub path: PathBuf,
    pub display_name: String,
    pub client_id: String,
}

#[derive(Debug)]
pub struct NsmError {
    pub code: i32,
    pub message: String,
}

impl NsmError {
    pub fn new(code: i32, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

type SaveResult = Result<u64, NsmError>;

pub struct NsmClient {
    socket: UdpSocket,
    messages: VecDeque<OscMessage>,
    pub manager: String,
    pub display_name: String,
    project: Option<PathBuf>,
    saved_revision: u64,
    last_dirty: Option<bool>,
    saving: Option<mpsc::Receiver<SaveResult>>,
}

impl NsmClient {
    pub fn connect(address: &str, executable: &str, shutdown: &AtomicBool) -> Result<Self, String> {
        let server = server_address(address)?;
        let socket = UdpSocket::bind(if server.is_ipv4() {
            "0.0.0.0:0"
        } else {
            "[::]:0"
        })
        .map_err(|error| format!("Cannot open the NSM socket: {error}"))?;
        socket
            .connect(server)
            .map_err(|error| format!("Cannot reach NSM: {error}"))?;
        socket
            .set_nonblocking(true)
            .map_err(|error| format!("Cannot configure NSM: {error}"))?;
        let mut client = Self {
            socket,
            messages: VecDeque::new(),
            manager: String::new(),
            display_name: String::new(),
            project: None,
            saved_revision: 0,
            last_dirty: None,
            saving: None,
        };
        client.send(
            ANNOUNCE,
            vec![
                "repeat_after_me".into(),
                ":dirty:".into(),
                executable.into(),
                OscType::Int(1),
                OscType::Int(0),
                OscType::Int(std::process::id() as i32),
            ],
        )?;
        let deadline = Instant::now() + Duration::from_secs(10);
        while !shutdown.load(Ordering::Relaxed) {
            if Instant::now() >= deadline {
                return Err("NSM did not answer the announce request within 10 seconds.".into());
            }
            if let Some(message) = client.receive()? {
                match (message.addr.as_str(), message.args.as_slice()) {
                    (
                        "/reply",
                        [OscType::String(path), OscType::String(_), OscType::String(manager), OscType::String(_)],
                    ) if path == ANNOUNCE => {
                        client.manager = manager.clone();
                        return Ok(client);
                    }
                    (
                        "/error",
                        [OscType::String(path), OscType::Int(_), OscType::String(error)],
                    ) if path == ANNOUNCE => {
                        return Err(format!("NSM rejected the application: {error}"));
                    }
                    (OPEN | SAVE, _) => {
                        client.error(
                            &message.addr,
                            &NsmError::new(ERR_NOT_NOW, "The NSM handshake is not complete."),
                        )?;
                    }
                    _ => {}
                }
            } else {
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        Err("Application shutdown requested.".into())
    }

    pub fn wait_open(&mut self, shutdown: &AtomicBool) -> Result<OpenRequest, String> {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !shutdown.load(Ordering::Relaxed) {
            if Instant::now() >= deadline {
                return Err("NSM did not send a session open request within 10 seconds.".into());
            }
            if let Some(message) = self.receive()? {
                match message.addr.as_str() {
                    OPEN => match parse_open(&message.args) {
                        Ok(request) => return Ok(request),
                        Err(error) => self.error(OPEN, &error)?,
                    },
                    SAVE => self.error(SAVE, &NsmError::new(ERR_NOT_NOW, "No session is open."))?,
                    _ => {}
                }
            } else {
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        Err("Application shutdown requested.".into())
    }

    fn send(&self, address: &str, args: Vec<OscType>) -> Result<(), String> {
        let bytes = rosc::encoder::encode(&OscPacket::Message(OscMessage {
            addr: address.into(),
            args,
        }))
        .map_err(|error| format!("Cannot encode an NSM message: {error}"))?;
        self.socket
            .send(&bytes)
            .map_err(|error| format!("Cannot send to NSM: {error}"))?;
        Ok(())
    }

    fn receive(&mut self) -> Result<Option<OscMessage>, String> {
        if let Some(message) = self.messages.pop_front() {
            return Ok(Some(message));
        }
        let mut buffer = [0; 65_536];
        let length = match self.socket.recv(&mut buffer) {
            Ok(length) => length,
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(None),
            Err(error) => return Err(format!("Cannot receive from NSM: {error}")),
        };
        let (remaining, packet) = rosc::decoder::decode_udp(&buffer[..length])
            .map_err(|error| format!("NSM sent an invalid OSC packet: {error}"))?;
        if !remaining.is_empty() {
            return Err("NSM sent unexpected data after an OSC packet.".into());
        }
        self.enqueue(packet);
        Ok(self.messages.pop_front())
    }

    fn enqueue(&mut self, packet: OscPacket) {
        match packet {
            OscPacket::Message(message) => self.messages.push_back(message),
            OscPacket::Bundle(bundle) => {
                for packet in bundle.content {
                    self.enqueue(packet);
                }
            }
        }
    }

    fn reply(&self, path: &str, message: &str) -> Result<(), String> {
        self.send("/reply", vec![path.into(), message.into()])
    }

    fn error(&self, path: &str, error: &NsmError) -> Result<(), String> {
        self.send(
            "/error",
            vec![
                path.into(),
                OscType::Int(error.code),
                error.message.clone().into(),
            ],
        )
    }

    pub fn open_failed(&self, error: &NsmError) -> Result<(), String> {
        self.error(OPEN, error)
    }

    pub fn opened(&mut self, request: OpenRequest, revision: u64) -> Result<(), String> {
        self.project = Some(request.path);
        self.display_name = request.display_name;
        self.saved_revision = revision;
        self.reply(OPEN, "Session opened.")?;
        self.send_dirty(false)
    }

    fn send_dirty(&mut self, dirty: bool) -> Result<(), String> {
        if self.last_dirty != Some(dirty) {
            self.send(
                if dirty {
                    "/nsm/client/is_dirty"
                } else {
                    "/nsm/client/is_clean"
                },
                vec![],
            )?;
            self.last_dirty = Some(dirty);
        }
        Ok(())
    }

    pub fn is_saving(&self) -> bool {
        self.saving.is_some()
    }

    pub fn is_dirty(&self, shared: &Shared) -> bool {
        shared.revision.load(Ordering::Relaxed) != self.saved_revision
    }

    fn start_save(&mut self, shared: Arc<Shared>) -> Result<(), String> {
        if self.saving.is_some() {
            return self.error(
                SAVE,
                &NsmError::new(ERR_NOT_NOW, "A session save is already running."),
            );
        }
        let Some(project) = self.project.clone() else {
            return self.error(SAVE, &NsmError::new(ERR_NOT_NOW, "No session is open."));
        };
        let (sender, receiver) = mpsc::channel();
        match std::thread::Builder::new()
            .name("session-save".into())
            .spawn(move || {
                let result = shared
                    .snapshot(Duration::from_secs(15))
                    .map_err(|error| NsmError::new(ERR_NOT_NOW, error))
                    .and_then(|(state, revision)| {
                        project::save(&project, &state).map_err(|error| {
                            NsmError::new(ERR_GENERAL, format!("Cannot save the session: {error}"))
                        })?;
                        Ok(revision)
                    });
                if sender.send(result).is_err() {
                    eprintln!(
                        "The application closed before the NSM save result could be delivered."
                    );
                }
            }) {
            Ok(_) => self.saving = Some(receiver),
            Err(error) => self.error(
                SAVE,
                &NsmError::new(
                    ERR_GENERAL,
                    format!("Cannot start the save worker: {error}"),
                ),
            )?,
        }
        Ok(())
    }

    pub fn poll(&mut self, shared: &Arc<Shared>) -> Result<(), String> {
        if let Some(receiver) = &self.saving {
            match receiver.try_recv() {
                Ok(result) => {
                    self.saving = None;
                    match result {
                        Ok(revision) => {
                            self.saved_revision = revision;
                            self.reply(SAVE, "Session saved.")?;
                        }
                        Err(error) => {
                            self.error(SAVE, &error)?;
                            return Err(error.message);
                        }
                    }
                }
                Err(mpsc::TryRecvError::Empty) => {}
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.saving = None;
                    let error =
                        NsmError::new(ERR_GENERAL, "The session save worker stopped unexpectedly.");
                    self.error(SAVE, &error)?;
                    return Err(error.message);
                }
            }
        }
        for _ in 0..32 {
            let Some(message) = self.receive()? else {
                break;
            };
            match message.addr.as_str() {
                SAVE if message.args.is_empty() => self.start_save(shared.clone())?,
                SAVE => self.error(
                    SAVE,
                    &NsmError::new(ERR_GENERAL, "Save does not accept arguments."),
                )?,
                OPEN => self.error(
                    OPEN,
                    &NsmError::new(
                        ERR_NOT_NOW,
                        "Restart the application to open another session.",
                    ),
                )?,
                _ => {}
            }
        }
        self.send_dirty(self.is_dirty(shared))
    }
}

fn server_address(address: &str) -> Result<SocketAddr, String> {
    let url = url::Url::parse(address).map_err(|error| format!("Invalid NSM_URL: {error}"))?;
    if url.scheme() != "osc.udp"
        || url.path() != "/" && !url.path().is_empty()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err("NSM_URL must use osc.udp://hostname:port/.".into());
    }
    let host = url.host_str().ok_or("NSM_URL has no hostname.")?;
    let port = url
        .port()
        .filter(|port| *port != 0)
        .ok_or("NSM_URL has no valid port.")?;
    (host.trim_matches(['[', ']']), port)
        .to_socket_addrs()
        .map_err(|error| format!("Cannot resolve NSM_URL: {error}"))?
        .next()
        .ok_or_else(|| "NSM_URL did not resolve to an address.".into())
}

fn parse_open(arguments: &[OscType]) -> Result<OpenRequest, NsmError> {
    match arguments {
        [OscType::String(path), OscType::String(display_name), OscType::String(client_id)]
            if PathBuf::from(path).is_absolute() && !client_id.is_empty() && !client_id.contains([':', '\0']) =>
        {
            Ok(OpenRequest { path: path.into(), display_name: display_name.clone(), client_id: client_id.clone() })
        }
        _ => Err(NsmError::new(ERR_BAD_PROJECT, "Open requires an absolute project path, a display name, and a valid client identifier.")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use repeat_after_me::{Action, Command, Engine, MidiEvent, TrackSettings, TRACKS};
    use std::sync::atomic::AtomicUsize;

    fn send(socket: &UdpSocket, peer: SocketAddr, address: &str, args: Vec<OscType>) {
        let packet = rosc::encoder::encode(&OscPacket::Message(OscMessage {
            addr: address.into(),
            args,
        }))
        .unwrap();
        socket.send_to(&packet, peer).unwrap();
    }

    fn receive(socket: &UdpSocket) -> (OscMessage, SocketAddr) {
        let mut bytes = [0; 65_536];
        let (length, peer) = socket.recv_from(&mut bytes).unwrap();
        match rosc::decoder::decode_udp(&bytes[..length]).unwrap().1 {
            OscPacket::Message(message) => (message, peer),
            _ => panic!("Expected an OSC message."),
        }
    }

    #[test]
    fn manager_handshake_save_dirty_notifications_and_recording_errors() {
        let manager = UdpSocket::bind("127.0.0.1:0").unwrap();
        manager
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let address = format!("osc.udp://{}/", manager.local_addr().unwrap());
        let directory = tempfile::tempdir().unwrap();
        let project_path = directory.path().join("repeat_after_me.instance");
        let path = project_path.clone();
        let phase = Arc::new(AtomicUsize::new(0));
        let server_phase = phase.clone();
        let server = std::thread::spawn(move || {
            let (announce, peer) = receive(&manager);
            assert_eq!(announce.addr, ANNOUNCE);
            assert_eq!(
                &announce.args[..3],
                &[
                    OscType::String("repeat_after_me".into()),
                    OscType::String(":dirty:".into()),
                    OscType::String("/custom/looper".into()),
                ]
            );
            assert_eq!(&announce.args[3..5], &[OscType::Int(1), OscType::Int(0)]);
            send(
                &manager,
                peer,
                "/reply",
                vec![
                    ANNOUNCE.into(),
                    "Welcome".into(),
                    "RaySession".into(),
                    ":optional-gui:".into(),
                ],
            );
            send(
                &manager,
                peer,
                OPEN,
                vec![
                    path.to_str().unwrap().into(),
                    "Test session".into(),
                    "repeat_after_me.nTEST".into(),
                ],
            );
            let (opened, source) = receive(&manager);
            assert_eq!(source, peer);
            assert_eq!(opened.addr, "/reply");
            assert_eq!(opened.args[0], OscType::String(OPEN.into()));
            let (clean, source) = receive(&manager);
            assert_eq!(source, peer);
            assert_eq!(clean.addr, "/nsm/client/is_clean");
            let (dirty, source) = receive(&manager);
            assert_eq!(source, peer);
            assert_eq!(dirty.addr, "/nsm/client/is_dirty");
            send(&manager, peer, SAVE, vec![]);
            let (saved, source) = receive(&manager);
            assert_eq!(source, peer);
            assert_eq!(saved.addr, "/reply");
            assert_eq!(saved.args[0], OscType::String(SAVE.into()));
            assert!(project::load(&path).unwrap().is_some());
            assert_eq!(receive(&manager).0.addr, "/nsm/client/is_clean");
            server_phase.store(1, Ordering::Release);
            assert_eq!(receive(&manager).0.addr, "/nsm/client/is_dirty");
            send(&manager, peer, SAVE, vec![]);
            let (failed, source) = receive(&manager);
            assert_eq!(source, peer);
            assert_eq!(failed.addr, "/error");
            assert_eq!(failed.args[0], OscType::String(SAVE.into()));
            assert_eq!(failed.args[1], OscType::Int(ERR_NOT_NOW));
        });
        let shutdown = AtomicBool::new(false);
        let mut client = NsmClient::connect(&address, "/custom/looper", &shutdown).unwrap();
        let request = client.wait_open(&shutdown).unwrap();
        assert_eq!(request.client_id, "repeat_after_me.nTEST");
        assert_eq!(request.path, project_path);
        let shared = Arc::new(Shared::default());
        let mut engine = Engine::new(shared.clone(), 100, 2).unwrap();
        shared.send(Command::Trigger(0, Action::Record)).unwrap();
        shared.send(Command::Trigger(0, Action::Start)).unwrap();
        engine.begin_block(false);
        engine.process_frame([0.25, -0.5], [[0.0; 2]; TRACKS]);
        shared.send(Command::Trigger(0, Action::Stop)).unwrap();
        shared
            .send(Command::Learn(Some((0, Action::Start))))
            .unwrap();
        engine.begin_block(false);
        engine.midi(MidiEvent::from_bytes(&[0x91, 60, 127]).unwrap());
        client
            .opened(request, shared.revision.load(Ordering::Relaxed))
            .unwrap();
        shared
            .send(Command::Configure(
                1,
                TrackSettings {
                    master: false,
                    threshold: true,
                    level_db: -18.0,
                    tempo_sync: false,
                },
            ))
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut recording = false;
        let mut save_failed = false;
        while !server.is_finished() {
            assert!(Instant::now() < deadline, "The NSM exchange timed out.");
            if !recording && phase.load(Ordering::Acquire) == 1 {
                shared.send(Command::Trigger(0, Action::Record)).unwrap();
                shared.send(Command::Trigger(0, Action::Start)).unwrap();
                recording = true;
            }
            engine.begin_block(false);
            engine.publish();
            if let Err(error) = client.poll(&shared) {
                assert!(error.contains("Stop recording"));
                save_failed = true;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        server.join().unwrap();
        assert!(save_failed);
        let state = project::load(&project_path).unwrap().unwrap();
        assert_eq!(state.seconds, 2);
        assert_eq!(state.tracks[0].audio, [[0.25, -0.5]]);
        assert_eq!(state.tracks[0].bindings[0], Some(128 + 60));
        assert!(!state.tracks[1].settings.master);
        assert!(state.tracks[1].settings.threshold);
        assert_eq!(state.tracks[1].settings.level_db, -18.0);
    }

    #[test]
    fn invalid_urls_and_open_arguments_are_rejected() {
        for address in [
            "not a URL",
            "osc.tcp://localhost:9000/",
            "osc.udp://localhost/",
            "osc.udp://localhost:0/",
            "osc.udp://localhost:9000/other",
        ] {
            assert!(server_address(address).is_err());
        }
        assert!(server_address("osc.udp://127.0.0.1:9000/").is_ok());
        assert!(server_address("osc.udp://[::1]:9000/").is_ok());
        assert!(parse_open(&["relative".into(), "Name".into(), "client.id".into()]).is_err());
        assert!(parse_open(&["/session".into(), "Name".into(), "bad:name".into()]).is_err());
        assert!(parse_open(&[]).is_err());
    }
}
