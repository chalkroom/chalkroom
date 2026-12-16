//! Forwarded services (`protocol::tunnel`): the TCP ends of the tunnel.
//!
//! On the sharer's computer a *forward* chan connects each stream the tab opens to one of
//! the services this app was started with (`--forward`, nothing else can be reached). On a
//! viewer's computer a *listen* chan accepts connections on a loopback port and makes each
//! one a stream. Frames travel to and from the paired tab as binary WebSocket messages;
//! which member is on the other side, and whether they are allowed, is the tab's business.
//!
//! Every stream is bounded by its flow-control window, nothing that passes through is
//! logged, and everything closes when the tab asks, when the session ends or is stopped,
//! and when the tab's socket goes away.

use protocol::tunnel::{Frame, FrameKind, ReceiveWindow, SendCredit, MAX_PAYLOAD, MAX_STREAMS};
use protocol::ServiceSpec;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, Notify};
use tokio::task::AbortHandle;

/// Chans one tab may hold: every member on every service of a sharer, with room to spare.
const MAX_CHANS: usize = 64;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// A service this app may forward: `--forward [label=]host:port`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub label: String,
    pub addr: String,
}

/// `[label=]host:port`. The label is what the room sees; without one it is `Service N`.
pub fn parse_target(input: &str, index: usize) -> Result<Target, String> {
    let (label, addr) = match input.split_once('=') {
        Some((label, addr)) => (protocol::tunnel::clean_label(label), addr.trim()),
        None => (String::new(), input.trim()),
    };
    let (host, port) = addr.rsplit_once(':').ok_or_else(|| format!("{input}: expected host:port"))?;
    let host_ok = !host.is_empty() && host.chars().all(|c| c.is_ascii_alphanumeric() || ".-:[]".contains(c));
    if !host_ok || !port.parse::<u16>().is_ok_and(|p| p > 0) {
        return Err(format!("{input}: expected host:port"));
    }
    let label = if label.is_empty() { format!("Service {}", index + 1) } else { label };
    Ok(Target { label, addr: addr.to_string() })
}

/// The services as the paired tab is told (the room never sees `target`).
pub fn specs(targets: &[Target]) -> Vec<ServiceSpec> {
    targets.iter().enumerate().map(|(id, t)| ServiceSpec { id: id as u8, label: t.label.clone(), target: t.addr.clone() }).collect()
}

struct Stream {
    /// Tells this stream apart from a later one under the same number.
    token: u64,
    /// Bytes for the socket, written in order by the stream's writer.
    to_socket: mpsc::UnboundedSender<Vec<u8>>,
    credit: Arc<(Mutex<SendCredit>, Notify)>,
    window: Arc<Mutex<ReceiveWindow>>,
    tasks: Vec<AbortHandle>,
}

impl Drop for Stream {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
    }
}

enum Kind {
    Forward(String),
    Listen(AbortHandle),
}

struct Chan {
    kind: Kind,
    streams: HashMap<u32, Stream>,
}

impl Drop for Chan {
    fn drop(&mut self) {
        if let Kind::Listen(task) = &self.kind {
            task.abort();
        }
    }
}

pub struct Tunnels {
    targets: Vec<Target>,
    chans: Mutex<HashMap<u32, Chan>>,
    /// Frames for the tab (`Frame::encode_agent`).
    out: mpsc::UnboundedSender<Vec<u8>>,
    next_token: AtomicU64,
    /// Counts `close_all`: a listener that was still starting when everything closed is dropped.
    epoch: AtomicU64,
}

impl Tunnels {
    /// The tunnels, and the frames they produce for the paired tab.
    pub fn new(targets: Vec<Target>) -> (Arc<Self>, mpsc::UnboundedReceiver<Vec<u8>>) {
        let (out, frames) = mpsc::unbounded_channel();
        (Arc::new(Self { targets, chans: Mutex::new(HashMap::new()), out, next_token: AtomicU64::new(1), epoch: AtomicU64::new(0) }), frames)
    }

    pub fn targets(&self) -> &[Target] {
        &self.targets
    }

    fn send(&self, chan: u32, frame: Frame) {
        let _ = self.out.send(frame.encode_agent(chan));
    }

