//! The `/ws` envelope (CORE-API section 3): decoding a client frame with the right error code, encoding a server
//! frame. The server calls `decode_client` on every text frame and sends back the `ErrorReply` it returns.

use crate::types::limits::{
    BAND_PASSWORD_MAX_CHARS, CEILING_DB, CUE_MAX_DB, DEVICE_BLOCKS, FADE_IN_MS, FADE_OUT_MS, FX_SEND_MAX_DB,
    GROUP_LEVEL_MAX_DB, HOUSE_DELAY_MS, MASTER_MAX_DB, MESSAGE_MAX_CHARS, PAD_FADE_MS, PAD_MAX_DB, PAN, PIN_DIGITS,
    RENDER_SEMITONES, RENDER_TEMPO_PCT, SAFE_START_DB, SEND_MAX_DB, STEM_LEVEL_MAX_DB,
};
use crate::types::{
    ClientFrame, ClientMsg, Db, ErrorCode, ErrorReply, LeaderCmd, Rejection, ServerMsg, Source, StopWhen, TransportCmd,
    CLIENT_TYPES,
};
use serde::Serialize;
use serde_json::Value;

/// The protocol version this server speaks. It accepts `v` = PROTOCOL and PROTOCOL - 1.
pub const PROTOCOL: u32 = 1;

fn reject(code: ErrorCode, re: Option<i64>, message: impl Into<String>) -> ErrorReply {
    Rejection::new(code, message).into_reply(re)
}

/// The fields of a message `type` that hold source ids: (single-source field, list field, patch outputs).
fn source_fields(ty: &str) -> (Option<&'static str>, Option<&'static str>, bool) {
    match ty {
        "set_send" | "set_mute" | "set_pan" | "mix.set_send" | "mix.set_mute" | "mix.set_pan" | "solo.set" => {
            (Some("source"), None, false)
        }
        "set_me" | "mix.set_me" => (None, Some("sources"), false),
        "routing.set" => (None, None, true),
        _ => (None, None, false),
    }
}

/// A string in a source field that is not a source id (CORE-API 4).
fn bad_source(obj: &serde_json::Map<String, Value>, ty: &str) -> Option<String> {
    let not_source = |v: &Value| v.as_str().filter(|s| s.parse::<Source>().is_err()).map(str::to_string);
    let (single, list, patch) = source_fields(ty);
    if let Some(bad) = single.and_then(|f| obj.get(f)).and_then(not_source) {
        return Some(bad);
    }
    if let Some(bad) = list.and_then(|f| obj.get(f)).and_then(Value::as_array).and_then(|a| a.iter().find_map(not_source)) {
        return Some(bad);
    }
    if patch {
        let outputs = obj.get("patch").and_then(|p| p.get("outputs")).and_then(Value::as_array);
        if let Some(bad) = outputs.and_then(|o| o.iter().find_map(|out| out.get("source").and_then(not_source))) {
            return Some(bad);
        }
    }
    None
}

fn above(db: Db, max: f32) -> bool {
    db.is_some_and(|x| !x.is_finite() || x > max)
}

fn is_pin(pin: &str) -> bool {
    pin.len() == PIN_DIGITS && pin.bytes().all(|b| b.is_ascii_digit())
}

/// A band password the engineer may set (CORE-API 11): 1 to `BAND_PASSWORD_MAX_CHARS` characters after trimming,
/// no control characters.
pub fn is_band_password(password: &str) -> bool {
    let p = password.trim();
    !p.is_empty() && p.chars().count() <= BAND_PASSWORD_MAX_CHARS && !p.chars().any(char::is_control)
}

/// A phone address the engineer may pick (`settings.set {join_host}`): a host name or an IPv4 address, no scheme,
/// port or path.
pub fn is_join_host(host: &str) -> bool {
    let h = host.trim();
    !h.is_empty() && h.len() <= 253 && h.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
}

