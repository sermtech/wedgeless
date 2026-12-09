//! `/ws`: one task per socket (CORE-API 3, 5). Text frames go through `wl_core::protocol::decode_client`, then
//! `crate::auth::permit`, then `dispatch`; replies and pushes go out through `wl_core::protocol::encode_server`.
//! A socket with no `ping` for 6 s is dropped and its seat freed. Playback never stops because a client leaves.

use crate::app::{rej, AppState, Door, FailedWaveform, Inner, Job, Topic};
use crate::auth::{self, ConnId, Session};
use crate::flexasio;
use crate::roots;
use wl_dsp::model::{Activity, ChainItem, ModuleSource, ModuleSpec, PathKind, Profile, StereoMode};
use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade};
use axum::extract::{ConnectInfo, State};
use axum::Extension;
use axum::http::{header, HeaderMap};
use axum::response::Response;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};
use str0m::change::SdpOffer;
use wl_audio::EngineCommand;
use wl_core::library::{check_groups_change, check_setlist, check_song, SetlistProblem};
use wl_core::mixer::Applied;
use wl_core::protocol::{decode_client, encode_server, PROTOCOL};
use wl_core::routing::{self, ConfirmBook, PatchCheck};
use wl_core::types::limits::{BAND_PASSWORD_MAX_CHARS, PING_TIMEOUT_MS};
use wl_core::types::*;

/// One `/ws` connection's state.
#[derive(Debug, Clone)]
pub struct Conn {
    pub id: ConnId,
    pub peer: SocketAddr,
    pub origin: Option<String>,
    pub session: Session,
    /// The last `delta.seq` sent on this socket.
    pub seq: u64,
    pub last_ping: Instant,
}

/// Largest text frame a client may send (a song.json with its sections is far smaller).
const MAX_FRAME: usize = 4 << 20;

/// `rtc.offer` from one socket: at most `OFFERS_PER_WINDOW` in `OFFER_WINDOW`, then `busy` (CORE-API 11, 2026-11-30).
const OFFERS_PER_WINDOW: usize = 3;
const OFFER_WINDOW: Duration = Duration::from_secs(10);

/// An `rtc.offer` whose SDP is longer than this is `bad_message` before it is read (a real one is a few KB).
const MAX_SDP_LEN: usize = 16 * 1024;

/// The axum handler for `/ws` (on either door).
pub async fn upgrade(
    ws: WebSocketUpgrade,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Extension(door): Extension<Door>,
    headers: HeaderMap,
    State(app): State<Arc<AppState>>,
) -> Response {
    let origin = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()).map(str::to_string);
    ws.max_message_size(MAX_FRAME).on_upgrade(move |socket| run_socket(socket, peer, origin, door, app))
}

/// Runs one socket until it closes or times out. The engineer without a PIN needs this door's own origin.
pub async fn run_socket(mut socket: WebSocket, peer: SocketAddr, origin: Option<String>, door: Door, app: Arc<AppState>) {
    let local = auth::is_local_engineer(peer, origin.as_deref(), &app.door_origins(door));
    let session = if local { Session { role: Some(Role::Engineer), musician_id: None } } else { Session::default() };
    let (id, mut rx, kill) = app.register(session.clone(), local);
    let mut conn = Conn { id, peer, origin, session, seq: 0, last_ping: Instant::now() };
    let timeout = Duration::from_millis(PING_TIMEOUT_MS);
    'run: loop {
        let deadline = tokio::time::Instant::from_std(conn.last_ping + timeout);
        tokio::select! {
            biased;
            _ = kill.notified() => {
                app.unregister(conn.id);
                let _ = socket.send(Message::Close(Some(CloseFrame { code: 4001, reason: "seat taken over or released".into() }))).await;
                break 'run;
            }
            _ = tokio::time::sleep_until(deadline) => {
                // The seat is free before the phone sees the close.
                app.unregister(conn.id);
                let _ = socket.send(Message::Close(Some(CloseFrame { code: 4000, reason: "no ping for 6 s".into() }))).await;
                break 'run;
            }
            frame = socket.recv() => {
                let replies = match frame {
                    Some(Ok(Message::Text(text))) if is_long_command(text.as_str()) => {
                        // CORE-API 11 (2026-11-26 UI fix wave, 2026-11-27 live import, 2026-12-01 waveforms): a song
                        // import or save can take minutes. It runs beside the socket, which keeps answering pings; its
                        // reply goes out through the socket's queue.
                        let (side_app, mut side) = (app.clone(), conn.clone());
                        let text = text.to_string();
                        tokio::spawn(async move {
                            for reply in handle_text(&side_app, &mut side, &text).await {
                                side_app.send_to(side.id, reply);
                            }
                        });
                        continue 'run;
                    }
                    Some(Ok(Message::Text(text))) => handle_text(&app, &mut conn, text.as_str()).await,
                    Some(Ok(Message::Binary(_))) => vec![error_text(None, ErrorCode::BadMessage, "/ws takes JSON text frames")],
                    Some(Ok(Message::Close(_))) | Some(Err(_)) | None => break 'run,
                    Some(Ok(_)) => continue 'run,
                };
                for text in replies {
                    if socket.send(Message::Text(text.into())).await.is_err() {
                        break 'run;
                    }
                }
            }
            out = rx.recv() => {
                let Some(out) = out else { break 'run };
                if let Some(seq) = out.seq {
                    conn.seq = seq;
                }
                if socket.send(Message::Text(out.text.into())).await.is_err() {
                    break 'run;
                }
            }
        }
    }
    app.unregister(conn.id);
}

/// A command whose work can outlast the ping timeout (`song.import` converts every stem, `song.save` moves them into
/// the library and reads the catalog again, `song.render_copy` renders it, CORE-API 11, 2026-11-30 phase 6;
/// `song.waveform` reads every stem, 2026-12-01): it must not hold the socket.
fn is_long_command(text: &str) -> bool {
    serde_json::from_str::<Value>(text).is_ok_and(|v| {
        let ty = v.get("type").and_then(Value::as_str);
        matches!(ty, Some("song.import" | "song.save" | "song.render_copy" | "song.waveform"))
    })
}

fn error_text(re: Option<i64>, code: ErrorCode, message: &str) -> String {
    encode_server(&ServerMsg::Error(Rejection::new(code, message).into_reply(re)))
}

/// One text frame: the session is re-read from the registry (an admin may have changed it), then decoded,
/// permitted and dispatched; the frames to send back, in order.
async fn handle_text(app: &AppState, conn: &mut Conn, text: &str) -> Vec<String> {
    match app.session_of(conn.id) {
        Some(session) => conn.session = session,
        None => return Vec::new(),
    }
    let frame = match decode_client(text) {
        Ok(frame) => frame,
        Err(reply) => return vec![encode_server(&ServerMsg::Error(reply))],
    };
    let msgs = dispatch(app, conn, frame).await;
    msgs.iter().map(encode_server).collect()
}

fn ok(re: Option<i64>) -> Vec<ServerMsg> {
    re.map(|re| ServerMsg::Ok(OkReply::new(re))).into_iter().collect()
}

fn ok_with(re: Option<i64>, fill: impl FnOnce(&mut OkReply)) -> Vec<ServerMsg> {
    re.map(|re| {
        let mut reply = OkReply::new(re);
        fill(&mut reply);
        ServerMsg::Ok(reply)
    })
    .into_iter()
    .collect()
}

fn bad_message(e: impl ToString) -> Rejection {
    rej(ErrorCode::BadMessage, e.to_string())
}

/// Runs file work off the async threads; its failure is `bad_message`.
async fn blocking<T, E>(work: impl FnOnce() -> Result<T, E> + Send + 'static) -> Result<T, Rejection>
where
    T: Send + 'static,
    E: ToString + Send + 'static,
{
    tokio::task::spawn_blocking(work).await.map_err(bad_message)?.map_err(bad_message)
}

fn refusal_text(code: ErrorCode) -> &'static str {
    match code {
        ErrorCode::StageLocked => "The engineer has locked stage control.",
        _ => "This sign-in may not send that message.",
    }
}

/// Handles one decoded, permitted message: applies it (mixer, routing, auth, library, engine), saves state when it
/// changed, and returns what this socket gets back (the reply first, then e.g. a fresh `state` after `join`).
/// Pushes to other sockets go through the app's fan-out.
pub async fn dispatch(app: &AppState, conn: &mut Conn, frame: ClientFrame) -> Vec<ServerMsg> {
    let re = frame.id;
    if let Err(code) = auth::permit(&conn.session, &frame.msg, app.stage_locked()) {
        return vec![ServerMsg::Error(Rejection::new(code, refusal_text(code)).into_reply(re))];
    }
    match handle(app, conn, re, frame.msg).await {
        Ok(out) => out,
        Err(r) => vec![ServerMsg::Error(r.into_reply(re))],
    }
}

type Handled = Result<Vec<ServerMsg>, Rejection>;

/// The musician whose seat this socket holds: `not_allowed` for a socket that has not joined, or that lost its seat
/// to another one.
fn seated(conn: &Conn, g: &Inner) -> Result<MusicianId, Rejection> {
    let joined = conn.session.musician_id.clone().filter(|id| g.seats.holder(id) == Some(conn.id));
    joined.ok_or_else(|| rej(ErrorCode::NotAllowed, "join a musician first"))
}

