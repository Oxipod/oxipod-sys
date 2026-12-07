use crate::error::{Result, SysError};
use oxipod_core::{AudioState, BluetoothDevice, PowerAction, PowerProfile, WifiNetwork};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use zbus::blocking::Connection;
use zbus::zvariant::{OwnedObjectPath, OwnedValue};

// ---------------------------------------------------------------------------
// Wi-Fi Backend (`iwd` preferred -> `NetworkManager` -> `wpa_supplicant`)
// ---------------------------------------------------------------------------

/// Distro-agnostic Wi-Fi management interface.
pub trait WifiBackend: Send + Sync {
    fn scan_networks(&self) -> Result<Vec<WifiNetwork>>;
    fn connect(&self, ssid: &str, passphrase: Option<&str>) -> Result<()>;
}

/// Auto-detecting Linux Wi-Fi backend prioritizing `iwd`, then `NetworkManager`, then `wpa_supplicant`.
#[derive(Debug, Default, Clone)]
pub struct AutoWifiBackend;

impl AutoWifiBackend {
    fn active_tool(&self) -> Option<&'static str> {
        if command_exists("iwctl") {
            Some("iwctl")
        } else if command_exists("nmcli") {
            Some("nmcli")
        } else if command_exists("wpa_cli") {
            Some("wpa_cli")
        } else {
            None
        }
    }

    fn first_wifi_interface() -> Option<String> {
        let entries = fs::read_dir("/sys/class/net").ok()?;
        for entry in entries.flatten() {
            if entry.path().join("wireless").is_dir() {
                return Some(entry.file_name().to_string_lossy().into_owned());
            }
        }
        None
    }
}

impl WifiBackend for AutoWifiBackend {
    fn scan_networks(&self) -> Result<Vec<WifiNetwork>> {
        match self.active_tool() {
            Some("iwctl") => {
                let iface = Self::first_wifi_interface()
                    .ok_or_else(|| SysError::Unavailable("no Wi-Fi interface found".to_string()))?;
                let _ = run_cmd("iwctl", &["station", &iface, "scan"]);
                let out = run_cmd("iwctl", &["station", &iface, "get-networks"])?;
                Ok(parse_iwctl_networks(&out))
            }
            Some("nmcli") => {
                let out = run_cmd(
                    "nmcli",
                    &[
                        "-t",
                        "-f",
                        "IN-USE,SSID,SIGNAL,SECURITY",
                        "device",
                        "wifi",
                        "list",
                    ],
                )?;
                Ok(parse_nmcli_networks(&out))
            }
            Some("wpa_cli") => {
                let _ = run_cmd("wpa_cli", &["scan"]);
                let out = run_cmd("wpa_cli", &["scan_results"])?;
                Ok(parse_wpa_cli_networks(&out))
            }
            _ => Err(SysError::Unavailable(
                "no supported Wi-Fi backend found (expected iwd, NetworkManager, or wpa_supplicant)"
                    .to_string(),
            )),
        }
    }

