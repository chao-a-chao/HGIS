//! 图层锁定（T1003）：锁定后不可编辑的标记，区分内容与位置两种粒度。
//!
//! - **内容锁定**（`content`）：属性、几何不可编辑；
//! - **位置锁定**（`position`）：图层/布局元素的位置、范围不可移动或缩放。
//!
//! 两种粒度可任意组合（[`LayerLock::NONE`] / [`CONTENT`] / [`POSITION`] / [`ALL`]）；
//! 组图层的锁定会沿图层树向下生效，合并结果由 [`crate::layer::MapLayers::effective_lock`] 计算。

use serde::{Deserialize, Serialize};

/// 图层锁定状态（内容 / 位置两个独立粒度）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct LayerLock {
    /// 内容锁定：属性与几何不可编辑。
    pub content: bool,
    /// 位置锁定：位置/范围不可移动、缩放。
    pub position: bool,
}

impl LayerLock {
    /// 未锁定。
    pub const NONE: Self = Self {
        content: false,
        position: false,
    };
    /// 仅锁定内容。
    pub const CONTENT: Self = Self {
        content: true,
        position: false,
    };
    /// 仅锁定位置。
    pub const POSITION: Self = Self {
        content: false,
        position: true,
    };
    /// 内容与位置全部锁定。
    pub const ALL: Self = Self {
        content: true,
        position: true,
    };

    /// 是否完全未锁定。
    pub const fn is_empty(self) -> bool {
        !self.content && !self.position
    }

    /// 是否有任意锁定。
    pub const fn is_locked(self) -> bool {
        self.content || self.position
    }

    /// 是否锁定内容。
    pub const fn locks_content(self) -> bool {
        self.content
    }

    /// 是否锁定位置。
    pub const fn locks_position(self) -> bool {
        self.position
    }

    /// 内容是否可编辑（未锁定内容）。
    pub const fn can_edit_content(self) -> bool {
        !self.content
    }

    /// 位置是否可编辑（未锁定位置）。
    pub const fn can_edit_position(self) -> bool {
        !self.position
    }

    /// 设置内容锁定标记（链式构造）。
    pub const fn with_content(mut self, content: bool) -> Self {
        self.content = content;
        self
    }

    /// 设置位置锁定标记（链式构造）。
    pub const fn with_position(mut self, position: bool) -> Self {
        self.position = position;
        self
    }

    /// 合并两个锁定状态（任一来源锁定的粒度都视为锁定，用于祖先组叠加）。
    pub const fn union(self, other: Self) -> Self {
        Self {
            content: self.content || other.content,
            position: self.position || other.position,
        }
    }
}

impl std::ops::BitOr for LayerLock {
    type Output = Self;

    fn bitor(self, rhs: Self) -> Self::Output {
        self.union(rhs)
    }
}
