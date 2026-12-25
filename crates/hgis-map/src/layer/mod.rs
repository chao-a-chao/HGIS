//! 地图图层领域模型（T1003，对应 M02-03 图层管理）。
//!
//! 模块划分：
//! - [`scale`]：[`ScaleRange`] 可见比例范围（最小/最大比例分母，含边界与非法范围校验）；
//! - [`lock`]：[`LayerLock`] 锁定粒度（内容 / 位置）；
//! - [`selection`]：[`SelectionMode`] 选择操作模式（新建/添加/移除/交集，T1041 语义）、
//!   [`SelectionDisplayMode`] 选中要素显示模式与 [`FeatureDisplay`] 单要素显示状态；
//! - [`tree`]：[`LayerNode`]（[`GroupLayer`] / [`FeatureLayer`] / [`BasemapLayer`]）与
//!   [`MapLayers`] 图层树（可见性、扁平化顺序、移动/排序、比例切换与序列化）。
//!
//! 顺序约定：所有列表（根列表与组内 `children`）都按**显示顺序自上而下**排列，索引 `0` 是最上层
//! （最后绘制、覆盖其它图层）。[`MapLayers::flatten`] 按此顺序前序遍历返回叶子图层。
//!
//! 比例切换无闪烁：比例变化只通过 [`MapLayers::apply_scale`] 重新计算各节点的
//! `effective_visible` 标记（以及各图层的 `in_scale` 标记），不增删、不重排任何节点；
//! [`MapLayers::visible_at_scale`] 提供不修改模型的纯查询版本，供渲染器直接判断。

pub mod lock;
pub mod scale;
pub mod selection;
pub mod tree;

pub use lock::LayerLock;
pub use scale::ScaleRange;
pub use selection::{FeatureDisplay, FeatureId, SelectionDisplayMode, SelectionMode};
pub use tree::{
    BasemapLayer, FeatureLayer, FlatLayer, GroupLayer, LayerId, LayerKind, LayerNode, MapLayers,
    VisibilityChange,
};

#[cfg(test)]
mod tests;
