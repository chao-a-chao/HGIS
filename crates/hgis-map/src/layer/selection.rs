//! 选择语义（T1003 与 T1041 对齐）：选择操作模式与选中要素显示模式。
//!
//! - [`SelectionMode`]：新建 / 添加 / 移除 / 交集，描述一次选择命中如何与已有选择集合并；
//! - [`SelectionDisplayMode`]：图层如何显示选中与未选中要素（高亮 / 仅显示选中 / 隐藏选中）；
//! - [`FeatureDisplay`]：单个要素最终显示状态。
//!
//! 选择集用 `BTreeSet` 表示，天然按要素 ID 升序去重，结果确定、可直接比较。

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

/// 要素标识（图层内唯一）。
pub type FeatureId = u64;

/// 选择操作模式（T1041 语义）：[`apply`](SelectionMode::apply) 把命中集合合并进已有选择集。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SelectionMode {
    /// 新建：用新的命中集合替换已有选择。
    #[default]
    New,
    /// 添加：已有选择并上命中集合。
    Add,
    /// 移除：从已有选择中减去命中集合。
    Remove,
    /// 交集：只保留同时被命中与已选中的要素。
    Intersect,
}

impl SelectionMode {
    /// 按本模式把 `hits`（本次命中要素）合并到 `current`（已有选择），返回新的选择集。
    pub fn apply(
        self,
        current: &BTreeSet<FeatureId>,
        hits: &BTreeSet<FeatureId>,
    ) -> BTreeSet<FeatureId> {
        match self {
            Self::New => hits.clone(),
            Self::Add => current.union(hits).copied().collect(),
            Self::Remove => current.difference(hits).copied().collect(),
            Self::Intersect => current.intersection(hits).copied().collect(),
        }
    }

    /// 原地应用选择模式（结果与 [`apply`](SelectionMode::apply) 一致）。
    pub fn apply_into(self, current: &mut BTreeSet<FeatureId>, hits: &BTreeSet<FeatureId>) {
        let next = self.apply(current, hits);
        *current = next;
    }
}

/// 选中要素显示模式：控制图层内选中/未选中要素的显示方式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SelectionDisplayMode {
    /// 高亮：选中要素高亮，未选中要素正常显示（默认）。
    #[default]
    Highlight,
    /// 仅显示选中：未选中要素隐藏。
    OnlySelected,
    /// 隐藏选中：选中要素隐藏，未选中要素正常显示。
    Hidden,
}

/// 单个要素的显示状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FeatureDisplay {
    /// 正常绘制。
    Normal,
    /// 高亮绘制。
    Highlighted,
    /// 不绘制。
    Hidden,
}

impl SelectionDisplayMode {
    /// 根据要素是否选中计算其显示状态（不考虑图层自身/祖先可见性）。
    pub const fn feature_display(self, selected: bool) -> FeatureDisplay {
        match (self, selected) {
            (Self::Highlight, true) | (Self::OnlySelected, true) => FeatureDisplay::Highlighted,
            (Self::Highlight, false) | (Self::Hidden, false) => FeatureDisplay::Normal,
            (Self::OnlySelected, false) | (Self::Hidden, true) => FeatureDisplay::Hidden,
        }
    }
}
