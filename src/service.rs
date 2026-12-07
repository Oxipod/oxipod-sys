use crate::backends::{
    AudioBackend, AutoAudioBackend, AutoWifiBackend, BluetoothBackend, BluezBackend, PowerBackend,
    SysfsPowerBackend, WifiBackend,
};
use crate::hardware::{HardwareProbe, SysfsHardwareProbe};
use oxipod_core::{SysRequest, SysResponse};

/// Coordinates all hardware probes and OS backends to answer `sys.sock` IPC requests.
pub struct SysService {
    hardware: Box<dyn HardwareProbe>,
    wifi: Box<dyn WifiBackend>,
    bluetooth: Box<dyn BluetoothBackend>,
    audio: Box<dyn AudioBackend>,
    power: Box<dyn PowerBackend>,
}

impl SysService {
    /// Creates a `SysService` wired to the standard Linux sysfs/procfs/BlueZ/PipeWire/iwd backends.
    pub fn linux_default() -> Self {
        Self {
            hardware: Box::new(SysfsHardwareProbe::default()),
            wifi: Box::new(AutoWifiBackend),
            bluetooth: Box::new(BluezBackend),
            audio: Box::new(AutoAudioBackend),
            power: Box::new(SysfsPowerBackend::default()),
        }
    }

    /// Creates a `SysService` with custom injected backends (for testing or custom hardware).
    pub fn with_backends(
        hardware: Box<dyn HardwareProbe>,
        wifi: Box<dyn WifiBackend>,
        bluetooth: Box<dyn BluetoothBackend>,
        audio: Box<dyn AudioBackend>,
        power: Box<dyn PowerBackend>,
    ) -> Self {
        Self {
            hardware,
            wifi,
            bluetooth,
            audio,
            power,
        }
    }

    /// Handles a single typed [`SysRequest`] and returns the corresponding [`SysResponse`].
    pub fn handle_request(&self, request: SysRequest) -> SysResponse {
        match request {
            SysRequest::GetHardwareInfo => match self.hardware.hardware_info() {
                Ok(info) => SysResponse::HardwareInfo(info),
                Err(err) => SysResponse::Error(err.to_string()),
            },
            SysRequest::GetTelemetry => match self.hardware.telemetry() {
                Ok(snapshot) => SysResponse::Telemetry(snapshot),
                Err(err) => SysResponse::Error(err.to_string()),
            },
            SysRequest::GetAudio => match self.audio.state() {
                Ok(state) => SysResponse::Audio(state),
                Err(err) => SysResponse::Error(err.to_string()),
            },
            SysRequest::SetVolume { volume_percent } => match self.audio.set_volume(volume_percent)
            {
                Ok(state) => SysResponse::Audio(state),
                Err(err) => SysResponse::Error(err.to_string()),
            },
            SysRequest::SetMuted { muted } => match self.audio.set_muted(muted) {
                Ok(state) => SysResponse::Audio(state),
                Err(err) => SysResponse::Error(err.to_string()),
            },
            SysRequest::GetBrightness => match self.power.brightness() {
                Ok(level) => SysResponse::Brightness(level),
                Err(err) => SysResponse::Error(err.to_string()),
            },
            SysRequest::SetBrightness { percent } => match self.power.set_brightness(percent) {
                Ok(()) => SysResponse::Ok,
                Err(err) => SysResponse::Error(err.to_string()),
            },
            SysRequest::ScanWifi => match self.wifi.scan_networks() {
                Ok(networks) => SysResponse::WifiNetworks(networks),
                Err(err) => SysResponse::Error(err.to_string()),
            },
            SysRequest::ConnectWifi { ssid, passphrase } => {
                match self.wifi.connect(&ssid, passphrase.as_deref()) {
                    Ok(()) => SysResponse::Ok,
                    Err(err) => SysResponse::Error(err.to_string()),
                }
            }
            SysRequest::ListBluetooth => match self.bluetooth.list_devices() {
                Ok(devices) => SysResponse::BluetoothDevices(devices),
                Err(err) => SysResponse::Error(err.to_string()),
            },
            SysRequest::ConnectBluetooth { address } => match self.bluetooth.connect(&address) {
                Ok(()) => SysResponse::Ok,
                Err(err) => SysResponse::Error(err.to_string()),
            },
            SysRequest::DisconnectBluetooth { address } => {
                match self.bluetooth.disconnect(&address) {
                    Ok(()) => SysResponse::Ok,
                    Err(err) => SysResponse::Error(err.to_string()),
                }
            }
            SysRequest::GetPowerProfile => match self.power.power_profile() {
                Ok(profile) => SysResponse::PowerProfile(profile),
                Err(err) => SysResponse::Error(err.to_string()),
            },
            SysRequest::SetPowerProfile { profile } => {
                match self.power.set_power_profile(profile) {
                    Ok(()) => SysResponse::Ok,
                    Err(err) => SysResponse::Error(err.to_string()),
                }
            }
            SysRequest::TriggerPowerAction { action } => match self.power.trigger_action(action) {
                Ok(()) => SysResponse::Ok,
                Err(err) => SysResponse::Error(err.to_string()),
            },
        }
    }
}
