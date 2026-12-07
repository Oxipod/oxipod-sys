use crate::error::Result;
use oxipod_core::{DisplayConnector, GpuInfo, GpuVendor, HardwareInfo, TelemetrySnapshot};
use std::fs;
use std::path::{Path, PathBuf};

/// Abstraction for detecting connected displays (DRM/KMS).
pub trait DisplayDetector: Send + Sync {
    /// Lists all detected DRM display connectors and their connection status.
    fn list_displays(&self) -> Result<Vec<DisplayConnector>>;

    /// Returns `true` if at least one display connector is currently `connected`.
    fn has_connected_display(&self) -> Result<bool> {
        Ok(self.list_displays()?.iter().any(|d| d.connected))
    }
}

/// Abstraction for reading static hardware inventory and live telemetry.
pub trait HardwareProbe: Send + Sync {
    fn hardware_info(&self) -> Result<HardwareInfo>;
    fn telemetry(&self) -> Result<TelemetrySnapshot>;
}

/// Linux `sysfs`-backed DRM display detector reading `<sysfs>/class/drm/card*-*/status`.
#[derive(Debug, Clone)]
pub struct SysfsDisplayDetector {
    sysfs_root: PathBuf,
}

impl Default for SysfsDisplayDetector {
    fn default() -> Self {
        Self::new("/sys")
    }
}

impl SysfsDisplayDetector {
    /// Creates a detector reading from a custom `sysfs` root (defaults to `/sys`).
    pub fn new(sysfs_root: impl Into<PathBuf>) -> Self {
        Self {
            sysfs_root: sysfs_root.into(),
        }
    }
}

impl DisplayDetector for SysfsDisplayDetector {
    fn list_displays(&self) -> Result<Vec<DisplayConnector>> {
        let drm_dir = self.sysfs_root.join("class/drm");
        if !drm_dir.is_dir() {
            return Ok(Vec::new());
        }

        let mut displays = Vec::new();
        for entry in fs::read_dir(&drm_dir)? {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().into_owned();
            // Connector directories follow `card<N>-<CONNECTOR>` (for example, `card0-HDMI-A-1`).
            if !name.starts_with("card") || !name.contains('-') {
                continue;
            }

            let status_path = entry.path().join("status");
            if !status_path.is_file() {
                continue;
            }

            let status = fs::read_to_string(&status_path)?;
            let connected = status.trim().eq_ignore_ascii_case("connected");
            displays.push(DisplayConnector { name, connected });
        }

        displays.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(displays)
    }
}

/// Linux `sysfs` + `procfs` hardware inventory and telemetry probe (`x86_64` and `ARM64`).
#[derive(Debug, Clone)]
pub struct SysfsHardwareProbe {
    sysfs_root: PathBuf,
    procfs_root: PathBuf,
}

impl Default for SysfsHardwareProbe {
    fn default() -> Self {
        Self::new("/sys", "/proc")
    }
}

impl SysfsHardwareProbe {
    /// Creates a probe pointing to custom `sysfs` and `procfs` roots for rootless testing.
    pub fn new(sysfs_root: impl Into<PathBuf>, procfs_root: impl Into<PathBuf>) -> Self {
        Self {
            sysfs_root: sysfs_root.into(),
            procfs_root: procfs_root.into(),
        }
    }

    fn read_cpu_info(&self) -> (String, u32) {
        let path = self.procfs_root.join("cpuinfo");
        let Ok(content) = fs::read_to_string(path) else {
            return ("Unknown CPU".to_string(), 1);
        };

        let mut model = None;
        let mut cores = 0u32;

        for line in content.lines() {
            if let Some((key, value)) = line.split_once(':') {
                let key = key.trim();
                let value = value.trim();
                if key == "processor" {
                    cores += 1;
                } else if model.is_none()
                    && matches!(key, "model name" | "Model" | "Hardware" | "CPU part")
                    && !value.is_empty()
                {
                    model = Some(value.to_string());
                }
            }
        }

        (
            model.unwrap_or_else(|| "Unknown CPU".to_string()),
            cores.max(1),
        )
    }