    fn connect(&self, ssid: &str, passphrase: Option<&str>) -> Result<()> {
        if ssid.trim().is_empty() {
            return Err(SysError::InvalidArgument(
                "Wi-Fi SSID cannot be empty".to_string(),
            ));
        }

        match self.active_tool() {
            Some("iwctl") => {
                let iface = Self::first_wifi_interface()
                    .ok_or_else(|| SysError::Unavailable("no Wi-Fi interface found".to_string()))?;
                let mut args = vec!["station", &iface, "connect", ssid];
                if let Some(pass) = passphrase {
                    args = vec!["--passphrase", pass, "station", &iface, "connect", ssid];
                }
                run_cmd("iwctl", &args)?;
                Ok(())
            }
            Some("nmcli") => {
                let mut args = vec!["device", "wifi", "connect", ssid];
                if let Some(pass) = passphrase {
                    args.push("password");
                    args.push(pass);
                }
                run_cmd("nmcli", &args)?;
                Ok(())
            }
            Some("wpa_cli") => {
                let net_id = run_cmd("wpa_cli", &["add_network"])?;
                let net_id = net_id.trim();
                let quoted_ssid = format!("\"{ssid}\"");
                run_cmd("wpa_cli", &["set_network", net_id, "ssid", &quoted_ssid])?;
                if let Some(pass) = passphrase {
                    let quoted_psk = format!("\"{pass}\"");
                    run_cmd("wpa_cli", &["set_network", net_id, "psk", &quoted_psk])?;
                } else {
                    run_cmd("wpa_cli", &["set_network", net_id, "key_mgmt", "NONE"])?;
                }
                run_cmd("wpa_cli", &["enable_network", net_id])?;
                Ok(())
            }
            _ => Err(SysError::Unavailable(
                "no supported Wi-Fi backend found".to_string(),
            )),
        }
    }
}

/// Parses `nmcli -t -f IN-USE,SSID,SIGNAL,SECURITY device wifi list` output.
pub fn parse_nmcli_networks(output: &str) -> Vec<WifiNetwork> {
    let mut networks = Vec::new();
    for line in output.lines() {
        let parts: Vec<&str> = line.split(':').collect();
        if parts.len() < 4 {
            continue;
        }
        let ssid = parts[1].trim();
        if ssid.is_empty() {
            continue;
        }
        let connected = parts[0].trim() == "*";
        let signal_percent = parts[2].trim().parse::<u8>().unwrap_or(0).min(100);
        let secured = !parts[3].trim().is_empty() && parts[3].trim() != "--";
        networks.push(WifiNetwork {
            ssid: ssid.to_string(),
            signal_percent,
            secured,
            connected,
        });
    }
    networks
}

/// Parses `iwctl station <iface> get-networks` output.
pub fn parse_iwctl_networks(output: &str) -> Vec<WifiNetwork> {
    let mut networks = Vec::new();
    for line in output.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty()
            || trimmed.starts_with("Available")
            || trimmed.starts_with("Network name")
            || trimmed.starts_with("----")
        {
            continue;
        }
        let connected = trimmed.starts_with('>');
        let body = trimmed.trim_start_matches('>').trim();
        let cols: Vec<&str> = body.split_whitespace().collect();
        if cols.len() < 2 {
            continue;
        }
        let signal_stars = cols.last().copied().unwrap_or("");
        let signal_percent = match signal_stars.chars().filter(|&c| c == '*').count() {
            4 => 100,
            3 => 75,
            2 => 50,
            1 => 25,
            _ => 10,
        };
        let security = cols
            .get(cols.len().saturating_sub(2))
            .copied()
            .unwrap_or("");
        let secured = !security.eq_ignore_ascii_case("open");
        let ssid = cols[..cols.len().saturating_sub(2)].join(" ");
        if ssid.is_empty() {
            continue;
        }
        networks.push(WifiNetwork {
            ssid,
            signal_percent,
            secured,
            connected,
        });
    }
    networks
}

fn parse_wpa_cli_networks(output: &str) -> Vec<WifiNetwork> {
    let mut networks = Vec::new();
    for line in output.lines().skip(1) {
        let cols: Vec<&str> = line.split('\t').collect();
        if cols.len() < 5 {
            continue;
        }
        let ssid = cols[4].trim();
        if ssid.is_empty() {
            continue;
        }
        let dbm = cols[2].trim().parse::<i32>().unwrap_or(-80);
        let signal_percent = ((dbm + 100).clamp(0, 70) * 100 / 70) as u8;
        let secured = cols[3].contains("WPA") || cols[3].contains("WEP");
        networks.push(WifiNetwork {
            ssid: ssid.to_string(),
            signal_percent,
            secured,
            connected: false,
        });
    }
    networks
}