async fn handle(app: &AppState, conn: &mut Conn, re: Option<i64>, msg: ClientMsg) -> Handled {
    if let Some((target, cmd)) = msg.mix_cmd() {
        let musician_id = match target {
            Some(id) => id.to_string(),
            None => conn.session.musician_id.clone().ok_or_else(|| rej(ErrorCode::NotAllowed, "join a musician first"))?,
        };
        let applied = app.apply_mix(&musician_id, &cmd).await?;
        return Ok(ok_with(re, |r| match applied {
            Applied::Db(db) => r.applied_db = Some(db),
            Applied::Pos(pos) => r.applied_pos = Some(pos),
            Applied::Done => {}
        }));
    }
    if let Some(cmd) = msg.leader_cmd() {
        return match cmd {
            LeaderCmd::Transport(cmd) => {
                let by = app.by_name(&conn.session);
                app.transport_cmd(cmd, by).await?;
                Ok(ok(re))
            }
            LeaderCmd::SetGroupLevel(level) => {
                let db = level.db;
                app.set_group_level(level)?;
                Ok(ok_with(re, |r| r.applied_db = Some(db)))
            }
            LeaderCmd::SetGroupMute(mute) => {
                app.set_group_mute(mute)?;
                Ok(ok(re))
            }
            LeaderCmd::SetPad(p) => {
                app.set_pad(p)?;
                Ok(ok(re))
            }
        };
    }
    use ClientMsg as M;
    match msg {
        M::Hello(h) => Ok(hello(app, conn, h)),
        M::Ping(p) => {
            conn.last_ping = Instant::now();
            Ok(vec![ServerMsg::Pong(Pong { t_client: p.t_client, t_server_us: wl_audio::server_time_us() })])
        }
        M::Join(j) => join(app, conn, re, j),
        M::Leave(_) => leave(app, conn, re),
        M::Pin(p) => pin(app, conn, re, p),
        M::AudioTicket(_) => {
            let mut g = app.lock();
            let musician_id = seated(conn, &g)?;
            let ticket = g.auth.issue_ticket(&musician_id, Instant::now());
            Ok(ok_with(re, |r| r.ticket = Some(ticket)))
        }
        M::RtcOffer(o) => {
            // CORE-API 11 (2026-11-28): a joined musician or leader, and (2026-11-30) more than 3 offers in 10 s from
            // one socket is `busy`. The SDP is read out here, before the queueing lock: a huge one from a joined phone
            // must not stall every socket. The queueing lock still holds the seat check, the limit and `queue_offer`
            // together, the same lock `kill_audio` holds when it queues `Close`, so the two can never overtake each
            // other, and a bad SDP still counts against the limit.
            let rtc = {
                let g = app.lock();
                seated(conn, &g)?;
                g.rtc.clone().ok_or_else(|| rej(ErrorCode::DeviceError, "the WebRTC audio path is off"))?
            };
            let offer = if o.sdp.len() > MAX_SDP_LEN {
                Err(format!("the SDP is longer than {MAX_SDP_LEN} bytes"))
            } else {
                SdpOffer::from_sdp_string(&o.sdp).map_err(|e| format!("the SDP cannot be read: {e}"))
            };
            let answer = {
                let mut g = app.lock();
                let musician_id = seated(conn, &g)?;
                let now = Instant::now();
                if let Some(entry) = g.conns.get_mut(&conn.id) {
                    let offers = &mut entry.offers;
                    offers.retain(|t| now.saturating_duration_since(*t) < OFFER_WINDOW);
                    if offers.len() >= OFFERS_PER_WINDOW {
                        return Err(rej(ErrorCode::Busy, "too many offers: try again in a few seconds"));
                    }
                    offers.push(now);
                }
                let offer = offer.map_err(|text| rej(ErrorCode::BadMessage, text))?;
                rtc.queue_offer(&musician_id, conn.id, offer)
            };
            let sdp = answer.await.map_err(|_| rej(ErrorCode::DeviceError, "the WebRTC task is not running"))?;
            let sdp = sdp.map_err(|e| match e {
                crate::rtc::OfferError::Seat => rej(ErrorCode::NotAllowed, "join a musician first"),
                crate::rtc::OfferError::Sdp(text) => rej(ErrorCode::BadMessage, text),
            })?;
            Ok(ok_with(re, |r| r.sdp = Some(sdp)))
        }
        M::Stats(s) => {
            let mut g = app.lock();
            let musician_id =
                conn.session.musician_id.clone().ok_or_else(|| rej(ErrorCode::NotAllowed, "join a musician first"))?;
            let stats = PhoneStats {
                musician_id: musician_id.clone(),
                buffer_ms: s.buffer_ms,
                underruns: s.underruns,
                lost: s.lost,
                rtt_ms: s.rtt_ms,
                output_latency_ms: s.output_latency_ms,
                latency_ms: s.latency_ms,
                transport: s.transport.clone(),
                last_seen: wl_audio::server_time_us() / 1000,
            };
            g.stats.insert(musician_id, stats);
            Ok(ok(re))
        }
        M::StripSet(s) => strip_set(app, re, s).await,
        M::StripActivity(s) => strip_activity(app, re, s).await,
        M::StripSetFxSend(s) => fx_send(app, re, s).await,
        M::FxSet(f) => fx_set(app, re, f).await,
        M::RoutingSet(r) => routing_set(app, re, r.patch).await,
        M::RoutingConfirm(c) => routing_confirm(app, re, c).await,
        M::SafetySet(s) => safety_set(app, re, s),
        M::HouseSetDelay(d) => house_delay(app, re, d).await,
        M::FadeAllEars(_) => {
            // Latched first: a phone that joins while the engine fades stays silent too.
            app.lock().saved.ears_faded = true;
            app.publish(&[Topic::EarsFaded]);
            app.mark_dirty();
            app.engine_call(EngineCommand::FadeAllEars).await?;
            Ok(ok(re))
        }
        M::UnfadeAllEars(_) => {
            app.engine_call(EngineCommand::UnfadeAllEars).await?;
            app.lock().saved.ears_faded = false;
            app.publish(&[Topic::EarsFaded]);
            app.mark_dirty();
            Ok(ok(re))
        }
        M::SoloSet(s) => {
            if let Some(id) = &s.musician_id {
                if app.lock().musician(id).is_none() {
                    return Err(rej(ErrorCode::NotFound, format!("no musician {id:?}")));
                }
            }
            app.engine_call(EngineCommand::Solo(s)).await?;
            Ok(ok(re))
        }
        M::StageLock(s) => {
            if s.on {
                // The stage lock ends MIDI learn (CORE-API 11, 2026-11-30).
                app.midi_learn(false, conn.id);
            }
            app.lock().saved.stage_locked = s.on;
            app.publish(&[Topic::StageLocked]);
            app.mark_dirty();
            Ok(ok(re))
        }
        M::MusicianAdd(m) => musician_add(app, re, m),
        M::MusicianRename(m) => {
            {
                let mut g = app.lock();
                let name = m.name.trim();
                if name.is_empty() {
                    return Err(rej(ErrorCode::BadMessage, "a musician needs a name"));
                }
                let entry = g
                    .saved
                    .musicians
                    .iter_mut()
                    .find(|x| x.id == m.musician_id)
                    .ok_or_else(|| rej(ErrorCode::NotFound, format!("no musician {:?}", m.musician_id)))?;
                entry.name = name.to_string();
            }
            app.publish(&[Topic::Musicians]);
            app.mark_dirty();
            Ok(ok(re))
        }
        M::MusicianRemove(m) => musician_remove(app, re, &m.musician_id),
        M::MusicianSetRole(m) => musician_set_role(app, re, m),
        M::MusicianRelease(m) => {
            {
                let mut g = app.lock();
                if g.musician(&m.musician_id).is_none() {
                    return Err(rej(ErrorCode::NotFound, format!("no musician {:?}", m.musician_id)));
                }
                // The phone's token goes too, so it cannot take the seat straight back.
                g.auth.revoke_musician(&m.musician_id);
                if let Some(holder) = g.seats.release(&m.musician_id) {
                    AppState::kill(&mut g, holder);
                }
                AppState::kill_audio(&mut g, &m.musician_id);
            }
            app.publish(&[Topic::Musicians]);
            app.mark_dirty();
            Ok(ok(re))
        }
        M::PinsSet(p) => pins_set(app, conn, re, p),
        M::DeviceSelect(d) => device_select(app, re, d.device).await,
        M::SongImport(s) => song_import(app, re, s).await,
        M::SongRenderCopy(s) => song_render_copy(app, re, s).await,
        M::SongRenderCancel(_) => Ok(song_render_cancel(app, re)),
        M::SongSave(s) => song_save(app, re, s.song).await,
        M::TracksSetStem(s) => stem_set(app, re, s).await,
        M::TracksKeepStems(s) => keep_stems(app, re, &s.song_id).await,
        M::TracksResetStems(s) => reset_stems(app, re, &s.song_id).await,
        M::SongDelete(s) => song_delete(app, re, s.song_id).await,
        M::LibraryBrowse(b) => library_browse(app, re, b.path).await,
        M::SetlistSave(s) => setlist_save(app, re, s.setlist).await,
        M::SetlistDelete(s) => {
            let library = app.lock().library.clone();
            library.delete_setlist(&s.setlist_id).map_err(|e| rej(ErrorCode::NotFound, e.to_string()))?;
            {
                let mut g = app.lock();
                if g.saved.setlist_id.as_deref() == Some(s.setlist_id.as_str()) {
                    g.saved.setlist_id = None;
                    g.saved.setlist_index = None;
                }
            }
            refresh_catalog(app).await?;
            Ok(ok(re))
        }
        M::LibrarySetPath(p) => library_set_path(app, re, p.path).await,
        M::LibrarySetGroups(g) => library_set_groups(app, re, g.groups),
        M::MidiSet(m) => midi_set(app, re, m).await,
        // MIDI learn (CORE-API 11, 2026-11-30): it ends by itself, on the socket's close and on the stage lock.
        M::MidiLearn(m) => {
            app.midi_learn(m.on, conn.id);
            Ok(ok(re))
        }
        M::SongGet(s) => {
            let library = app.lock().library.clone();
            let song = library.song(&s.song_id).map_err(|e| rej(ErrorCode::NotFound, e.to_string()))?;
            Ok(ok_with(re, |r| r.song = Some(Box::new(song))))
        }
        M::SetlistGet(s) => {
            let library = app.lock().library.clone();
            let setlist = library.setlist(&s.setlist_id).map_err(|e| rej(ErrorCode::NotFound, e.to_string()))?;
            Ok(ok_with(re, |r| r.setlist = Some(Box::new(setlist))))
        }
        M::SongWaveform(s) => song_waveform(app, conn, re, s.song_id).await,
        M::MessageSend(m) => message_send(app, conn, re, m),
        M::MessageSeen(m) => message_seen(app, conn, re, m),
        M::SettingsSet(s) => {
            let changed = s.wifi_name.is_some() || s.band_password.is_some() || s.join_host.is_some();
            let roots_changed = s.import_roots.is_some();
            let player_changed = s.player.is_some();
            // Each root is saved in canonical plain form (links and ".." resolved, the system's separators, no `\\?\`),
            // so the roots list reads like the paths of `library.browse` (CORE-API 11).
            let mut canonical_roots = Vec::new();
            for root in s.import_roots.iter().flatten() {
                if !Path::new(root).is_absolute() {
                    return Err(rej(ErrorCode::BadMessage, format!("an import folder must be an absolute path: {root}")));
                }
                if !Path::new(root).is_dir() {
                    return Err(rej(ErrorCode::NotFound, format!("{root} is not a folder")));
                }
                let found = std::fs::canonicalize(root).map_err(|e| rej(ErrorCode::BadMessage, format!("{root}: {e}")))?;
                canonical_roots.push(roots::plain(&found));
            }
            {
                let mut g = app.lock();
                // The password first: a refused one changes nothing.
                if let Some(password) = &s.band_password {
                    g.auth.set_band_password(password).map_err(|code| {
                        rej(code, format!("a band password is 1 to {BAND_PASSWORD_MAX_CHARS} characters"))
                    })?;
                }
                if let Some(name) = s.wifi_name {
                    g.saved.wifi_name = name.map(|n| n.trim().to_string()).filter(|n| !n.is_empty());
                }
                if let Some(host) = s.join_host {
                    g.saved.join_host = host.map(|h| h.trim().to_string());
                }
                if roots_changed {
                    g.saved.import_roots = Some(canonical_roots);
                }
                if let Some(player) = s.player.as_ref() {
                    // A field the message leaves out stays as it is (CORE-API 11, 2026-11-30).
                    if let Some(fade_ms) = player.fade_ms {
                        g.saved.player.fade_ms = fade_ms;
                    }
                    if let Some(cues) = &player.cues {
                        g.saved.player.cues = cues.clone();
                    }
                }
            }
            // The spoken cues reach the engine as their own command (CORE-API 11, 2026-11-30 player phase 5): it
            // reads the pack from the library folder and answers a missing pack or word as an alert.
            if let Some(cues) = s.player.and_then(|p| p.cues) {
                app.engine_fire(EngineCommand::SetCues { on: cues.on, pack: cues.pack, db: cues.db });
            }
            if changed {
                app.publish(&[Topic::Join]);
            }
            if roots_changed {
                app.publish(&[Topic::ImportRoots]);
            }
            if player_changed {
                app.publish(&[Topic::Player]);
            }
            if changed || roots_changed || player_changed {
                app.mark_dirty();
            }
            Ok(ok(re))
        }
        other => Err(rej(ErrorCode::UnknownType, format!("{} is not handled here", other.type_name()))),
    }
}

