//! LRU 内存瓦片缓存与 `.hgislod` 磁盘缓存。
//!
//! - [`TileLru`]：按字节计费的 LRU（`O(1)` 访问/插入/淘汰，哈希表 + 侵入式索引），超预算淘汰最久未用；
//! - [`DiskCache`]：二进制瓦片文件（魔数 `HGSLOD01` + 版本 + 指纹 + 几何 + FNV-1a 校验和），
//!   读时校验魔数/版本/校验和/指纹/结构，任何不一致视为损坏；支持目录字节配额与 LRU 淘汰。

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use hgis_core::{HgisError, Result};
use hgis_geom::{Coord, LineString, Polygon};

use crate::lod::quadtree::QuadKey;
use crate::lod::tile::{TileData, TileError, TileFingerprint, TileGeometry};
use crate::scene::LayerId;

/// 内存瓦片缓存键：图层 + 瓦片键（不同图层可拥有同一瓦片键的不同几何，互不覆盖）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TileKey {
    /// 图层 ID。
    pub layer_id: LayerId,
    /// 四叉树瓦片键。
    pub key: QuadKey,
}

impl TileKey {
    /// 构造缓存键。
    pub fn new(layer_id: LayerId, key: QuadKey) -> Self {
        Self { layer_id, key }
    }
}

/// 内存瓦片缓存条目（几何 + 估算字节数）。
#[derive(Debug, Clone)]
pub struct CachedTile {
    /// 缓存键（图层 + 瓦片键）。
    pub key: TileKey,
    /// 瓦片几何与统计。
    pub data: TileData,
    /// 估算字节数（LRU 计费）。
    pub bytes: usize,
}

#[derive(Debug)]
struct LruNode {
    key: TileKey,
    data: Arc<TileData>,
    bytes: usize,
    prev: Option<usize>,
    next: Option<usize>,
}

/// 按字节计费的 LRU 瓦片缓存（双向链表 + 索引表）。
///
/// `get` 命中会把条目移到表头（最近使用）；`insert` 超预算时从表尾淘汰最久未用条目，
/// 单条超过预算时拒绝插入（不缓存）。
#[derive(Debug)]
pub struct TileLru {
    budget: usize,
    used: usize,
    map: HashMap<TileKey, usize>,
    nodes: Vec<Option<LruNode>>,
    free: Vec<usize>,
    head: Option<usize>,
    tail: Option<usize>,
    hits: u64,
    misses: u64,
    evictions: u64,
}

impl TileLru {
    /// 创建预算为 `budget_bytes` 的 LRU 缓存。
    pub fn new(budget_bytes: usize) -> Self {
        Self {
            budget: budget_bytes,
            used: 0,
            map: HashMap::new(),
            nodes: Vec::new(),
            free: Vec::new(),
            head: None,
            tail: None,
            hits: 0,
            misses: 0,
            evictions: 0,
        }
    }

    /// 字节预算。
    pub fn budget(&self) -> usize {
        self.budget
    }

    /// 当前占用字节。
    pub fn used_bytes(&self) -> usize {
        self.used
    }

    /// 当前条目数。
    pub fn len(&self) -> usize {
        self.map.len()
    }

    /// 是否为空。
    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    /// 命中次数。
    pub fn hits(&self) -> u64 {
        self.hits
    }

    /// 未命中次数。
    pub fn misses(&self) -> u64 {
        self.misses
    }

    /// 淘汰次数。
    pub fn evictions(&self) -> u64 {
        self.evictions
    }

    /// 是否包含某瓦片。
    pub fn contains(&self, key: TileKey) -> bool {
        self.map.contains_key(&key)
    }

    /// 读取瓦片（命中则移到最近使用）。
    pub fn get(&mut self, key: TileKey) -> Option<Arc<TileData>> {
        let Some(&index) = self.map.get(&key) else {
            self.misses += 1;
            return None;
        };
        self.hits += 1;
        self.move_to_front(index);
        self.nodes[index]
            .as_ref()
            .map(|node| Arc::clone(&node.data))
    }