/// A folder's own name, never a path: the name of a pad sound or a cue pack.
fn is_folder_name(name: &str) -> bool {
    !name.trim().is_empty() && !name.contains(['/', '\\', ':'])
}

/// A message a phone may show (CORE-API 11, 2026-11-27 wave 3): 1 to `MESSAGE_MAX_CHARS` characters after trimming.
pub fn is_message_text(text: &str) -> bool {
    let t = text.trim();
    !t.is_empty() && t.chars().count() <= MESSAGE_MAX_CHARS
}

/// The range rules of a decoded message: the message text for `out_of_range`, or for `unknown_source` when a mix
/// message names an output-only source (`mix:*`, `solo`).
fn check_ranges(msg: &ClientMsg) -> Result<(), (ErrorCode, String)> {
    let range = |what: String| Err((ErrorCode::OutOfRange, what));
    let mix_source = |s: &Source| {
        if s.is_output_only() {
            Err((ErrorCode::UnknownSource, format!("{s} can feed outputs only, never a mix")))
        } else {
            Ok(())
        }
    };
    if let Some(cmd) = msg.leader_cmd() {
        check_leader_ranges(&cmd).or_else(range)?;
    }
    match msg {
        ClientMsg::SetSend(m) => {
            mix_source(&m.source)?;
            if above(m.db, SEND_MAX_DB) {
                return range(format!("send level {:?} dB is above +10", m.db));
            }
        }
        ClientMsg::MixSetSend(m) => {
            mix_source(&m.source)?;
            if above(m.db, SEND_MAX_DB) {
                return range(format!("send level {:?} dB is above +10", m.db));
            }
        }
        ClientMsg::SetMaster(m) if above(m.db, MASTER_MAX_DB) => {
            return range(format!("master {:?} dB is above 0", m.db));
        }
        ClientMsg::MixSetMaster(m) if above(m.db, MASTER_MAX_DB) => {
            return range(format!("master {:?} dB is above 0", m.db));
        }
        ClientMsg::SetPan(m) => {
            mix_source(&m.source)?;
            if !PAN.contains(&m.pos) {
                return range(format!("pan {} is outside -1..1", m.pos));
            }
        }
        ClientMsg::MixSetPan(m) => {
            mix_source(&m.source)?;
            if !PAN.contains(&m.pos) {
                return range(format!("pan {} is outside -1..1", m.pos));
            }
        }
        ClientMsg::SetMute(m) => mix_source(&m.source)?,
        ClientMsg::MixSetMute(m) => mix_source(&m.source)?,
        ClientMsg::SetMe(m) => m.sources.iter().try_for_each(mix_source)?,
        ClientMsg::MixSetMe(m) => m.sources.iter().try_for_each(mix_source)?,
        // A solo may also cue a musician's whole mix (`mix:<id>`); only the `solo` bus itself cannot be soloed.
        ClientMsg::SoloSet(m) if m.source == Source::Solo => {
            return Err((ErrorCode::UnknownSource, "solo cannot be soloed".into()));
        }
        // The house sum is one stereo mix, not one musician's view of it (CORE-API 11, 2026-11-27 wave 2).
        ClientMsg::SoloSet(m) if m.source == Source::House && m.musician_id.is_some() => {
            return Err((ErrorCode::BadMessage, "house takes no musician_id".into()));
        }
        // A stem is heard on the listen bus only, before its level, in one place: a mix's view of it would be the
        // group (CORE-API 11, 2026-11-30).
        ClientMsg::SoloSet(m) if m.source.is_listen_only() && m.musician_id.is_some() => {
            return Err((ErrorCode::BadMessage, format!("{} takes no musician_id", m.source)));
        }
        ClientMsg::TracksSetStem(m) => {
            if m.db.is_none() && m.mute.is_none() {
                return Err((ErrorCode::BadMessage, "tracks.set_stem takes db, mute or both".into()));
            }
            if above(m.db.flatten(), STEM_LEVEL_MAX_DB) {
                return range(format!("stem level {:?} dB is above +10", m.db));
            }
        }
        ClientMsg::MoreMe(m) if m.step != 1 && m.step != -1 => {
            return range(format!("more_me step {} is not +1 or -1", m.step));
        }
        ClientMsg::SafetySet(m) => {
            if m.ceiling_db.is_some_and(|x| !CEILING_DB.contains(&x)) {
                return range(format!("ceiling {:?} dB is outside the limiter range -12..0", m.ceiling_db));
            }
            if m.safe_start_db.is_some_and(|x| !SAFE_START_DB.contains(&x)) {
                return range(format!("safe start {:?} dB is outside -40..0", m.safe_start_db));
            }
            if m.fade_in_ms.is_some_and(|x| !FADE_IN_MS.contains(&x)) {
                return range(format!("fade-in {:?} ms is outside 500..10000", m.fade_in_ms));
            }
        }
        ClientMsg::HouseSetDelay(m) if !HOUSE_DELAY_MS.contains(&m.ms) => {
            return range(format!("house delay {} ms is outside 0..100", m.ms));
        }
        ClientMsg::StripSetFxSend(m) => {
            if m.input == 0 {
                return range("inputs are numbered from 1".into());
            }
            if above(m.db, FX_SEND_MAX_DB) {
                return range(format!("effect send {:?} dB is above +6", m.db));
            }
        }
        ClientMsg::Pin(m) if !is_pin(&m.pin) => return range("a PIN is 6 digits".into()),
        ClientMsg::PinsSet(m) => {
            let bad = [&m.leader_pin, &m.engineer_pin].into_iter().flatten().any(|p| !is_pin(p));
            if bad {
                return range("a PIN is 6 digits".into());
            }
        }
        ClientMsg::SettingsSet(m) => {
            if m.band_password.as_deref().is_some_and(|p| !is_band_password(p)) {
                return range(format!("a band password is 1 to {BAND_PASSWORD_MAX_CHARS} characters"));
            }
            if m.join_host.iter().flatten().any(|h| !is_join_host(h)) {
                return range("a join host is a host name or an IPv4 address".into());
            }
            if let Some(fade) = m.player.as_ref().and_then(|p| p.fade_ms).filter(|ms| !FADE_OUT_MS.contains(ms)) {
                return range(format!("a fade is 500 to 15000 ms, not {fade}"));
            }
            // The spoken cues (CORE-API 11, 2026-11-30 player phase 5): a pack is a folder name under cues/, its
            // level null..0 dB.
            if let Some(cues) = m.player.as_ref().and_then(|p| p.cues.as_ref()) {
                if let Some(pack) = &cues.pack {
                    if !is_folder_name(pack) {
                        return range(format!("cue pack {pack:?} is not a folder name under cues/"));
                    }
                }
                if above(cues.db, CUE_MAX_DB) {
                    return range(format!("cue level {:?} dB is above 0", cues.db));
                }
            }
        }
        // Only a fade takes a length (CORE-API 11, 2026-11-30).
        ClientMsg::TransportStop(m) if m.fade_ms.is_some() && m.when != StopWhen::Fade => {
            return Err((ErrorCode::BadMessage, "fade_ms is a fade's length only: use when: \"fade\"".into()));
        }
        ClientMsg::DeviceSelect(m) if !DEVICE_BLOCKS.contains(&m.device.block) => {
            return range(format!("block {} is not 64, 128 or 256", m.device.block));
        }
        ClientMsg::MessageSend(m) if !is_message_text(&m.text) => {
            return range(format!("a message is 1 to {MESSAGE_MAX_CHARS} characters"));
        }
        ClientMsg::SongRenderCopy(m) => {
            if !RENDER_SEMITONES.contains(&m.semitones) || m.semitones.is_nan() {
                return range(format!("semitones {:?} is outside -6..6", m.semitones));
            }
            if !RENDER_TEMPO_PCT.contains(&m.tempo_pct) || m.tempo_pct.is_nan() {
                return range(format!("tempo_pct {:?} is outside 75..125", m.tempo_pct));
            }
            if m.semitones == 0.0 && m.tempo_pct == 100.0 {
                return range("the copy is the same song: change the key or the tempo".into());
            }
        }
        // Only FlexASIO takes an exclusive setting: cpal opens a WASAPI endpoint in shared mode only, and another
        // driver decides for itself (CORE-API 11, 2026-11-27 wave 2; ROUTING 1).
        ClientMsg::DeviceSelect(m) if m.device.exclusive.is_some() && !m.device.is_flexasio() => {
            return Err((
                ErrorCode::BadMessage,
                format!("exclusive is FlexASIO's setting only, not {}'s: it decides for itself", m.device.output_name),
            ));
        }
        // Exactly one of index and item_id names the item (CORE-API 11, 2026-11-30).
        ClientMsg::SetlistSelect(m) if m.index.is_some() == m.item_id.is_some() => {
            return Err((ErrorCode::BadMessage, "setlist.select takes exactly one of index and item_id".into()));
        }
        // Exactly one of a section and an arrangement block names where a jump goes, and exactly one of a position
        // and an arrangement position where a seek goes (CORE-API 11, 2026-11-30 player phase 5).
        ClientMsg::TransportJump(m) if m.section_id.is_some() == m.block_id.is_some() => {
            return Err((ErrorCode::BadMessage, "transport.jump takes exactly one of section_id and block_id".into()));
        }
        ClientMsg::TransportSeek(m) if m.position.is_some() == m.arr_position.is_some() => {
            return Err((
                ErrorCode::BadMessage,
                "transport.seek takes exactly one of position and arr_position".into(),
            ));
        }
        _ => {}
    }
    Ok(())
}

