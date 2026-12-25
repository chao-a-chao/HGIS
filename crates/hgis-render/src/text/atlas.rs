//! 字形 SDF 图集与打包（T0036）：固定容量单页 R8 图集、Shelf 打包、LRU 淘汰与压缩。
//!
//! 「图集不爆」约束：
//! - 图集尺寸固定（默认 `1024×1024`，单通道 1 MiB），不会随字形数量无限增长；
//! - 新字形优先追加到已有 Shelf；放不下时先尝试压缩（不淘汰）→ 再按 LRU 淘汰**本帧未使用**
//!   的字形并重排；若本帧字形全部被固定且仍放不下则返回错误（不破坏正在绘制的字形）；
//! - 每个字形周围保留 `padding` 像素间隔（默认 1px），SDF 外圈本身为远外部（0），
//!   双线性采样不会与相邻字形串色。

use std::collections::HashMap;

use cosmic_text::fontdb;

use hgis_core::{HgisError, Result};

use super::sdf::SdfBitmap;

/// 字形缓存键：字体面 + 字形下标（SDF 与字号无关，同一字形可任意缩放/旋转）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct GlyphKey {
    /// `fontdb` 字体面 ID（由 `cosmic-text` shaping 给出，已含家族/字重/斜体选择）。
    pub font_id: fontdb::ID,
    /// 字形下标（来自 shaping）。
    pub glyph_id: u16,
}

impl GlyphKey {
    /// 构造字形键。
    pub const fn new(font_id: fontdb::ID, glyph_id: u16) -> Self {
        Self { font_id, glyph_id }
    }
}

/// 图集配置。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AtlasConfig {
    /// 图集宽度（像素，16..=8192）。
    pub width: u32,
    /// 图集高度（像素，16..=8192）。
    pub height: u32,
    /// 字形间隔/边距（像素，0..=16）。
    pub padding: u32,
}

impl Default for AtlasConfig {
    fn default() -> Self {
        Self {
            width: 1024,
            height: 1024,
            padding: 1,
        }
    }
}

impl AtlasConfig {
    /// 指定宽高（默认 1px 间隔）。
    pub fn new(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            padding: 1,
        }
    }

    /// 设置间隔/边距（像素）。
    pub fn with_padding(mut self, padding: u32) -> Self {
        self.padding = padding;
        self
    }

    /// 校验配置。
    pub fn validate(&self) -> Result<()> {
        if !(16..=8192).contains(&self.width) || !(16..=8192).contains(&self.height) {
            return Err(HgisError::InvalidInput(format!(
                "图集尺寸无效: {}×{}（需在 16..=8192 内）",
                self.width, self.height
            )));
        }
        if self.padding > 16 || 2 * self.padding >= self.width.min(self.height) {
            return Err(HgisError::InvalidInput(format!(
                "图集间隔无效: {}（需 ≤ 16 且小于图集边长一半）",
                self.padding
            )));
        }
        Ok(())
    }
}

/// 图集内单个字形的条目。
#[derive(Debug, Clone, PartialEq)]
pub struct GlyphSlot {
    /// 字形键。
    pub key: GlyphKey,
    /// 图集内左上角 x（像素）。
    pub x: u32,
    /// 图集内左上角 y（像素）。
    pub y: u32,
    /// SDF 位图宽（像素，含外扩）。
    pub width: u32,
    /// SDF 位图高（像素，含外扩）。
    pub height: u32,
    /// 归一化纹理坐标 `[u0, v0, u1, v1]`。
    pub uv: [f32; 4],
    /// 位图左边缘相对笔尖的 x 偏移（基础字号像素，已含外扩）。
    pub left: i32,
    /// 位图上边缘相对基线的 y 偏移（基础字号像素，向上为正，已含外扩）。
    pub top: i32,
    /// SDF 外扩（基础字号像素）。
    pub spread: f32,
    /// 最近使用序号（LRU）。
    pub last_used: u64,
}