    /// Streams the tab opens on `chan` connect to service `service`. `None`: no such
    /// service, or too many chans. Returns the service's label.
    pub fn forward(&self, chan: u32, service: u8) -> Option<String> {
        let target = self.targets.get(service as usize)?;
        let mut chans = self.chans.lock().expect("tunnel lock");
        if chans.len() >= MAX_CHANS && !chans.contains_key(&chan) {
            return None;
        }
        chans.insert(chan, Chan { kind: Kind::Forward(target.addr.clone()), streams: HashMap::new() });
        Some(target.label.clone())
    }

    /// Listen on a loopback port: each connection becomes a stream on `chan`. Returns the port.
    pub async fn listen(self: &Arc<Self>, chan: u32) -> Option<u16> {
        if self.chans.lock().expect("tunnel lock").len() >= MAX_CHANS {
            return None;
        }
        let epoch = self.epoch.load(Ordering::SeqCst);
        // 127.0.0.1 only: never reachable from another computer.
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.ok()?;
        let port = listener.local_addr().ok()?.port();
        let tunnels = self.clone();
        let accept = tokio::spawn(async move {
            let mut next_stream: u32 = 0;
            loop {
                let Ok((socket, _)) = listener.accept().await else {
                    return;
                };
                next_stream = next_stream.wrapping_add(1);
                let stream = next_stream;
                let mut chans = tunnels.chans.lock().expect("tunnel lock");
                let Some(entry) = chans.get_mut(&chan) else {
                    continue;
                };
                // Full: the connection is dropped at once (the browser retries later).
                if entry.streams.len() >= MAX_STREAMS || entry.streams.contains_key(&stream) {
                    continue;
                }
                tunnels.send(chan, Frame::open(stream));
                let handle = tunnels.start_stream(chan, stream, Connection::Ready(socket));
                entry.streams.insert(stream, handle);
            }
        });
        let mut chans = self.chans.lock().expect("tunnel lock");
        // The session ended while the port was being opened: nothing may outlive it.
        if self.epoch.load(Ordering::SeqCst) != epoch {
            accept.abort();
            return None;
        }
        chans.insert(chan, Chan { kind: Kind::Listen(accept.abort_handle()), streams: HashMap::new() });
        Some(port)
    }

    /// End `chan` and every connection on it.
    pub fn close_chan(&self, chan: u32) {
        self.chans.lock().expect("tunnel lock").remove(&chan);
    }

    /// End everything (stopped here, session over, tab gone).
    pub fn close_all(&self) {
        let mut chans = self.chans.lock().expect("tunnel lock");
        self.epoch.fetch_add(1, Ordering::SeqCst);
        chans.clear();
    }

    /// How many connections are open (for tests and status lines; never their content).
    pub fn open_streams(&self) -> usize {
        self.chans.lock().expect("tunnel lock").values().map(|c| c.streams.len()).sum()
    }

    /// A binary message from the tab.
    pub fn on_frame(self: &Arc<Self>, bytes: &[u8]) {
        let Some((chan, frame)) = Frame::decode_agent(bytes) else {
            return;
        };
        let mut chans = self.chans.lock().expect("tunnel lock");
        let Some(entry) = chans.get_mut(&chan) else {
            return;
        };
        let stream = frame.stream;
        match frame.kind {
            FrameKind::Open => {
                let Kind::Forward(addr) = &entry.kind else {
                    return;
                };
                if entry.streams.len() >= MAX_STREAMS || entry.streams.contains_key(&stream) {
                    self.send(chan, Frame::close(stream));
                    return;
                }
                let handle = self.start_stream(chan, stream, Connection::To(addr.clone()));
                entry.streams.insert(stream, handle);
            }
            FrameKind::Data => {
                let Some(handle) = entry.streams.get(&stream) else {
                    return;
                };
                let within = handle.window.lock().expect("window lock").received(frame.payload.len());
                if !within || handle.to_socket.send(frame.payload).is_err() {
                    entry.streams.remove(&stream);
                    self.send(chan, Frame::close(stream));
                }
            }
            FrameKind::Window => {
                let Some(handle) = entry.streams.get(&stream) else {
                    return;
                };
                let ok = handle.credit.0.lock().expect("credit lock").add(frame.credit().unwrap_or(0));
                if ok {
                    handle.credit.1.notify_one();
                } else {
                    entry.streams.remove(&stream);
                    self.send(chan, Frame::close(stream));
                }
            }
            FrameKind::Close => {
                entry.streams.remove(&stream);
            }
        }
    }