/// The range rules of a stage control command, the same for a message and for a MIDI action (CORE-API 11, 2026-12-01):
/// the message text for `out_of_range`.
pub fn check_leader_ranges(cmd: &LeaderCmd) -> Result<(), String> {
    match cmd {
        LeaderCmd::SetGroupLevel(m) if above(m.db, GROUP_LEVEL_MAX_DB) => {
            return Err(format!("group level {:?} dB is above +6", m.db));
        }
        // The pad (CORE-API 11, 2026-11-30): a key name or "follow", db null..0, a fade 500..15000 ms.
        LeaderCmd::SetPad(m) => {
            if let Some(key) = &m.key {
                if !crate::pad::is_follow(key) && crate::pad::key_name(key).is_none() {
                    return Err(format!("pad key {key:?} is not one of C Db D Eb E F Gb G Ab A Bb B, nor follow"));
                }
            }
            if let Some(id) = &m.pad_id {
                if !is_folder_name(id) {
                    return Err(format!("pad sound {id:?} is not a folder name under pads/"));
                }
            }
            if above(m.db.flatten(), PAD_MAX_DB) {
                return Err(format!("pad level {:?} dB is above 0", m.db));
            }
            if let Some(ms) = m.fade_ms.filter(|ms| !PAD_FADE_MS.contains(ms)) {
                return Err(format!("pad fade {ms} ms is outside 500..15000"));
            }
        }
        // A fade's own length (CORE-API 11, 2026-11-30).
        LeaderCmd::Transport(TransportCmd::Stop(m)) if m.when == StopWhen::Fade => {
            if let Some(ms) = m.fade_ms.filter(|ms| !FADE_OUT_MS.contains(ms)) {
                return Err(format!("a fade is 500 to 15000 ms, not {ms}"));
            }
        }
        _ => {}
    }
    Ok(())
}