// ---------------------------------------------------------------------------
// Bluetooth Backend (`BlueZ` over D-Bus via `zbus`)
// ---------------------------------------------------------------------------

/// Distro-agnostic Bluetooth management interface.
pub trait BluetoothBackend: Send + Sync {
    fn list_devices(&self) -> Result<Vec<BluetoothDevice>>;
    fn connect(&self, address: &str) -> Result<()>;
    fn disconnect(&self, address: &str) -> Result<()>;
}

type ManagedObjects = HashMap<OwnedObjectPath, HashMap<String, HashMap<String, OwnedValue>>>;

/// Pure-Rust `BlueZ` backend using `zbus` over the Linux system D-Bus.
#[derive(Debug, Default, Clone)]
pub struct BluezBackend;

impl BluezBackend {
    fn system_bus() -> Result<Connection> {
        Connection::system()
            .map_err(|err| SysError::Unavailable(format!("system D-Bus unavailable: {err}")))
    }

    fn find_device_path(conn: &Connection, address: &str) -> Result<OwnedObjectPath> {
        let objects = Self::get_managed_objects(conn)?;
        for (path, ifaces) in objects {
            let Some(dev) = ifaces.get("org.bluez.Device1") else {
                continue;
            };
            if let Some(addr) = value_as_string(dev.get("Address"))
                && addr.eq_ignore_ascii_case(address)
            {
                return Ok(path);
            }
        }
        Err(SysError::Backend(format!(
            "Bluetooth device '{address}' not found in BlueZ"
        )))
    }

    fn get_managed_objects(conn: &Connection) -> Result<ManagedObjects> {
        let reply = conn
            .call_method(
                Some("org.bluez"),
                "/",
                Some("org.freedesktop.DBus.ObjectManager"),
                "GetManagedObjects",
                &(),
            )
            .map_err(|err| SysError::Backend(format!("BlueZ GetManagedObjects failed: {err}")))?;

        reply
            .body()
            .deserialize()
            .map_err(|err| SysError::Backend(format!("failed to decode BlueZ objects: {err}")))
    }
}

impl BluetoothBackend for BluezBackend {
    fn list_devices(&self) -> Result<Vec<BluetoothDevice>> {
        let conn = Self::system_bus()?;
        let objects = Self::get_managed_objects(&conn)?;
        let mut devices = Vec::new();

        for ifaces in objects.values() {
            let Some(dev) = ifaces.get("org.bluez.Device1") else {
                continue;
            };
            let Some(address) = value_as_string(dev.get("Address")) else {
                continue;
            };
            let name = value_as_string(dev.get("Alias"))
                .or_else(|| value_as_string(dev.get("Name")))
                .unwrap_or_else(|| address.clone());
            let paired = value_as_bool(dev.get("Paired")).unwrap_or(false);
            let connected = value_as_bool(dev.get("Connected")).unwrap_or(false);
            let battery_percent = ifaces
                .get("org.bluez.Battery1")
                .and_then(|bat| value_as_u8(bat.get("Percentage")));

            devices.push(BluetoothDevice {
                address,
                name,
                paired,
                connected,
                battery_percent,
            });
        }

        devices.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(devices)
    }

    fn connect(&self, address: &str) -> Result<()> {
        let conn = Self::system_bus()?;
        let path = Self::find_device_path(&conn, address)?;
        conn.call_method(
            Some("org.bluez"),
            path.as_str(),
            Some("org.bluez.Device1"),
            "Connect",
            &(),
        )
        .map_err(|err| SysError::Backend(format!("BlueZ Connect failed: {err}")))?;
        Ok(())
    }

    fn disconnect(&self, address: &str) -> Result<()> {
        let conn = Self::system_bus()?;
        let path = Self::find_device_path(&conn, address)?;
        conn.call_method(
            Some("org.bluez"),
            path.as_str(),
            Some("org.bluez.Device1"),
            "Disconnect",
            &(),
        )
        .map_err(|err| SysError::Backend(format!("BlueZ Disconnect failed: {err}")))?;
        Ok(())
    }
}

