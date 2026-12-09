//! Audio over WebRTC, beside `/audio` (CORE-API 11, 2026-11-28): one UDP port (`--rtc-port`) for every phone, one
//! ICE-lite peer connection per musician, and each musician's mix (the same packets as `/audio`, section 6) on the
//! phone's data channel labelled "audio", one binary message per packet.
//!
//! str0m is sans-IO: this module owns the sockets and drives every `Rtc` from one task. Each mutation (a datagram, a
//! timeout, a packet written) is followed by a full drain of `poll_output` before the next one, which is str0m's
//! rule. One socket is bound per local address on the one port, because ICE must send from the address it was
//! reached on (str0m drops a binding request that did not arrive on a local candidate). A phone's mix arrives on its
//! own `engine.phone_audio` stream, forwarded into the driver's queue; a channel with no room drops the packet, so a
//! slow channel never holds the audio source.

use crate::app::AppState;
use crate::auth::ConnId;
use bytes::Bytes;
use std::collections::BTreeMap;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};
use str0m::change::SdpOffer;
use str0m::channel::ChannelId;
use str0m::net::{Protocol, Receive};
use str0m::{Candidate, Event, IceConnectionState, Input, Output, Rtc};
use tokio::net::UdpSocket;
use tokio::sync::{Notify, mpsc, oneshot};
use wl_audio::EngineCommand;
use wl_core::types::MusicianId;

/// The largest datagram str0m may hand us (a full packet is 528 bytes).
const MAX_DATAGRAM: usize = 2048;
/// The queue between a phone's engine stream and the driver task: full means the packet is dropped.
const PACKET_QUEUE: usize = 64;
/// The queue between the sockets' readers and the driver task: full means a datagram is dropped.
const DATAGRAM_QUEUE: usize = 256;
/// How long the driver sleeps when no peer asks for a sooner wake-up.
const MAX_IDLE: Duration = Duration::from_secs(1);
/// The data channel a phone's mix travels on.
const AUDIO_LABEL: &str = "audio";

/// The WebRTC path, as the app sees it: it talks to the driver task over a channel.
pub struct RtcService {
    tx: mpsc::UnboundedSender<Command>,
    port: u16,
}

enum Command {
    /// Accept this phone's offer; the SDP answer, or why it could not be made.
    Offer {
        musician_id: MusicianId,
        /// The socket that made it: the seat must still be its own when the offer and the channel are accepted.
        conn: ConnId,
        offer: SdpOffer,
        reply: oneshot::Sender<Result<String, OfferError>>,
    },
    /// Close this musician's peer connection (`kill_audio`).
    Close { musician_id: MusicianId },
}

/// Why an `rtc.offer` got no answer.
pub enum OfferError {
    /// The seat moved: the phone left, was released or was taken over (CORE-API 11, 2026-11-30).
    Seat,
    /// The offer itself: str0m would not make an answer.
    Sdp(String),
}

impl RtcService {
    /// The UDP port actually bound (`--rtc-port 0` gets a free one).
    pub fn port(&self) -> u16 {
        self.port
    }

    /// Closes a musician's peer connection, if one is open.
    pub fn close(&self, musician_id: &str) {
        let _ = self.tx.send(Command::Close { musician_id: musician_id.to_string() });
    }

    /// Queues this phone's offer. The caller holds the app lock that `kill_audio` holds when it queues `Close`, so
    /// the two can never overtake each other (CORE-API 11, 2026-11-30); the answer is awaited outside the lock.
    pub fn queue_offer(
        &self,
        musician_id: &MusicianId,
        conn: ConnId,
        offer: SdpOffer,
    ) -> oneshot::Receiver<Result<String, OfferError>> {
        let (reply, answer) = oneshot::channel();
        let _ = self.tx.send(Command::Offer { musician_id: musician_id.clone(), conn, offer, reply });
        answer
    }
}