/// 图集统计。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AtlasStats {
    /// 命中次数（`get` 命中）。
    pub hits: u64,
    /// 未命中次数（`get` 未命中）。
    pub misses: u64,
    /// 成功插入次数。
    pub insertions: u64,
    /// LRU 淘汰次数。
    pub evictions: u64,
    /// 压缩/重排次数（含淘汰后的重排）。
    pub repacks: u64,
    /// 当前条目数。
    pub glyphs: usize,
}

/// Shelf 打包的一条横向层。
#[derive(Debug, Clone, Copy)]
struct Shelf {
    y: u32,
    height: u32,
    cursor_x: u32,
}

struct PackResult {
    placements: Vec<(GlyphKey, u32, u32)>,
    shelves: Vec<Shelf>,
    next_shelf_y: u32,
}

/// 字形 SDF 图集（单页固定尺寸，R8 像素）。
pub struct GlyphAtlas {
    config: AtlasConfig,
    data: Vec<u8>,
    entries: HashMap<GlyphKey, GlyphSlot>,
    shelves: Vec<Shelf>,
    next_shelf_y: u32,
    tick: u64,
    pin_tick: Option<u64>,
    version: u64,
    stats: AtlasStats,
}

impl std::fmt::Debug for GlyphAtlas {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GlyphAtlas")
            .field("config", &self.config)
            .field("glyphs", &self.entries.len())
            .field("version", &self.version)
            .finish_non_exhaustive()
    }
}

impl GlyphAtlas {
    /// 按配置新建空图集（像素清零）。
    pub fn new(config: AtlasConfig) -> Result<Self> {
        config.validate()?;
        let data = vec![0u8; config.width as usize * config.height as usize];
        let next_shelf_y = config.padding;
        Ok(Self {
            config,
            data,
            entries: HashMap::new(),
            shelves: Vec::new(),
            next_shelf_y,
            tick: 0,
            pin_tick: None,
            version: 0,
            stats: AtlasStats::default(),
        })
    }

    /// 配置。
    pub fn config(&self) -> &AtlasConfig {
        &self.config
    }

    /// 图集宽度（像素）。
    pub fn width(&self) -> u32 {
        self.config.width
    }

    /// 图集高度（像素）。
    pub fn height(&self) -> u32 {
        self.config.height
    }

    /// 像素数据（`width × height`，R8 行优先，可整张上传 GPU）。
    pub fn pixels(&self) -> &[u8] {
        &self.data
    }

    /// 内容版本号：像素或条目布局变化时递增（用于 GPU 增量同步）。
    pub fn version(&self) -> u64 {
        self.version
    }

    /// 累计统计。
    pub fn stats(&self) -> &AtlasStats {
        &self.stats
    }

    /// 当前条目数。
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// 是否为空图集。
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// 当前字形面积占比（0..=1，不含间隔）。
    pub fn used_ratio(&self) -> f32 {
        let used: u64 = self
            .entries
            .values()
            .map(|slot| u64::from(slot.width) * u64::from(slot.height))
            .sum();
        let total = u64::from(self.config.width) * u64::from(self.config.height);
        if total == 0 {
            0.0
        } else {
            used as f32 / total as f32
        }
    }

    /// 所有条目（只读）。
    pub fn slots(&self) -> impl Iterator<Item = &GlyphSlot> {
        self.entries.values()
    }

    /// 查询条目并标记为最近使用；未命中计入 `misses`。
    pub fn get(&mut self, key: &GlyphKey) -> Option<GlyphSlot> {
        let tick = self.next_tick();
        match self.entries.get_mut(key) {
            Some(slot) => {
                slot.last_used = tick;
                self.stats.hits += 1;
                Some(slot.clone())
            }
            None => {
                self.stats.misses += 1;
                None
            }
        }
    }