fn value_as_string(val: Option<&OwnedValue>) -> Option<String> {
    let val = val?;
    <&str>::try_from(val).ok().map(str::to_string)
}

fn value_as_bool(val: Option<&OwnedValue>) -> Option<bool> {
    let val = val?;
    bool::try_from(val).ok()
}

fn value_as_u8(val: Option<&OwnedValue>) -> Option<u8> {
    let val = val?;
    u8::try_from(val).ok()
}

// ---------------------------------------------------------------------------
// Audio Backend (`PipeWire` via `wpctl` -> `ALSA` via `amixer`)
// ---------------------------------------------------------------------------

/// Distro-agnostic master audio control interface.
pub trait AudioBackend: Send + Sync {
    fn state(&self) -> Result<AudioState>;
    fn set_volume(&self, volume_percent: u8) -> Result<AudioState>;
    fn set_muted(&self, muted: bool) -> Result<AudioState>;
}

/// Auto-detecting Linux audio backend preferring PipeWire (`wpctl`) with ALSA (`amixer`) fallback.
#[derive(Debug, Default, Clone)]
pub struct AutoAudioBackend;

impl AutoAudioBackend {
    fn active_tool(&self) -> Option<&'static str> {
        if command_exists("wpctl") {
            Some("wpctl")
        } else if command_exists("amixer") {
            Some("amixer")
        } else {
            None
        }
    }
}

impl AudioBackend for AutoAudioBackend {
    fn state(&self) -> Result<AudioState> {
        match self.active_tool() {
            Some("wpctl") => {
                let out = run_cmd("wpctl", &["get-volume", "@DEFAULT_AUDIO_SINK@"])?;
                parse_wpctl_volume(&out)
            }
            Some("amixer") => {
                let out = run_cmd("amixer", &["sget", "Master"])?;
                parse_amixer_volume(&out)
            }
            _ => Err(SysError::Unavailable(
                "no supported audio backend found (expected PipeWire wpctl or ALSA amixer)"
                    .to_string(),
            )),
        }
    }

    fn set_volume(&self, volume_percent: u8) -> Result<AudioState> {
        let clamped = volume_percent.min(100);
        match self.active_tool() {
            Some("wpctl") => {
                let arg = format!("{clamped}%");
                run_cmd("wpctl", &["set-volume", "@DEFAULT_AUDIO_SINK@", &arg])?;
                self.state()
            }
            Some("amixer") => {
                let arg = format!("{clamped}%");
                run_cmd("amixer", &["sset", "Master", &arg])?;
                self.state()
            }
            _ => Err(SysError::Unavailable(
                "no supported audio backend found".to_string(),
            )),
        }
    }

    fn set_muted(&self, muted: bool) -> Result<AudioState> {
        match self.active_tool() {
            Some("wpctl") => {
                let flag = if muted { "1" } else { "0" };
                run_cmd("wpctl", &["set-mute", "@DEFAULT_AUDIO_SINK@", flag])?;
                self.state()
            }
            Some("amixer") => {
                let flag = if muted { "mute" } else { "unmute" };
                run_cmd("amixer", &["sset", "Master", flag])?;
                self.state()
            }
            _ => Err(SysError::Unavailable(
                "no supported audio backend found".to_string(),
            )),
        }
    }
}

/// Parses `wpctl get-volume @DEFAULT_AUDIO_SINK@` (for example, `Volume: 0.65 [MUTED]`).
pub fn parse_wpctl_volume(output: &str) -> Result<AudioState> {
    let muted = output.contains("[MUTED]");
    let float_val = output
        .split_whitespace()
        .nth(1)
        .and_then(|tok| tok.parse::<f32>().ok())
        .ok_or_else(|| SysError::Backend(format!("unexpected wpctl output: {output}")))?;
    let volume_percent = (float_val * 100.0).round().clamp(0.0, 100.0) as u8;
    Ok(AudioState {
        volume_percent,
        muted,
        active_sink: Some("@DEFAULT_AUDIO_SINK@".to_string()),
    })
}

