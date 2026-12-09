//! Sign-in and permissions (CORE-API section 2, 11): PINs, the band password, tokens, audio tickets, the lockout,
//! seats, and who may send which message. Risk code: test every failure mode.

use ring::pbkdf2;
use ring::rand::{SecureRandom, SystemRandom};
use std::collections::{BTreeMap, HashMap};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::num::NonZeroU32;
use std::time::{Duration, Instant};
use wl_core::protocol::is_band_password;
use wl_core::types::limits::{PIN_DIGITS, PIN_LOCKOUT_MS, PIN_TRIES, TICKET_TTL_MS, TOKEN_BITS};
use wl_core::types::{ClientMsg, ErrorCode, MsgClass, MusicianId, Pins, Role, TokenRecord};

/// Who a socket is: nothing until `join`, `pin` or `hello {token}`; the engineer from `is_local_engineer` or a PIN.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Session {
    pub role: Option<Role>,
    pub musician_id: Option<MusicianId>,
}

/// PBKDF2-HMAC-SHA256 rounds for a stored PIN (the 5-try lockout is the main guard; the hash protects state.json).
const PBKDF2_ROUNDS: u32 = 30_000;
const HASH_TAG: &str = "pbkdf2-sha256";

/// `bytes` random bytes from the OS generator, as lowercase hex.
pub(crate) fn random_hex(bytes: usize) -> String {
    let mut buf = vec![0u8; bytes];
    SystemRandom::new().fill(&mut buf).expect("the operating system's random generator failed");
    hex(&buf)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) {
        return None;
    }
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok()).collect()
}

fn is_pin(pin: &str) -> bool {
    pin.len() == PIN_DIGITS && pin.bytes().all(|b| b.is_ascii_digit())
}

/// Words for a generated band password (CORE-API 11: a simple word and two digits, read out to the band): short,
/// lowercase, easy to say and to spell.
const PASSWORD_WORDS: &[&str] = &[
    "amber", "anchor", "anthem", "apple", "aspen", "banjo", "birch", "bloom", "brass", "breeze", "bridge", "candle", "cedar",
    "chorus", "cloud", "comet", "coral", "crane", "creek", "dawn", "delta", "dove", "eagle", "ember", "fern", "field",
    "flute", "forest", "garden", "glory", "grace", "harbor", "harp", "hazel", "honey", "hope", "island", "lantern", "lemon",
    "light", "lily", "maple", "meadow", "melody", "mercy", "olive", "orchid", "pebble", "piano", "pine", "planet", "praise",
    "psalm", "rain", "raven", "river", "robin", "sage", "sparrow", "spring", "star", "stone", "summer", "tempo", "tiger",
    "timber", "trumpet", "tulip", "valley", "violet", "willow", "winter",
];

/// A new band password: a lowercase word and two digits (10 to 99), e.g. `grace42`.
pub fn new_band_password() -> String {
    let mut buf = [0u8; 8];
    SystemRandom::new().fill(&mut buf).expect("the operating system's random generator failed");
    let word = u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]) as usize % PASSWORD_WORDS.len();
    let number = 10 + u32::from_le_bytes([buf[4], buf[5], buf[6], buf[7]]) % 90;
    format!("{}{number}", PASSWORD_WORDS[word])
}

/// A salted PBKDF2 hash: `pbkdf2-sha256$<rounds>$<salt hex>$<hash hex>`.
fn hash_pin(pin: &str) -> String {
    let mut salt = [0u8; 16];
    SystemRandom::new().fill(&mut salt).expect("the operating system's random generator failed");
    let mut out = [0u8; 32];
    let rounds = NonZeroU32::new(PBKDF2_ROUNDS).expect("rounds above 0");
    pbkdf2::derive(pbkdf2::PBKDF2_HMAC_SHA256, rounds, &salt, pin.as_bytes(), &mut out);
    format!("{HASH_TAG}${PBKDF2_ROUNDS}${}${}", hex(&salt), hex(&out))
}

/// Constant-time check of `pin` against a stored hash; a malformed hash never matches.
fn verify_pin(stored: &str, pin: &str) -> bool {
    let parts: Vec<&str> = stored.split('$').collect();
    let [tag, rounds, salt, hash] = parts.as_slice() else { return false };
    if *tag != HASH_TAG {
        return false;
    }
    let (Some(rounds), Some(salt), Some(hash)) =
        (rounds.parse::<u32>().ok().and_then(NonZeroU32::new), unhex(salt), unhex(hash))
    else {
        return false;
    };
    pbkdf2::verify(pbkdf2::PBKDF2_HMAC_SHA256, rounds, &salt, pin.as_bytes(), &hash).is_ok()
}

