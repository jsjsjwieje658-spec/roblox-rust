use serde::{Deserialize, Serialize};

use crate::{Result, RuntimeError};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeviceTier {
    /// 2 GB devices at the iOS 14/15 floor: iPhone 6s/SE1/7/8, iPad Air 2/mini 4/(5th gen).
    Legacy2Gb,
    Low3Gb,
    Mid4Gb,
    Modern,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceProfile {
    pub id: String,
    pub label: String,
    pub tier: DeviceTier,
    pub ram_mb: u32,
    pub cpu_cores: u16,
    pub gpu_family: String,
    pub pvrtc_supported: bool,
    pub etc1_supported: bool,
    pub astc_supported: bool,
    pub bc_supported: bool,
    pub max_texture_dimension: u32,
    pub recommended_fps: u16,
    /// Conservative thermal derating assumption for sustained play (1000 = none).
    pub thermal_derating_permille: u16,
}

impl DeviceProfile {
    pub fn iphone_6s() -> Self {
        Self {
            id: "iphone_6s".into(),
            label: "iPhone 6s / SE (1st gen) — A9, 2 GB".into(),
            tier: DeviceTier::Legacy2Gb,
            ram_mb: 2_048,
            cpu_cores: 2,
            gpu_family: "PowerVR GT7600 (Apple A9)".into(),
            pvrtc_supported: true,
            etc1_supported: true,
            astc_supported: true,
            bc_supported: false,
            max_texture_dimension: 4_096,
            recommended_fps: 30,
            thermal_derating_permille: 750,
        }
    }

    pub fn iphone_7() -> Self {
        Self {
            id: "iphone_7".into(),
            label: "iPhone 7 / iPod touch 7 — A10, 2 GB".into(),
            gpu_family: "PowerVR GT7600 Plus (Apple A10)".into(),
            cpu_cores: 2,
            thermal_derating_permille: 700,
            ..Self::iphone_6s()
        }
    }

    pub fn iphone_8() -> Self {
        Self {
            id: "iphone_8".into(),
            label: "iPhone 8 — A11, 2 GB".into(),
            gpu_family: "Apple A11 GPU (3-core)".into(),
            cpu_cores: 6,
            thermal_derating_permille: 800,
            ..Self::iphone_6s()
        }
    }

    pub fn ipad_air_2() -> Self {
        Self {
            id: "ipad_air_2".into(),
            label: "iPad Air 2 — A8X, 2 GB, 2048x1536".into(),
            gpu_family: "PowerVR GXA6850 (Apple A8X)".into(),
            thermal_derating_permille: 800,
            ..Self::iphone_6s()
        }
    }

    pub fn ipad_mini_4() -> Self {
        Self {
            id: "ipad_mini_4".into(),
            label: "iPad mini 4 — A8, 2 GB, 2048x1536".into(),
            gpu_family: "PowerVR GX6450 (Apple A8)".into(),
            thermal_derating_permille: 750,
            ..Self::iphone_6s()
        }
    }

    pub fn low_3gb() -> Self {
        Self {
            id: "low_3gb".into(),
            label: "3 GB iPhone/iPad (XR / 8 Plus / X)".into(),
            tier: DeviceTier::Low3Gb,
            ram_mb: 3_072,
            cpu_cores: 6,
            recommended_fps: 45,
            thermal_derating_permille: 850,
            ..Self::iphone_8()
        }
    }

    pub fn modern_ios() -> Self {
        Self {
            id: "modern_ios".into(),
            label: "Modern 64-bit iOS device (>= 4 GB)".into(),
            tier: DeviceTier::Modern,
            ram_mb: 6_144,
            cpu_cores: 6,
            gpu_family: "Apple GPU".into(),
            max_texture_dimension: 8_192,
            recommended_fps: 60,
            thermal_derating_permille: 900,
            ..Self::iphone_8()
        }
    }

    pub fn by_name(name: &str) -> Option<Self> {
        match name.trim().to_ascii_lowercase().as_str() {
            "iphone_6s" | "iphone6s" | "6s" | "se1" | "iphone_se" => Some(Self::iphone_6s()),
            "iphone_7" | "iphone7" | "7" | "ipod7" => Some(Self::iphone_7()),
            "iphone_8" | "iphone8" | "8" => Some(Self::iphone_8()),
            "ipad_air_2" | "air2" => Some(Self::ipad_air_2()),
            "ipad_mini_4" | "mini4" => Some(Self::ipad_mini_4()),
            "low_3gb" | "3gb" | "xr" => Some(Self::low_3gb()),
            "modern" | "modern_ios" | "default" => Some(Self::modern_ios()),
            other
                if other.contains(',')
                    || other.starts_with("iphone")
                    || other.starts_with("ipad")
                    || other.starts_with("ipod") =>
            {
                Some(Self::from_ios_machine(name))
            }
            _ => None,
        }
    }

    /// Map `hw.machine` identifiers (`iPhone8,1`, `iPad5,3`, ...). Unknown models
    /// fall back conservatively by major generation rather than assuming high RAM.
    pub fn from_ios_machine(machine: &str) -> Self {
        let m = machine.trim();
        match m {
            "iPhone8,1" | "iPhone8,2" | "iPhone8,4" => return Self::iphone_6s(),
            "iPhone9,1" | "iPhone9,2" | "iPhone9,3" | "iPhone9,4" | "iPod9,1" => {
                return Self::iphone_7()
            }
            "iPhone10,1" | "iPhone10,4" => return Self::iphone_8(),
            "iPhone10,2" | "iPhone10,5" | "iPhone10,3" | "iPhone10,6" | "iPhone11,8" => {
                return Self::low_3gb()
            }
            "iPad5,3" | "iPad5,4" => return Self::ipad_air_2(),
            "iPad5,1" | "iPad5,2" => return Self::ipad_mini_4(),
            "iPad6,11" | "iPad6,12" | "iPad7,5" | "iPad7,6" | "iPad11,6" | "iPad11,7"
            | "iPad12,1" | "iPad12,2" | "iPad13,18" | "iPad13,19" => {
                let mut p = Self::iphone_6s();
                p.id = format!("ipad_2gb({m})");
                p.label = format!("{m} — 2/3 GB iPad baseline treated as 2 GB class");
                return p;
            }
            _ => {}
        }
        let parse_gen = |prefix: &str| -> Option<u32> {
            let rest = m.strip_prefix(prefix)?;
            let (maj, _min) = rest.split_once(',')?;
            maj.parse::<u32>().ok()
        };
        if let Some(gen) = parse_gen("iPhone") {
            return match gen {
                0..=10 => Self {
                    id: format!("{m}_conservative_2gb"),
                    ..Self::iphone_6s()
                },
                11..=12 => Self {
                    id: format!("{m}_conservative_3gb"),
                    ..Self::low_3gb()
                },
                13..=14 => Self {
                    id: m.into(),
                    tier: DeviceTier::Mid4Gb,
                    ram_mb: 4_096,
                    recommended_fps: 60,
                    ..Self::modern_ios()
                },
                _ => Self {
                    id: m.into(),
                    ..Self::modern_ios()
                },
            };
        }
        if let Some(gen) = parse_gen("iPad") {
            return match gen {
                0..=7 => Self {
                    id: format!("{m}_conservative_2gb"),
                    ..Self::ipad_mini_4()
                },
                8..=12 => Self {
                    id: format!("{m}_conservative_3gb"),
                    ..Self::low_3gb()
                },
                _ => Self {
                    id: m.into(),
                    tier: DeviceTier::Mid4Gb,
                    ram_mb: 4_096,
                    ..Self::modern_ios()
                },
            };
        }
        if m.starts_with("iPod") {
            return Self {
                id: format!("{m}_conservative_2gb"),
                ..Self::iphone_7()
            };
        }
        Self {
            id: "unknown_conservative_2gb".into(),
            label: format!("Unknown machine {m:?}; using conservative 2 GB profile"),
            ..Self::iphone_6s()
        }
    }

    pub fn validate(&self) -> Result<()> {
        if !(512..=65_536).contains(&self.ram_mb) {
            return Err(RuntimeError::InvalidDevice("ram_mb out of range".into()));
        }
        if self.cpu_cores == 0 || !(15..=120).contains(&self.recommended_fps) {
            return Err(RuntimeError::InvalidDevice(
                "cpu_cores/recommended_fps invalid".into(),
            ));
        }
        if !self.max_texture_dimension.is_power_of_two()
            || !(256..=16_384).contains(&self.max_texture_dimension)
        {
            return Err(RuntimeError::InvalidDevice(
                "max_texture_dimension must be power of two in 256..=16384".into(),
            ));
        }
        if !(250..=1_000).contains(&self.thermal_derating_permille) {
            return Err(RuntimeError::InvalidDevice(
                "thermal_derating_permille out of range".into(),
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn machine_identifiers_map_to_expected_tiers() {
        assert_eq!(
            DeviceProfile::from_ios_machine("iPhone8,1").tier,
            DeviceTier::Legacy2Gb
        );
        assert_eq!(DeviceProfile::from_ios_machine("iPhone8,4").ram_mb, 2_048);
        assert_eq!(DeviceProfile::from_ios_machine("iPad5,3").id, "ipad_air_2");
        assert_eq!(
            DeviceProfile::from_ios_machine("iPhone10,2").tier,
            DeviceTier::Low3Gb
        );
        assert_eq!(
            DeviceProfile::from_ios_machine("iPhone10,9").tier,
            DeviceTier::Legacy2Gb
        );
        assert_eq!(
            DeviceProfile::from_ios_machine("iPhone17,2").tier,
            DeviceTier::Modern
        );
        assert_eq!(
            DeviceProfile::from_ios_machine("totally-unknown").ram_mb,
            2_048
        );
        assert!(!DeviceProfile::from_ios_machine("iPad5,3").bc_supported);
    }

    #[test]
    fn presets_validate() {
        for p in [
            DeviceProfile::iphone_6s(),
            DeviceProfile::iphone_7(),
            DeviceProfile::iphone_8(),
            DeviceProfile::ipad_air_2(),
            DeviceProfile::ipad_mini_4(),
            DeviceProfile::low_3gb(),
            DeviceProfile::modern_ios(),
        ] {
            p.validate().unwrap();
        }
    }
}
