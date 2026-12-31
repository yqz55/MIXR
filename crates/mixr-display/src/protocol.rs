use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

// Candidates only. The temporary output is created on request and Windows
// must validate and confirm its actual mode before the lease can commit.
pub const SIZES: [&str; 13] = [
    "3840x2160",
    "2560x1600",
    "2560x1440",
    "1920x1200",
    "1920x1080",
    "1600x1200",
    "1600x900",
    "1440x900",
    "1366x768",
    "1360x768",
    "1280x800",
    "1280x720",
    "1024x768",
];
pub const SCALES: [i32; 12] = [100, 125, 150, 175, 200, 225, 250, 300, 350, 400, 450, 500];

pub(crate) fn valid_id(id: &str) -> bool {
    id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit())
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(rename_all = "PascalCase")]
pub struct ScreenPlan {
    pub id: String,
    pub resolution: String,
    pub rate: u32,
}
impl ScreenPlan {
    pub fn parse(id: &str, mode: &str) -> Result<Self> {
        let (resolution, hz) = mode.split_once('@').context("缺少刷新率")?;
        let plan = Self {
            id: id.into(),
            resolution: resolution.into(),
            rate: hz.parse()?,
        };
        ensure!(plan.mode() == mode, "显示模式格式无效");
        plan.size()?;
        Ok(plan)
    }
    pub fn mode(&self) -> String {
        format!("{}@{}", self.resolution, self.rate)
    }
    pub fn size(&self) -> Result<(u32, u32)> {
        let (w, h) = self.resolution.split_once('x').context("无效的屏幕尺寸")?;
        let (w, h) = (w.parse::<u32>()?, h.parse::<u32>()?);
        ensure!(
            valid_id(&self.id)
                && (320..=16384).contains(&w)
                && (200..=16384).contains(&h)
                && (self.rate == 0 || (10..=1000).contains(&self.rate))
                && self.resolution == format!("{w}x{h}"),
            "屏幕参数无效"
        );
        Ok((w, h))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct ScreenOffer {
    pub id: String,
    pub label: String,
    pub approved: bool,
    #[serde(rename = "Virtual")]
    pub virtual_output: bool,
    #[serde(default)]
    pub temporary: bool,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct VirtualChoice {
    pub output: ScreenOffer,
    pub modes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct ScreenScale {
    pub current: i32,
    pub recommended: i32,
    pub values: Vec<i32>,
}
impl ScreenScale {
    pub fn decode(min: i32, current: i32, max: i32) -> Result<Self> {
        ensure!(
            (-11..=0).contains(&min)
                && (0..=11).contains(&max)
                && max - min < 12
                && (min..=max).contains(&current),
            "系统没有可验证的缩放档位"
        );
        Ok(Self {
            current: SCALES[(current - min) as usize],
            recommended: SCALES[-min as usize],
            values: SCALES[..=(max - min) as usize].to_vec(),
        })
    }
    pub fn offset(&self, percent: i32) -> Result<i32> {
        ensure!(
            SCALES.starts_with(&self.values) && self.values.contains(&self.current),
            "无效的缩放档位"
        );
        let index = |p| {
            self.values
                .iter()
                .position(|v| *v == p)
                .map(|i| i as i32)
                .context("不支持所选缩放档位")
        };
        Ok(index(percent)? - index(self.recommended)?)
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct QuickOffer {
    pub output: ScreenOffer,
    pub modes: Vec<String>,
    pub before: String,
    pub windows_scale: Option<ScreenScale>,
    pub scale_issue: Option<String>,
    /// A host-pinned source has no selectable capture indices.
    pub display_count: usize,
    pub alternatives: Option<Vec<VirtualChoice>>,
    pub guidance: Option<String>,
    #[serde(default)]
    pub restore_before: bool,
}
impl QuickOffer {
    /// Prefer permitted physical modes over virtual modes at the same size,
    /// then the current output and the closest refresh rate.
    pub fn resolutions(&self) -> Result<Vec<ScreenPlan>> {
        let extras = self.alternatives.as_deref().unwrap_or_default();
        ensure!(
            self.display_count <= 128 && extras.len() <= 7 && (1..=512).contains(&self.modes.len()),
            "无效的显示列表"
        );
        if let Some(scale) = &self.windows_scale {
            scale.offset(scale.current)?;
        }
        if let Some(info) = &self.guidance {
            ensure!(
                info.chars().count() <= 256 && !info.chars().any(char::is_control),
                "无效的显示提示"
            );
        }
        let primary = &self.output.id;
        let hz = ScreenPlan::parse(primary, &self.modes[0])?.rate;
        ScreenPlan::parse(primary, &self.before)?;
        let mut ids = HashSet::new();
        let mut modes = Vec::new();
        for (out, options) in std::iter::once((&self.output, &self.modes))
            .chain(extras.iter().map(|c| (&c.output, &c.modes)))
        {
            ensure!(
                ids.insert(out.id.to_ascii_uppercase())
                    && !out.label.trim().is_empty()
                    && out.label.chars().count() <= 180
                    && !out.label.chars().any(char::is_control)
                    && (&out.id == primary
                        || (out.virtual_output && (1..=96).contains(&options.len()))),
                "无效的显示输出"
            );
            for mode in options {
                let plan = ScreenPlan::parse(&out.id, mode)?;
                let (w, h) = plan.size()?;
                modes.push((
                    std::cmp::Reverse((
                        w * h,
                        w,
                        out.approved && !out.temporary,
                        !out.virtual_output,
                        &out.id == primary,
                        std::cmp::Reverse(plan.rate.abs_diff(hz)),
                        plan.rate,
                    )),
                    plan,
                ));
            }
        }
        modes.sort_by_key(|m| m.0);
        modes.dedup_by(|a, b| a.1.resolution == b.1.resolution);
        Ok(modes.into_iter().map(|m| m.1).collect())
    }
    pub fn output_for(&self, plan: &ScreenPlan) -> Option<&ScreenOffer> {
        if self.output.id == plan.id {
            return Some(&self.output);
        }
        self.alternatives
            .as_deref()?
            .iter()
            .find(|alt| alt.output.id == plan.id)
            .map(|alt| &alt.output)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct QuickChange {
    pub plan: ScreenPlan,
    pub previous: Option<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct QuickGrant {
    pub token: String,
    pub in_place: bool,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct ScaleRequest {
    pub token: String,
    pub output: String,
    pub mode: String,
    pub expected: i32,
    pub percent: i32,
}

/// Occupancy comes from the host's live capture sessions, never from the wire.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", deny_unknown_fields)]
pub struct ExtendRequest {
    #[serde(default)]
    pub occupied: Vec<String>,
    pub resolution: String,
    pub scale: Option<i32>,
}

/// This token stays bound to one output until its stream is released.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct ExtensionGrant {
    pub token: String,
    pub plan: ScreenPlan,
    pub index: usize,
}