    /// 插入或替换瓦片（按 `bytes` 计费；`bytes > budget` 时拒绝插入并返回 false）。
    pub fn insert(&mut self, key: TileKey, data: TileData, bytes: usize) -> bool {
        if bytes > self.budget {
            return false;
        }
        if let Some(&index) = self.map.get(&key) {
            // 已存在：替换数据、调整计费并移到表头
            let old_bytes = self.nodes[index].as_ref().map_or(0, |node| node.bytes);
            self.used = self.used - old_bytes + bytes;
            if let Some(node) = self.nodes[index].as_mut() {
                node.data = Arc::new(data);
                node.bytes = bytes;
            }
            self.move_to_front(index);
        } else {
            let slot = match self.free.pop() {
                Some(index) => {
                    self.nodes[index] = Some(LruNode {
                        key,
                        data: Arc::new(data),
                        bytes,
                        prev: None,
                        next: self.head,
                    });
                    index
                }
                None => {
                    let index = self.nodes.len();
                    self.nodes.push(Some(LruNode {
                        key,
                        data: Arc::new(data),
                        bytes,
                        prev: None,
                        next: self.head,
                    }));
                    index
                }
            };
            if let Some(head) = self.head {
                if let Some(node) = self.nodes[head].as_mut() {
                    node.prev = Some(slot);
                }
            } else {
                self.tail = Some(slot);
            }
            self.head = Some(slot);
            self.map.insert(key, slot);
            self.used += bytes;
        }
        self.evict_to_budget();
        true
    }

    /// 移除某瓦片（存在返回 true）。
    pub fn remove(&mut self, key: TileKey) -> bool {
        let Some(index) = self.map.remove(&key) else {
            return false;
        };
        self.unlink(index);
        if let Some(node) = self.nodes[index].take() {
            self.used -= node.bytes;
        }
        self.free.push(index);
        true
    }

    /// 清空全部条目。
    pub fn clear(&mut self) {
        self.map.clear();
        self.nodes.clear();
        self.free.clear();
        self.used = 0;
        self.head = None;
        self.tail = None;
    }

    /// 当前条目键（按最近使用从新到旧）。
    pub fn keys_mru(&self) -> Vec<TileKey> {
        let mut keys = Vec::with_capacity(self.map.len());
        let mut cursor = self.head;
        while let Some(index) = cursor {
            if let Some(node) = self.nodes[index].as_ref() {
                keys.push(node.key);
                cursor = node.next;
            } else {
                break;
            }
        }
        keys
    }

    fn move_to_front(&mut self, index: usize) {
        if self.head == Some(index) {
            return;
        }
        self.unlink(index);
        let head = self.head;
        if let Some(node) = self.nodes[index].as_mut() {
            node.prev = None;
            node.next = head;
        }
        if let Some(head) = head {
            if let Some(node) = self.nodes[head].as_mut() {
                node.prev = Some(index);
            }
        } else {
            self.tail = Some(index);
        }
        self.head = Some(index);
    }

    fn unlink(&mut self, index: usize) {
        let Some(node) = self.nodes[index].as_mut() else {
            return;
        };
        let prev = node.prev.take();
        let next = node.next.take();
        match prev {
            Some(prev) => {
                if let Some(node) = self.nodes[prev].as_mut() {
                    node.next = next;
                }
            }
            None => self.head = next,
        }
        match next {
            Some(next) => {
                if let Some(node) = self.nodes[next].as_mut() {
                    node.prev = prev;
                }
            }
            None => self.tail = prev,
        }
    }

    fn evict_to_budget(&mut self) {
        while self.used > self.budget {
            let Some(tail) = self.tail else {
                break;
            };
            self.unlink(tail);
            let Some(node) = self.nodes[tail].take() else {
                break;
            };
            self.map.remove(&node.key);
            self.used -= node.bytes;
            self.free.push(tail);
            self.evictions += 1;
        }
    }
}

/// 磁盘缓存配置。
#[derive(Debug, Clone)]
pub struct DiskCacheConfig {
    /// 缓存目录。
    pub dir: PathBuf,
    /// 目录字节配额（0 表示不限制）。
    pub quota_bytes: u64,
}

impl DiskCacheConfig {
    /// 以缓存目录与配额创建配置。
    pub fn new(dir: impl Into<PathBuf>, quota_bytes: u64) -> Self {
        Self {
            dir: dir.into(),
            quota_bytes,
        }
    }
}