/// Parses `amixer sget Master` output for percentage and `[off]` mute state.
pub fn parse_amixer_volume(output: &str) -> Result<AudioState> {
    let muted = output.contains("[off]");
    let volume_percent = output
        .split('[')
        .find_map(|segment| {
            let (num, _) = segment.split_once("%]")?;
            num.parse::<u8>().ok().map(|v| v.min(100))
        })
        .ok_or_else(|| SysError::Backend(format!("unexpected amixer output: {output}")))?;
    Ok(AudioState {
        volume_percent,
        muted,
        active_sink: Some("Master".to_string()),
    })
}

// ---------------------------------------------------------------------------
// Power & Brightness Backend (`sysfs` backlight, CPU governors, power actions)
// ---------------------------------------------------------------------------

/// Distro-agnostic power, CPU governor, and display backlight interface.
pub trait PowerBackend: Send + Sync {
    fn brightness(&self) -> Result<Option<u8>>;
    fn set_brightness(&self, percent: u8) -> Result<()>;
    fn power_profile(&self) -> Result<PowerProfile>;
    fn set_power_profile(&self, profile: PowerProfile) -> Result<()>;
    fn trigger_action(&self, action: PowerAction) -> Result<()>;
}

/// Linux `sysfs`-backed power and backlight controller.
#[derive(Debug, Clone)]
pub struct SysfsPowerBackend {
    sysfs_root: PathBuf,
}

impl Default for SysfsPowerBackend {
    fn default() -> Self {
        Self::new("/sys")
    }
}

impl SysfsPowerBackend {
    pub fn new(sysfs_root: impl Into<PathBuf>) -> Self {
        Self {
            sysfs_root: sysfs_root.into(),
        }
    }

    fn first_backlight_dir(&self) -> Option<PathBuf> {
        let dir = self.sysfs_root.join("class/backlight");
        let mut entries: Vec<PathBuf> = fs::read_dir(dir)
            .ok()?
            .flatten()
            .map(|e| e.path())
            .collect();
        entries.sort();
        entries.into_iter().next()
    }

    fn cpu_governor_paths(&self) -> Vec<PathBuf> {
        let cpu_dir = self.sysfs_root.join("devices/system/cpu");
        let Ok(entries) = fs::read_dir(cpu_dir) else {
            return Vec::new();
        };
        let mut paths = Vec::new();
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with("cpu") && name[3..].chars().all(|c| c.is_ascii_digit()) {
                let gov = entry.path().join("cpufreq/scaling_governor");
                if gov.is_file() {
                    paths.push(gov);
                }
            }
        }
        paths.sort();
        paths
    }
}

impl PowerBackend for SysfsPowerBackend {
    fn brightness(&self) -> Result<Option<u8>> {
        let Some(bl_dir) = self.first_backlight_dir() else {
            return Ok(None);
        };
        let max_val = fs::read_to_string(bl_dir.join("max_brightness"))?
            .trim()
            .parse::<u64>()
            .unwrap_or(0);
        if max_val == 0 {
            return Ok(None);
        }
        let cur_val = fs::read_to_string(bl_dir.join("brightness"))?
            .trim()
            .parse::<u64>()
            .unwrap_or(0);
        let percent = ((cur_val * 100) / max_val).min(100) as u8;
        Ok(Some(percent))
    }