    /// 只读查询（不更新 LRU/统计）。
    pub fn peek(&self, key: &GlyphKey) -> Option<&GlyphSlot> {
        self.entries.get(key)
    }

    /// 是否包含指定字形。
    pub fn contains(&self, key: &GlyphKey) -> bool {
        self.entries.contains_key(key)
    }

    /// 标记一帧开始：本帧内查询/插入的字形在帧结束前不会被淘汰（防止同帧字形被挤出）。
    ///
    /// 支持嵌套调用（由 [`super::cache::GlyphCache`] 维护深度）。
    pub fn begin_frame(&mut self) {
        self.tick += 1;
        self.pin_tick = Some(self.tick);
    }

    /// 结束当前帧固定（允许后续帧淘汰本帧字形）。
    pub fn end_frame(&mut self) {
        self.pin_tick = None;
    }

    /// 插入字形 SDF 位图：优先 Shelf 追加；放不下时先压缩、再按 LRU 淘汰本帧未使用字形并重排。
    ///
    /// 字形尺寸（含两侧间隔）超过图集容量，或本帧固定字形占满且无法腾挪时返回 `InvalidInput`。
    pub fn insert(
        &mut self,
        key: GlyphKey,
        sdf: &SdfBitmap,
        left: i32,
        top: i32,
    ) -> Result<GlyphSlot> {
        if sdf.is_empty() {
            return Err(HgisError::InvalidInput(format!(
                "空 SDF 位图不应插入图集: {key:?}"
            )));
        }
        let pad = self.config.padding;
        if sdf.width + 2 * pad > self.config.width || sdf.height + 2 * pad > self.config.height {
            return Err(HgisError::InvalidInput(format!(
                "字形 SDF {}×{} 超过图集容量 {}×{}（间隔 {pad}px）",
                sdf.width, sdf.height, self.config.width, self.config.height
            )));
        }
        // 同键替换：先移除旧条目（像素由新条目覆盖或压缩时清零）。
        if self.entries.remove(&key).is_some() {
            self.stats.glyphs = self.entries.len();
        }

        // 1) 直接追加到 Shelf。
        if let Some((x, y)) = self.allocate_incremental(sdf.width, sdf.height) {
            self.place_bitmap(x, y, sdf);
            let tick = self.next_tick();
            let slot = self.make_slot(key, x, y, sdf, left, top, tick);
            self.entries.insert(key, slot.clone());
            self.version += 1;
            self.stats.insertions += 1;
            self.stats.glyphs = self.entries.len();
            return Ok(slot);
        }

        // 2) 压缩/淘汰后重排，直到容纳新字形。
        loop {
            let mut items: Vec<(GlyphKey, u32, u32)> = self
                .entries
                .iter()
                .map(|(key, slot)| (*key, slot.width, slot.height))
                .collect();
            items.push((key, sdf.width, sdf.height));
            if let Some(packed) = pack_shelves(&items, &self.config) {
                let old = std::mem::take(&mut self.data);
                let mut new_data =
                    vec![0u8; self.config.width as usize * self.config.height as usize];
                let old_width = self.config.width as usize;
                let tick = self.next_tick();
                let mut new_entries = HashMap::with_capacity(self.entries.len() + 1);
                for (placed_key, x, y) in &packed.placements {
                    if *placed_key == key {
                        write_bitmap(&mut new_data, self.config.width, *x, *y, sdf);
                        let slot = self.make_slot(key, *x, *y, sdf, left, top, tick);
                        new_entries.insert(key, slot);
                    } else if let Some(old_slot) = self.entries.get(placed_key) {
                        let mut slot = old_slot.clone();
                        copy_rect(
                            &old,
                            &mut new_data,
                            old_width,
                            old_slot.x,
                            old_slot.y,
                            old_slot.width,
                            old_slot.height,
                            *x,
                            *y,
                        );
                        slot.x = *x;
                        slot.y = *y;
                        slot.uv = uv_rect(*x, *y, slot.width, slot.height, &self.config);
                        new_entries.insert(*placed_key, slot);
                    }
                }
                self.data = new_data;
                self.entries = new_entries;
                self.shelves = packed.shelves;
                self.next_shelf_y = packed.next_shelf_y;
                self.version += 1;
                self.stats.repacks += 1;
                self.stats.insertions += 1;
                self.stats.glyphs = self.entries.len();
                let slot = self.entries.get(&key).cloned().expect("刚插入的字形");
                return Ok(slot);
            }

            // 压缩仍放不下 → 淘汰一个本帧未使用的最久未用字形。
            let victim = self
                .entries
                .iter()
                .filter(|(entry_key, _)| **entry_key != key)
                .filter(|(_, slot)| self.pin_tick.is_none_or(|pin| slot.last_used < pin))
                .min_by_key(|(_, slot)| slot.last_used)
                .map(|(entry_key, _)| *entry_key);
            let Some(victim) = victim else {
                return Err(HgisError::InvalidInput(format!(
                    "字形图集已满：本帧固定字形占用 {} 个，无法容纳 {key:?}（{}×{}）",
                    self.entries.len(),
                    sdf.width,
                    sdf.height
                )));
            };
            self.entries.remove(&victim);
            self.stats.evictions += 1;
            self.stats.glyphs = self.entries.len();
        }
    }