// ---- messages to phones ----

/// How many sent messages the server remembers for `message.seen` (CORE-API 11, 2026-11-27 wave 3).
const MESSAGE_LOG: usize = 200;

/// `message.send`: push `message` to one joined phone (`to`) or to every joined phone except the sender's own
/// (`to: null`). Messages are not saved.
fn message_send(app: &AppState, conn: &Conn, re: Option<i64>, m: MessageSend) -> Handled {
    let text = m.text.trim().to_string();
    // "Engineer", or the leader's name with " (leader)".
    let from = match conn.session.role {
        Some(Role::Leader) => app.by_name(&conn.session),
        _ => "Engineer".to_string(),
    };
    let message_id = format!("m-{}", auth::random_hex(8));
    let targets: Vec<(MusicianId, ConnId)> = {
        let mut g = app.lock();
        if let Some(id) = &m.to {
            if g.musician(id).is_none() {
                return Err(rej(ErrorCode::NotFound, format!("no musician {id:?}")));
            }
        }
        let targets = match &m.to {
            Some(id) => g.seats.holder(id).map(|c| vec![(id.clone(), c)]).unwrap_or_default(),
            None => g.seats.joined().filter(|(_, c)| *c != conn.id).map(|(id, c)| (id.clone(), c)).collect(),
        };
        let to: Vec<MusicianId> = targets.iter().map(|(id, _)| id.clone()).collect();
        g.messages.push_back((message_id.clone(), conn.id, to));
        while g.messages.len() > MESSAGE_LOG {
            g.messages.pop_front();
        }
        targets
    };
    let push = encode_server(&ServerMsg::Message(MessagePush { message_id: message_id.clone(), from, text }));
    for (_, target) in &targets {
        app.send_to(*target, push.clone());
    }
    let to: Vec<MusicianId> = targets.into_iter().map(|(id, _)| id).collect();
    Ok(ok_with(re, |r| {
        r.message_id = Some(message_id);
        r.to = Some(to);
    }))
}

/// `message.seen`: push `message_seen` to the socket that sent the message, if it is still open. An old or unknown
/// message id, a phone that was not a target, and a socket that is not joined are ignored with `ok`.
fn message_seen(app: &AppState, conn: &Conn, re: Option<i64>, m: MessageSeen) -> Handled {
    let Some(musician_id) = conn.session.musician_id.clone() else { return Ok(ok(re)) };
    let sender = {
        let g = app.lock();
        g.messages
            .iter()
            .find(|(id, _, to)| *id == m.message_id && to.contains(&musician_id))
            .map(|(_, conn, _)| *conn)
    };
    if let Some(sender) = sender {
        let push = encode_server(&ServerMsg::MessageSeen(MessageSeenPush { message_id: m.message_id, musician_id }));
        app.send_to(sender, push);
    }
    Ok(ok(re))
}

// ---- sign-in ----

fn hello(app: &AppState, conn: &mut Conn, h: Hello) -> Vec<ServerMsg> {
    let mut g = app.lock();
    let mut seats_changed = false;
    if let Some(restored) = h.token.as_deref().and_then(|t| g.auth.restore(t)) {
        let mut role = restored.role;
        let musician_id = restored.musician_id.filter(|id| g.musician(id).is_some());
        if let Some(id) = &musician_id {
            if let Ok(Some(old)) = g.seats.claim(id, conn.id, true) {
                AppState::kill(&mut g, old);
                // The phone that held the seat loses its audio too (CORE-API 11, 2026-11-28), its unused tickets with
                // it (2026-12-01).
                AppState::kill_audio(&mut g, id);
                g.auth.drop_tickets(id);
            }
            seats_changed = true;
            // A leader token is only good while the entry is still leader (a role change revokes it anyway).
            if role == Some(Role::Leader) && g.musician(id).map(|m| m.role) != Some(Role::Leader) {
                role = Some(Role::Musician);
            }
        }
        if let Some(prev) = conn.session.musician_id.clone() {
            if Some(&prev) != musician_id.as_ref() {
                seats_changed |= leave_seat(&mut g, &prev, conn.id);
            }
        }
        let engineer = AppState::is_local(&g, conn.id) || conn.session.role == Some(Role::Engineer);
        conn.session = Session { role: if engineer { Some(Role::Engineer) } else { role }, musician_id };
        AppState::set_session(&mut g, conn.id, &conn.session);
    }
    let welcome = Welcome {
        server_version: env!("CARGO_PKG_VERSION").to_string(),
        protocol: PROTOCOL,
        musicians: g.musician_infos(),
        role: conn.session.role,
        musician_id: conn.session.musician_id.clone(),
    };
    let mut out = vec![ServerMsg::Welcome(welcome)];
    if conn.session.role.is_some() {
        out.extend(app.state_for(&mut g, conn.id, &conn.session));
    }
    let engineer = conn.session.role == Some(Role::Engineer);
    drop(g);
    if seats_changed {
        app.publish(&[Topic::Musicians]);
    }
    if engineer {
        app.refresh_hardware();
    }
    out
}

/// A socket gives the seat it holds back: its musician's audio paths end and its unused tickets go, so nothing of that
/// mix reaches a phone that is on another seat (CORE-API 11, 2026-11-30). False when the seat was not its own.
fn leave_seat(g: &mut Inner, musician_id: &str, conn: ConnId) -> bool {
    if g.seats.holder(musician_id) != Some(conn) {
        return false;
    }
    g.seats.release(musician_id);
    AppState::kill_audio(g, musician_id);
    g.auth.drop_tickets(musician_id);
    true
}

fn join(app: &AppState, conn: &mut Conn, re: Option<i64>, j: Join) -> Handled {
    let mut g = app.lock();
    let entry = g.musician(&j.musician_id).cloned().ok_or_else(|| rej(ErrorCode::NotFound, format!("no musician {:?}", j.musician_id)))?;
    let restored = j
        .token
        .as_deref()
        .and_then(|t| g.auth.restore(t))
        .filter(|s| s.musician_id.as_deref() == Some(entry.id.as_str()));
    // CORE-API 11: without this musician's live token, the band password (before the seat, so a guess learns nothing).
    if restored.is_none() {
        g.auth.check_band_password(conn.peer.ip(), j.password.as_deref(), Instant::now()).map_err(|code| {
            let text = match code {
                ErrorCode::PinLocked => "Too many wrong tries from this phone: try again in 5 minutes.",
                _ => "Wrong band password: ask the engineer for it.",
            };
            rej(code, text)
        })?;
    }
    let old = g
        .seats
        .claim(&entry.id, conn.id, restored.is_some())
        .map_err(|code| rej(code, format!("{} is in use on another phone", entry.name)))?;
    if let Some(old) = old {
        AppState::kill(&mut g, old);
        // A takeover ends the old phone's audio paths (CORE-API 11, 2026-11-28) and drops its unused tickets
        // (2026-12-01).
        AppState::kill_audio(&mut g, &entry.id);
        g.auth.drop_tickets(&entry.id);
    }
    if let Some(prev) = conn.session.musician_id.clone() {
        if prev != entry.id {
            leave_seat(&mut g, &prev, conn.id);
        }
    }
    let token = match (&j.token, &restored) {
        (Some(t), Some(_)) => t.clone(),
        _ => g.auth.join_token(&entry.id, Role::Musician),
    };
    let leader = restored.is_some_and(|r| r.role == Some(Role::Leader)) && entry.role == Role::Leader;
    let role = if conn.session.role == Some(Role::Engineer) {
        Role::Engineer
    } else if leader {
        Role::Leader
    } else {
        Role::Musician
    };
    conn.session = Session { role: Some(role), musician_id: Some(entry.id.clone()) };
    AppState::set_session(&mut g, conn.id, &conn.session);
    let mut out = ok_with(re, |r| r.token = Some(token));
    out.extend(app.state_for(&mut g, conn.id, &conn.session));
    drop(g);
    app.publish(&[Topic::Musicians]);
    app.mark_dirty();
    Ok(out)
}

/// `leave` (CORE-API 5.1, 11): a joined phone (or a leader) gives its seat back at once, exactly as its socket
/// dropping would (every client is pushed `joined: false`), and its mix stream ends. The socket stays open but not
/// joined, and its token stays valid, so picking the name again needs no band password.
fn leave(app: &AppState, conn: &mut Conn, re: Option<i64>) -> Handled {
    let mut g = app.lock();
    let musician_id =
        conn.session.musician_id.clone().ok_or_else(|| rej(ErrorCode::NotAllowed, "join a musician first"))?;
    if g.seats.holder(&musician_id) == Some(conn.id) {
        g.seats.release(&musician_id);
    }
    AppState::kill_audio(&mut g, &musician_id);
    // The musician's unused audio tickets go too, as `musician.release` drops them (CORE-API 11, 2026-11-30).
    g.auth.drop_tickets(&musician_id);
    conn.session = Session::default();
    AppState::set_session(&mut g, conn.id, &conn.session);
    // No `state` any more: deltas stay away until the phone joins again, as after `welcome`.
    if let Some(e) = g.conns.get_mut(&conn.id) {
        e.has_state = false;
    }
    drop(g);
    app.publish(&[Topic::Musicians]);
    Ok(ok(re))
}

fn pin(app: &AppState, conn: &mut Conn, re: Option<i64>, p: Pin) -> Handled {
    if p.role == Role::Musician {
        return Err(rej(ErrorCode::BadMessage, "pin.role is leader or engineer"));
    }
    let mut g = app.lock();
    let musician = conn.session.musician_id.as_deref().and_then(|id| g.musician(id)).map(|m| (m.id.clone(), m.role));
    let token = g
        .auth
        .check_pin(conn.peer.ip(), p.role, &p.pin, musician.as_ref().map(|(id, r)| (id.as_str(), *r)), Instant::now())
        .map_err(|code| {
            let text = match code {
                ErrorCode::PinWrong => "Wrong PIN.",
                ErrorCode::PinLocked => "Too many wrong PINs or band passwords from this phone: try again in 5 minutes.",
                ErrorCode::PinNotSet if p.role == Role::Leader => "No leader PIN is set on the desk.",
                ErrorCode::PinNotSet => "No engineer PIN is set on the desk.",
                _ => "Only a musician marked leader on the desk can sign in as leader.",
            };
            rej(code, text)
        })?;
    conn.session.role = conn.session.role.max(Some(p.role));
    AppState::set_session(&mut g, conn.id, &conn.session);
    let mut out = ok_with(re, |r| r.token = Some(token));
    out.extend(app.state_for(&mut g, conn.id, &conn.session));
    drop(g);
    app.mark_dirty();
    Ok(out)
}