    fn set_brightness(&self, percent: u8) -> Result<()> {
        let bl_dir = self
            .first_backlight_dir()
            .ok_or_else(|| SysError::Unavailable("no backlight device found".to_string()))?;
        let max_val = fs::read_to_string(bl_dir.join("max_brightness"))?
            .trim()
            .parse::<u64>()
            .unwrap_or(0);
        if max_val == 0 {
            return Err(SysError::Unavailable(
                "backlight max_brightness is zero".to_string(),
            ));
        }
        let clamped = u64::from(percent.min(100));
        let target = (max_val * clamped) / 100;
        fs::write(bl_dir.join("brightness"), target.to_string())?;
        Ok(())
    }

    fn power_profile(&self) -> Result<PowerProfile> {
        let paths = self.cpu_governor_paths();
        let Some(first) = paths.first() else {
            return Ok(PowerProfile::Balanced);
        };
        let gov = fs::read_to_string(first)?;
        Ok(match gov.trim() {
            "powersave" => PowerProfile::PowerSave,
            "performance" => PowerProfile::Performance,
            _ => PowerProfile::Balanced,
        })
    }

    fn set_power_profile(&self, profile: PowerProfile) -> Result<()> {
        let paths = self.cpu_governor_paths();
        if paths.is_empty() {
            return Err(SysError::Unavailable(
                "no cpufreq scaling_governor entries found".to_string(),
            ));
        }
        let governor = match profile {
            PowerProfile::PowerSave => "powersave",
            PowerProfile::Balanced => "schedutil",
            PowerProfile::Performance => "performance",
        };
        for path in paths {
            fs::write(path, governor)?;
        }
        Ok(())
    }

