//! 静态批量构建 R-tree（Sort-Tile-Recursive 批量装载 + 扁平节点数组）。
//!
//! 结构：
//! - 叶条目（`item_ids` / `item_boxes`）按 STR 排序后连续存放，每 [`node_size`] 个条目组成一个叶节点；
//! - `levels[0]` 为叶节点外包框数组（下标即叶节点号，其子项为叶条目下标区间）；
//! - `levels[k]` 的节点为 `levels[k - 1]` 节点按 `node_size` 分组后的父节点，`levels.last()` 为根层（1 个节点）；
//! - 查询为自顶向下的栈式遍历，与查询框相交的节点才继续深入，叶节点内逐条目精确判交，结果按 id 升序去重返回。
//!
//! 构建复杂度 `O(n log n)`（两次键排序 + 线性分组），只读查询无需分配额外树节点。

use hgis_geom::Extent;

use crate::model::FeatureCollection;

/// 默认节点容量（每个节点最多子项数）。
pub const DEFAULT_NODE_SIZE: usize = 16;

/// 矩形外包框内部表示：`[min_x, min_y, max_x, max_y]`。
pub(crate) type RawBox = [f64; 4];

fn box_of(extent: &Extent) -> RawBox {
    [extent.min_x, extent.min_y, extent.max_x, extent.max_y]
}

fn boxes_intersect(left: &RawBox, right: &RawBox) -> bool {
    left[0] <= right[2] && left[2] >= right[0] && left[1] <= right[3] && left[3] >= right[1]
}

fn union_into(accumulator: &mut RawBox, other: &RawBox) {
    accumulator[0] = accumulator[0].min(other[0]);
    accumulator[1] = accumulator[1].min(other[1]);
    accumulator[2] = accumulator[2].max(other[2]);
    accumulator[3] = accumulator[3].max(other[3]);
}

/// 浮点映射为可按 `u64` 升序比较的键（NaN 视为最大值）。
fn ordered_key(value: f64) -> u64 {
    let value = if value.is_nan() { f64::NAN } else { value };
    let bits = value.to_bits();
    if bits & (1u64 << 63) != 0 {
        !bits
    } else {
        bits | (1u64 << 63)
    }
}

/// 静态 R-tree 空间索引。
#[derive(Debug, Clone, PartialEq)]
pub struct RTree {
    node_size: usize,
    item_ids: Vec<u32>,
    item_boxes: Vec<RawBox>,
    levels: Vec<Vec<RawBox>>,
    extent: Option<Extent>,
}

impl RTree {
    /// 由 `(id, Extent)` 条目批量构建（默认节点容量 [`DEFAULT_NODE_SIZE`]）。
    pub fn build(entries: impl IntoIterator<Item = (u32, Extent)>) -> Self {
        Self::build_with_node_size(entries, DEFAULT_NODE_SIZE)
    }

    /// 由连续 id 的范围数组构建（`id = 下标`）。
    pub fn from_extents(extents: &[Extent]) -> Self {
        Self::build(
            extents
                .iter()
                .enumerate()
                .map(|(index, extent)| (index as u32, *extent)),
        )
    }

    /// 由要素集合的几何外包框构建（跳过空值/空几何，`id = 行号`）。
    pub fn from_geometries(collection: &FeatureCollection) -> Self {
        Self::from_geometries_with_node_size(collection, DEFAULT_NODE_SIZE)
    }

    pub(crate) fn from_geometries_with_node_size(
        collection: &FeatureCollection,
        node_size: usize,
    ) -> Self {
        let geometry = collection.geometry();
        let mut entries = Vec::with_capacity(collection.len());
        for row in 0..collection.len() {
            if let Some(bbox) = geometry.get(row).and_then(|geometry| geometry.bbox()) {
                entries.push((row as u32, bbox));
            }
        }
        Self::build_with_node_size(entries, node_size)
    }

    /// 指定节点容量批量构建（`node_size` 小于 2 时取 2）。
    pub fn build_with_node_size(
        entries: impl IntoIterator<Item = (u32, Extent)>,
        node_size: usize,
    ) -> Self {
        let node_size = node_size.max(2);
        let entries: Vec<(u32, RawBox)> = entries
            .into_iter()
            .map(|(id, extent)| (id, box_of(&extent)))
            .collect();
        Self::build_from_boxes(node_size, entries)
    }