/// Binds the UDP sockets on `port` (0 = any free one) and starts the driver task: one socket per local address
/// (127.0.0.1 and every LAN address of this PC), all on that one port, as the answer's host candidates. A bind
/// failure is the caller's to report: the rest of the server runs without the WebRTC path.
pub fn start(port: u16, app: &Arc<AppState>) -> std::io::Result<Arc<RtcService>> {
    let mut sockets: BTreeMap<SocketAddr, Arc<UdpSocket>> = BTreeMap::new();
    let mut candidates = Vec::new();
    let mut bound = None;
    for ip in local_ips() {
        match bind(ip, bound.unwrap_or(port)) {
            Ok(socket) => {
                let addr = socket.local_addr()?;
                bound = Some(addr.port());
                match Candidate::host(addr, "udp") {
                    Ok(candidate) => candidates.push(candidate),
                    Err(e) => eprintln!("wedgeless: WebRTC: no candidate for {addr}: {e}"),
                }
                sockets.insert(addr, Arc::new(socket));
            }
            // The first address must bind (the port is the whole path); a LAN address that cannot is left out.
            Err(e) if bound.is_none() => return Err(e),
            Err(e) => eprintln!("wedgeless: WebRTC: no socket on {ip}:{port}: {e}"),
        }
    }
    let port = bound.ok_or_else(|| std::io::Error::other("no local address to bind"))?;
    let (tx, commands) = mpsc::unbounded_channel();
    crate::supervise::spawn_vital(drive(sockets, candidates, commands, Arc::downgrade(app)));
    Ok(Arc::new(RtcService { tx, port }))
}

/// 127.0.0.1, then every LAN address of this PC, best first, without duplicates.
fn local_ips() -> Vec<Ipv4Addr> {
    let mut ips = vec![Ipv4Addr::LOCALHOST];
    for ip in crate::network::candidates().iter().filter_map(|s| s.parse::<Ipv4Addr>().ok()) {
        if !ips.contains(&ip) {
            ips.push(ip);
        }
    }
    ips
}

fn bind(ip: Ipv4Addr, port: u16) -> std::io::Result<UdpSocket> {
    let socket = std::net::UdpSocket::bind(SocketAddr::from((ip, port)))?;
    socket.set_nonblocking(true)?;
    UdpSocket::from_std(socket)
}

/// One phone's peer connection.
struct Peer {
    rtc: Rtc,
    musician_id: MusicianId,
    /// The socket that made the offer: the seat must still be its own at the accept and at the channel open.
    conn: ConnId,
    /// The "audio" data channel, once the phone opened it.
    audio: Option<ChannelId>,
    /// The generation this channel opened in `Inner::audio` (the same book as `/audio`), once the channel is open.
    generation: Option<u64>,
    /// Ends this peer's packet forwarder when the peer goes.
    stop: Arc<Notify>,
    /// When str0m wants to be driven again.
    next: Instant,
}

/// What every drain needs beside the peer: the queue the packets go into, and the app for the seat, the one book of
/// audio paths and the engine's `PhoneJoined` / `PhoneLeft`.
#[derive(Clone)]
struct Ctx {
    app: Weak<AppState>,
    packets: mpsc::Sender<(MusicianId, Bytes)>,
}