fn pins_set(app: &AppState, conn: &Conn, re: Option<i64>, p: PinsSet) -> Handled {
    {
        let mut g = app.lock();
        g.auth.set_pins(p.leader_pin.as_deref(), p.engineer_pin.as_deref()).map_err(|code| rej(code, "a PIN is 6 digits"))?;
        // Sessions gained with the old PIN lose that role (the desk on this PC and the sender keep theirs).
        let mut demoted: Vec<ConnId> = Vec::new();
        for (id, entry) in g.conns.iter_mut() {
            if *id == conn.id || entry.local {
                continue;
            }
            let lose = match entry.session.role {
                Some(Role::Leader) => p.leader_pin.is_some(),
                Some(Role::Engineer) => p.engineer_pin.is_some(),
                _ => false,
            };
            if lose {
                entry.session.role = entry.session.musician_id.as_ref().map(|_| Role::Musician);
                demoted.push(*id);
            }
        }
        for id in demoted {
            app.push_state(&mut g, id);
        }
    }
    app.mark_dirty();
    Ok(ok(re))
}

// ---- musicians ----

fn musician_add(app: &AppState, re: Option<i64>, m: MusicianAdd) -> Handled {
    let role = m.role.unwrap_or(Role::Musician);
    if role == Role::Engineer {
        return Err(rej(ErrorCode::BadMessage, "a musician entry is musician or leader"));
    }
    let name = m.name.trim().to_string();
    if name.is_empty() {
        return Err(rej(ErrorCode::BadMessage, "a musician needs a name"));
    }
    let (id, mix, safety) = {
        let mut g = app.lock();
        let id = crate::app::new_musician_id(&name, &g.saved.musicians);
        let safety = g.saved.safety.for_musician(&id);
        let mix = g.mixes.add(&id, safety.ceiling_db).clone();
        g.saved.musicians.push(Musician { id: id.clone(), name, role });
        (id, mix, safety)
    };
    app.engine_fire(EngineCommand::AddMusician { musician_id: id.clone(), mix, safety });
    app.publish(&[Topic::Musicians, Topic::Mix(id.clone())]);
    app.mark_dirty();
    Ok(ok_with(re, |r| r.musician_id = Some(id)))
}

fn musician_remove(app: &AppState, re: Option<i64>, musician_id: &str) -> Handled {
    {
        let mut g = app.lock();
        if g.musician(musician_id).is_none() {
            return Err(rej(ErrorCode::NotFound, format!("no musician {musician_id:?}")));
        }
        let mix_source = Source::Mix(musician_id.to_string());
        if let Some(out) = g.patch.as_ref().and_then(|p| p.patch().outputs.iter().find(|o| o.source == mix_source)) {
            return Err(rej(ErrorCode::Busy, format!("output {} carries this musician's mix: change the patch first", out.out)));
        }
        g.saved.musicians.retain(|m| m.id != musician_id);
        g.mixes.remove(musician_id);
        g.saved.safety.musicians.remove(musician_id);
        g.auth.revoke_musician(musician_id);
        g.stats.remove(musician_id);
        if let Some(holder) = g.seats.release(musician_id) {
            AppState::kill(&mut g, holder);
        }
        AppState::kill_audio(&mut g, musician_id);
        for entry in g.conns.values_mut() {
            if entry.session.musician_id.as_deref() == Some(musician_id) {
                entry.session.musician_id = None;
            }
        }
    }
    app.engine_fire(EngineCommand::RemoveMusician { musician_id: musician_id.to_string() });
    app.publish(&[Topic::Musicians, Topic::Mix(musician_id.to_string()), Topic::Safety]);
    app.mark_dirty();
    Ok(ok(re))
}

fn musician_set_role(app: &AppState, re: Option<i64>, m: MusicianSetRole) -> Handled {
    if m.role == Role::Engineer {
        return Err(rej(ErrorCode::BadMessage, "a musician entry is musician or leader"));
    }
    {
        let mut g = app.lock();
        let entry = g
            .saved
            .musicians
            .iter_mut()
            .find(|x| x.id == m.musician_id)
            .ok_or_else(|| rej(ErrorCode::NotFound, format!("no musician {:?}", m.musician_id)))?;
        if entry.role == m.role {
            return Ok(ok(re));
        }
        entry.role = m.role;
        g.auth.revoke_musician(&m.musician_id);
        // A live leader session of a musician that is no longer leader loses the leader rights now.
        let mut demoted = Vec::new();
        for (id, e) in g.conns.iter_mut() {
            if e.session.musician_id.as_deref() == Some(m.musician_id.as_str()) && e.session.role == Some(Role::Leader) {
                e.session.role = Some(Role::Musician);
                demoted.push(*id);
            }
        }
        for id in demoted {
            app.push_state(&mut g, id);
        }
    }
    app.publish(&[Topic::Musicians]);
    app.mark_dirty();
    Ok(ok(re))
}

fn safety_set(app: &AppState, re: Option<i64>, s: SafetySet) -> Handled {
    let changed: Vec<(MusicianId, Safety, Option<Mix>)> = {
        let mut g = app.lock();
        let apply = |x: &mut Safety| {
            if let Some(v) = s.ceiling_db {
                x.ceiling_db = v;
            }
            if let Some(v) = s.safe_start_db {
                x.safe_start_db = v;
            }
            if let Some(v) = s.fade_in_ms {
                x.fade_in_ms = v;
            }
        };
        let affected: Vec<MusicianId> = match &s.musician_id {
            None => {
                apply(&mut g.saved.safety.default);
                let own: BTreeSet<MusicianId> = g.saved.safety.musicians.keys().cloned().collect();
                g.musician_ids().into_iter().filter(|id| !own.contains(id)).collect()
            }
            Some(id) => {
                if g.musician(id).is_none() {
                    return Err(rej(ErrorCode::NotFound, format!("no musician {id:?}")));
                }
                let mut current = g.saved.safety.for_musician(id);
                apply(&mut current);
                g.saved.safety.musicians.insert(id.clone(), current);
                vec![id.clone()]
            }
        };
        affected
            .into_iter()
            .map(|id| {
                let safety = g.saved.safety.for_musician(&id);
                let _ = g.mixes.set_ceiling(&id, safety.ceiling_db);
                let mix = g.mixes.get(&id).cloned();
                (id, safety, mix)
            })
            .collect()
    };
    let mut topics = vec![Topic::Safety];
    for (id, safety, mix) in changed {
        app.engine_fire(EngineCommand::SetSafety { musician_id: id.clone(), safety });
        if let Some(mix) = mix {
            app.engine_fire(EngineCommand::SetMix { musician_id: id.clone(), mix });
        }
        topics.push(Topic::Mix(id));
    }
    app.publish(&topics);
    app.mark_dirty();
    Ok(ok(re))
}

// ---- strips and effects ----

fn default_module(id: &str, type_id: &str, flavor: Option<&str>, activity: Activity) -> ChainItem {
    ChainItem::Module {
        module: ModuleSpec {
            id: id.into(),
            type_id: type_id.into(),
            type_version: 1,
            flavor: flavor.map(str::to_string),
            source: ModuleSource::Internal,
            activity,
            stereo: StereoMode::Linked,
            params: Default::default(),
            key: Vec::new(),
        },
    }
}

/// The strip an input has before the desk changes it (CORE-API 7: trim, cut, gate, eq, comp; params at the module
/// defaults). Gate and compressor start bypassed, exactly as the engine runs a new input (wl-audio `default_strip`):
/// the desk must show what is heard (CORE-API 11, UI fix wave).
pub(crate) fn default_strip(input: u32) -> ChainSpec {
    ChainSpec {
        schema: 1,
        name: format!("in-{input}"),
        profile: Profile::Live,
        path: PathKind::Insert,
        items: vec![
            default_module("trim", "trim", None, Activity::Active),
            default_module("cut", "cut", None, Activity::Active),
            default_module("gate", "gate", None, Activity::Bypassed),
            default_module("eq", "eq", Some("clean"), Activity::Active),
            default_module("comp", "compressor", Some("clean"), Activity::Bypassed),
        ],
    }
}

fn module_mut<'a>(chain: &'a mut ChainSpec, module_id: &str) -> Option<&'a mut ModuleSpec> {
    for item in chain.items.iter_mut() {
        match item {
            ChainItem::Module { module } if module.id == module_id => return Some(module),
            ChainItem::Module { .. } => {}
            ChainItem::Split { lanes, .. } => {
                for lane in lanes.iter_mut() {
                    if let Some(m) = lane.modules.iter_mut().find(|m| m.id == module_id) {
                        return Some(m);
                    }
                }
            }
        }
    }
    None
}

fn check_strip_module(app: &AppState, input: u32, module_id: &str) -> Result<(), Rejection> {
    if input == 0 {
        return Err(rej(ErrorCode::OutOfRange, "inputs are numbered from 1"));
    }
    let g = app.lock();
    let known = match g.saved.strips.get(&input) {
        Some(chain) => chain.modules().iter().any(|m| m.id == module_id),
        None => ["trim", "cut", "gate", "eq", "comp"].contains(&module_id),
    };
    if known { Ok(()) } else { Err(rej(ErrorCode::NotFound, format!("input {input} has no module {module_id:?}"))) }
}

async fn strip_set(app: &AppState, re: Option<i64>, s: StripSet) -> Handled {
    check_strip_module(app, s.input, &s.module_id)?;
    app.engine_call(EngineCommand::SetStrip(s.clone())).await?;
    {
        let mut g = app.lock();
        let chain = g.saved.strips.entry(s.input).or_insert_with(|| default_strip(s.input));
        if let Some(module) = module_mut(chain, &s.module_id) {
            module.params.insert(s.param.clone(), s.value.clone());
        }
    }
    app.publish(&[Topic::Strips(s.input)]);
    app.mark_dirty();
    Ok(ok(re))
}

async fn strip_activity(app: &AppState, re: Option<i64>, s: StripActivity) -> Handled {
    check_strip_module(app, s.input, &s.module_id)?;
    app.engine_call(EngineCommand::SetStripActivity(s.clone())).await?;
    {
        let mut g = app.lock();
        let chain = g.saved.strips.entry(s.input).or_insert_with(|| default_strip(s.input));
        if let Some(module) = module_mut(chain, &s.module_id) {
            // Off keeps its latency as Bypassed (our reading: latency does not jump when a module is switched).
            module.activity = if s.on { Activity::Active } else { Activity::Bypassed };
        }
    }
    app.publish(&[Topic::Strips(s.input)]);
    app.mark_dirty();
    Ok(ok(re))
}

async fn fx_set(app: &AppState, re: Option<i64>, f: FxSet) -> Handled {
    // `param: "flavor"` with a text value changes the flavor (room/hall/plate, clean/tape); any other param goes to
    // the effect's wl-dsp params.
    let flavor = (f.param == "flavor").then(|| serde_json::to_value(&f.value).unwrap_or(Value::Null));
    let (reverb, delay) = match (&flavor, f.fx) {
        (Some(v), FxKind::Reverb) => (
            Some(serde_json::from_value::<ReverbFlavor>(v.clone()).map_err(|_| rej(ErrorCode::OutOfRange, "reverb flavor is room, hall or plate"))?),
            None,
        ),
        (Some(v), FxKind::Delay) => (
            None,
            Some(serde_json::from_value::<DelayFlavor>(v.clone()).map_err(|_| rej(ErrorCode::OutOfRange, "delay flavor is clean or tape"))?),
        ),
        (None, _) => (None, None),
    };
    app.engine_call(EngineCommand::SetFx(f.clone())).await?;
    {
        let mut g = app.lock();
        let fx = &mut g.saved.fx;
        match (f.fx, reverb, delay) {
            (FxKind::Reverb, Some(fl), _) => fx.reverb.flavor = fl,
            (FxKind::Delay, _, Some(fl)) => fx.delay.flavor = fl,
            (FxKind::Reverb, _, _) => {
                fx.reverb.params.insert(f.param.clone(), f.value.clone());
            }
            (FxKind::Delay, _, _) => {
                fx.delay.params.insert(f.param.clone(), f.value.clone());
            }
        }
    }
    app.publish(&[Topic::Fx]);
    app.mark_dirty();
    Ok(ok(re))
}

