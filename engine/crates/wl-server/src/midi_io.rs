//! MIDI ports (MIDI.md section 1) through midir: one input port into `wl_core::midi::map_input` (leader rights, obeys
//! the stage lock; errors go to the desk as an `alert`), one output port fed by the engine's `Cue` events through
//! `wl_core::midi::cue_messages` on a MIDI thread (the audio thread never does MIDI I/O).
//!
//! Each midir connection lives on its own thread (midir connections are not `Send` on every backend), so `MidiIo`
//! is only channels and join handles.

use midir::{Ignore, MidiInput, MidiOutput};
use std::sync::mpsc as std_mpsc;
use std::thread::JoinHandle;
use tokio::sync::{broadcast, oneshot};
use wl_audio::EngineEvent;
use wl_core::midi::{cue_messages, MidiIn};
use wl_core::types::{MidiOutMap, MidiSettings};

#[derive(Debug, thiserror::Error)]
pub enum MidiIoError {
    #[error("midi: {0}")]
    Init(String),
    /// `midi.set` answers `not_found`.
    #[error("no MIDI port named {0:?}")]
    NoSuchPort(String),
    #[error("midi connect: {0}")]
    Connect(String),
}

/// The ports this PC offers (`midi_ports` in the engineer's state).
pub use wl_core::types::MidiPorts;

const CLIENT: &str = "wedgeless";

pub fn list_ports() -> Result<MidiPorts, MidiIoError> {
    let input = MidiInput::new(CLIENT).map_err(|e| MidiIoError::Init(e.to_string()))?;
    let output = MidiOutput::new(CLIENT).map_err(|e| MidiIoError::Init(e.to_string()))?;
    Ok(MidiPorts {
        inputs: input.ports().iter().filter_map(|p| input.port_name(p).ok()).collect(),
        outputs: output.ports().iter().filter_map(|p| output.port_name(p).ok()).collect(),
    })
}

type CueSetup = (broadcast::Receiver<EngineEvent>, MidiOutMap);

/// The open ports; dropping it closes them.
pub struct MidiIo {
    in_stop: Option<std_mpsc::Sender<()>>,
    in_thread: Option<JoinHandle<()>>,
    out_setup: Option<std_mpsc::Sender<CueSetup>>,
    out_stop: Option<oneshot::Sender<()>>,
    out_thread: Option<JoinHandle<()>>,
}

fn spawn_input(name: String, mut on_input: impl FnMut(MidiIn) + Send + 'static) -> Result<(std_mpsc::Sender<()>, JoinHandle<()>), MidiIoError> {
    let (ready_tx, ready_rx) = std_mpsc::channel::<Result<(), MidiIoError>>();
    let (stop_tx, stop_rx) = std_mpsc::channel::<()>();
    let thread = std::thread::Builder::new()
        .name("wedgeless-midi-in".into())
        .spawn(move || {
            let connect = || -> Result<midir::MidiInputConnection<()>, MidiIoError> {
                let mut input = MidiInput::new(CLIENT).map_err(|e| MidiIoError::Init(e.to_string()))?;
                input.ignore(Ignore::All);
                let port = input
                    .ports()
                    .into_iter()
                    .find(|p| input.port_name(p).ok().as_deref() == Some(name.as_str()))
                    .ok_or_else(|| MidiIoError::NoSuchPort(name.clone()))?;
                input
                    .connect(
                        &port,
                        "wedgeless-in",
                        move |_stamp, bytes, _| {
                            if let Some(msg) = MidiIn::parse(bytes) {
                                on_input(msg);
                            }
                        },
                        (),
                    )
                    .map_err(|e| MidiIoError::Connect(e.to_string()))
            };
            match connect() {
                Ok(conn) => {
                    let _ = ready_tx.send(Ok(()));
                    // Until MidiIo drops the stop sender.
                    let _ = stop_rx.recv();
                    drop(conn);
                }
                Err(e) => {
                    let _ = ready_tx.send(Err(e));
                }
            }
        })
        .map_err(|e| MidiIoError::Init(e.to_string()))?;
    match ready_rx.recv() {
        Ok(Ok(())) => Ok((stop_tx, thread)),
        Ok(Err(e)) => {
            let _ = thread.join();
            Err(e)
        }
        Err(_) => Err(MidiIoError::Init("the MIDI input thread ended".into())),
    }
}