/// An IPv4 peer seen through an IPv6 socket counts as its IPv4 address.
fn canonical(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map(IpAddr::V4).unwrap_or(ip),
        v4 => v4,
    }
}

#[derive(Debug, Default)]
struct Failures {
    count: u32,
    locked_until: Option<Instant>,
}

/// PIN hashes, the band password, live tokens, audio tickets and the lockout table (wrong PINs and wrong band
/// passwords count together, per address).
pub struct Auth {
    pins: Pins,
    tokens: Vec<TokenRecord>,
    band_password: Option<String>,
    tickets: HashMap<String, (MusicianId, Instant)>,
    failures: HashMap<IpAddr, Failures>,
}

impl Auth {
    /// From the saved PIN hashes, tokens and band password (`None` = no password: any phone on the WiFi may join).
    pub fn new(pins: Pins, tokens: Vec<TokenRecord>, band_password: Option<String>) -> Self {
        Auth { pins, tokens, band_password, tickets: HashMap::new(), failures: HashMap::new() }
    }

    /// For state.json and the engineer's `join` card.
    pub fn band_password(&self) -> Option<String> {
        self.band_password.clone()
    }

    /// `settings.set {band_password}`: 1 to 32 characters after trimming (else `out_of_range`), stored trimmed. Live
    /// musician tokens stay valid, so phones already in keep their seats (our reading: CORE-API 11 revokes nothing).
    pub fn set_band_password(&mut self, password: &str) -> Result<(), ErrorCode> {
        if !is_band_password(password) {
            return Err(ErrorCode::OutOfRange);
        }
        self.band_password = Some(password.trim().to_string());
        Ok(())
    }

    /// `join` from `peer` without a valid musician token (CORE-API 11). With a band password set, `given` must match
    /// it, trimmed and ignoring letter case (phone keyboards capitalise the first letter; our reading). While the
    /// address is locked out: `pin_locked`. No password: `password_wrong`, not counted (no guess was made). A wrong
    /// one: `password_wrong`, counted toward the lockout shared with PINs (five lock the address out for 5 minutes).
    pub fn check_band_password(&mut self, peer: IpAddr, given: Option<&str>, now: Instant) -> Result<(), ErrorCode> {
        let Some(expected) = self.band_password.clone() else { return Ok(()) };
        let ip = canonical(peer);
        self.check_lockout(ip, now)?;
        let Some(given) = given.map(str::trim).filter(|g| !g.is_empty()) else { return Err(ErrorCode::PasswordWrong) };
        if !given.eq_ignore_ascii_case(&expected) {
            self.note_failure(ip, now);
            return Err(ErrorCode::PasswordWrong);
        }
        self.failures.remove(&ip);
        Ok(())
    }

    /// `pin_locked` while `ip` is locked out; a lockout that has run out is forgotten.
    fn check_lockout(&mut self, ip: IpAddr, now: Instant) -> Result<(), ErrorCode> {
        if let Some(until) = self.failures.get(&ip).and_then(|f| f.locked_until) {
            if now < until {
                return Err(ErrorCode::PinLocked);
            }
            self.failures.remove(&ip);
        }
        Ok(())
    }

    /// One wrong PIN or band password from `ip`: the fifth locks it out of `pin` and of password joins for 5 minutes.
    fn note_failure(&mut self, ip: IpAddr, now: Instant) {
        let f = self.failures.entry(ip).or_default();
        f.count += 1;
        if f.count >= PIN_TRIES {
            f.locked_until = Some(now + Duration::from_millis(PIN_LOCKOUT_MS));
        }
    }

    /// For state.json.
    pub fn pins(&self) -> Pins {
        self.pins.clone()
    }

    /// For state.json.
    pub fn tokens(&self) -> Vec<TokenRecord> {
        self.tokens.clone()
    }