/// `strip.set_fx_send` (CORE-API 11): the engine first (`not_found` for an input the patch does not have), then
/// state.json.
async fn fx_send(app: &AppState, re: Option<i64>, s: StripFxSend) -> Handled {
    app.engine_call(EngineCommand::SetFxSend { input: s.input, fx: s.fx, db: s.db }).await?;
    app.lock().saved.fx_sends.entry(s.input).or_default().set(s.fx, s.db);
    app.publish(&[Topic::FxSends]);
    app.mark_dirty();
    Ok(ok_with(re, |r| r.applied_db = Some(s.db)))
}

// ---- routing ----

fn routing_text(code: ErrorCode) -> &'static str {
    match code {
        ErrorCode::BadMessage => "patch refused: a rule of ROUTING section 2 is broken (confirmed is written by the server only)",
        ErrorCode::OutOfRange => "patch refused: an output used twice, or a channel outside the device",
        ErrorCode::UnknownSource => "patch refused: a source that is not an input, a library group or a musician",
        ErrorCode::NeedsConfirm => "patch refused: click, guide or a mix on a house output without a confirm",
        _ => "patch refused",
    }
}

/// Applies a checked patch: the engine first, then the server's copy, the mixes' sources and the pushes. Every
/// pending `needs_confirm` token dies here: its kept patch carries the confirms and the device of the patch in force
/// when it was issued, so confirming it later could bring back a source this patch removed (review 13, finding 1).
async fn apply_patch(app: &AppState, vp: wl_core::routing::ValidPatch, select_device: bool) -> Result<(), Rejection> {
    let mut not_open = None;
    if select_device {
        let device = vp.patch().device.clone();
        if let Err(rejection) = app.engine_call(EngineCommand::SelectDevice(device.clone())).await {
            // The saved device is always the one the engine runs or retries (CORE-API 11): with no patch yet no device
            // ran, so the engine retries this one and the patch naming it is saved; the answer stays the error.
            if app.engine.selected_device().as_ref() != Some(&device) {
                return Err(rejection);
            }
            not_open = Some(rejection);
        }
    }
    app.engine_call(EngineCommand::SetPatch(vp.clone())).await?;
    let changed = {
        let mut g = app.lock();
        g.patch = Some(vp);
        g.confirms = ConfirmBook::new();
        g.sync_sources()
    };
    let mut topics = vec![Topic::Patch, Topic::Sources];
    for (id, mix) in changed {
        app.engine_fire(EngineCommand::SetMix { musician_id: id.clone(), mix });
        topics.push(Topic::Mix(id));
    }
    app.publish(&topics);
    app.mark_dirty();
    not_open.map_or(Ok(()), Err)
}

async fn routing_set(app: &AppState, re: Option<i64>, patch: Patch) -> Handled {
    let mut patch = patch;
    // A stereo input takes the next input number too, so the input that held it goes into the pair (CORE-API 11):
    // ticking Stereo on input 1 while input 2 exists would otherwise break "a number used twice".
    patch.inputs.sort_by_key(|i| i.input);
    let mut paired = BTreeSet::new();
    patch.inputs.retain(|i| {
        let keep = !paired.contains(&i.input);
        if keep && i.stereo {
            paired.insert(i.input + 1);
        }
        keep
    });
    let (vp, select) = {
        let mut g = app.lock();
        // The device lives in patch.device and only device.select changes it (ROUTING 1).
        if let Some(current) = &g.patch {
            patch.device = current.patch().device.clone();
        }
        let ids = g.musician_ids();
        let ctx = routing::RouteCtx { caps: g.caps, groups: &g.groups, musicians: &ids };
        let check = routing::validate(&patch, &ctx, g.patch.as_ref())
            .map_err(|code| rej(code, routing::problem(&patch, &ctx).unwrap_or_else(|| routing_text(code).into())))?;
        match check {
            PatchCheck::Valid(vp) => (vp, g.patch.is_none()),
            PatchCheck::NeedsConfirm { patch, outputs } => {
                let token = format!("c-{}", auth::random_hex(8));
                let text = patch
                    .outputs
                    .iter()
                    .filter(|o| outputs.contains(&o.out))
                    .map(|o| format!("{} goes to house output {}", o.source, o.out))
                    .collect::<Vec<_>>()
                    .join("; ");
                let now = app.now_ms();
                g.confirms.issue(token.clone(), patch, outputs.clone(), now);
                return Err(Rejection { code: ErrorCode::NeedsConfirm, message: text, token: Some(token), outputs: Some(outputs), reason: None });
            }
        }
    };
    apply_patch(app, vp, select).await?;
    Ok(ok(re))
}

async fn routing_confirm(app: &AppState, re: Option<i64>, c: RoutingConfirm) -> Handled {
    let (vp, alert, select) = {
        let mut g = app.lock();
        let now = app.now_ms();
        let confirmed = g
            .confirms
            .redeem(&c.token, now, &crate::tls::iso_now())
            .map_err(|code| rej(code, "unknown, used or expired confirm token"))?;
        // Checked again: the device, groups or musicians may have changed since the token was issued.
        let (vp, alert) = g.reload_patch(confirmed.into_patch()).map_err(|code| rej(code, routing_text(code)))?;
        (vp, alert, g.patch.is_none())
    };
    apply_patch(app, vp, select).await?;
    if let Some(alert) = alert {
        app.alert_engineers(alert.level, alert.text);
    }
    Ok(ok(re))
}

async fn house_delay(app: &AppState, re: Option<i64>, d: HouseSetDelay) -> Handled {
    let vp = {
        let g = app.lock();
        let current = g.patch.clone().ok_or_else(|| rej(ErrorCode::NotFound, "no patch yet: select a device first"))?;
        let mut patch = current.into_patch();
        patch.house_delay_ms = d.ms;
        g.reload_patch(patch).map_err(|code| rej(code, routing_text(code)))?.0
    };
    app.engine_call(EngineCommand::SetHouseDelay { ms: d.ms }).await?;
    {
        // A kept token's patch has the old delay (see `apply_patch`).
        let mut g = app.lock();
        g.patch = Some(vp);
        g.confirms = ConfirmBook::new();
    }
    app.publish(&[Topic::Patch]);
    app.mark_dirty();
    Ok(ok(re))
}

/// `device.select`: the patch is made to fit the NEW device's listing first (a patch that does not fit it is refitted to
/// the default patch for that device, with a danger alert), so the engine never runs a device the server's patch does not
/// name. A device missing from the listing is checked by the internal rules only. A device that does not open answers
/// `device_error`; it is saved only when the engine keeps retrying it (no device ran before).
async fn device_select(app: &AppState, re: Option<i64>, device: Device) -> Handled {
    // FlexASIO's exclusive mode lives in its own settings file (CORE-API 11, 2026-11-27 wave 2; ROUTING 1), so the
    // file is written FIRST: a file that cannot be written answers `device_error` and nothing else changes (the device
    // keeps running and the saved patch keeps the old value).
    let previous = app.lock().patch.as_ref().map(|p| p.patch().device.clone());
    let in_force = previous.as_ref().and_then(|d| d.exclusive);
    // The file as it was before the write, so a select the engine does not keep can put it back (see below).
    let mut before: Option<Option<Vec<u8>>> = None;
    if let Some(exclusive) = flexasio::exclusive_change(&device, in_force) {
        let written = match &app.flexasio_path {
            Some(path) => match flexasio::saved_content(path).and_then(|content| flexasio::write_settings(path, exclusive).map(|()| content)) {
                Ok(content) => {
                    before = Some(content);
                    Ok(())
                }
                Err(e) => Err(format!("{} could not be written: {e}", path.display())),
            },
            None => Err("there is no USERPROFILE (or HOME) to find FlexASIO.toml in".to_string()),
        };
        if let Err(message) = written {
            return Err(Rejection::device(DeviceErrorReason::OpenFailed, format!("FlexASIO's settings file: {message}")));
        }
        // The engine is asked for the device below even though its name did not change: it closes and reopens it, and
        // a reopen goes through safe start, so every listener path ramps from the safe level (section 8).
    }
    // The engine's own listing: the desk's copy is refreshed every few seconds and may not have the device yet.
    let listed = app.engine.devices().unwrap_or_default();
    let (vp, caps, alert) = {
        let g = app.lock();
        let caps = crate::app::caps_of(&listed, &device);
        let patch = match g.patch.clone() {
            Some(current) => {
                let mut patch = current.into_patch();
                // A routing nobody changed (the default for the old device) becomes the default for the new one.
                let untouched = g.caps.is_some_and(|old| {
                    let was = routing::default_patch(patch.device.clone(), &g.groups, old);
                    (was.inputs, was.outputs, was.house_delay_ms) == (patch.inputs.clone(), patch.outputs.clone(), patch.house_delay_ms)
                });
                match caps.filter(|_| untouched) {
                    Some(new) => routing::default_patch(device.clone(), &g.groups, new),
                    None => {
                        patch.device = device.clone();
                        patch
                    }
                }
            }
            // First device: the default patch for its channel counts (ROUTING 4, CORE-API 11); a device missing from
            // the listing is checked by the internal rules only and gets the X32 default.
            None => match caps {
                Some(c) => routing::default_patch(device.clone(), &g.groups, c),
                None => routing::default_x32_patch(device.clone(), &g.groups),
            },
        };
        let ids = g.musician_ids();
        let ctx = routing::RouteCtx { caps, groups: &g.groups, musicians: &ids };
        // A patch that does not fit the new device is refitted, never run on a device it does not name (review 13,
        // finding 6) and never refused for the engineer to rebuild by hand (CORE-API 11).
        let (patch, alert) = match routing::refit(&patch, &ctx) {
            Some((fitted, alert)) => (fitted, Some(alert)),
            None => (patch, None),
        };
        let (vp, _) = routing::load_saved(patch.clone(), &ctx)
            .map_err(|code| rej(code, routing::problem(&patch, &ctx).unwrap_or_else(|| routing_text(code).into())))?;
        (vp, caps, alert)
    };
    let answer = app.engine_call(EngineCommand::SelectDevice(device.clone())).await;
    // The saved device is always the one the engine runs or retries (CORE-API 11). A device that does not open while
    // another runs is dropped (the engine went back to the device in force) and nothing here changes; when none ran,
    // the engine retries the new one every 2 s and it is saved.
    if let Err(rejection) = &answer {
        if app.engine.selected_device().as_ref() != Some(&device) {
            let mut rejection = rejection.clone();
            // The engine went back to the device in force, which is the same FlexASIO driver: its reopen read the file
            // written above, so the file goes back exactly as it was and the old device is asked for again, which
            // reopens it in the old mode through safe start. A file that cannot go back is said in the same error.
            if let Some((path, before)) = app.flexasio_path.as_ref().zip(before.as_ref()) {
                match flexasio::put_back(path, before.as_deref()) {
                    Ok(()) => {
                        // The device in force is reopened, so FlexASIO reads the old mode again (through safe start).
                        if let Some(previous) = previous.clone() {
                            drop(app.engine_call(EngineCommand::SelectDevice(previous)).await);
                        }
                    }
                    Err(e) => rejection.message = format!("{}; FlexASIO's settings file could not be put back: {e}", rejection.message),
                }
            }
            let in_force = app.engine.selected_device().map_or_else(|| "no device".to_string(), |d| d.output_name);
            let text = format!("{} did not open ({}); Wedgeless stays on {in_force}", device.output_name, rejection.message);
            app.alert_engineers(AlertLevel::Danger, text);
            return Err(rejection);
        }
    } else if caps.is_some() {
        // The new device's counts now, not only once the engine's device event reaches the pump.
        app.lock().caps = caps;
    }
    apply_patch(app, vp, false).await?;
    if let Some(alert) = alert {
        app.alert_engineers(alert.level, alert.text);
    }
    app.refresh_hardware();
    answer.map(|()| ok(re))
}