    /// The stream ended on this side (socket closed or failed): forget it and tell the tab.
    fn ended(&self, chan: u32, stream: u32, token: u64) {
        let mut chans = self.chans.lock().expect("tunnel lock");
        let Some(entry) = chans.get_mut(&chan) else {
            return;
        };
        if entry.streams.get(&stream).is_some_and(|s| s.token == token) {
            entry.streams.remove(&stream);
            self.send(chan, Frame::close(stream));
        }
    }

    fn start_stream(self: &Arc<Self>, chan: u32, stream: u32, connection: Connection) -> Stream {
        let token = self.next_token.fetch_add(1, Ordering::Relaxed);
        let (to_socket, mut from_tab) = mpsc::unbounded_channel::<Vec<u8>>();
        let credit = Arc::new((Mutex::new(SendCredit::default()), Notify::new()));
        let window = Arc::new(Mutex::new(ReceiveWindow::default()));
        let tunnels = self.clone();
        let (reader_credit, writer_window) = (credit.clone(), window.clone());
        // One task per stream: it owns the socket and ends (dropping it) when aborted.
        let task = tokio::spawn(async move {
            let socket = match connection {
                Connection::Ready(socket) => socket,
                Connection::To(addr) => match tokio::time::timeout(CONNECT_TIMEOUT, TcpStream::connect(&addr)).await {
                    Ok(Ok(socket)) => socket,
                    _ => {
                        tunnels.ended(chan, stream, token);
                        return;
                    }
                },
            };
            let _ = socket.set_nodelay(true);
            let (mut read_half, mut write_half) = socket.into_split();
            let to_tab = async {
                let mut buffer = vec![0u8; MAX_PAYLOAD];
                loop {
                    // Read only what the other side has room for.
                    let room = reader_credit.0.lock().expect("credit lock").available().min(MAX_PAYLOAD as u32) as usize;
                    if room == 0 {
                        reader_credit.1.notified().await;
                        continue;
                    }
                    match read_half.read(&mut buffer[..room]).await {
                        Ok(n) if n > 0 => {
                            reader_credit.0.lock().expect("credit lock").take(n);
                            tunnels.send(chan, Frame::data(stream, &buffer[..n]));
                        }
                        _ => return,
                    }
                }
            };
            let to_service = async {
                while let Some(bytes) = from_tab.recv().await {
                    if write_half.write_all(&bytes).await.is_err() {
                        return;
                    }
                    let confirm = writer_window.lock().expect("window lock").delivered(bytes.len());
                    if let Some(credit) = confirm {
                        tunnels.send(chan, Frame::window(stream, credit));
                    }
                }
            };
            // Either direction ending ends the connection.
            tokio::select! {
                _ = to_tab => {},
                _ = to_service => {},
            }
            tunnels.ended(chan, stream, token);
        });
        Stream { token, to_socket, credit, window, tasks: vec![task.abort_handle()] }
    }
}

enum Connection {
    Ready(TcpStream),
    To(String),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_targets_from_the_command_line() {
        assert_eq!(parse_target("127.0.0.1:8188", 0), Ok(Target { label: "Service 1".into(), addr: "127.0.0.1:8188".into() }));
        assert_eq!(parse_target("ComfyUI=127.0.0.1:8188", 0), Ok(Target { label: "ComfyUI".into(), addr: "127.0.0.1:8188".into() }));
        assert_eq!(parse_target(" My  NAS =nas.local:443", 2).unwrap().label, "My NAS");
        assert_eq!(parse_target("[::1]:8080", 1).unwrap().addr, "[::1]:8080");
        for bad in ["", "localhost", "host:0", "host:99999", "a b:80", "http://host:80", "=host:"] {
            assert!(parse_target(bad, 0).is_err(), "{bad}");
        }
        let targets = vec![parse_target("a=h:1", 0).unwrap(), parse_target("h:2", 1).unwrap()];
        let specs = specs(&targets);
        assert_eq!((specs[1].id, specs[1].label.as_str(), specs[1].target.as_str()), (1, "Service 2", "h:2"));
    }
}
