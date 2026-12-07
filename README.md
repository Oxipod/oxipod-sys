# `oxipod-sys`

Distro-agnostic Linux hardware discovery, OS backend adapters, and `oxipod-sysd` daemon for the **Oxipod** ecosystem (`github.com/Oxipod`).

## Responsibilities

- **DRM Display Detection (`hardware`)**: Reads `/sys/class/drm/card*-*/status` behind the testable `DisplayDetector` trait.
- **Hardware Inventory & Telemetry (`hardware`)**: Probes CPU, RAM, PCI/DRM GPUs (Intel, AMD, NVIDIA, ARM SBCs), Wi-Fi, Bluetooth, thermal zones, and battery state from `sysfs` and `procfs`.
- **Distro-Agnostic Backends (`backends`)**:
  - **Wi-Fi**: `iwd` (`iwctl`, preferred) with automatic fallback to `NetworkManager` (`nmcli`) and `wpa_supplicant` (`wpa_cli`).
  - **Bluetooth**: `BlueZ` over D-Bus via pure-Rust `zbus`.
  - **Audio**: `PipeWire` (`wpctl`) with fallback to `ALSA` (`amixer`).
  - **Power & Brightness**: Backlight (`/sys/class/backlight`), CPU frequency governors, and host power actions.
  - **Input**: Gamepad discovery via `sysfs` and Guide/Home (`BTN_MODE`) `evdev` event decoding.
- **Daemon (`oxipod-sysd`)**: Serves `SysRequest`/`SysResponse` over `sys.sock` using length-prefixed `postcard` frames.

## Internal Dependencies

- `oxipod-core`

## Build & Verification

```bash
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

## License

Licensed under the **GNU General Public License v3.0 only** (`GPL-3.0-only`). See [LICENSE](LICENSE).