// ---- library ----

/// Which of `problems` the engineers have not heard about yet, and the new watched set: one warn per file and
/// reason, again only when the reason changes or the file was fixed and broke again (CORE-API 11, 2026-11-30).
fn fresh_problems(
    watched: &mut BTreeMap<String, String>,
    problems: &[crate::library::Problem],
) -> Vec<crate::library::Problem> {
    let fresh = problems.iter().filter(|p| watched.get(&p.path) != Some(&p.reason)).cloned().collect();
    *watched = problems.iter().map(|p| (p.path.clone(), p.reason.clone())).collect();
    fresh
}

/// Re-reads the catalog after a save or delete and hands it to the engine.
async fn refresh_catalog(app: &AppState) -> Result<(), Rejection> {
    let _one_at_a_time = app.catalog_lock.lock().await;
    let library = app.lock().library.clone();
    let (catalog, problems) = blocking(move || library.catalog()).await?;
    let catalog = Arc::new(catalog);
    let fresh = {
        let mut g = app.lock();
        let fresh = fresh_problems(&mut g.catalog_problems, &problems);
        g.catalog = catalog.clone();
        fresh
    };
    for p in &fresh {
        app.alert_engineers(AlertLevel::Warn, format!("The library file {} was skipped: {}", p.path, p.reason));
    }
    app.engine_fire(EngineCommand::SetCatalog(catalog));
    app.publish(&[Topic::Catalog, Topic::Setlist]);
    Ok(())
}

/// Moves inside a stem are pushed at most this often (CORE-API 11: about 4 `import` pushes a second per import).
const IMPORT_PUSH_EVERY: Duration = Duration::from_millis(250);

/// The `import` pushes of one import or render job, to the engineers.
struct ImportPushes<'a> {
    app: &'a AppState,
    path: &'a str,
    /// The highest percent sent: it never falls.
    floor: u8,
    /// The stem and index of the last push, and when it went.
    pushed: Option<(Option<String>, usize, Instant)>,
    last: wl_import::Progress,
}

impl<'a> ImportPushes<'a> {
    fn new(app: &'a AppState, path: &'a str) -> Self {
        let last = wl_import::Progress { stem: None, index: 0, total: 0, percent: 0 };
        ImportPushes { app, path, floor: 0, pushed: None, last }
    }

    /// The push of `p` is due: the first one, a new stem (or the step after the last one), or `IMPORT_PUSH_EVERY` after
    /// the last push; a move inside a stem before that is left out.
    fn due(&mut self, p: &wl_import::Progress) -> bool {
        let now = Instant::now();
        let due = match &self.pushed {
            None => true,
            Some((stem, index, at)) => *stem != p.stem || *index != p.index || now.duration_since(*at) >= IMPORT_PUSH_EVERY,
        };
        if due {
            self.pushed = Some((p.stem.clone(), p.index, now));
        }
        due
    }

    fn push(&mut self, state: ImportState, p: &wl_import::Progress) {
        self.floor = self.floor.max(p.percent);
        let msg = ServerMsg::Import(ImportProgress {
            path: self.path.to_string(),
            state,
            stem: p.stem.clone(),
            index: p.index as u32,
            total: p.total as u32,
            percent: self.floor,
        });
        self.app.push_engineers(encode_server(&msg));
    }

    fn running(&mut self, p: wl_import::Progress) {
        if self.due(&p) {
            self.push(ImportState::Running, &p);
        }
        self.last = p;
    }

    /// Runs `work` on a blocking thread and pushes its progress until it ends, then `done` or `failed`.
    async fn run<T, E>(
        &mut self,
        work: impl FnOnce(&mut dyn FnMut(wl_import::Progress)) -> Result<T, E> + Send + 'static,
    ) -> Result<Result<T, E>, Rejection>
    where
        T: Send + 'static,
        E: Send + 'static,
    {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut work = tokio::task::spawn_blocking(move || {
            work(&mut |p| {
                let _ = tx.send(p);
            })
        });
        let result = loop {
            tokio::select! {
                Some(p) = rx.recv() => self.running(p),
                r = &mut work => break r,
            }
        };
        while let Ok(p) = rx.try_recv() {
            self.running(p);
        }
        let result = result.map_err(bad_message)?;
        let (state, end) = match &result {
            Ok(_) => (
                ImportState::Done,
                wl_import::Progress { stem: None, index: self.last.total, percent: 100, ..self.last.clone() },
            ),
            Err(_) => (ImportState::Failed, wl_import::Progress { stem: None, ..self.last.clone() }),
        };
        self.push(state, &end);
        Ok(result)
    }
}

/// The one library job slot, taken (CORE-API 11, 2026-11-30 phase 6): the guard clears it when the handler ends,
/// however it ends.
struct JobGuard<'a>(&'a AppState);

impl Drop for JobGuard<'_> {
    fn drop(&mut self) {
        self.0.lock().job = None;
    }
}

/// Takes the job slot; `busy` while another job runs.
fn take_job(app: &AppState, job: Job) -> Result<JobGuard<'_>, Rejection> {
    let mut g = app.lock();
    if g.job.is_some() {
        return Err(rej(ErrorCode::Busy, "another import or render is running"));
    }
    g.job = Some(job);
    Ok(JobGuard(app))
}

async fn song_import(app: &AppState, re: Option<i64>, s: SongImport) -> Handled {
    let (root, import_roots, catalog) = {
        let g = app.lock();
        (g.library.root().to_path_buf(), roots::effective(g.saved.import_roots.as_deref(), g.library.root()), g.catalog.clone())
    };
    let canonical = roots::resolve(&import_roots, &s.path).map_err(|(code, text)| rej(code, text))?;
    // An import of a folder a saved song came from replaces that song: never while audio comes from it (the playing
    // one and the outgoing one of a transition; CORE-API 11, 2026-11-30).
    let transport = app.engine.transport();
    if transport.state != TransportState::Stopped {
        let replaced = catalog
            .songs
            .iter()
            .filter(|c| roots::same_source(&c.song.source.from, &canonical))
            .find(|c| transport.songs_in_use().iter().any(|id| *id == &c.song.id));
        if let Some(song) = replaced {
            return Err(rej(ErrorCode::Busy, format!("{:?} is playing: stop it first", song.song.title)));
        }
    }
    let _job = take_job(app, Job::Import)?;
    let imported = ImportPushes::new(app, &s.path)
        .run(move |progress| {
            let old = catalog.songs.iter().find(|c| roots::same_source(&c.song.source.from, &canonical));
            // The song remembers the folder as a plain path (no `\\?\` prefix): the desk shows it.
            let source = PathBuf::from(roots::plain(&canonical));
            wl_import::import_with(&source, &root, old.map(|c| &c.song), progress)
        })
        .await?;
    let draft = imported.map_err(|e| {
        let code = match e {
            wl_import::ImportError::NotFound(_) | wl_import::ImportError::NoStems(_) => ErrorCode::NotFound,
            _ => ErrorCode::BadMessage,
        };
        rej(code, e.to_string())
    })?;
    app.lock().drafts.insert(draft.song.id.clone(), draft.staged.clone());
    Ok(ok_with(re, |r| {
        r.song = Some(Box::new(draft.song));
        r.warnings = Some(draft.warnings);
        r.updates = draft.updates.then_some(true);
    }))
}

/// `song.render_copy` (CORE-API 11, 2026-11-30 phase 6): a copy of a saved song in another key or tempo, rendered
/// stem by stem on a background thread (the audio thread never) as an import job: the `import` pushes report it,
/// one job runs at a time (`busy`), and `song.render_cancel` stops it. The reply comes when the copy is in the
/// library: `ok {song_id}` of the new song. A cancel or a failure leaves no half song (the render removes its own
/// draft; a save that fails is cleaned here).
async fn song_render_copy(app: &AppState, re: Option<i64>, m: SongRenderCopy) -> Handled {
    let (library, source) = {
        let g = app.lock();
        (g.library.clone(), g.catalog.songs.iter().find(|c| c.song.id == m.song_id).map(|c| c.song.clone()))
    };
    let cancel = Arc::new(AtomicBool::new(false));
    let _job = take_job(app, Job::Render(cancel.clone()))?;
    let source = source.ok_or_else(|| rej(ErrorCode::NotFound, format!("no song {:?}", m.song_id)))?;
    let root = library.root().to_path_buf();
    let (semitones, tempo_pct) = (m.semitones, m.tempo_pct as f64);
    // A background thread at whatever priority the pool gives it: the `windows` crate is not a dependency of this
    // crate, so no SetThreadPriority (CORE-API 11 phase 6: "a low-priority thread").
    let rendered = ImportPushes::new(app, &m.song_id)
        .run(move |progress| {
            let cancelled = || cancel.load(Ordering::Relaxed);
            wl_import::render_copy(&source, &root, semitones, tempo_pct, progress, &cancelled)
        })
        .await?;
    let copy = rendered.map_err(|e| {
        let text = match &e {
            wl_import::RenderError::Cancelled => "the render was cancelled".to_string(),
            other => other.to_string(),
        };
        rej(ErrorCode::Busy, text)
    })?;
    // The copy must be a song the library takes, like any save; a refusal takes the draft with it.
    let lib = library.library().map_err(bad_message)?;
    if let Err(p) = check_song(&copy.song, &lib) {
        let _ = library.discard_draft(&copy.staged);
        return Err(rej(p.code(), p.to_string()));
    }
    let song_id = copy.song.id.clone();
    blocking(move || {
        library.save_song(&copy.song, Some(&copy.staged)).inspect_err(|_| {
            // A failed save never leaves a half song: the folder it was writing (new id, so nothing was there before)
            // goes with it.
            let _ = std::fs::remove_dir_all(library.root().join("songs").join(&copy.song.id));
            let _ = library.discard_draft(&copy.staged);
        })
    })
    .await?;
    refresh_catalog(app).await?;
    Ok(ok_with(re, |r| r.song_id = Some(song_id)))
}

/// `song.render_cancel` (CORE-API 11, 2026-11-30 phase 6): asks the running render to stop; it removes what it
/// wrote. Nothing rendering: `ok`, nothing to stop.
fn song_render_cancel(app: &AppState, re: Option<i64>) -> Vec<ServerMsg> {
    if let Some(Job::Render(cancel)) = &app.lock().job {
        cancel.store(true, Ordering::Relaxed);
    }
    ok(re)
}