    pub(crate) fn build_from_boxes(node_size: usize, entries: Vec<(u32, RawBox)>) -> Self {
        let node_size = node_size.max(2);
        let count = entries.len();
        if count == 0 {
            return Self {
                node_size,
                item_ids: Vec::new(),
                item_boxes: Vec::new(),
                levels: Vec::new(),
                extent: None,
            };
        }
        // STR 批量装载：按中心点 X 排序 → 切成 ceil(sqrt(叶节点数)) 个竖直切片 → 每个切片内按中心点 Y 排序
        let mut x_keys = Vec::with_capacity(count);
        let mut y_keys = Vec::with_capacity(count);
        for (_, item_box) in &entries {
            x_keys.push(ordered_key((item_box[0] + item_box[2]) * 0.5));
            y_keys.push(ordered_key((item_box[1] + item_box[3]) * 0.5));
        }
        let mut order: Vec<u32> = (0..count as u32).collect();
        order.sort_unstable_by_key(|&index| x_keys[index as usize]);
        let leaf_count = count.div_ceil(node_size);
        let slice_count = (leaf_count as f64).sqrt().ceil() as usize;
        let per_slice = count.div_ceil(slice_count.max(1));
        for slice in order.chunks_mut(per_slice) {
            slice.sort_unstable_by_key(|&index| y_keys[index as usize]);
        }

        let mut item_ids = Vec::with_capacity(count);
        let mut item_boxes = Vec::with_capacity(count);
        let mut leaf_boxes = Vec::with_capacity(leaf_count);
        let mut current: RawBox = [
            f64::INFINITY,
            f64::INFINITY,
            f64::NEG_INFINITY,
            f64::NEG_INFINITY,
        ];
        for (position, &index) in order.iter().enumerate() {
            let (id, item_box) = entries[index as usize];
            item_ids.push(id);
            item_boxes.push(item_box);
            union_into(&mut current, &item_box);
            if (position + 1) % node_size == 0 || position + 1 == count {
                leaf_boxes.push(current);
                current = [
                    f64::INFINITY,
                    f64::INFINITY,
                    f64::NEG_INFINITY,
                    f64::NEG_INFINITY,
                ];
            }
        }

        let mut levels: Vec<Vec<RawBox>> = vec![leaf_boxes];
        loop {
            let previous = levels.last().expect("至少一层");
            if previous.len() <= 1 {
                break;
            }
            let mut parents = Vec::with_capacity(previous.len().div_ceil(node_size));
            for chunk in previous.chunks(node_size) {
                let mut accumulator = chunk[0];
                for sibling in &chunk[1..] {
                    union_into(&mut accumulator, sibling);
                }
                parents.push(accumulator);
            }
            levels.push(parents);
        }
        let root = levels.last().expect("至少一层")[0];
        let extent = Extent::new(root[0], root[1], root[2], root[3]).ok();
        Self {
            node_size,
            item_ids,
            item_boxes,
            levels,
            extent,
        }
    }

    /// 节点容量。
    pub fn node_size(&self) -> usize {
        self.node_size
    }

    /// 被索引的条目数量（不含空几何）。
    pub fn len(&self) -> usize {
        self.item_ids.len()
    }

    /// 是否没有索引任何条目。
    pub fn is_empty(&self) -> bool {
        self.item_ids.is_empty()
    }

    /// 树高度（层数：叶节点层为 1；空树为 0）。
    pub fn height(&self) -> usize {
        self.levels.len()
    }

    /// 总节点数（所有层的内部/叶节点之和，不含条目）。
    pub fn node_count(&self) -> usize {
        self.levels.iter().map(Vec::len).sum()
    }

    /// 全部条目的整体外包框（空树为 `None`）。
    pub fn extent(&self) -> Option<Extent> {
        self.extent
    }

    /// 外包框查询：返回与 `bbox` 相交（含边界接触）的条目 id，按 id 升序。
    pub fn query(&self, bbox: &Extent) -> Vec<u32> {
        let mut result = Vec::new();
        if self.levels.is_empty() || self.item_ids.is_empty() {
            return result;
        }
        let query_box = box_of(bbox);
        let top = self.levels.len() - 1;
        let mut stack: Vec<(usize, usize)> = Vec::with_capacity(self.levels.len() * 2);
        for node in 0..self.levels[top].len() {
            stack.push((top, node));
        }
        while let Some((level, node)) = stack.pop() {
            let node_box = &self.levels[level][node];
            if !boxes_intersect(node_box, &query_box) {
                continue;
            }
            if level == 0 {
                let start = node * self.node_size;
                let end = (start + self.node_size).min(self.item_ids.len());
                for index in start..end {
                    if boxes_intersect(&self.item_boxes[index], &query_box) {
                        result.push(self.item_ids[index]);
                    }
                }
            } else {
                let child_start = node * self.node_size;
                let child_end = (child_start + self.node_size).min(self.levels[level - 1].len());
                for child in child_start..child_end {
                    stack.push((level - 1, child));
                }
            }
        }
        result.sort_unstable();
        result
    }

    /// 条目 id 是否在索引中（线性扫描，供测试/校验使用）。
    pub fn contains_id(&self, id: u32) -> bool {
        self.item_ids.contains(&id)
    }

    pub(crate) fn item_ids(&self) -> &[u32] {
        &self.item_ids
    }

    pub(crate) fn item_boxes(&self) -> &[RawBox] {
        &self.item_boxes
    }

    pub(crate) fn levels(&self) -> &[Vec<RawBox>] {
        &self.levels
    }

    /// 由缓存文件恢复并校验结构一致性。
    pub(crate) fn from_parts(
        node_size: usize,
        item_ids: Vec<u32>,
        item_boxes: Vec<RawBox>,
        levels: Vec<Vec<RawBox>>,
    ) -> Option<Self> {
        if node_size < 2 || item_ids.len() != item_boxes.len() {
            return None;
        }
        if item_ids.is_empty() {
            return Some(Self {
                node_size,
                item_ids,
                item_boxes,
                levels: Vec::new(),
                extent: None,
            });
        }
        if levels.is_empty() {
            return None;
        }
        let mut expected_nodes = item_ids.len().div_ceil(node_size);
        for (index, level) in levels.iter().enumerate() {
            if level.len() != expected_nodes || level.is_empty() {
                return None;
            }
            if index > 0 && level.len() != levels[index - 1].len().div_ceil(node_size) {
                return None;
            }
            expected_nodes = level.len().div_ceil(node_size);
        }
        if levels.last().map(Vec::len) != Some(1) {
            return None;
        }
        let root = levels[levels.len() - 1][0];
        if !root.iter().all(|value| value.is_finite()) {
            return None;
        }
        let extent = Extent::new(root[0], root[1], root[2], root[3]).ok()?;
        Some(Self {
            node_size,
            item_ids,
            item_boxes,
            levels,
            extent: Some(extent),
        })
    }
}