/// 磁盘缓存统计。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DiskCacheStats {
    /// 写入次数。
    pub writes: u64,
    /// 读取命中次数。
    pub hits: u64,
    /// 读取未命中次数。
    pub misses: u64,
    /// 读取到损坏文件次数。
    pub corrupt: u64,
    /// 因配额淘汰的文件数。
    pub evicted: u64,
}

/// `.hgislod` 磁盘缓存（按指纹 + 瓦片键命名；读取校验魔数/版本/校验和/指纹/结构）。
#[derive(Debug)]
pub struct DiskCache {
    config: DiskCacheConfig,
    stats: Mutex<DiskCacheStats>,
    writes: AtomicU64,
}

impl DiskCache {
    /// 创建磁盘缓存（目录不存在时在首次写入时创建）。
    pub fn new(config: DiskCacheConfig) -> Result<Self> {
        if config.dir.exists() && !config.dir.is_dir() {
            return Err(HgisError::InvalidInput(format!(
                "磁盘缓存路径不是目录: {}",
                config.dir.display()
            )));
        }
        Ok(Self {
            config,
            stats: Mutex::new(DiskCacheStats::default()),
            writes: AtomicU64::new(0),
        })
    }

    /// 缓存目录。
    pub fn dir(&self) -> &Path {
        &self.config.dir
    }

    /// 缓存统计。
    pub fn stats(&self) -> DiskCacheStats {
        let mut stats = *self.stats.lock().expect("磁盘缓存统计锁");
        stats.writes = self.writes.load(Ordering::SeqCst);
        stats
    }

    /// 某瓦片的缓存文件路径：`<dir>/<source_hash>-<digest>.hgislod`。
    pub fn path_for(&self, fingerprint: &TileFingerprint, key: QuadKey) -> PathBuf {
        let source_hash = fnv1a64(fingerprint.source.as_bytes());
        self.config.dir.join(format!(
            "{source_hash:016x}-{:016x}.hgislod",
            fingerprint.digest(key)
        ))
    }

    /// 写入瓦片（原子替换：写临时文件后 rename）。
    pub fn write(
        &self,
        fingerprint: &TileFingerprint,
        key: QuadKey,
        data: &TileData,
    ) -> Result<()> {
        fs::create_dir_all(&self.config.dir)?;
        let bytes = encode_tile(fingerprint, key, data);
        let path = self.path_for(fingerprint, key);
        let tmp = path.with_extension("tmp");
        {
            let mut file = File::create(&tmp)?;
            file.write_all(&bytes)?;
            file.sync_all().ok();
        }
        fs::rename(&tmp, &path)?;
        self.writes.fetch_add(1, Ordering::SeqCst);
        self.enforce_quota(&path);
        Ok(())
    }