    /// `pins.set`: 6 digits each (else `out_of_range`), stored as hashes; a changed PIN revokes every token that
    /// carries that role.
    pub fn set_pins(&mut self, leader: Option<&str>, engineer: Option<&str>) -> Result<(), ErrorCode> {
        if [leader, engineer].into_iter().flatten().any(|p| !is_pin(p)) {
            return Err(ErrorCode::OutOfRange);
        }
        if let Some(pin) = leader {
            self.pins.leader = Some(hash_pin(pin));
            self.tokens.retain(|t| t.role != Role::Leader);
        }
        if let Some(pin) = engineer {
            self.pins.engineer = Some(hash_pin(pin));
            self.tokens.retain(|t| t.role != Role::Engineer);
        }
        Ok(())
    }

    /// `pin {role, pin}` from `peer`: a new token carrying the role (and the musician, if joined). `pin_not_set` when
    /// that role's PIN is not set; `not_allowed` for `leader` from a socket whose musician is not marked leader; `pin_wrong`; five
    /// wrong PINs (or band passwords) from one address lock it out of `pin` for 5 minutes: `pin_locked`.
    pub fn check_pin(
        &mut self,
        peer: IpAddr,
        role: Role,
        pin: &str,
        musician: Option<(&str, Role)>,
        now: Instant,
    ) -> Result<String, ErrorCode> {
        let ip = canonical(peer);
        self.check_lockout(ip, now)?;
        let hash = match role {
            Role::Leader => self.pins.leader.as_deref(),
            Role::Engineer => self.pins.engineer.as_deref(),
            Role::Musician => None,
        }
        .ok_or(ErrorCode::PinNotSet)?;
        if role == Role::Leader && !matches!(musician, Some((_, Role::Leader))) {
            return Err(ErrorCode::NotAllowed);
        }
        let right = is_pin(pin) && verify_pin(hash, pin);
        if !right {
            self.note_failure(ip, now);
            return Err(ErrorCode::PinWrong);
        }
        self.failures.remove(&ip);
        let token = new_token();
        self.tokens.push(TokenRecord { token: token.clone(), role, musician_id: musician.map(|(id, _)| id.to_string()) });
        Ok(token)
    }

    /// `join`: a new musician token (128 random bits). The musician's older tokens are revoked: whoever joins a free
    /// seat without a token owns it from now on (our reading).
    pub fn join_token(&mut self, musician_id: &str, role: Role) -> String {
        self.revoke_musician(musician_id);
        let token = new_token();
        self.tokens.push(TokenRecord { token: token.clone(), role, musician_id: Some(musician_id.to_string()) });
        token
    }

    /// `hello {token}` / `join {token}`: the session a live token restores.
    pub fn restore(&self, token: &str) -> Option<Session> {
        self.tokens
            .iter()
            .find(|t| t.token == token)
            .map(|t| Session { role: Some(t.role), musician_id: t.musician_id.clone() })
    }

    /// Revokes a musician's tokens and its unused audio tickets (its role changed, it was removed or released, or
    /// a phone joined its free seat without a token), so a phone that lost the seat cannot open `/audio` with a
    /// ticket it still holds.
    pub fn revoke_musician(&mut self, musician_id: &str) {
        self.tokens.retain(|t| t.musician_id.as_deref() != Some(musician_id));
        self.tickets.retain(|_, (holder, _)| holder != musician_id);
    }

    /// `leave`: the musician's unused audio tickets go, as `musician.release` drops them; its tokens stay, so the
    /// phone can take its seat back (CORE-API 11, 2026-11-30).
    pub fn drop_tickets(&mut self, musician_id: &str) {
        self.tickets.retain(|_, (holder, _)| holder != musician_id);
    }

    /// `audio.ticket`: single use, 30 s, bound to this musician.
    pub fn issue_ticket(&mut self, musician_id: &str, now: Instant) -> String {
        let ttl = Duration::from_millis(TICKET_TTL_MS);
        self.tickets.retain(|_, (_, issued)| now.saturating_duration_since(*issued) < ttl);
        let ticket = format!("t-{}", random_hex(16));
        self.tickets.insert(ticket.clone(), (musician_id.to_string(), now));
        ticket
    }

    /// `/audio?ticket=`: the musician, once; `None` for an unknown, used or expired ticket.
    pub fn redeem_ticket(&mut self, ticket: &str, now: Instant) -> Option<MusicianId> {
        let (musician_id, issued) = self.tickets.remove(ticket)?;
        (now.saturating_duration_since(issued) < Duration::from_millis(TICKET_TTL_MS)).then_some(musician_id)
    }
}

fn new_token() -> String {
    format!("k-{}", random_hex((TOKEN_BITS / 8) as usize))
}

