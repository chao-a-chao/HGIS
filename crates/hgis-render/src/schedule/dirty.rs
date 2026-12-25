//! 脏标记：按原因位集记录需要重绘的原因（按需渲染的输入）。
//!
//! 每种原因占一位（[`DirtyReason::bit`]），多个原因可合并为 [`DirtyFlags`]；
//! [`DirtyFlags::reasons`] 按固定顺序展开原因，供 HUD 与日志显示。

use std::fmt;
use std::ops::{BitAnd, BitOr, BitOrAssign};

/// 触发重绘的原因。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum DirtyReason {
    /// 相机变化（平移/缩放/旋转/视口）。
    Camera,
    /// 图层增删、顺序或可见性变化。
    Layers,
    /// 图层数据版本变化（要素/栅格数据更新）。
    Data,
    /// 符号/样式/拉伸等显示参数变化。
    Style,
    /// 表面尺寸或 DPI 变化（需要重建交换链/重绘）。
    Resize,
    /// 异步资源就绪（后台预取结果、纹理/图集上传完成）。
    Resource,
    /// 显式请求重绘（外部 `request_redraw`、模式切换、清屏色变化等）。
    Explicit,
}

impl DirtyReason {
    /// 全部原因（固定顺序，用于展开与显示）。
    pub const ALL: [DirtyReason; 7] = [
        DirtyReason::Camera,
        DirtyReason::Layers,
        DirtyReason::Data,
        DirtyReason::Style,
        DirtyReason::Resize,
        DirtyReason::Resource,
        DirtyReason::Explicit,
    ];

    /// 该原因对应的位掩码（单一比特）。
    pub const fn bit(self) -> u32 {
        1 << (self as u32)
    }

    /// 中文短标签（HUD/日志用）。
    pub const fn label(self) -> &'static str {
        match self {
            DirtyReason::Camera => "相机",
            DirtyReason::Layers => "图层",
            DirtyReason::Data => "数据",
            DirtyReason::Style => "样式",
            DirtyReason::Resize => "尺寸",
            DirtyReason::Resource => "资源",
            DirtyReason::Explicit => "显式",
        }
    }
}

impl fmt::Display for DirtyReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

/// 脏标记位集（空集表示当前无需重绘）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct DirtyFlags(u32);

impl DirtyFlags {
    /// 空集（无脏）。
    pub const EMPTY: Self = Self(0);
    /// 相机变化。
    pub const CAMERA: Self = Self(DirtyReason::Camera.bit());
    /// 图层变化。
    pub const LAYERS: Self = Self(DirtyReason::Layers.bit());
    /// 数据版本变化。
    pub const DATA: Self = Self(DirtyReason::Data.bit());
    /// 样式变化。
    pub const STYLE: Self = Self(DirtyReason::Style.bit());
    /// 尺寸/DPI 变化。
    pub const RESIZE: Self = Self(DirtyReason::Resize.bit());
    /// 异步资源就绪。
    pub const RESOURCE: Self = Self(DirtyReason::Resource.bit());
    /// 显式请求重绘。
    pub const EXPLICIT: Self = Self(DirtyReason::Explicit.bit());
    /// 全部原因。
    pub const ALL: Self = Self(
        DirtyReason::Camera.bit()
            | DirtyReason::Layers.bit()
            | DirtyReason::Data.bit()
            | DirtyReason::Style.bit()
            | DirtyReason::Resize.bit()
            | DirtyReason::Resource.bit()
            | DirtyReason::Explicit.bit(),
    );

    /// 由单个原因构造。
    pub const fn from_reason(reason: DirtyReason) -> Self {
        Self(reason.bit())
    }

    /// 原始位模式。
    pub const fn bits(self) -> u32 {
        self.0
    }

    /// 是否为空集（无需重绘）。
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// 是否包含 `other` 的全部位。
    pub const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    /// 是否包含某个原因。
    pub const fn contains_reason(self, reason: DirtyReason) -> bool {
        self.0 & reason.bit() != 0
    }

    /// 并入 `other` 的原因。
    pub fn insert(&mut self, other: Self) {
        self.0 |= other.0;
    }

    /// 移除 `other` 的原因。
    pub fn remove(&mut self, other: Self) {
        self.0 &= !other.0;
    }

    /// 并入单个原因。
    pub fn set_reason(&mut self, reason: DirtyReason) {
        self.0 |= reason.bit();
    }

    /// 按固定顺序展开全部已置位的原因。
    pub fn reasons(self) -> Vec<DirtyReason> {
        DirtyReason::ALL
            .into_iter()
            .filter(|reason| self.contains_reason(*reason))
            .collect()
    }

    /// 中文标签（多个原因以 `+` 连接；空集返回「无」）。
    pub fn label(self) -> String {
        let reasons = self.reasons();
        if reasons.is_empty() {
            return "无".to_string();
        }
        reasons
            .iter()
            .map(|reason| reason.label())
            .collect::<Vec<_>>()
            .join("+")
    }
}

impl BitOr for DirtyFlags {
    type Output = Self;

    fn bitor(self, rhs: Self) -> Self::Output {
        Self(self.0 | rhs.0)
    }
}

impl BitOrAssign for DirtyFlags {
    fn bitor_assign(&mut self, rhs: Self) {
        self.0 |= rhs.0;
    }
}

impl BitAnd for DirtyFlags {
    type Output = Self;

    fn bitand(self, rhs: Self) -> Self::Output {
        Self(self.0 & rhs.0)
    }
}