    /// 读取瓦片：不存在返回 `NotFound`；损坏返回 `Corrupt`（同时计入统计）。
    pub fn read(
        &self,
        fingerprint: &TileFingerprint,
        key: QuadKey,
    ) -> std::result::Result<TileData, TileError> {
        let path = self.path_for(fingerprint, key);
        let bytes = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                self.stats.lock().expect("统计锁").misses += 1;
                return Err(TileError::NotFound);
            }
            Err(err) => {
                self.stats.lock().expect("统计锁").misses += 1;
                return Err(TileError::Corrupt(format!("读取失败: {err}")));
            }
        };
        match decode_tile(&bytes, fingerprint, key) {
            Ok(data) => {
                let mut stats = self.stats.lock().expect("统计锁");
                stats.hits += 1;
                drop(stats);
                // 更新访问时间（LRU 依据）
                if let Ok(file) = fs::OpenOptions::new().write(true).open(&path) {
                    let _ = file.set_modified(std::time::SystemTime::now());
                }
                Ok(data)
            }
            Err(reason) => {
                self.stats.lock().expect("统计锁").corrupt += 1;
                Err(TileError::Corrupt(reason))
            }
        }
    }

    /// 读取或构建：命中返回缓存瓦片（`from_disk=true`），否则构建并写入。
    pub fn get_or_build(
        &self,
        fingerprint: &TileFingerprint,
        key: QuadKey,
        build: impl FnOnce() -> TileData,
    ) -> Result<(TileData, bool)> {
        if let Ok(data) = self.read(fingerprint, key) {
            return Ok((data, true));
        }
        let data = build();
        self.write(fingerprint, key, &data)?;
        Ok((data, false))
    }

    /// 清除目录内全部 `.hgislod` 文件（返回删除数量）。
    pub fn clear(&self) -> Result<usize> {
        let mut removed = 0;
        if !self.config.dir.exists() {
            return Ok(0);
        }
        for entry in fs::read_dir(&self.config.dir)? {
            let entry = entry?;
            if entry.path().extension().and_then(|ext| ext.to_str()) == Some("hgislod")
                && fs::remove_file(entry.path()).is_ok()
            {
                removed += 1;
            }
        }
        Ok(removed)
    }

    /// 当前目录内 `.hgislod` 文件总字节与数量。
    pub fn usage(&self) -> (u64, usize) {
        let mut bytes = 0u64;
        let mut count = 0usize;
        let Ok(entries) = fs::read_dir(&self.config.dir) else {
            return (0, 0);
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|ext| ext.to_str()) != Some("hgislod") {
                continue;
            }
            if let Ok(meta) = entry.metadata() {
                bytes += meta.len();
                count += 1;
            }
        }
        (bytes, count)
    }

    /// 配额淘汰：总字节超过配额时按修改时间从旧到新删除（保留刚写入的 `keep`）。
    fn enforce_quota(&self, keep: &Path) {
        let quota = self.config.quota_bytes;
        if quota == 0 {
            return;
        }
        let (mut bytes, _) = self.usage();
        if bytes <= quota {
            return;
        }
        let mut files: Vec<(PathBuf, std::time::SystemTime, u64)> = Vec::new();
        let Ok(entries) = fs::read_dir(&self.config.dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|ext| ext.to_str()) != Some("hgislod") {
                continue;
            }
            if let Ok(meta) = entry.metadata() {
                let modified = meta.modified().unwrap_or(std::time::UNIX_EPOCH);
                files.push((path, modified, meta.len()));
            }
        }
        files.sort_by_key(|(_, modified, _)| *modified);
        for (path, _, len) in files {
            if bytes <= quota {
                break;
            }
            if path == keep {
                continue;
            }
            if fs::remove_file(&path).is_ok() {
                bytes = bytes.saturating_sub(len);
                self.stats.lock().expect("统计锁").evicted += 1;
            }
        }
    }
}

fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &byte in bytes {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

fn push_u32(buffer: &mut Vec<u8>, value: u32) {
    buffer.extend_from_slice(&value.to_le_bytes());
}

fn push_f64(buffer: &mut Vec<u8>, value: f64) {
    buffer.extend_from_slice(&value.to_bits().to_le_bytes());
}

fn push_coords(buffer: &mut Vec<u8>, coords: &[Coord]) {
    push_u32(buffer, coords.len() as u32);
    for coord in coords {
        push_f64(buffer, coord.x);
        push_f64(buffer, coord.y);
    }
}

/// 编码瓦片：头部（魔数/版本/指纹/键）+ 几何（点/线/面）+ FNV-1a 校验和（尾 8 字节）。
pub fn encode_tile(fingerprint: &TileFingerprint, key: QuadKey, data: &TileData) -> Vec<u8> {
    let mut buffer = Vec::with_capacity(256 + data.geometry.num_coords() * 16);
    buffer.extend_from_slice(&crate::lod::CACHE_MAGIC);
    buffer.extend_from_slice(&crate::lod::CACHE_VERSION.to_le_bytes());
    let source = fingerprint.source.as_bytes();
    push_u32(&mut buffer, source.len() as u32);
    buffer.extend_from_slice(source);
    buffer.extend_from_slice(&fingerprint.data_version.to_le_bytes());
    let extent = fingerprint.root.extent();
    for value in [
        extent.min_x,
        extent.min_y,
        extent.max_x,
        extent.max_y,
        fingerprint.root.tile_size(),
        fingerprint.simplify_tolerance,
    ] {
        push_f64(&mut buffer, value);
    }
    push_u32(&mut buffer, key.level);
    push_u32(&mut buffer, key.x);
    push_u32(&mut buffer, key.y);
    let stats = &data.stats;
    push_u32(&mut buffer, stats.input as u32);
    push_u32(&mut buffer, stats.selected as u32);
    push_u32(&mut buffer, stats.dropped as u32);
    push_u32(&mut buffer, stats.coords_before as u32);
    push_u32(&mut buffer, stats.coords_after as u32);
    push_u32(&mut buffer, stats.parts as u32);

    let geometry = &data.geometry;
    push_u32(&mut buffer, geometry.points.len() as u32);
    for point in &geometry.points {
        push_f64(&mut buffer, point.coord.x);
        push_f64(&mut buffer, point.coord.y);
    }
    push_u32(&mut buffer, geometry.lines.len() as u32);
    for line in &geometry.lines {
        push_coords(&mut buffer, &line.coords);
    }
    push_u32(&mut buffer, geometry.polygons.len() as u32);
    for polygon in &geometry.polygons {
        push_coords(&mut buffer, &polygon.exterior.coords);
        push_u32(&mut buffer, polygon.interiors.len() as u32);
        for ring in &polygon.interiors {
            push_coords(&mut buffer, &ring.coords);
        }
    }
    let checksum = fnv1a64(&buffer);
    buffer.extend_from_slice(&checksum.to_le_bytes());
    buffer
}

struct Reader<'a> {
    bytes: &'a [u8],
    position: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, len: usize) -> std::result::Result<&'a [u8], TileError> {
        let end = self
            .position
            .checked_add(len)
            .ok_or_else(|| TileError::Corrupt("长度溢出".to_string()))?;
        if end > self.bytes.len() {
            return Err(TileError::Corrupt("数据截断".to_string()));
        }
        let slice = &self.bytes[self.position..end];
        self.position = end;
        Ok(slice)
    }

    fn u16(&mut self) -> std::result::Result<u16, TileError> {
        Ok(u16::from_le_bytes(
            self.take(2)?.try_into().expect("2 字节"),
        ))
    }

    fn u32(&mut self) -> std::result::Result<u32, TileError> {
        Ok(u32::from_le_bytes(
            self.take(4)?.try_into().expect("4 字节"),
        ))
    }

    fn u64(&mut self) -> std::result::Result<u64, TileError> {
        Ok(u64::from_le_bytes(
            self.take(8)?.try_into().expect("8 字节"),
        ))
    }

    fn f64(&mut self) -> std::result::Result<f64, TileError> {
        Ok(f64::from_bits(self.u64()?))
    }

    fn count(&mut self, item_bytes: usize) -> std::result::Result<usize, TileError> {
        let count = self.u32()? as usize;
        let remaining = self.bytes.len().saturating_sub(self.position);
        if count.saturating_mul(item_bytes) > remaining {
            return Err(TileError::Corrupt(format!("条目数量异常: {count}")));
        }
        Ok(count)
    }
}

fn decode_coords(reader: &mut Reader<'_>) -> std::result::Result<Vec<Coord>, TileError> {
    let count = reader.count(16)?;
    let mut coords = Vec::with_capacity(count);
    for _ in 0..count {
        let x = reader.f64()?;
        let y = reader.f64()?;
        if !x.is_finite() || !y.is_finite() {
            return Err(TileError::Corrupt("坐标非有限".to_string()));
        }
        coords.push(Coord::new(x, y));
    }
    Ok(coords)
}