    fn read_memory_mb(&self) -> (u64, u64) {
        let path = self.procfs_root.join("meminfo");
        let Ok(content) = fs::read_to_string(path) else {
            return (0, 0);
        };

        let mut total_kb = 0u64;
        let mut available_kb = 0u64;

        for line in content.lines() {
            if let Some(rest) = line.strip_prefix("MemTotal:") {
                total_kb = parse_first_u64(rest).unwrap_or(0);
            } else if let Some(rest) = line.strip_prefix("MemAvailable:") {
                available_kb = parse_first_u64(rest).unwrap_or(0);
            }
        }

        let used_kb = total_kb.saturating_sub(available_kb);
        (used_kb / 1024, total_kb / 1024)
    }

    fn detect_gpus(&self) -> Vec<GpuInfo> {
        let drm_dir = self.sysfs_root.join("class/drm");
        let Ok(entries) = fs::read_dir(&drm_dir) else {
            return Vec::new();
        };

        let mut gpus = Vec::new();
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            // Match primary GPU card nodes (`card0`, `card1`), skipping connectors (`card0-HDMI-A-1`).
            if !name.starts_with("card") || name.contains('-') {
                continue;
            }

            let device_dir = entry.path().join("device");
            if !device_dir.exists() {
                continue;
            }

            let vendor_hex = read_trimmed(&device_dir.join("vendor"));
            let device_hex = read_trimmed(&device_dir.join("device"));
            let uevent = fs::read_to_string(device_dir.join("uevent")).unwrap_or_default();
            let driver = uevent
                .lines()
                .find_map(|line| line.strip_prefix("DRIVER="))
                .map(str::to_string);

            let vendor = classify_gpu_vendor(vendor_hex.as_deref(), driver.as_deref());
            let model = match (&driver, &device_hex) {
                (Some(drv), Some(dev)) => format!("{drv} ({dev})"),
                (Some(drv), None) => drv.clone(),
                (None, Some(dev)) => format!("GPU {dev}"),
                (None, None) => name,
            };
            let vulkan_supported = is_vulkan_capable_driver(driver.as_deref());

            gpus.push(GpuInfo {
                vendor,
                model,
                driver,
                vulkan_supported,
            });
        }

        gpus.sort_by(|a, b| a.model.cmp(&b.model));
        gpus
    }

    fn has_wifi(&self) -> bool {
        let net_dir = self.sysfs_root.join("class/net");
        let Ok(entries) = fs::read_dir(net_dir) else {
            return false;
        };
        entries
            .flatten()
            .any(|entry| entry.path().join("wireless").is_dir())
    }

    fn has_bluetooth(&self) -> bool {
        let bt_dir = self.sysfs_root.join("class/bluetooth");
        let Ok(mut entries) = fs::read_dir(bt_dir) else {
            return false;
        };
        entries.next().is_some()
    }

    fn read_cpu_usage_percent(&self) -> f32 {
        let path = self.procfs_root.join("stat");
        let Ok(content) = fs::read_to_string(path) else {
            return 0.0;
        };
        let Some(cpu_line) = content.lines().find(|l| l.starts_with("cpu ")) else {
            return 0.0;
        };

        let values: Vec<u64> = cpu_line
            .split_whitespace()
            .skip(1)
            .filter_map(|v| v.parse::<u64>().ok())
            .collect();
        if values.len() < 4 {
            return 0.0;
        }

        let total: u64 = values.iter().sum();
        if total == 0 {
            return 0.0;
        }
        let idle = values[3] + values.get(4).copied().unwrap_or(0);
        let active = total.saturating_sub(idle);
        ((active as f64 / total as f64) * 100.0) as f32
    }

    fn read_temperatures(&self) -> (Option<f32>, Option<f32>) {
        let thermal_dir = self.sysfs_root.join("class/thermal");
        let Ok(entries) = fs::read_dir(thermal_dir) else {
            return (None, None);
        };

        let mut cpu_temp = None;
        let mut gpu_temp = None;

        for entry in entries.flatten() {
            let path = entry.path();
            let zone_type = read_trimmed(&path.join("type")).unwrap_or_default();
            let Some(temp_raw) = read_trimmed(&path.join("temp")) else {
                continue;
            };
            let Ok(millidegrees) = temp_raw.parse::<f32>() else {
                continue;
            };
            let celsius = millidegrees / 1000.0;
            let lower = zone_type.to_ascii_lowercase();

            if gpu_temp.is_none() && (lower.contains("gpu") || lower.contains("amdgpu")) {
                gpu_temp = Some(celsius);
            } else if cpu_temp.is_none()
                && (lower.contains("cpu")
                    || lower.contains("x86_pkg")
                    || lower.contains("soc")
                    || lower.contains("coretemp"))
            {
                cpu_temp = Some(celsius);
            }
        }

        (cpu_temp, gpu_temp)
    }

    fn read_battery(&self) -> (Option<u8>, Option<bool>) {
        let ps_dir = self.sysfs_root.join("class/power_supply");
        let Ok(entries) = fs::read_dir(ps_dir) else {
            return (None, None);
        };

        for entry in entries.flatten() {
            let path = entry.path();
            let kind = read_trimmed(&path.join("type")).unwrap_or_default();
            if !kind.eq_ignore_ascii_case("Battery") {
                continue;
            }
            let capacity = read_trimmed(&path.join("capacity"))
                .and_then(|s| s.parse::<u8>().ok())
                .map(|c| c.min(100));
            let charging = read_trimmed(&path.join("status"))
                .map(|s| s.eq_ignore_ascii_case("Charging") || s.eq_ignore_ascii_case("Full"));
            return (capacity, charging);
        }

        (None, None)
    }
}