type OutThread = (std_mpsc::Sender<CueSetup>, oneshot::Sender<()>, JoinHandle<()>);

fn spawn_output(name: String) -> Result<OutThread, MidiIoError> {
    let (ready_tx, ready_rx) = std_mpsc::channel::<Result<(), MidiIoError>>();
    let (setup_tx, setup_rx) = std_mpsc::channel::<CueSetup>();
    let (stop_tx, stop_rx) = oneshot::channel::<()>();
    let thread = std::thread::Builder::new()
        .name("wedgeless-midi-out".into())
        .spawn(move || {
            let connect = || -> Result<midir::MidiOutputConnection, MidiIoError> {
                let output = MidiOutput::new(CLIENT).map_err(|e| MidiIoError::Init(e.to_string()))?;
                let port = output
                    .ports()
                    .into_iter()
                    .find(|p| output.port_name(p).ok().as_deref() == Some(name.as_str()))
                    .ok_or_else(|| MidiIoError::NoSuchPort(name.clone()))?;
                output.connect(&port, "wedgeless-out").map_err(|e| MidiIoError::Connect(e.to_string()))
            };
            let mut conn = match connect() {
                Ok(conn) => {
                    let _ = ready_tx.send(Ok(()));
                    conn
                }
                Err(e) => {
                    let _ = ready_tx.send(Err(e));
                    return;
                }
            };
            // Until run_cues hands over the events (or MidiIo is dropped first).
            let Ok((mut events, out)) = setup_rx.recv() else { return };
            let Ok(rt) = tokio::runtime::Builder::new_current_thread().build() else { return };
            rt.block_on(async move {
                let mut stop_rx = stop_rx;
                loop {
                    tokio::select! {
                        _ = &mut stop_rx => break,
                        event = events.recv() => match event {
                            Ok(EngineEvent::Cue { cue, .. }) => {
                                for msg in cue_messages(&out, &cue) {
                                    if let Err(e) = conn.send(msg.as_bytes()) {
                                        eprintln!("wedgeless: MIDI out: {e}");
                                    }
                                }
                            }
                            Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => {}
                            Err(broadcast::error::RecvError::Closed) => break,
                        },
                    }
                }
            });
        })
        .map_err(|e| MidiIoError::Init(e.to_string()))?;
    match ready_rx.recv() {
        Ok(Ok(())) => Ok((setup_tx, stop_tx, thread)),
        Ok(Err(e)) => {
            let _ = thread.join();
            Err(e)
        }
        Err(_) => Err(MidiIoError::Init("the MIDI output thread ended".into())),
    }
}

impl MidiIo {
    /// Opens the ports `settings` names (none = MIDI off on that side); `on_input` runs on midir's thread for every
    /// parsed input message.
    pub fn open(settings: &MidiSettings, on_input: impl FnMut(MidiIn) + Send + 'static) -> Result<MidiIo, MidiIoError> {
        let mut io = MidiIo { in_stop: None, in_thread: None, out_setup: None, out_stop: None, out_thread: None };
        if let Some(name) = &settings.in_port {
            let (stop, thread) = spawn_input(name.clone(), on_input)?;
            io.in_stop = Some(stop);
            io.in_thread = Some(thread);
        }
        if let Some(name) = &settings.out_port {
            let (setup, stop, thread) = spawn_output(name.clone())?;
            io.out_setup = Some(setup);
            io.out_stop = Some(stop);
            io.out_thread = Some(thread);
        }
        Ok(io)
    }

    /// Starts the cue thread: every `EngineEvent::Cue` becomes `cue_messages(out, cue)` on the output port.
    pub fn run_cues(&mut self, events: broadcast::Receiver<EngineEvent>, out: MidiOutMap) {
        if let Some(setup) = self.out_setup.take() {
            let _ = setup.send((events, out));
        }
    }
}

impl Drop for MidiIo {
    fn drop(&mut self) {
        self.in_stop.take();
        self.out_setup.take();
        self.out_stop.take();
        for thread in [self.in_thread.take(), self.out_thread.take()].into_iter().flatten() {
            let _ = thread.join();
        }
    }
}