/// 解码并校验瓦片（魔数/版本/校验和/指纹/键/结构）。
pub fn decode_tile(
    bytes: &[u8],
    fingerprint: &TileFingerprint,
    key: QuadKey,
) -> std::result::Result<TileData, String> {
    if bytes.len() < crate::lod::CACHE_MAGIC.len() + 2 + 8 {
        return Err("文件过短".to_string());
    }
    let payload = &bytes[..bytes.len() - 8];
    let checksum = u64::from_le_bytes(bytes[bytes.len() - 8..].try_into().expect("8 字节"));
    if fnv1a64(payload) != checksum {
        return Err("校验和不匹配".to_string());
    }
    let mut reader = Reader {
        bytes: payload,
        position: 0,
    };
    let magic = reader.take(8).map_err(|_| "读取魔数失败".to_string())?;
    if magic != crate::lod::CACHE_MAGIC {
        return Err("魔数不匹配".to_string());
    }
    let version = reader.u16().map_err(|_| "读取版本失败".to_string())?;
    if version != crate::lod::CACHE_VERSION {
        return Err(format!("版本不支持: {version}"));
    }
    let source_len = reader.u32().map_err(|_| "读取源标识失败".to_string())? as usize;
    let source = reader
        .take(source_len)
        .map_err(|_| "源标识截断".to_string())?;
    if source != fingerprint.source.as_bytes() {
        return Err("源标识不匹配".to_string());
    }
    let data_version = reader.u64().map_err(|_| "读取数据版本失败".to_string())?;
    if data_version != fingerprint.data_version {
        return Err("数据版本不匹配".to_string());
    }
    let mut values = [0.0f64; 6];
    for value in &mut values {
        *value = reader.f64().map_err(|_| "读取范围失败".to_string())?;
    }
    let extent = fingerprint.root.extent();
    let expected = [
        extent.min_x,
        extent.min_y,
        extent.max_x,
        extent.max_y,
        fingerprint.root.tile_size(),
        fingerprint.simplify_tolerance,
    ];
    for (actual, expected) in values.iter().zip(expected) {
        if actual.to_bits() != expected.to_bits() {
            return Err("根范围/简化参数不匹配".to_string());
        }
    }
    let level = reader.u32().map_err(|_| "读取键失败".to_string())?;
    let x = reader.u32().map_err(|_| "读取键失败".to_string())?;
    let y = reader.u32().map_err(|_| "读取键失败".to_string())?;
    if (level, x, y) != (key.level, key.x, key.y) {
        return Err("瓦片键不匹配".to_string());
    }
    let stats = crate::lod::tile::TileBuildStats {
        input: reader.u32().map_err(|_| "读取统计失败".to_string())? as usize,
        selected: reader.u32().map_err(|_| "读取统计失败".to_string())? as usize,
        dropped: reader.u32().map_err(|_| "读取统计失败".to_string())? as usize,
        coords_before: reader.u32().map_err(|_| "读取统计失败".to_string())? as usize,
        coords_after: reader.u32().map_err(|_| "读取统计失败".to_string())? as usize,
        parts: reader.u32().map_err(|_| "读取统计失败".to_string())? as usize,
    };
    let point_count = reader.count(16).map_err(|err| err.to_string())?;
    let mut points = Vec::with_capacity(point_count);
    for _ in 0..point_count {
        let px = reader.f64().map_err(|_| "读取点失败".to_string())?;
        let py = reader.f64().map_err(|_| "读取点失败".to_string())?;
        if !px.is_finite() || !py.is_finite() {
            return Err("点坐标非有限".to_string());
        }
        points.push(hgis_geom::Point::new(px, py));
    }
    let line_count = reader.count(4).map_err(|err| err.to_string())?;
    let mut lines = Vec::with_capacity(line_count);
    for _ in 0..line_count {
        let coords = decode_coords(&mut reader).map_err(|err| err.to_string())?;
        lines.push(LineString::new(coords));
    }
    let polygon_count = reader.count(8).map_err(|err| err.to_string())?;
    let mut polygons = Vec::with_capacity(polygon_count);
    for _ in 0..polygon_count {
        let exterior = decode_coords(&mut reader).map_err(|err| err.to_string())?;
        let hole_count = reader.count(4).map_err(|err| err.to_string())?;
        let mut interiors = Vec::with_capacity(hole_count);
        for _ in 0..hole_count {
            let ring = decode_coords(&mut reader).map_err(|err| err.to_string())?;
            interiors.push(LineString::new(ring));
        }
        polygons.push(Polygon::with_interiors(
            LineString::new(exterior),
            interiors,
        ));
    }
    if reader.position != payload.len() {
        return Err("尾部存在多余数据".to_string());
    }
    Ok(TileData {
        geometry: TileGeometry {
            points,
            lines,
            polygons,
        },
        stats,
    })
}
