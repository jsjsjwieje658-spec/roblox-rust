use serde::{Deserialize, Serialize};

use crate::device::{DeviceProfile, DeviceTier};
use crate::{Result, RuntimeError};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QualityLevel {
    UltraLow = 0,
    VeryLow = 1,
    Low = 2,
    Medium = 3,
    High = 4,
}

impl QualityLevel {
    pub const ALL: [Self; 5] = [
        Self::UltraLow,
        Self::VeryLow,
        Self::Low,
        Self::Medium,
        Self::High,
    ];

    pub fn rank(self) -> u8 {
        self as u8
    }

    pub fn from_rank(rank: u8) -> Self {
        Self::ALL[usize::from(rank.min(4))]
    }

    pub fn lower(self) -> Option<Self> {
        self.rank().checked_sub(1).map(Self::from_rank)
    }

    pub fn higher(self) -> Option<Self> {
        let r = self.rank();
        (r < 4).then(|| Self::from_rank(r + 1))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QualitySettings {
    pub level: QualityLevel,
    pub render_scale_permille: u16,
    pub max_texture_dim: u32,
    pub prefer_gpu_compressed_textures: bool,
    pub max_uncompressed_rgba_dim: u32,
    pub shadows: bool,
    pub shadow_distance_studs: u16,
    pub post_fx: bool,
    pub max_particles: u32,
    pub max_dynamic_lights: u16,
    pub draw_distance_studs: u32,
    pub mesh_lod_bias: u8,
    pub target_fps: u16,
    pub task_drain_budget: usize,
}

pub fn baseline_ceiling(tier: DeviceTier) -> QualityLevel {
    match tier {
        DeviceTier::Legacy2Gb => QualityLevel::VeryLow,
        DeviceTier::Low3Gb => QualityLevel::Low,
        DeviceTier::Mid4Gb => QualityLevel::Medium,
        DeviceTier::Modern => QualityLevel::High,
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TexturePolicyDecision {
    pub target_max_dim: u32,
    pub drop_top_mips: u8,
    pub allow_rgba_expansion: bool,
    pub keep_gpu_compressed: bool,
    pub reason: String,
}

impl QualitySettings {
    pub fn for_device(device: &DeviceProfile) -> Self {
        Self::at_level(baseline_ceiling(device.tier), device)
    }

    pub fn at_level(level: QualityLevel, device: &DeviceProfile) -> Self {
        let raw = match level {
            QualityLevel::UltraLow => Self {
                level,
                render_scale_permille: 550,
                max_texture_dim: 256,
                prefer_gpu_compressed_textures: true,
                max_uncompressed_rgba_dim: 64,
                shadows: false,
                shadow_distance_studs: 0,
                post_fx: false,
                max_particles: 48,
                max_dynamic_lights: 0,
                draw_distance_studs: 256,
                mesh_lod_bias: 2,
                target_fps: 30,
                task_drain_budget: 64,
            },
            QualityLevel::VeryLow => Self {
                level,
                render_scale_permille: 700,
                max_texture_dim: 512,
                prefer_gpu_compressed_textures: true,
                max_uncompressed_rgba_dim: 128,
                shadows: false,
                shadow_distance_studs: 0,
                post_fx: false,
                max_particles: 96,
                max_dynamic_lights: 1,
                draw_distance_studs: 384,
                mesh_lod_bias: 2,
                target_fps: 30,
                task_drain_budget: 96,
            },
            QualityLevel::Low => Self {
                level,
                render_scale_permille: 800,
                max_texture_dim: 1_024,
                prefer_gpu_compressed_textures: true,
                max_uncompressed_rgba_dim: 256,
                shadows: false,
                shadow_distance_studs: 0,
                post_fx: false,
                max_particles: 192,
                max_dynamic_lights: 2,
                draw_distance_studs: 512,
                mesh_lod_bias: 1,
                target_fps: 45,
                task_drain_budget: 128,
            },
            QualityLevel::Medium => Self {
                level,
                render_scale_permille: 900,
                max_texture_dim: 1_024,
                prefer_gpu_compressed_textures: true,
                max_uncompressed_rgba_dim: 512,
                shadows: true,
                shadow_distance_studs: 64,
                post_fx: false,
                max_particles: 512,
                max_dynamic_lights: 4,
                draw_distance_studs: 1_024,
                mesh_lod_bias: 1,
                target_fps: 60,
                task_drain_budget: 192,
            },
            QualityLevel::High => Self {
                level,
                render_scale_permille: 1_000,
                max_texture_dim: 2_048,
                prefer_gpu_compressed_textures: true,
                max_uncompressed_rgba_dim: 1_024,
                shadows: true,
                shadow_distance_studs: 128,
                post_fx: true,
                max_particles: 2_048,
                max_dynamic_lights: 8,
                draw_distance_studs: 2_048,
                mesh_lod_bias: 0,
                target_fps: 60,
                task_drain_budget: 256,
            },
        };
        let mut clamped = raw;
        clamped.max_texture_dim = clamped.max_texture_dim.min(device.max_texture_dimension);
        clamped.max_uncompressed_rgba_dim = clamped
            .max_uncompressed_rgba_dim
            .min(clamped.max_texture_dim);
        clamped.target_fps = clamped.target_fps.min(device.recommended_fps);
        clamped
    }

    pub fn degrade(&self, device: &DeviceProfile) -> Option<Self> {
        self.level.lower().map(|l| Self::at_level(l, device))
    }

    pub fn upgrade(&self, device: &DeviceProfile) -> Option<Self> {
        let ceil = baseline_ceiling(device.tier);
        if self.level >= ceil {
            None
        } else {
            self.level
                .higher()
                .map(|l| Self::at_level(l.min(ceil), device))
        }
    }

    pub fn validate_against(&self, device: &DeviceProfile) -> Result<()> {
        if !(400..=1_000).contains(&self.render_scale_permille) {
            return Err(RuntimeError::InvalidQuality("render_scale_permille".into()));
        }
        if !self.max_texture_dim.is_power_of_two()
            || self.max_texture_dim < 64
            || self.max_texture_dim > device.max_texture_dimension
        {
            return Err(RuntimeError::InvalidQuality(
                "max_texture_dim exceeds device".into(),
            ));
        }
        if self.max_uncompressed_rgba_dim > self.max_texture_dim {
            return Err(RuntimeError::InvalidQuality(
                "uncompressed dim > max dim".into(),
            ));
        }
        if !self.shadows && self.shadow_distance_studs != 0 {
            return Err(RuntimeError::InvalidQuality(
                "shadow distance without shadows".into(),
            ));
        }
        if !(15..=120).contains(&self.target_fps) || self.target_fps > device.recommended_fps {
            return Err(RuntimeError::InvalidQuality(
                "target_fps exceeds device cap".into(),
            ));
        }
        if self.task_drain_budget == 0 || self.draw_distance_studs == 0 {
            return Err(RuntimeError::InvalidQuality(
                "zero drain/draw budget".into(),
            ));
        }
        Ok(())
    }

    pub fn texture_policy(
        &self,
        width: u32,
        height: u32,
        is_gpu_compressed: bool,
    ) -> TexturePolicyDecision {
        let src_max = width.max(height).max(1);
        let target = src_max.min(self.max_texture_dim);
        let drop_top_mips = if src_max > target {
            (src_max as f64 / target as f64).log2().ceil() as u8
        } else {
            0
        };
        let allow_rgba = target <= self.max_uncompressed_rgba_dim;
        let keep = is_gpu_compressed || !allow_rgba;
        let reason = if is_gpu_compressed && target >= src_max {
            "upload GPU-compressed mip chain directly; avoid 4x-16x RGBA8 expansion".into()
        } else if is_gpu_compressed {
            format!("upload compressed chain starting after dropping {drop_top_mips} top mip(s)")
        } else if !allow_rgba {
            format!(
                "{width}x{height} uncompressed exceeds {} px RGBA cap; downsample offline/GPU or transcode",
                self.max_uncompressed_rgba_dim
            )
        } else {
            "small uncompressed texture within RGBA budget".into()
        };
        TexturePolicyDecision {
            target_max_dim: target,
            drop_top_mips,
            allow_rgba_expansion: allow_rgba,
            keep_gpu_compressed: keep,
            reason,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn monotonic_degrade_and_upgrade_respect_device_ceiling() {
        let dev = DeviceProfile::iphone_6s();
        let mut q = QualitySettings::for_device(&dev);
        assert_eq!(q.level, QualityLevel::VeryLow);
        assert_eq!(q.target_fps, 30);
        assert!(!q.shadows && !q.post_fx);
        assert!(q.upgrade(&dev).is_none());
        let mut last = q.clone();
        while let Some(next) = q.degrade(&dev) {
            assert!(next.level < last.level);
            assert!(next.max_texture_dim <= last.max_texture_dim);
            assert!(next.max_particles <= last.max_particles);
            next.validate_against(&dev).unwrap();
            last = next.clone();
            q = next;
        }
        assert_eq!(q.level, QualityLevel::UltraLow);
        assert!(q.upgrade(&dev).unwrap().level == QualityLevel::VeryLow);
        assert!(q.upgrade(&dev).unwrap().upgrade(&dev).is_none());
    }

    #[test]
    fn texture_policy_avoids_rgba_blowup_on_legacy_devices() {
        let dev = DeviceProfile::iphone_6s();
        let q = QualitySettings::for_device(&dev);
        let d = q.texture_policy(2048, 2048, true);
        assert_eq!(d.target_max_dim, 512);
        assert_eq!(d.drop_top_mips, 2);
        assert!(d.keep_gpu_compressed);
        let raw = q.texture_policy(1024, 1024, false);
        assert!(!raw.allow_rgba_expansion);
        let small = q.texture_policy(64, 64, false);
        assert!(small.allow_rgba_expansion);
    }
}
