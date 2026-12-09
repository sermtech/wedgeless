//! `/audio?ticket=<t>`: one phone mix per socket, one binary frame per packet (CORE-API 6). The ticket comes from
//! `audio.ticket` over `/ws` (single use, 30 s, bound to the musician).

use crate::app::AppState;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use std::sync::Arc;
use std::time::Instant;
use wl_audio::EngineCommand;
use wl_core::types::MusicianId;

#[derive(Clone, Debug, Deserialize)]
pub struct AudioQuery {
    pub ticket: String,
}

/// The axum handler for `/audio`: refuses (HTTP 403) an unknown, used or expired ticket before upgrading.
pub async fn upgrade(ws: WebSocketUpgrade, Query(query): Query<AudioQuery>, State(app): State<Arc<AppState>>) -> Response {
    let musician_id = {
        let mut g = app.lock();
        let redeemed = g.auth.redeem_ticket(&query.ticket, Instant::now());
        redeemed.filter(|id| g.musician(id).is_some())
    };
    match musician_id {
        None => (StatusCode::FORBIDDEN, "unknown, used or expired audio ticket").into_response(),
        Some(id) => ws.on_upgrade(move |socket| run_audio(socket, id, app)),
    }
}

/// Forwards `EngineControl::phone_audio(musician_id)` packets to the socket until either side closes; tells the
/// engine `PhoneJoined` at the start and `PhoneLeft` at the end.
pub async fn run_audio(socket: WebSocket, musician_id: MusicianId, app: Arc<AppState>) {
    let mut socket = socket;
    // A newer stream for the same musician (a reconnect or a takeover) closes this one; only the newest says
    // PhoneLeft, so a late close never silences the new phone.
    let mut packets = app.engine.phone_audio(&musician_id);
    let (generation, kill) = {
        let mut g = app.lock();
        let path = AppState::new_audio_generation(&mut g, &musician_id);
        // One path at a time, both ways (CORE-API 11, 2026-11-30): `/audio` opening ends the phone's WebRTC path.
        if let Some(rtc) = &g.rtc {
            rtc.close(&musician_id);
        }
        path
    };
    app.engine_fire(EngineCommand::PhoneJoined { musician_id: musician_id.clone() });
    loop {
        tokio::select! {
            biased;
            _ = kill.notified() => break,
            packet = packets.recv() => match packet {
                Some(bytes) => {
                    if socket.send(Message::Binary(bytes)).await.is_err() {
                        break;
                    }
                }
                None => break,
            },
            incoming = socket.recv() => match incoming {
                Some(Ok(Message::Close(_))) | Some(Err(_)) | None => break,
                Some(Ok(_)) => {}
            },
        }
    }
    let newest = AppState::end_audio_generation(&mut app.lock(), &musician_id, generation);
    if newest {
        app.engine_fire(EngineCommand::PhoneLeft { musician_id });
    }
    let _ = socket.send(Message::Close(None)).await;
}
