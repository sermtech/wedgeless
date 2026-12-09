//! The audio device and the patch (ROUTING sections 1-3). Rules: `crate::routing`.
use super::error::DeviceErrorReason;
use super::source::Source;
use serde::{Deserialize, Serialize};

/// `patch.json`, schema 1 (ROUTING section 2).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Patch {
    pub schema: u32,
    /// The one place the device lives (`device.select` writes it).
    pub device: Device,
    pub inputs: Vec<PatchInput>,
    pub outputs: Vec<PatchOutput>,
    /// 0..100, default 8 (ROUTING section 3).
    pub house_delay_ms: f32,
    /// WRITTEN BY THE SERVER ONLY. Kept as `Option` so that a client patch that carries it (a `bad_message`) is
    /// still visible after parsing; absent in JSON = `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirmed: Option<Vec<Confirmation>>,
}

/// The ASIO driver whose exclusive mode Wedgeless writes (CORE-API 11, 2026-11-27 wave 2; ROUTING 1).
pub const FLEXASIO: &str = "FlexASIO";

/// The practice device at the PC (CORE-API 11, 2026-11-30): the Windows default output of the moment, in shared mode,
/// output only. It never moves; the endpoint it opened is what the engine keeps and retries.
pub const WINDOWS_DEFAULT: &str = "Windows default";

/// The audio device (ROUTING section 1): one device for inputs and outputs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Device {
    pub driver: Driver,
    /// With ASIO both names are the driver's name.
    pub input_name: String,
    pub output_name: String,
    /// 64, 128 or 256 frames.
    pub block: u32,
    /// FlexASIO only: `Some` asks it to run exclusive (`true`) or shared (`false`); absent = `None` = the driver's own
    /// settings file decides (CORE-API 11, 2026-11-27 wave 2). Any other device is `bad_message`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exclusive: Option<bool>,
}

impl Device {
    /// The one driver whose settings file Wedgeless writes; with ASIO both names are the driver's name.
    pub fn is_flexasio(&self) -> bool {
        self.driver == Driver::Asio && (self.input_name == FLEXASIO || self.output_name == FLEXASIO)
    }

    /// The Windows default device (CORE-API 11, 2026-11-30): an endpoint found when it opens, never a fixed name.
    pub fn is_windows_default(&self) -> bool {
        self.driver == Driver::Wasapi && self.output_name == WINDOWS_DEFAULT
    }
}

/// How a device's exclusive mode is chosen, as the engineer state's `devices` entries say it (CORE-API 11).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExclusiveMode {
    /// FlexASIO: `patch.device.exclusive` decides, and `device.select` writes its settings file.
    Settable,
    /// A WASAPI endpoint: cpal 0.18.2 opens it in shared mode only.
    SharedOnly,
    /// Any other driver (another ASIO driver, Core Audio): it decides for itself.
    Driver,
}

impl ExclusiveMode {
    pub fn of(driver: Driver, name: &str) -> ExclusiveMode {
        match driver {
            Driver::Asio if name == FLEXASIO => ExclusiveMode::Settable,
            Driver::Wasapi => ExclusiveMode::SharedOnly,
            _ => ExclusiveMode::Driver,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Driver {
    #[serde(rename = "asio")]
    Asio,
    #[serde(rename = "wasapi")]
    Wasapi,
    #[serde(rename = "coreaudio")]
    CoreAudio,
}

/// A live input channel. `stereo: true` pairs `in` and `in + 1`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PatchInput {
    #[serde(rename = "in")]
    pub input: u32,
    pub name: String,
    pub role: String,
    pub color: Option<String>,
    pub stereo: bool,
}

/// A device output. `stereo: true` uses `out` (left) and `out + 1` (right).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PatchOutput {
    pub out: u32,
    pub stereo: bool,
    pub kind: OutputKind,
    pub source: Source,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutputKind {
    /// To the desk for the room; `grp:*` sources here are delayed by `house_delay_ms`.
    House,
    /// Wired monitors through the desk: only `mix:<musician_id>`.
    Monitor,
    /// The engineer's PC headphones: only `solo`, through a -6 dBFS limiter.
    Listen,
}

/// A server-recorded confirm of a click/guide/mix/solo source on a house output (ROUTING section 2).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Confirmation {
    pub out: u32,
    pub source: Source,
    /// ISO timestamp.
    pub at: String,
}

/// A device the desk can choose (`devices` in the engineer's state, CORE-API 11; ROUTING 1). With WASAPI and Core
/// Audio, inputs and outputs are separate endpoints, so one of the channel counts may be 0.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceListing {
    pub driver: Driver,
    pub name: String,
    pub inputs: u32,
    pub outputs: u32,
    pub rates: Vec<u32>,
}

/// The `device` field of the `state` push (CORE-API 5.4).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceStatus {
    pub ok: bool,
    pub reason: Option<DeviceErrorReason>,
    /// Why the device does not run, in plain words, with what to do; cleared when a device opens (CORE-API 11,
    /// 2026-11-30).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// The endpoint that runs when it is not the name in `patch.device` (the Windows default); absent otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opened: Option<String>,
}