    /// 移除字形并清零其占用区域。
    pub fn remove(&mut self, key: &GlyphKey) -> bool {
        let Some(slot) = self.entries.remove(key) else {
            return false;
        };
        self.zero_rect(slot.x, slot.y, slot.width, slot.height);
        self.version += 1;
        self.stats.glyphs = self.entries.len();
        true
    }

    /// 清空图集（像素清零、条目清空；累计统计保留，`glyphs` 归零）。
    pub fn clear(&mut self) {
        self.entries.clear();
        self.shelves.clear();
        self.data.fill(0);
        self.next_shelf_y = self.config.padding;
        self.version += 1;
        self.stats.glyphs = 0;
    }

    /// 手动按 LRU 淘汰最多 `max_count` 个本帧未使用字形；返回实际淘汰数。
    pub fn evict_lru(&mut self, max_count: usize) -> usize {
        let mut evicted = 0usize;
        while evicted < max_count {
            let victim = self
                .entries
                .iter()
                .filter(|(_, slot)| self.pin_tick.is_none_or(|pin| slot.last_used < pin))
                .min_by_key(|(_, slot)| slot.last_used)
                .map(|(key, _)| *key);
            let Some(victim) = victim else {
                break;
            };
            if self.remove(&victim) {
                self.stats.evictions += 1;
                evicted += 1;
            } else {
                break;
            }
        }
        evicted
    }

    fn next_tick(&mut self) -> u64 {
        self.tick += 1;
        self.tick
    }

    #[allow(clippy::too_many_arguments)]
    fn make_slot(
        &self,
        key: GlyphKey,
        x: u32,
        y: u32,
        sdf: &SdfBitmap,
        left: i32,
        top: i32,
        last_used: u64,
    ) -> GlyphSlot {
        GlyphSlot {
            key,
            x,
            y,
            width: sdf.width,
            height: sdf.height,
            uv: uv_rect(x, y, sdf.width, sdf.height, &self.config),
            left,
            top,
            spread: sdf.spread,
            last_used,
        }
    }

    fn allocate_incremental(&mut self, width: u32, height: u32) -> Option<(u32, u32)> {
        let pad = self.config.padding;
        if width + 2 * pad > self.config.width || height + 2 * pad > self.config.height {
            return None;
        }
        for shelf in &mut self.shelves {
            if shelf.height >= height && shelf.cursor_x + width + pad <= self.config.width {
                let x = shelf.cursor_x;
                shelf.cursor_x = x + width + pad;
                return Some((x, shelf.y));
            }
        }
        let y = self.next_shelf_y;
        if y + height + pad <= self.config.height {
            let x = pad;
            self.shelves.push(Shelf {
                y,
                height,
                cursor_x: x + width + pad,
            });
            self.next_shelf_y = y + height + pad;
            return Some((x, y));
        }
        None
    }