/// Decodes one `/ws` text frame from a client and checks every rule about the message itself (CORE-API 3, 4, 5;
/// ranges in `crate::types::limits`). Unknown FIELDS are ignored. On error, the `error` reply to send, with `re` =
/// the frame's `id` when it could be read:
/// - not JSON, not an object, `v` missing or not an integer, `type` missing, a field missing or of the wrong type:
///   `bad_message`
/// - `v` other than PROTOCOL or PROTOCOL - 1: `version_unsupported`
/// - `type` not in `CLIENT_TYPES`: `unknown_type` (the connection stays open)
/// - a source id that is not one (CORE-API 4): `unknown_source`; also `mix:*` or `solo` in a mix or solo message
///   (they feed outputs only)
/// - a value outside its range: `out_of_range` (send db above +10, master above 0, pan outside -1..1, more_me step
///   not +1/-1, ceiling outside -12..0, safe start outside -40..0, fade-in outside 500..10000, a fade's own length
///   or the show's `player.fade_ms` outside 500..15000, house delay outside 0..100, group level above +6, effect
///   send above +6 or input 0, PIN not 6 digits, device block not 64/128/256, a band password that is blank or
///   longer than 32 characters, a message that is blank or longer than 80 characters)
/// - `exclusive` on a device that is not the ASIO driver "FlexASIO": `bad_message` (CORE-API 11, 2026-11-27 wave 2)
/// - `fade_ms` on a stop that is not a fade: `bad_message` (CORE-API 11, 2026-11-30)
///
/// Fixtures: every line of messages-valid.jsonl decodes; every line of messages-invalid.jsonl fails with the code of
/// the rule its `_breaks` names.
pub fn decode_client(text: &str) -> Result<ClientFrame, ErrorReply> {
    let value: Value =
        serde_json::from_str(text).map_err(|e| reject(ErrorCode::BadMessage, None, format!("not JSON: {e}")))?;
    let Value::Object(obj) = &value else {
        return Err(reject(ErrorCode::BadMessage, None, "a message is a JSON object"));
    };
    let re = match obj.get("id") {
        None | Some(Value::Null) => None,
        Some(id) => Some(id.as_i64().ok_or_else(|| reject(ErrorCode::BadMessage, None, "id must be an integer"))?),
    };
    let v = obj
        .get("v")
        .and_then(Value::as_u64)
        .ok_or_else(|| reject(ErrorCode::BadMessage, re, "v (the protocol version) is missing or not an integer"))?;
    if v != PROTOCOL as u64 && v != (PROTOCOL - 1) as u64 {
        return Err(reject(ErrorCode::VersionUnsupported, re, format!("protocol {v} is not supported (1 or 0)")));
    }
    let ty = obj
        .get("type")
        .and_then(Value::as_str)
        .ok_or_else(|| reject(ErrorCode::BadMessage, re, "type is missing or not a string"))?;
    if !CLIENT_TYPES.contains(&ty) {
        return Err(reject(ErrorCode::UnknownType, re, format!("unknown message type {ty:?}")));
    }
    if let Some(bad) = bad_source(obj, ty) {
        return Err(reject(ErrorCode::UnknownSource, re, format!("unknown source id {bad:?}")));
    }
    let frame: ClientFrame = serde_json::from_value(value.clone())
        .map_err(|e| reject(ErrorCode::BadMessage, re, format!("{ty}: {e}")))?;
    check_ranges(&frame.msg).map_err(|(code, message)| reject(code, re, message))?;
    Ok(frame)
}

/// Encodes a server message as one `/ws` text frame, `{"v": PROTOCOL, "type": ..., ...}`.
pub fn encode_server(msg: &ServerMsg) -> String {
    #[derive(Serialize)]
    struct Frame<'a> {
        v: u32,
        #[serde(flatten)]
        msg: &'a ServerMsg,
    }
    serde_json::to_string(&Frame { v: PROTOCOL, msg }).expect("server messages have string keys only")
}