    fn trigger_action(&self, action: PowerAction) -> Result<()> {
        if command_exists("systemctl") {
            let verb = match action {
                PowerAction::Reboot => "reboot",
                PowerAction::Shutdown => "poweroff",
                PowerAction::Suspend => "suspend",
            };
            run_cmd("systemctl", &[verb])?;
            return Ok(());
        }

        if command_exists("loginctl") {
            let verb = match action {
                PowerAction::Reboot => "reboot",
                PowerAction::Shutdown => "poweroff",
                PowerAction::Suspend => "suspend",
            };
            run_cmd("loginctl", &[verb])?;
            return Ok(());
        }

        match action {
            PowerAction::Reboot => {
                run_cmd("reboot", &[])?;
                Ok(())
            }
            PowerAction::Shutdown => {
                run_cmd("poweroff", &[])?;
                Ok(())
            }
            PowerAction::Suspend => {
                fs::write(self.sysfs_root.join("power/state"), "mem")?;
                Ok(())
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Input Backend (Gamepad discovery + Guide/Home `BTN_MODE` decoding)
// ---------------------------------------------------------------------------

/// Linux `evdev` event type for key/button events (`EV_KEY`).
pub const EV_KEY: u16 = 0x01;
/// Linux `evdev` button code for gamepad Guide / Home (`BTN_MODE`).
pub const BTN_MODE: u16 = 0x13c;
/// Linux `evdev` base button code for gamepads (`BTN_GAMEPAD` / `BTN_SOUTH`).
pub const BTN_GAMEPAD: u16 = 0x130;

/// Discovered gamepad device backed by `/dev/input/event*`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GamepadDevice {
    pub name: String,
    pub event_path: PathBuf,
    pub has_guide_button: bool,
}

/// Distro-agnostic gamepad discovery interface.
pub trait InputBackend: Send + Sync {
    fn list_gamepads(&self) -> Result<Vec<GamepadDevice>>;
}

/// Linux `sysfs`-backed gamepad discovery reading `<sysfs>/class/input/event*`.
#[derive(Debug, Clone)]
pub struct SysfsInputBackend {
    sysfs_root: PathBuf,
    dev_input_root: PathBuf,
}

impl Default for SysfsInputBackend {
    fn default() -> Self {
        Self::new("/sys", "/dev/input")
    }
}

impl SysfsInputBackend {
    pub fn new(sysfs_root: impl Into<PathBuf>, dev_input_root: impl Into<PathBuf>) -> Self {
        Self {
            sysfs_root: sysfs_root.into(),
            dev_input_root: dev_input_root.into(),
        }
    }
}

impl InputBackend for SysfsInputBackend {
    fn list_gamepads(&self) -> Result<Vec<GamepadDevice>> {
        let input_dir = self.sysfs_root.join("class/input");
        if !input_dir.is_dir() {
            return Ok(Vec::new());
        }

        let mut gamepads = Vec::new();
        for entry in fs::read_dir(input_dir)? {
            let entry = entry?;
            let event_name = entry.file_name().to_string_lossy().into_owned();
            if !event_name.starts_with("event") {
                continue;
            }

            let device_dir = entry.path().join("device");
            let key_caps =
                fs::read_to_string(device_dir.join("capabilities/key")).unwrap_or_default();
            let has_gamepad_btn = key_bitmask_has_code(&key_caps, BTN_GAMEPAD);
            let has_guide_btn = key_bitmask_has_code(&key_caps, BTN_MODE);

            if !has_gamepad_btn && !has_guide_btn {
                continue;
            }

            let name = fs::read_to_string(device_dir.join("name"))
                .unwrap_or_else(|_| event_name.clone())
                .trim()
                .to_string();

            gamepads.push(GamepadDevice {
                name,
                event_path: self.dev_input_root.join(&event_name),
                has_guide_button: has_guide_btn,
            });
        }

        gamepads.sort_by(|a, b| a.event_path.cmp(&b.event_path));
        Ok(gamepads)
    }
}

/// Checks whether a Linux `sysfs` hex key capability bitmask contains `code`.
///
/// Linux formats `capabilities/key` as space-separated hex words in descending word order
/// (highest word first, lowest word last), with word size equal to `usize::BITS`.
pub fn key_bitmask_has_code(mask_str: &str, code: u16) -> bool {
    let words: Vec<usize> = mask_str
        .split_whitespace()
        .rev()
        .filter_map(|w| usize::from_str_radix(w, 16).ok())
        .collect();

    let bits_per_word = usize::BITS as usize;
    let word_index = (code as usize) / bits_per_word;
    let bit_index = (code as usize) % bits_per_word;

    words
        .get(word_index)
        .is_some_and(|word| (word & (1usize << bit_index)) != 0)
}

/// Decodes a raw 24-byte (64-bit Linux) `struct input_event` buffer and returns `true`
/// if it represents a Guide/Home (`BTN_MODE`) key-press event (`value == 1`).
pub fn is_guide_button_press(raw_event: &[u8]) -> bool {
    // 64-bit Linux `struct input_event`:
    //   tv_sec:  i64 (bytes 0..8)
    //   tv_usec: i64 (bytes 8..16)
    //   type:    u16 (bytes 16..18)
    //   code:    u16 (bytes 18..20)
    //   value:   i32 (bytes 20..24)
    if raw_event.len() < 24 {
        return false;
    }
    let ev_type = u16::from_ne_bytes([raw_event[16], raw_event[17]]);
    let ev_code = u16::from_ne_bytes([raw_event[18], raw_event[19]]);
    let ev_value = i32::from_ne_bytes([raw_event[20], raw_event[21], raw_event[22], raw_event[23]]);

    ev_type == EV_KEY && ev_code == BTN_MODE && ev_value == 1
}

// ---------------------------------------------------------------------------
// Internal process helpers
// ---------------------------------------------------------------------------

fn command_exists(program: &str) -> bool {
    let Some(path_var) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&path_var).any(|dir| is_executable(&dir.join(program)))
}

fn is_executable(path: &Path) -> bool {
    path.is_file()
}

fn run_cmd(program: &str, args: &[&str]) -> Result<String> {
    let output = Command::new(program).args(args).output()?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(SysError::Backend(format!(
            "{program} exited with {}: {stderr}",
            output.status
        )));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}