    fn place_bitmap(&mut self, x: u32, y: u32, sdf: &SdfBitmap) {
        write_bitmap(&mut self.data, self.config.width, x, y, sdf);
    }

    fn zero_rect(&mut self, x: u32, y: u32, width: u32, height: u32) {
        let atlas_w = self.config.width as usize;
        for row in 0..height as usize {
            let start = (y as usize + row) * atlas_w + x as usize;
            self.data[start..start + width as usize].fill(0);
        }
    }
}

/// 归一化 UV 矩形 `[u0, v0, u1, v1]`。
fn uv_rect(x: u32, y: u32, width: u32, height: u32, config: &AtlasConfig) -> [f32; 4] {
    let aw = config.width as f32;
    let ah = config.height as f32;
    [
        x as f32 / aw,
        y as f32 / ah,
        (x + width) as f32 / aw,
        (y + height) as f32 / ah,
    ]
}

fn write_bitmap(data: &mut [u8], atlas_width: u32, x: u32, y: u32, sdf: &SdfBitmap) {
    let atlas_w = atlas_width as usize;
    let w = sdf.width as usize;
    let h = sdf.height as usize;
    for row in 0..h {
        let src = &sdf.data[row * w..(row + 1) * w];
        let dst_start = (y as usize + row) * atlas_w + x as usize;
        data[dst_start..dst_start + w].copy_from_slice(src);
    }
}

#[allow(clippy::too_many_arguments)]
fn copy_rect(
    old: &[u8],
    new: &mut [u8],
    old_width: usize,
    old_x: u32,
    old_y: u32,
    width: u32,
    height: u32,
    new_x: u32,
    new_y: u32,
) {
    let w = width as usize;
    let h = height as usize;
    for row in 0..h {
        let src_start = (old_y as usize + row) * old_width + old_x as usize;
        let dst_start = (new_y as usize + row) * old_width + new_x as usize;
        new[dst_start..dst_start + w].copy_from_slice(&old[src_start..src_start + w]);
    }
}

/// Shelf 打包：按高度降序（同高按宽度降序、键升序）放入横向层；放不下返回 `None`。
fn pack_shelves(items: &[(GlyphKey, u32, u32)], config: &AtlasConfig) -> Option<PackResult> {
    let pad = config.padding;
    let mut sorted = items.to_vec();
    sorted.sort_by(|a, b| {
        b.2.cmp(&a.2)
            .then_with(|| b.1.cmp(&a.1))
            .then_with(|| a.0.cmp(&b.0))
    });
    let mut shelves: Vec<Shelf> = Vec::new();
    let mut next_y = pad;
    let mut placements = Vec::with_capacity(sorted.len());
    for (key, width, height) in sorted {
        if width + 2 * pad > config.width || height + 2 * pad > config.height {
            return None;
        }
        let mut placed = None;
        for shelf in &mut shelves {
            if shelf.height >= height && shelf.cursor_x + width + pad <= config.width {
                let x = shelf.cursor_x;
                shelf.cursor_x = x + width + pad;
                placed = Some((x, shelf.y));
                break;
            }
        }
        let (x, y) = match placed {
            Some(position) => position,
            None => {
                if next_y + height + pad > config.height {
                    return None;
                }
                let x = pad;
                let y = next_y;
                shelves.push(Shelf {
                    y,
                    height,
                    cursor_x: x + width + pad,
                });
                next_y = y + height + pad;
                (x, y)
            }
        };
        placements.push((key, x, y));
    }
    Some(PackResult {
        placements,
        shelves,
        next_shelf_y: next_y,
    })
}