async fn library_browse(app: &AppState, re: Option<i64>, path: Option<String>) -> Handled {
    let (library, import_roots, catalog) = {
        let g = app.lock();
        (g.library.root().to_path_buf(), roots::effective(g.saved.import_roots.as_deref(), g.library.root()), g.catalog.clone())
    };
    // Each entry's `song_id` comes from the saved songs' `source.from` in the catalog (no song.json is read).
    let (path, parent, entries) = tokio::task::spawn_blocking(move || {
        let saved: Vec<(&str, &str)> = catalog.songs.iter().map(|c| (c.song.id.as_str(), c.song.source.from.as_str())).collect();
        roots::browse(&import_roots, &library, path.as_deref(), &saved)
    })
    .await
    .map_err(|e| rej(ErrorCode::BadMessage, e.to_string()))?
    .map_err(|(code, text)| rej(code, text))?;
    Ok(ok_with(re, |r| {
        r.path = Some(path);
        r.parent = Some(parent);
        r.entries = Some(entries);
    }))
}

/// `tracks.set_stem` (engineer; CORE-API 11, 2026-11-30): one stem's live level and mute, before its group. It is
/// show state: `state.stem_levels` and a `stem_levels` delta, never saved. The engine answers `out_of_range` for a
/// stem past the song's 64 stem channels. One change at a time, and the show state moves only once the engine accepted
/// it: two quick changes to the same stem end with the state the engine plays (review wave 1, finding 3).
async fn stem_set(app: &AppState, re: Option<i64>, msg: StemSet) -> Handled {
    let _one = app.stem_lock.lock().await;
    let song = {
        let g = app.lock();
        g.catalog.songs.iter().find(|s| s.song.id == msg.song_id).map(|s| s.song.clone())
    };
    let song = song.ok_or_else(|| rej(ErrorCode::NotFound, format!("no song {:?}", msg.song_id)))?;
    let stem = song
        .stems
        .iter()
        .find(|s| s.id == msg.stem_id)
        .ok_or_else(|| rej(ErrorCode::NotFound, format!("no stem {:?} in {:?}", msg.stem_id, msg.song_id)))?;
    // The song's own level and mute: a stem that ends up at them is not in `stem_levels` at all.
    let own = StemLevel { db: Some(stem.default_db), mute: stem.mute };
    let now = {
        let g = app.lock();
        let now = g.stem_levels.get(&song.id).and_then(|m| m.get(&msg.stem_id)).cloned().unwrap_or_else(|| own.clone());
        StemLevel { db: msg.db.unwrap_or(now.db), mute: msg.mute.unwrap_or(now.mute) }
    };
    let cmd = EngineCommand::SetStemLevel {
        song_id: song.id.clone(),
        stem_id: msg.stem_id.clone(),
        db: now.db,
        mute: now.mute,
    };
    // The engine first: a refusal (a stem past the song's channels) leaves the show state as it plays.
    app.engine_call(cmd).await?;
    {
        let mut g = app.lock();
        let entry = g.stem_levels.entry(song.id.clone()).or_default();
        if now == own {
            entry.remove(&msg.stem_id);
        } else {
            entry.insert(msg.stem_id.clone(), now);
        }
        if entry.is_empty() {
            g.stem_levels.remove(&song.id);
        }
    }
    app.publish(&[Topic::StemLevels]);
    Ok(ok(re))
}

/// `tracks.reset_stems` (engineer): the song's own levels and mutes again; the song that plays is not interrupted
/// (CORE-API 11, 2026-11-30).
async fn reset_stems(app: &AppState, re: Option<i64>, song_id: &str) -> Handled {
    let _one = app.stem_lock.lock().await;
    let exists = app.lock().catalog.songs.iter().any(|s| s.song.id == song_id);
    if !exists {
        return Err(rej(ErrorCode::NotFound, format!("no song {song_id:?}")));
    }
    app.engine_call(EngineCommand::ClearStemLevels { song_id: song_id.to_string() }).await?;
    app.lock().stem_levels.remove(song_id);
    app.publish(&[Topic::StemLevels]);
    Ok(ok(re))
}

/// `tracks.keep_stems` (engineer): the live levels and mutes into the song's own `song.json` (`default_db`, `mute`),
/// through the save path, without touching the stem files and without interrupting the song that plays (CORE-API 11,
/// 2026-11-30). The engine gets the song as saved before its live levels are let go: at no moment does it have neither,
/// so a kept mute is never open. No live change comes between the levels that are read and the ones let go.
async fn keep_stems(app: &AppState, re: Option<i64>, song_id: &str) -> Handled {
    let _one = app.stem_lock.lock().await;
    let (library, song, levels) = {
        let g = app.lock();
        let song = g.catalog.songs.iter().find(|s| s.song.id == song_id).map(|s| s.song.clone());
        (g.library.clone(), song, g.stem_levels.get(song_id).cloned().unwrap_or_default())
    };
    let mut song = song.ok_or_else(|| rej(ErrorCode::NotFound, format!("no song {song_id:?}")))?;
    // Nothing of the song's own is changed: there is nothing to write.
    if levels.is_empty() {
        return Ok(ok(re));
    }
    for stem in song.stems.iter_mut() {
        if let Some(level) = levels.get(&stem.id) {
            match level.db {
                Some(db) => {
                    stem.default_db = db;
                    stem.mute = level.mute;
                }
                // Silence is a mute: a saved level is a number.
                None => stem.mute = true,
            }
        }
    }
    blocking(move || library.save_song(&song, None)).await?;
    refresh_catalog(app).await?;
    // The song holds them now: the engine plays its own levels, the show state is empty again, and playback is
    // untouched (the pages are the same).
    app.engine_call(EngineCommand::ClearStemLevels { song_id: song_id.to_string() }).await?;
    app.lock().stem_levels.remove(song_id);
    app.publish(&[Topic::StemLevels]);
    Ok(ok(re))
}

async fn song_save(app: &AppState, re: Option<i64>, song: Song) -> Handled {
    let (library, draft, replaces, catalog) = {
        let g = app.lock();
        (
            g.library.clone(),
            g.drafts.get(&song.id).cloned(),
            g.catalog.songs.iter().any(|c| c.song.id == song.id),
            g.catalog.clone(),
        )
    };
    if draft.is_some() && replaces {
        // Every song audio comes from is protected: the playing one and the outgoing one of a transition
        // (CORE-API 11, 2026-11-30).
        let transport = app.engine.transport();
        let in_use = transport.state != TransportState::Stopped
            && transport.songs_in_use().iter().any(|id| *id == &song.id);
        if in_use {
            return Err(rej(ErrorCode::Busy, format!("{:?} is playing: stop it first", song.title)));
        }
    }
    let lib = library.library().map_err(|e| rej(ErrorCode::BadMessage, e.to_string()))?;
    check_song(&song, &lib).map_err(|p| rej(p.code(), p.to_string()))?;
    // An arrangement a saved setlist plays is not dropped under it, by deleting it or by changing its id (CORE-API 11,
    // 2026-11-30 player phase 5): the item would play the whole recording instead of its cut, with no error. The save
    // names the setlists, as `song.delete` does.
    let dropped: Vec<&str> = catalog
        .songs
        .iter()
        .find(|c| c.song.id == song.id)
        .into_iter()
        .flat_map(|c| c.song.arrangements.iter())
        .map(|a| a.id.as_str())
        .filter(|id| !song.arrangements.iter().any(|a| a.id == *id))
        .collect();
    let mut names: Vec<&str> = Vec::new();
    let mut arrangement: Option<&str> = None;
    for list in catalog.setlists.iter() {
        let plays = list
            .items
            .iter()
            .filter(|i| i.song_id == song.id)
            .find_map(|i| i.arrangement_id.as_deref().filter(|a| dropped.contains(a)));
        let Some(id) = plays else { continue };
        arrangement = arrangement.or(Some(id));
        if !names.contains(&list.name.as_str()) {
            names.push(list.name.as_str());
        }
    }
    if let Some(arrangement) = arrangement {
        let names: Vec<String> = names.iter().map(|name| format!("{name:?}")).collect();
        return Err(rej(
            ErrorCode::Busy,
            format!(
                "{:?} would drop the arrangement {arrangement:?} a saved setlist plays ({}): take it out first",
                song.title,
                names.join(", ")
            ),
        ));
    }
    let song_id = song.id.clone();
    blocking(move || library.save_song(&song, draft.as_deref().filter(|d| d.exists()))).await?;
    app.lock().drafts.remove(&song_id);
    refresh_catalog(app).await?;
    // Its waveform is there before anyone asks (CORE-API 11, 2026-12-01). A failure is the next asker's answer too.
    if let Some(app) = app.background.get().and_then(Weak::upgrade) {
        tokio::spawn(async move {
            if let Err(r) = waveform_of(&app, &song_id).await {
                eprintln!("wedgeless: the waveform of {song_id} was not worked out: {}", r.message);
            }
        });
    }
    Ok(ok(re))
}

/// How many waveforms one socket may wait for at once (a phone shows one song's): it runs beside the socket, so nothing
/// else slows a client down that asks and asks.
const WAVEFORMS_AT_ONCE: usize = 8;

/// A waveform a socket waits for, counted in the registry until its answer is made.
struct AskedWaveform<'a> {
    app: &'a AppState,
    conn: ConnId,
}

impl<'a> AskedWaveform<'a> {
    fn new(app: &'a AppState, conn: ConnId) -> Result<Self, Rejection> {
        let mut g = app.lock();
        let entry = g.conns.get_mut(&conn).ok_or_else(|| rej(ErrorCode::NotAllowed, "the socket is closed"))?;
        if entry.waveforms >= WAVEFORMS_AT_ONCE {
            return Err(rej(ErrorCode::Busy, "too many waveforms at once: wait for the first"));
        }
        entry.waveforms += 1;
        Ok(AskedWaveform { app, conn })
    }
}

impl Drop for AskedWaveform<'_> {
    fn drop(&mut self) {
        if let Some(entry) = self.app.lock().conns.get_mut(&self.conn) {
            entry.waveforms -= 1;
        }
    }
}

/// `song.waveform` (CORE-API 11).
async fn song_waveform(app: &AppState, conn: &Conn, re: Option<i64>, song_id: SongId) -> Handled {
    let _asked = AskedWaveform::new(app, conn.id)?;
    let waveform = waveform_of(app, &song_id).await?;
    Ok(ok_with(re, |r| r.waveform = Some(waveform)))
}

/// While a song plays, the waveform's work rests this many times as long as each piece of it took, at most
/// `WAVEFORM_REST_MAX`: the stem reader reads from the same disk.
const WAVEFORM_REST: u32 = 3;
const WAVEFORM_REST_MAX: Duration = Duration::from_millis(500);

