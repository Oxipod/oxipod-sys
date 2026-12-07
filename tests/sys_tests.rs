use oxipod_core::{
    AudioState, BluetoothDevice, GpuVendor, IpcClient, IpcServer, PowerProfile, SocketKind,
    SysRequest, SysResponse, WifiNetwork,
};
use oxipod_sys::{
    AudioBackend, BTN_GAMEPAD, BTN_MODE, BluetoothBackend, DisplayDetector, EV_KEY, HardwareProbe,
    InputBackend, PowerBackend, Result, SysService, SysfsDisplayDetector, SysfsHardwareProbe,
    SysfsInputBackend, SysfsPowerBackend, WifiBackend, is_guide_button_press, key_bitmask_has_code,
    parse_amixer_volume, parse_iwctl_networks, parse_nmcli_networks, parse_wpctl_volume,
};
use std::fs;
use std::path::PathBuf;
use std::sync::Mutex;
use std::thread;
use std::time::{SystemTime, UNIX_EPOCH};

fn unique_temp_dir(label: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system time")
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "oxipod-sys-test-{}-{}-{}",
        label,
        std::process::id(),
        nanos
    ));
    fs::create_dir_all(&dir).expect("create temp test dir");
    dir
}

#[test]
fn drm_display_detector_reads_connected_and_disconnected_outputs() {
    let root = unique_temp_dir("drm");
    let sysfs = root.join("sys");

    fs::create_dir_all(sysfs.join("class/drm/card0-HDMI-A-1")).unwrap();
    fs::write(sysfs.join("class/drm/card0-HDMI-A-1/status"), "connected\n").unwrap();

    fs::create_dir_all(sysfs.join("class/drm/card0-DP-1")).unwrap();
    fs::write(sysfs.join("class/drm/card0-DP-1/status"), "disconnected\n").unwrap();

    // Non-connector node must be ignored.
    fs::create_dir_all(sysfs.join("class/drm/card0")).unwrap();

    let detector = SysfsDisplayDetector::new(&sysfs);
    let displays = detector.list_displays().expect("list displays");
    assert_eq!(displays.len(), 2);
    assert_eq!(displays[0].name, "card0-DP-1");
    assert!(!displays[0].connected);
    assert_eq!(displays[1].name, "card0-HDMI-A-1");
    assert!(displays[1].connected);
    assert!(detector.has_connected_display().unwrap());

    // Simulate headless state.
    fs::write(
        sysfs.join("class/drm/card0-HDMI-A-1/status"),
        "disconnected\n",
    )
    .unwrap();
    assert!(!detector.has_connected_display().unwrap());

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn hardware_probe_reads_mock_sysfs_and_procfs() {
    let root = unique_temp_dir("hw");
    let sysfs = root.join("sys");
    let procfs = root.join("proc");
    fs::create_dir_all(&procfs).unwrap();

    fs::write(
        procfs.join("cpuinfo"),
        "processor\t: 0\nmodel name\t: AMD Ryzen 5 5500U\n\nprocessor\t: 1\nmodel name\t: AMD Ryzen 5 5500U\n",
    )
    .unwrap();
    fs::write(
        procfs.join("meminfo"),
        "MemTotal:        8192000 kB\nMemAvailable:    6144000 kB\n",
    )
    .unwrap();
    fs::write(procfs.join("stat"), "cpu  200 0 100 700 0 0 0 0\n").unwrap();

    // GPU card0 (AMD)
    let gpu_dev = sysfs.join("class/drm/card0/device");
    fs::create_dir_all(&gpu_dev).unwrap();
    fs::write(gpu_dev.join("vendor"), "0x1002\n").unwrap();
    fs::write(gpu_dev.join("device"), "0x164c\n").unwrap();
    fs::write(gpu_dev.join("uevent"), "DRIVER=amdgpu\n").unwrap();

    // Wi-Fi & Bluetooth presence
    fs::create_dir_all(sysfs.join("class/net/wlan0/wireless")).unwrap();
    fs::create_dir_all(sysfs.join("class/bluetooth/hci0")).unwrap();

    // Thermal & Battery
    fs::create_dir_all(sysfs.join("class/thermal/thermal_zone0")).unwrap();
    fs::write(
        sysfs.join("class/thermal/thermal_zone0/type"),
        "x86_pkg_temp\n",
    )
    .unwrap();
    fs::write(sysfs.join("class/thermal/thermal_zone0/temp"), "52500\n").unwrap();

    fs::create_dir_all(sysfs.join("class/power_supply/BAT0")).unwrap();
    fs::write(sysfs.join("class/power_supply/BAT0/type"), "Battery\n").unwrap();
    fs::write(sysfs.join("class/power_supply/BAT0/capacity"), "77\n").unwrap();
    fs::write(
        sysfs.join("class/power_supply/BAT0/status"),
        "Discharging\n",
    )
    .unwrap();

    let probe = SysfsHardwareProbe::new(&sysfs, &procfs);
    let info = probe.hardware_info().expect("hardware info");
    assert_eq!(info.cpu_model, "AMD Ryzen 5 5500U");
    assert_eq!(info.cpu_cores, 2);
    assert_eq!(info.total_memory_mb, 8000);
    assert!(info.has_wifi);
    assert!(info.has_bluetooth);
    assert_eq!(info.gpus.len(), 1);
    assert_eq!(info.gpus[0].vendor, GpuVendor::Amd);
    assert!(info.gpus[0].vulkan_supported);

    let telemetry = probe.telemetry().expect("telemetry");
    assert_eq!(telemetry.mem_total_mb, 8000);
    assert_eq!(telemetry.mem_used_mb, 2000);
    assert!((telemetry.cpu_usage_percent - 30.0).abs() < 0.1);
    assert_eq!(telemetry.cpu_temp_c, Some(52.5));
    assert_eq!(telemetry.battery_percent, Some(77));
    assert_eq!(telemetry.charging, Some(false));

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn sysfs_power_backend_reads_and_writes_brightness_and_governors() {
    let root = unique_temp_dir("power");
    let sysfs = root.join("sys");

    let bl = sysfs.join("class/backlight/intel_backlight");
    fs::create_dir_all(&bl).unwrap();
    fs::write(bl.join("max_brightness"), "200").unwrap();
    fs::write(bl.join("brightness"), "100").unwrap();

    let cpu0 = sysfs.join("devices/system/cpu/cpu0/cpufreq");
    fs::create_dir_all(&cpu0).unwrap();
    fs::write(cpu0.join("scaling_governor"), "schedutil").unwrap();

    let power = SysfsPowerBackend::new(&sysfs);
    assert_eq!(power.brightness().unwrap(), Some(50));
    power.set_brightness(80).unwrap();
    assert_eq!(power.brightness().unwrap(), Some(80));

    assert_eq!(power.power_profile().unwrap(), PowerProfile::Balanced);
    power.set_power_profile(PowerProfile::Performance).unwrap();
    assert_eq!(power.power_profile().unwrap(), PowerProfile::Performance);

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn gamepad_discovery_and_guide_button_event_decoding() {
    let root = unique_temp_dir("input");
    let sysfs = root.join("sys");
    let dev_input = root.join("dev-input");

    // On 64-bit Linux, BTN_GAMEPAD (0x130 = 304) is word 4, bit 48; BTN_MODE (0x13c = 316) is word 4, bit 60.
    // Word 4 value = (1 << 48) | (1 << 60) = 0x1001000000000000.
    let bitmask = if usize::BITS == 64 {
        "1001000000000000 0 0 0 0"
    } else {
        "10010000 0 0 0 0 0 0 0 0 0"
    };
    assert!(key_bitmask_has_code(bitmask, BTN_GAMEPAD));
    assert!(key_bitmask_has_code(bitmask, BTN_MODE));

    let ev_dir = sysfs.join("class/input/event7/device/capabilities");
    fs::create_dir_all(&ev_dir).unwrap();
    fs::write(
        sysfs.join("class/input/event7/device/name"),
        "Xbox Wireless Controller\n",
    )
    .unwrap();
    fs::write(ev_dir.join("key"), bitmask).unwrap();

    let input = SysfsInputBackend::new(&sysfs, &dev_input);
    let gamepads = input.list_gamepads().expect("list gamepads");
    assert_eq!(gamepads.len(), 1);
    assert_eq!(gamepads[0].name, "Xbox Wireless Controller");
    assert!(gamepads[0].has_guide_button);

    // Construct a raw 24-byte Linux input_event for EV_KEY + BTN_MODE + value=1 (press).
    let mut raw = [0u8; 24];
    raw[16..18].copy_from_slice(&EV_KEY.to_ne_bytes());
    raw[18..20].copy_from_slice(&BTN_MODE.to_ne_bytes());
    raw[20..24].copy_from_slice(&1i32.to_ne_bytes());
    assert!(is_guide_button_press(&raw));

    // Key release (value = 0) should not trigger press.
    raw[20..24].copy_from_slice(&0i32.to_ne_bytes());
    assert!(!is_guide_button_press(&raw));

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn cli_parsers_for_wifi_and_audio_work() {
    let nmcli_out = "*:HomeWiFi:88:WPA2\n :GuestNet:42:--\n";
    let nm_nets = parse_nmcli_networks(nmcli_out);
    assert_eq!(nm_nets.len(), 2);
    assert!(nm_nets[0].connected);
    assert!(nm_nets[0].secured);
    assert_eq!(nm_nets[0].signal_percent, 88);
    assert!(!nm_nets[1].secured);

    let iwctl_out =
        "Available networks\n----\n  > HomeWiFi   psk   ****\n    CoffeeShop open  **\n";
    let iw_nets = parse_iwctl_networks(iwctl_out);
    assert_eq!(iw_nets.len(), 2);
    assert!(iw_nets[0].connected);
    assert_eq!(iw_nets[0].signal_percent, 100);
    assert!(!iw_nets[1].secured);
    assert_eq!(iw_nets[1].signal_percent, 50);

    let wp = parse_wpctl_volume("Volume: 0.65 [MUTED]\n").unwrap();
    assert_eq!(wp.volume_percent, 65);
    assert!(wp.muted);

    let am = parse_amixer_volume("  Mono: Playback 45 [75%] [-12.00dB] [on]\n").unwrap();
    assert_eq!(am.volume_percent, 75);
    assert!(!am.muted);
}

struct MockWifi;
impl WifiBackend for MockWifi {
    fn scan_networks(&self) -> Result<Vec<WifiNetwork>> {
        Ok(vec![WifiNetwork {
            ssid: "OxipodLAN".to_string(),
            signal_percent: 95,
            secured: true,
            connected: true,
        }])
    }
    fn connect(&self, _ssid: &str, _passphrase: Option<&str>) -> Result<()> {
        Ok(())
    }
}

struct MockBluetooth;
impl BluetoothBackend for MockBluetooth {
    fn list_devices(&self) -> Result<Vec<BluetoothDevice>> {
        Ok(vec![BluetoothDevice {
            address: "AA:BB:CC:DD:EE:FF".to_string(),
            name: "DualSense".to_string(),
            paired: true,
            connected: true,
            battery_percent: Some(90),
        }])
    }
    fn connect(&self, _address: &str) -> Result<()> {
        Ok(())
    }
    fn disconnect(&self, _address: &str) -> Result<()> {
        Ok(())
    }
}

struct MockAudio(Mutex<AudioState>);
impl AudioBackend for MockAudio {
    fn state(&self) -> Result<AudioState> {
        Ok(self.0.lock().unwrap().clone())
    }
    fn set_volume(&self, volume_percent: u8) -> Result<AudioState> {
        let mut s = self.0.lock().unwrap();
        s.volume_percent = volume_percent.min(100);
        Ok(s.clone())
    }
    fn set_muted(&self, muted: bool) -> Result<AudioState> {
        let mut s = self.0.lock().unwrap();
        s.muted = muted;
        Ok(s.clone())
    }
}

#[test]
fn sys_service_ipc_roundtrip_over_unix_socket() {
    let dir = unique_temp_dir("sys-ipc");
    let sock_path = dir.join(SocketKind::Sys.file_name());
    let sysfs = dir.join("sys");
    let procfs = dir.join("proc");
    fs::create_dir_all(&sysfs).unwrap();
    fs::create_dir_all(&procfs).unwrap();

    let service = SysService::with_backends(
        Box::new(SysfsHardwareProbe::new(&sysfs, &procfs)),
        Box::new(MockWifi),
        Box::new(MockBluetooth),
        Box::new(MockAudio(Mutex::new(AudioState {
            volume_percent: 50,
            muted: false,
            active_sink: Some("mock".to_string()),
        }))),
        Box::new(SysfsPowerBackend::new(&sysfs)),
    );

    let server = IpcServer::bind_path(&sock_path).expect("bind sys.sock");
    let handle = thread::spawn(move || {
        server
            .handle_next(|req| service.handle_request(req))
            .expect("handle audio request");
        server
            .handle_next(|req| service.handle_request(req))
            .expect("handle bluetooth request");
    });

    let mut client1 = IpcClient::connect_path(&sock_path).expect("connect 1");
    let resp1: SysResponse = client1
        .request(&SysRequest::SetVolume { volume_percent: 85 })
        .expect("set volume");
    match resp1 {
        SysResponse::Audio(state) => assert_eq!(state.volume_percent, 85),
        other => panic!("unexpected response: {other:?}"),
    }

    let mut client2 = IpcClient::connect_path(&sock_path).expect("connect 2");
    let resp2: SysResponse = client2
        .request(&SysRequest::ListBluetooth)
        .expect("list bt");
    match resp2 {
        SysResponse::BluetoothDevices(devs) => {
            assert_eq!(devs.len(), 1);
            assert_eq!(devs[0].name, "DualSense");
        }
        other => panic!("unexpected response: {other:?}"),
    }

    handle.join().expect("server thread");
    let _ = fs::remove_dir_all(&dir);
}