/// The one task that owns the sockets and every peer connection.
async fn drive(
    sockets: BTreeMap<SocketAddr, Arc<UdpSocket>>,
    candidates: Vec<Candidate>,
    mut commands: mpsc::UnboundedReceiver<Command>,
    app: Weak<AppState>,
) {
    // One reader per socket: a datagram arrives with the local address it was sent to, which is the `destination`
    // str0m needs to match it against the local candidates. A full queue drops the datagram; ICE retransmits.
    let (datagram_tx, mut datagrams) = mpsc::channel::<(SocketAddr, SocketAddr, Bytes)>(DATAGRAM_QUEUE);
    for (local, socket) in sockets.clone() {
        let tx = datagram_tx.clone();
        tokio::spawn(async move {
            let mut buf = vec![0u8; MAX_DATAGRAM];
            loop {
                match socket.recv_from(&mut buf).await {
                    Ok((n, source)) => {
                        let _ = tx.try_send((local, source, Bytes::copy_from_slice(&buf[..n])));
                    }
                    Err(e) => {
                        eprintln!("wedgeless: WebRTC socket on {local} read failed: {e}");
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                }
            }
        });
    }
    let (packet_tx, mut packets) = mpsc::channel::<(MusicianId, Bytes)>(PACKET_QUEUE);
    let ctx = Ctx { app, packets: packet_tx };
    let mut peers: BTreeMap<MusicianId, Peer> = BTreeMap::new();
    let mut wake = Instant::now() + MAX_IDLE;
    loop {
        let sleep = tokio::time::sleep_until(tokio::time::Instant::from_std(wake));
        tokio::pin!(sleep);
        tokio::select! {
            biased;
            // Audio first, then commands (CORE-API 11, 2026-11-30): a packet already in hand is never held behind a
            // control message, and the queue is bounded, so a command is never starved.
            packet = packets.recv() => {
                if let Some((musician_id, bytes)) = packet {
                    if let Some(peer) = peers.get_mut(&musician_id) {
                        send_audio(peer, &bytes);
                        drain(peer, &sockets, &ctx);
                    }
                }
            }
            command = commands.recv() => match command {
                Some(Command::Offer { musician_id, conn, offer, reply }) => {
                    let answer = accept(&musician_id, conn, offer, &candidates, &sockets, &ctx, &mut peers);
                    let _ = reply.send(answer);
                }
                Some(Command::Close { musician_id }) => {
                    if let Some(peer) = peers.remove(&musician_id) {
                        end_peer(peer, &ctx);
                    }
                }
                None => break,
            },
            datagram = datagrams.recv() => {
                if let Some((local, source, bytes)) = datagram {
                    let Ok(contents) = (&bytes[..]).try_into() else { continue };
                    let input = Input::Receive(Instant::now(), Receive { proto: Protocol::Udp, source, destination: local, contents });
                    if let Some(peer) = peers.values_mut().find(|p| p.rtc.accepts(&input)) {
                        if peer.rtc.handle_input(input).is_ok() {
                            drain(peer, &sockets, &ctx);
                        } else {
                            peer.rtc.disconnect();
                        }
                    }
                }
            }
            _ = &mut sleep => {
                let now = Instant::now();
                for peer in peers.values_mut() {
                    if peer.rtc.is_alive() && peer.rtc.handle_input(Input::Timeout(now)).is_ok() {
                        drain(peer, &sockets, &ctx);
                    } else {
                        peer.rtc.disconnect();
                    }
                }
            }
        }
        // A connection that went (a close, ICE disconnected, a failed handshake) takes its forwarder with it.
        let gone: Vec<MusicianId> = peers.iter().filter(|(_, p)| !p.rtc.is_alive()).map(|(id, _)| id.clone()).collect();
        for musician_id in gone {
            if let Some(peer) = peers.remove(&musician_id) {
                end_peer(peer, &ctx);
            }
        }
        wake = peers.values().map(|p| p.next).min().unwrap_or_else(|| Instant::now() + MAX_IDLE);
    }
}
/// ICE-lite, host candidates for every local address, this phone's offer accepted; the answer's SDP. The offer is
/// bound to the seat it came from (CORE-API 11, 2026-11-30): a phone that lost it while the offer waited gets no
/// connection. The mix is not subscribed here; the channel opening does that, as a `/audio` socket opening does.
fn accept(
    musician_id: &MusicianId,
    conn: ConnId,
    offer: SdpOffer,
    candidates: &[Candidate],
    sockets: &BTreeMap<SocketAddr, Arc<UdpSocket>>,
    ctx: &Ctx,
    peers: &mut BTreeMap<MusicianId, Peer>,
) -> Result<String, OfferError> {
    let app = ctx.app.upgrade().ok_or(OfferError::Seat)?;
    if app.lock().seats.holder(musician_id) != Some(conn) {
        return Err(OfferError::Seat);
    }
    let mut rtc = Rtc::builder().set_ice_lite(true).build(Instant::now());
    for candidate in candidates {
        let _ = rtc.add_local_candidate(candidate.clone());
    }
    let answer = rtc
        .sdp_api()
        .accept_offer(offer)
        .map_err(|e| OfferError::Sdp(format!("the offer cannot be accepted: {e}")))?;
    let mut peer = Peer {
        rtc,
        musician_id: musician_id.clone(),
        conn,
        audio: None,
        generation: None,
        stop: Arc::new(Notify::new()),
        next: Instant::now() + MAX_IDLE,
    };
    drain(&mut peer, sockets, ctx);
    // One connection per musician: a new offer (a reconnect, a takeover) replaces the old one.
    if let Some(old) = peers.insert(musician_id.clone(), peer) {
        end_peer(old, ctx);
    }
    Ok(answer.to_sdp_string())
}

/// This peer goes: its packet forwarder stops, and a path that is still the newest says the phone left (CORE-API 11,
/// 2026-11-30: `/audio` and a peer share one generation per musician, so a superseded path stays quiet).
fn end_peer(peer: Peer, ctx: &Ctx) {
    peer.stop.notify_one();
    let Some(generation) = peer.generation else { return };
    let Some(app) = ctx.app.upgrade() else { return };
    let newest = AppState::end_audio_generation(&mut app.lock(), &peer.musician_id, generation);
    if newest {
        app.engine_fire(EngineCommand::PhoneLeft { musician_id: peer.musician_id });
    }
}

/// This packet on the phone's "audio" channel: one binary message. No channel yet, or no room in it, drops it.
fn send_audio(peer: &mut Peer, bytes: &[u8]) {
    let Some(id) = peer.audio else { return };
    let Some(mut channel) = peer.rtc.channel(id) else { return };
    let _ = channel.write(true, bytes);
}

/// Drains str0m's output: datagrams go out from the address they belong to, events are applied, and the timeout it
/// wants is kept.
fn drain(peer: &mut Peer, sockets: &BTreeMap<SocketAddr, Arc<UdpSocket>>, ctx: &Ctx) {
    loop {
        match peer.rtc.poll_output() {
            Ok(Output::Transmit(transmit)) => {
                let socket = sockets.get(&transmit.source).or_else(|| sockets.values().next());
                // A full socket buffer drops the datagram: ICE retransmits, and audio is never blocked.
                if let Some(socket) = socket {
                    let _ = socket.try_send_to(&transmit.contents, transmit.destination);
                }
            }
            Ok(Output::Timeout(next)) => {
                peer.next = next;
                return;
            }
            Ok(Output::Event(event)) => on_event(peer, ctx, event),
            Err(_) => {
                peer.rtc.disconnect();
                peer.next = Instant::now() + MAX_IDLE;
                return;
            }
        }
    }
}

fn on_event(peer: &mut Peer, ctx: &Ctx, event: Event) {
    match event {
        Event::ChannelOpen(id, label) if label == AUDIO_LABEL => open_channel(peer, ctx, id),
        Event::IceConnectionStateChange(IceConnectionState::Disconnected) => peer.rtc.disconnect(),
        _ => {}
    }
}

/// The phone's "audio" channel opened: this is where the path starts, exactly as a `/audio` socket opening, so the
/// engine's safe start and `PhoneJoined` happen here and nothing is subscribed before (CORE-API 11, 2026-11-30).
/// The seat is read again in the same lock, so a phone that left, was released or was taken over while the handshake
/// ran gets no stream and never takes the new holder's.
fn open_channel(peer: &mut Peer, ctx: &Ctx, id: ChannelId) {
    let Some(app) = ctx.app.upgrade() else {
        peer.rtc.disconnect();
        return;
    };
    let musician_id = peer.musician_id.clone();
    let path = {
        let mut g = app.lock();
        if g.seats.holder(&musician_id) != Some(peer.conn) {
            None
        } else {
            // The same book as `/audio`: the newest path is the only one that says the phone left, and opening one
            // path closes the other.
            let (generation, _) = AppState::new_audio_generation(&mut g, &musician_id);
            Some((generation, app.engine.phone_audio(&musician_id)))
        }
    };
    let Some((generation, mut stream)) = path else {
        peer.rtc.disconnect();
        return;
    };
    peer.audio = Some(id);
    peer.generation = Some(generation);
    let stop = peer.stop.clone();
    let packets = ctx.packets.clone();
    let forward_id = musician_id.clone();
    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = stop.notified() => break,
                packet = stream.recv() => match packet {
                    // try_send: a full queue drops the packet; it never holds the audio source.
                    Some(bytes) => {
                        if packets.try_send((forward_id.clone(), bytes)).is_err() {
                            continue;
                        }
                    }
                    None => break,
                },
            }
        }
    });
    app.engine_fire(EngineCommand::PhoneJoined { musician_id });
}