/// A song's waveform (CORE-API 11, 2026-12-01): the stored one, else worked out from the stems on a blocking thread and
/// stored, one at a time. Whoever asks meanwhile gets the same outcome: the file it left, or its error.
async fn waveform_of(app: &AppState, song_id: &str) -> Result<Waveform, Rejection> {
    let asked = Instant::now();
    let library = app.lock().library.clone();
    library.song(song_id).map_err(|e| rej(ErrorCode::NotFound, e.to_string()))?;
    let (store, id) = (library.clone(), song_id.to_string());
    if let Some(stored) = blocking(move || store.stored_waveform(&id)).await? {
        return Ok(stored);
    }
    let mut failed = app.waveform_lock.lock().await;
    if let Some(f) = failed.as_ref().filter(|f| f.song_id == song_id && f.at > asked) {
        return Err(f.rejection.clone());
    }
    let (engine, server, id) = (app.engine.clone(), app.background.get().cloned(), song_id.to_string());
    let mut since = Instant::now();
    let mut go_on = move || {
        if engine.transport().state != TransportState::Stopped {
            std::thread::sleep((since.elapsed() * WAVEFORM_REST).min(WAVEFORM_REST_MAX));
        }
        since = Instant::now();
        // The server's exit does not wait for it.
        server.as_ref().is_none_or(|server| server.strong_count() > 0)
    };
    let waveform = blocking(move || library.waveform(&id, &mut go_on)).await;
    if let Err(rejection) = &waveform {
        *failed = Some(FailedWaveform { song_id: song_id.to_string(), at: Instant::now(), rejection: rejection.clone() });
    }
    waveform
}

async fn song_delete(app: &AppState, re: Option<i64>, song_id: SongId) -> Handled {
    let (library, catalog, draft) = {
        let g = app.lock();
        (g.library.clone(), g.catalog.clone(), g.drafts.get(&song_id).cloned())
    };
    let saved = catalog.songs.iter().find(|c| c.song.id == song_id).map(|c| c.song.clone());
    let transport = app.engine.transport();
    if let Some(song) = &saved {
        let in_use = transport.state != TransportState::Stopped
            && transport.songs_in_use().iter().any(|id| *id == &song_id);
        if in_use {
            return Err(rej(ErrorCode::Busy, format!("{:?} is playing: stop it first", song.title)));
        }
        let loaded = transport.setlist_id.as_deref().and_then(|id| catalog.setlists.iter().find(|s| s.id == id));
        if let Some(setlist) = loaded.filter(|s| s.items.iter().any(|i| i.song_id == song_id)) {
            return Err(rej(
                ErrorCode::Busy,
                format!(
                    "{:?} is in the loaded setlist {:?}: take it out or load another setlist first",
                    song.title, setlist.name
                ),
            ));
        }
    } else if draft.is_none() {
        return Err(rej(ErrorCode::NotFound, format!("no song {song_id:?}")));
    }
    let loaded_setlist = transport.setlist_id.clone();
    let id = song_id.clone();
    let changed = blocking(move || -> Result<Vec<String>, crate::library::LibraryError> {
        let mut names = Vec::new();
        if let Some(staged) = &draft {
            library.discard_draft(staged)?;
        }
        if saved.is_some() {
            // A setlist that cannot be read is left alone (its problem is reported by the refresh below).
            let (setlists, _) = library.setlists()?;
            for mut setlist in setlists {
                if loaded_setlist.as_deref() == Some(setlist.id.as_str()) {
                    continue;
                }
                let before = setlist.items.len();
                setlist.items.retain(|i| i.song_id != id);
                if setlist.items.len() != before {
                    library.save_setlist(&setlist)?;
                    names.push(setlist.name.clone());
                }
            }
            library.delete_song(&id)?;
        }
        Ok(names)
    })
    .await?;
    app.lock().drafts.remove(&song_id);
    refresh_catalog(app).await?;
    Ok(ok_with(re, |r| r.setlists = Some(changed)))
}

async fn setlist_save(app: &AppState, re: Option<i64>, setlist: Setlist) -> Handled {
    let (library, catalog) = {
        let g = app.lock();
        (g.library.clone(), g.catalog.clone())
    };
    // A row without an id gets one here and the list takes the schema its rows need, before the rules see it
    // (SONG-PACKAGE 5, CORE-API 11, 2026-11-30).
    let setlist = setlist.as_saved();
    check_setlist(&setlist, |id| catalog.songs.iter().find(|s| s.song.id == id).map(|s| &s.song)).map_err(|p| {
        let code = match p {
            SetlistProblem::UnknownSong { .. }
            | SetlistProblem::UnknownSection { .. }
            | SetlistProblem::UnknownEndSection { .. }
            | SetlistProblem::UnknownArrangement { .. }
            | SetlistProblem::StartSectionOfNoBlock { .. } => ErrorCode::NotFound,
            SetlistProblem::CountIn { .. } | SetlistProblem::TransitionMs { .. } => ErrorCode::OutOfRange,
            _ => ErrorCode::BadMessage,
        };
        rej(code, p.to_string())
    })?;
    library.save_setlist(&setlist).map_err(|e| rej(ErrorCode::BadMessage, e.to_string()))?;
    refresh_catalog(app).await?;
    // The first setlist saved is the one in use (CORE-API 11): there is nothing to load by hand.
    if app.engine.transport().setlist_id.is_none() && !setlist.items.is_empty() {
        let cmd = TransportCmd::Select(SetlistSelect { setlist_id: setlist.id.clone(), index: Some(0), item_id: None });
        if let Err(r) = app.engine_call(EngineCommand::Transport { cmd, by: "setlist.save".into() }).await {
            app.alert_engineers(AlertLevel::Warn, format!("The setlist {:?} was saved but not selected: {}", setlist.name, r.message));
        }
    }
    // The answer carries the list as saved, every item's id included (CORE-API 11, 2026-11-30).
    Ok(ok_with(re, |r| r.setlist = Some(Box::new(setlist))))
}

async fn library_set_path(app: &AppState, re: Option<i64>, path: String) -> Handled {
    let root = PathBuf::from(&path);
    if !root.is_dir() {
        return Err(rej(ErrorCode::NotFound, format!("{path} is not a folder")));
    }
    // A refresh that runs reads the old library: it ends first, so it never installs the old catalog after the new one.
    let _one_at_a_time = app.catalog_lock.lock().await;
    let (store, groups, catalog, problems) = blocking(move || {
        let store = crate::library::LibraryStore::open(root)?;
        let groups = store.library()?.groups;
        let (catalog, problems) = store.catalog()?;
        Ok::<_, crate::library::LibraryError>((store, groups, catalog, problems))
    })
    .await?;
    let catalog = Arc::new(catalog);
    let library_root = store.root().to_path_buf();
    let fresh = {
        let mut g = app.lock();
        // A new library root: every problem in it is new (the engineers hear about each once).
        fresh_problems(&mut g.catalog_problems, &problems)
    };
    for p in &fresh {
        app.alert_engineers(AlertLevel::Warn, format!("The library file {} was skipped: {}", p.path, p.reason));
    }
    let changed = {
        let mut g = app.lock();
        g.library = Arc::new(store);
        g.groups = groups;
        g.catalog = catalog.clone();
        g.drafts.clear();
        g.saved.library_path = Some(path);
        g.sync_sources()
    };
    app.engine_fire(EngineCommand::SetLibrary(library_root));
    app.engine_fire(EngineCommand::SetCatalog(catalog));
    let mut topics = vec![Topic::LibraryPath, Topic::Catalog, Topic::Setlist, Topic::LibraryGroups, Topic::Sources, Topic::ImportRoots];
    for (id, mix) in changed {
        app.engine_fire(EngineCommand::SetMix { musician_id: id.clone(), mix });
        topics.push(Topic::Mix(id));
    }
    app.publish(&topics);
    app.mark_dirty();
    Ok(ok(re))
}

fn library_set_groups(app: &AppState, re: Option<i64>, groups: Vec<StemGroup>) -> Handled {
    let changed = {
        let mut g = app.lock();
        let current = g.library.library().map_err(|e| rej(ErrorCode::BadMessage, e.to_string()))?;
        let mut in_use: BTreeSet<GroupId> =
            g.catalog.songs.iter().flat_map(|s| s.song.stems.iter().filter_map(|st| st.group.clone())).collect();
        if let Some(p) = &g.patch {
            in_use.extend(p.patch().outputs.iter().filter_map(|o| match &o.source {
                Source::Group(id) => Some(id.clone()),
                _ => None,
            }));
        }
        check_groups_change(&current, &groups, &in_use).map_err(|code| {
            let text = if code == ErrorCode::Busy { "a group in use by a song or the patch cannot be removed" } else { "group ids are lowercase kebab and unique" };
            rej(code, text)
        })?;
        g.library.set_groups(&groups).map_err(|e| rej(ErrorCode::BadMessage, e.to_string()))?;
        let ids: BTreeSet<&str> = groups.iter().map(|x| x.id.as_str()).collect();
        g.saved.group_levels.retain(|id, _| ids.contains(id.as_str()));
        g.saved.group_mutes.retain(|id, _| ids.contains(id.as_str()));
        g.groups = groups;
        g.sync_sources()
    };
    let mut topics = vec![Topic::LibraryGroups, Topic::GroupLevels, Topic::GroupMutes, Topic::Sources];
    for (id, mix) in changed {
        app.engine_fire(EngineCommand::SetMix { musician_id: id.clone(), mix });
        topics.push(Topic::Mix(id));
    }
    app.publish(&topics);
    app.mark_dirty();
    Ok(ok(re))
}

// ---- MIDI ----

fn check_map(map: &MidiMap) -> Result<(), Rejection> {
    let bad = |what: &str| Err(rej(ErrorCode::OutOfRange, format!("midi map: {what}")));
    if map.schema != 1 {
        return Err(rej(ErrorCode::BadMessage, "midi map schema must be 1"));
    }
    for b in &map.bindings {
        let m = &b.matcher;
        if !(1..=16).contains(&m.channel) {
            return bad("a channel is 1..16");
        }
        if m.number.is_some_and(|n| n > 127) || m.min_value.is_some_and(|n| n > 127) {
            return bad("numbers and values are 0..127");
        }
    }
    let o = &map.out;
    if !(1..=16).contains(&o.channel) || o.section_cc > 127 || o.kind_cc > 127 || o.stop_cc > 127 {
        return bad("out channel 1..16, CC numbers 0..127");
    }
    Ok(())
}

async fn midi_set(app: &AppState, re: Option<i64>, m: MidiSet) -> Handled {
    if let Some(map) = &m.map {
        check_map(map)?;
    }
    let ports = tokio::task::spawn_blocking(crate::midi_io::list_ports)
        .await
        .map_err(|e| rej(ErrorCode::NotFound, e.to_string()))?
        .map_err(|e| rej(ErrorCode::NotFound, e.to_string()))?;
    if let Some(Some(name)) = &m.in_port {
        if !ports.inputs.contains(name) {
            return Err(rej(ErrorCode::NotFound, format!("no MIDI input named {name:?}")));
        }
    }
    if let Some(Some(name)) = &m.out_port {
        if !ports.outputs.contains(name) {
            return Err(rej(ErrorCode::NotFound, format!("no MIDI output named {name:?}")));
        }
    }
    let mut settings = app.lock().saved.midi.clone();
    if let Some(port) = m.in_port {
        settings.in_port = port;
    }
    if let Some(port) = m.out_port {
        settings.out_port = port;
    }
    if let Some(map) = m.map {
        settings.map = map;
    }
    app.open_midi(&settings).map_err(|e| rej(ErrorCode::NotFound, e.to_string()))?;
    {
        let mut g = app.lock();
        g.saved.midi = settings;
        g.midi_ports = ports;
    }
    app.publish(&[Topic::Midi, Topic::MidiPorts]);
    app.mark_dirty();
    Ok(ok(re))
}
