//! Distro-agnostic Linux hardware discovery, OS backend adapters, and `sys.sock` service.

pub mod backends;
pub mod error;
pub mod hardware;
pub mod service;

pub use backends::{
    AudioBackend, AutoAudioBackend, AutoWifiBackend, BTN_GAMEPAD, BTN_MODE, BluetoothBackend,
    BluezBackend, EV_KEY, GamepadDevice, InputBackend, PowerBackend, SysfsInputBackend,
    SysfsPowerBackend, WifiBackend, is_guide_button_press, key_bitmask_has_code,
    parse_amixer_volume, parse_iwctl_networks, parse_nmcli_networks, parse_wpctl_volume,
};
pub use error::{Result, SysError};
pub use hardware::{DisplayDetector, HardwareProbe, SysfsDisplayDetector, SysfsHardwareProbe};
pub use service::SysService;