/// The engineer without a PIN: `/desk` loaded from the PC itself, i.e. peer 127.0.0.1 or ::1 AND an `Origin` equal
/// to one of this server's own origins.
pub fn is_local_engineer(peer: SocketAddr, origin: Option<&str>, own_origins: &[String]) -> bool {
    let ip = canonical(peer.ip());
    let local = ip == IpAddr::V4(Ipv4Addr::LOCALHOST) || ip == IpAddr::V6(Ipv6Addr::LOCALHOST);
    let Some(origin) = origin else { return false };
    let origin = origin.trim().trim_end_matches('/');
    local && !origin.is_empty() && own_origins.iter().any(|o| o.trim_end_matches('/').eq_ignore_ascii_case(origin))
}

/// May this session send this message? `MsgClass::Session`: anyone (join and pin have their own rules);
/// `OwnMix`: a joined musician (its own mix only); `Stage`: leader or engineer, and `stage_locked` for a leader
/// while the stage lock is on (never for the engineer); `Look`: a joined musician, a leader or the engineer,
/// whatever the stage lock (CORE-API 11, 2026-11-27: the strip on every phone); `Message`: engineer or leader,
/// whatever the stage lock (a message to the phones is not stage control); `Desk`: engineer. Otherwise
/// `not_allowed`.
pub fn permit(session: &Session, msg: &ClientMsg, stage_locked: bool) -> Result<(), ErrorCode> {
    match msg.class() {
        MsgClass::Session => Ok(()),
        MsgClass::OwnMix if session.musician_id.is_some() => Ok(()),
        MsgClass::Stage => match session.role {
            Some(Role::Engineer) => Ok(()),
            Some(Role::Leader) if stage_locked => Err(ErrorCode::StageLocked),
            Some(Role::Leader) => Ok(()),
            _ => Err(ErrorCode::NotAllowed),
        },
        MsgClass::Look => match session.role {
            Some(Role::Engineer | Role::Leader) => Ok(()),
            _ if session.musician_id.is_some() => Ok(()),
            _ => Err(ErrorCode::NotAllowed),
        },
        MsgClass::Message => match session.role {
            Some(Role::Engineer | Role::Leader) => Ok(()),
            _ => Err(ErrorCode::NotAllowed),
        },
        MsgClass::Desk if session.role == Some(Role::Engineer) => Ok(()),
        _ => Err(ErrorCode::NotAllowed),
    }
}

/// A socket's id inside this process.
pub type ConnId = u64;

/// Who holds each musician seat (CORE-API 2).
#[derive(Debug, Default)]
pub struct Seats {
    held: BTreeMap<MusicianId, ConnId>,
}

impl Seats {
    /// `join`: a free seat is taken; a held seat with the musician's token is TAKEN OVER (returns the old socket to
    /// close); a held seat without it is `busy`.
    pub fn claim(&mut self, musician_id: &str, conn: ConnId, has_token: bool) -> Result<Option<ConnId>, ErrorCode> {
        match self.held.get(musician_id).copied() {
            None => {
                self.held.insert(musician_id.to_string(), conn);
                Ok(None)
            }
            Some(holder) if holder == conn => Ok(None),
            Some(holder) if has_token => {
                self.held.insert(musician_id.to_string(), conn);
                Ok(Some(holder))
            }
            Some(_) => Err(ErrorCode::Busy),
        }
    }

    /// `musician.release` or a socket with no `ping` for 6 s: frees the seat, returns the socket that held it.
    pub fn release(&mut self, musician_id: &str) -> Option<ConnId> {
        self.held.remove(musician_id)
    }

    /// A socket closed: frees its seat, if it held one.
    pub fn leave(&mut self, conn: ConnId) -> Option<MusicianId> {
        let id = self.held.iter().find(|(_, c)| **c == conn).map(|(id, _)| id.clone())?;
        self.held.remove(&id);
        Some(id)
    }

    /// For `joined` in musician lists.
    pub fn is_joined(&self, musician_id: &str) -> bool {
        self.held.contains_key(musician_id)
    }

    /// Every joined seat and the socket holding it, by musician id (`message.send` with `to: null`).
    pub fn joined(&self) -> impl Iterator<Item = (&MusicianId, ConnId)> {
        self.held.iter().map(|(id, conn)| (id, *conn))
    }

    /// The socket holding a seat.
    pub(crate) fn holder(&self, musician_id: &str) -> Option<ConnId> {
        self.held.get(musician_id).copied()
    }
}