impl HardwareProbe for SysfsHardwareProbe {
    fn hardware_info(&self) -> Result<HardwareInfo> {
        let (cpu_model, cpu_cores) = self.read_cpu_info();
        let (_, total_memory_mb) = self.read_memory_mb();
        let displays = SysfsDisplayDetector::new(&self.sysfs_root).list_displays()?;

        Ok(HardwareInfo {
            arch: std::env::consts::ARCH.to_string(),
            cpu_model,
            cpu_cores,
            total_memory_mb,
            gpus: self.detect_gpus(),
            displays,
            has_wifi: self.has_wifi(),
            has_bluetooth: self.has_bluetooth(),
        })
    }

    fn telemetry(&self) -> Result<TelemetrySnapshot> {
        let (mem_used_mb, mem_total_mb) = self.read_memory_mb();
        let (cpu_temp_c, gpu_temp_c) = self.read_temperatures();
        let (battery_percent, charging) = self.read_battery();

        Ok(TelemetrySnapshot {
            cpu_usage_percent: self.read_cpu_usage_percent(),
            mem_used_mb,
            mem_total_mb,
            cpu_temp_c,
            gpu_temp_c,
            battery_percent,
            charging,
        })
    }
}

fn read_trimmed(path: &Path) -> Option<String> {
    fs::read_to_string(path)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn parse_first_u64(input: &str) -> Option<u64> {
    input.split_whitespace().next()?.parse::<u64>().ok()
}

fn classify_gpu_vendor(vendor_hex: Option<&str>, driver: Option<&str>) -> GpuVendor {
    if let Some(hex) = vendor_hex {
        match hex.to_ascii_lowercase().as_str() {
            "0x8086" => return GpuVendor::Intel,
            "0x1002" => return GpuVendor::Amd,
            "0x10de" => return GpuVendor::Nvidia,
            _ => {}
        }
    }

    if let Some(drv) = driver {
        let lower = drv.to_ascii_lowercase();
        if lower.contains("i915") || lower.contains("xe") {
            return GpuVendor::Intel;
        }
        if lower.contains("amdgpu") || lower.contains("radeon") {
            return GpuVendor::Amd;
        }
        if lower.contains("nvidia") || lower.contains("nouveau") {
            return GpuVendor::Nvidia;
        }
        if lower.contains("vc4")
            || lower.contains("v3d")
            || lower.contains("panfrost")
            || lower.contains("panthor")
            || lower.contains("msm")
            || lower.contains("lima")
            || lower.contains("etnaviv")
        {
            return GpuVendor::Arm;
        }
    }

    GpuVendor::Unknown
}

fn is_vulkan_capable_driver(driver: Option<&str>) -> bool {
    let Some(drv) = driver else {
        return false;
    };
    matches!(
        drv.to_ascii_lowercase().as_str(),
        "i915" | "xe" | "amdgpu" | "nvidia" | "v3d" | "vc4" | "panfrost" | "panthor" | "msm"
    )
}
