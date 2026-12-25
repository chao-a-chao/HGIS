//! `.hgisindex` 磁盘缓存与 [`SpatialIndex`] 高层封装。
//!
//! 缓存文件（小端）布局：
//! - 8 字节魔数 `HGISIDX1`；
//! - `u16` 版本号（1）、`u16` 标志位（0）；
//! - 源指纹：`u64` 源文件字节数、`u64` 修改时间（Unix 纳秒）、`u64` 头部样本（前 4 KiB）FNV-1a 哈希、
//!   `u64` 要素总数、`u32` 键长度 + 键 UTF-8 字节（用于区分同源不同图层的索引，默认 `default`）；
//! - `u16` 节点容量、`u16` 保留；
//! - 树数据：`u64` 条目数、`u32` 层数、逐层 `u32` 节点数 + 节点外包框（`f64 × 4`）、
//!   叶条目 id（`u32 × 条目数`）、叶条目外包框（`f64 × 4 × 条目数`）；
//! - 末尾 `u64` FNV-1a 校验和（覆盖此前全部字节）。
//!
//! 读取时任何一项校验失败（魔数/版本/校验和/指纹/树结构不一致/长度越界）都返回 `None`，
//! 由调用方重新构建并覆盖缓存。

use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};

use hgis_geom::Extent;

use crate::error::{DataError, Result};
use crate::index::rtree::{DEFAULT_NODE_SIZE, RTree, RawBox};
use crate::model::FeatureCollection;

const CACHE_MAGIC: &[u8; 8] = b"HGISIDX1";
const CACHE_VERSION: u16 = 1;
const HEADER_FIXED_LEN: usize = 8 + 2 + 2 + 8 + 8 + 8 + 8 + 4;
const MAX_LEVELS: usize = 64;

pub(crate) fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// 目录缓存的默认路径：`<源文件>.hgisindex`。
pub fn cache_path_for_source(source: &Path) -> PathBuf {
    let mut name = source.as_os_str().to_os_string();
    name.push(".hgisindex");
    PathBuf::from(name)
}

/// 空间索引缓存指纹（源文件与要素集特征）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexFingerprint {
    source_len: u64,
    source_mtime_nanos: u64,
    source_sample_hash: u64,
    feature_count: u64,
    key: String,
}

impl IndexFingerprint {
    /// 由源文件与要素总数计算指纹：文件长度、修改时间（Unix 纳秒）、前 4 KiB 内容哈希、要素总数与键。
    pub fn for_source(source: &Path, key: impl Into<String>, feature_count: u64) -> Result<Self> {
        let metadata = fs::metadata(source)?;
        let mtime_nanos = metadata
            .modified()
            .ok()
            .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|duration| duration.as_nanos() as u64)
            .unwrap_or(0);
        let mut file = File::open(source)?;
        let mut sample = vec![0u8; 4096];
        let read = file.read(&mut sample)?;
        sample.truncate(read);
        Ok(Self {
            source_len: metadata.len(),
            source_mtime_nanos: mtime_nanos,
            source_sample_hash: fnv1a64(&sample),
            feature_count,
            key: key.into(),
        })
    }

    /// 构造离线指纹（测试或调用方自行计算时使用）。
    pub fn new(
        source_len: u64,
        source_mtime_nanos: u64,
        source_sample_hash: u64,
        feature_count: u64,
        key: impl Into<String>,
    ) -> Self {
        Self {
            source_len,
            source_mtime_nanos,
            source_sample_hash,
            feature_count,
            key: key.into(),
        }
    }

    /// 源文件字节数。
    pub fn source_len(&self) -> u64 {
        self.source_len
    }

    /// 源文件修改时间（Unix 纳秒）。
    pub fn source_mtime_nanos(&self) -> u64 {
        self.source_mtime_nanos
    }

    /// 源文件头部样本哈希。
    pub fn source_sample_hash(&self) -> u64 {
        self.source_sample_hash
    }

    /// 要素总数。
    pub fn feature_count(&self) -> u64 {
        self.feature_count
    }

    /// 索引键（区分同源不同图层）。
    pub fn key(&self) -> &str {
        &self.key
    }
}

/// 空间索引构建与缓存选项。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexOptions {
    cache_enabled: bool,
    cache_path: Option<PathBuf>,
    key: String,
    node_size: usize,
}

impl Default for IndexOptions {
    fn default() -> Self {
        Self::new()
    }
}

impl IndexOptions {
    /// 默认选项：启用 `<源文件>.hgisindex` 缓存、键 `default`、节点容量 [`DEFAULT_NODE_SIZE`]。
    pub fn new() -> Self {
        Self {
            cache_enabled: true,
            cache_path: None,
            key: "default".to_string(),
            node_size: DEFAULT_NODE_SIZE,
        }
    }

    /// 是否启用磁盘缓存。
    pub fn with_cache_enabled(mut self, enabled: bool) -> Self {
        self.cache_enabled = enabled;
        self
    }

    /// 指定缓存文件路径（默认 `<源文件>.hgisindex`）。
    pub fn with_cache_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.cache_path = Some(path.into());
        self
    }

    /// 设置索引键（同源多图层时区分缓存；默认 `default`）。
    pub fn with_key(mut self, key: impl Into<String>) -> Self {
        self.key = key.into();
        self
    }

    /// 设置 R-tree 节点容量（>= 2）。
    pub fn with_node_size(mut self, node_size: usize) -> Self {
        self.node_size = node_size;
        self
    }

    /// 是否启用磁盘缓存。
    pub fn cache_enabled(&self) -> bool {
        self.cache_enabled
    }

    /// 自定义缓存路径。
    pub fn cache_path(&self) -> Option<&Path> {
        self.cache_path.as_deref()
    }

    /// 索引键。
    pub fn key(&self) -> &str {
        &self.key
    }

    /// 节点容量。
    pub fn node_size(&self) -> usize {
        self.node_size
    }
}

/// 解析实际使用的缓存路径（自定义优先，否则 `<源文件>.hgisindex`）。
pub fn index_cache_path(source: &Path, options: &IndexOptions) -> PathBuf {
    options
        .cache_path()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| cache_path_for_source(source))
}

/// 删除指定路径的索引缓存文件；返回是否确实删除了文件。
pub fn remove_index_cache(path: &Path) -> Result<bool> {
    match fs::remove_file(path) {
        Ok(()) => Ok(true),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(DataError::Io(err.to_string())),
    }
}

/// 写入 `.hgisindex` 缓存文件（先写临时文件再原子重命名）。
pub fn write_hgisindex(path: &Path, fingerprint: &IndexFingerprint, tree: &RTree) -> Result<()> {
    let mut buffer: Vec<u8> = Vec::new();
    buffer.extend_from_slice(CACHE_MAGIC);
    buffer.extend_from_slice(&CACHE_VERSION.to_le_bytes());
    buffer.extend_from_slice(&0u16.to_le_bytes());
    buffer.extend_from_slice(&fingerprint.source_len.to_le_bytes());
    buffer.extend_from_slice(&fingerprint.source_mtime_nanos.to_le_bytes());
    buffer.extend_from_slice(&fingerprint.source_sample_hash.to_le_bytes());
    buffer.extend_from_slice(&fingerprint.feature_count.to_le_bytes());
    let key_bytes = fingerprint.key.as_bytes();
    let key_len = u32::try_from(key_bytes.len())
        .map_err(|_| DataError::InvalidRequest("索引键过长".to_string()))?;
    buffer.extend_from_slice(&key_len.to_le_bytes());
    buffer.extend_from_slice(key_bytes);
    buffer.extend_from_slice(
        &u16::try_from(tree.node_size())
            .unwrap_or(u16::MAX)
            .to_le_bytes(),
    );
    buffer.extend_from_slice(&0u16.to_le_bytes());

    buffer.extend_from_slice(&(tree.len() as u64).to_le_bytes());
    buffer.extend_from_slice(&(tree.levels().len() as u32).to_le_bytes());
    for level in tree.levels() {
        buffer.extend_from_slice(&(level.len() as u32).to_le_bytes());
        for node_box in level {
            for value in node_box {
                buffer.extend_from_slice(&value.to_le_bytes());
            }
        }
    }
    for id in tree.item_ids() {
        buffer.extend_from_slice(&id.to_le_bytes());
    }
    for item_box in tree.item_boxes() {
        for value in item_box {
            buffer.extend_from_slice(&value.to_le_bytes());
        }
    }
    let checksum = fnv1a64(&buffer);
    buffer.extend_from_slice(&checksum.to_le_bytes());

    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| DataError::InvalidRequest("索引缓存路径无效".to_string()))?;
    let temp_path = path.with_file_name(format!(".{file_name}.tmp"));
    fs::write(&temp_path, &buffer)?;
    fs::rename(&temp_path, path)?;
    Ok(())
}

/// 读取并校验 `.hgisindex` 缓存；任何不一致返回 `None`。
pub fn read_hgisindex(path: &Path, fingerprint: &IndexFingerprint) -> Option<RTree> {
    let bytes = fs::read(path).ok()?;
    parse_hgisindex(&bytes, fingerprint)
}

fn parse_hgisindex(bytes: &[u8], fingerprint: &IndexFingerprint) -> Option<RTree> {
    if bytes.len() < HEADER_FIXED_LEN + 8 {
        return None;
    }
    let payload = &bytes[..bytes.len() - 8];
    let stored_checksum = u64::from_le_bytes(bytes[bytes.len() - 8..].try_into().ok()?);
    if fnv1a64(payload) != stored_checksum {
        return None;
    }
    if &payload[0..8] != CACHE_MAGIC {
        return None;
    }
    let mut cursor = Cursor::new(payload, 8);
    let version = cursor.u16()?;
    if version != CACHE_VERSION {
        return None;
    }
    let _flags = cursor.u16()?;
    let source_len = cursor.u64()?;
    let mtime_nanos = cursor.u64()?;
    let sample_hash = cursor.u64()?;
    let feature_count = cursor.u64()?;
    let key_len = cursor.u32()? as usize;
    let key_bytes = cursor.take(key_len)?;
    let key = std::str::from_utf8(key_bytes).ok()?;
    if source_len != fingerprint.source_len
        || mtime_nanos != fingerprint.source_mtime_nanos
        || sample_hash != fingerprint.source_sample_hash
        || feature_count != fingerprint.feature_count
        || key != fingerprint.key
    {
        return None;
    }
    let node_size = cursor.u16()? as usize;
    let _reserved = cursor.u16()?;

    let item_count = cursor.u64()?;
    let remaining = payload.len().saturating_sub(cursor.position());
    if item_count > (remaining as u64) / 4 {
        return None;
    }
    let item_count = item_count as usize;
    let level_count = cursor.u32()? as usize;
    if level_count > MAX_LEVELS {
        return None;
    }
    let mut levels = Vec::with_capacity(level_count);
    for _ in 0..level_count {
        let node_count = cursor.u32()? as usize;
        let remaining = payload.len().saturating_sub(cursor.position());
        if node_count > remaining / 32 {
            return None;
        }
        let mut level = Vec::with_capacity(node_count);
        for _ in 0..node_count {
            let node_box = cursor.raw_box()?;
            if !node_box.iter().all(|value| value.is_finite()) {
                return None;
            }
            level.push(node_box);
        }
        levels.push(level);
    }
    let mut item_ids = Vec::with_capacity(item_count);
    for _ in 0..item_count {
        item_ids.push(cursor.u32()?);
    }
    let mut item_boxes = Vec::with_capacity(item_count);
    for _ in 0..item_count {
        let item_box = cursor.raw_box()?;
        if !item_box.iter().all(|value| value.is_finite()) {
            return None;
        }
        item_boxes.push(item_box);
    }
    if cursor.position() != payload.len() {
        return None;
    }
    RTree::from_parts(node_size, item_ids, item_boxes, levels)
}

struct Cursor<'a> {
    bytes: &'a [u8],
    position: usize,
}

impl<'a> Cursor<'a> {
    fn new(bytes: &'a [u8], position: usize) -> Self {
        Self { bytes, position }
    }

    fn position(&self) -> usize {
        self.position
    }

    fn take(&mut self, len: usize) -> Option<&'a [u8]> {
        let end = self.position.checked_add(len)?;
        let slice = self.bytes.get(self.position..end)?;
        self.position = end;
        Some(slice)
    }

    fn u16(&mut self) -> Option<u16> {
        let slice = self.take(2)?;
        Some(u16::from_le_bytes([slice[0], slice[1]]))
    }

    fn u32(&mut self) -> Option<u32> {
        let slice = self.take(4)?;
        Some(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
    }

    fn u64(&mut self) -> Option<u64> {
        let slice = self.take(8)?;
        Some(u64::from_le_bytes([
            slice[0], slice[1], slice[2], slice[3], slice[4], slice[5], slice[6], slice[7],
        ]))
    }

    fn f64(&mut self) -> Option<f64> {
        let slice = self.take(8)?;
        Some(f64::from_le_bytes([
            slice[0], slice[1], slice[2], slice[3], slice[4], slice[5], slice[6], slice[7],
        ]))
    }

    fn raw_box(&mut self) -> Option<RawBox> {
        Some([self.f64()?, self.f64()?, self.f64()?, self.f64()?])
    }
}

/// 空间索引（R-tree + 可选磁盘缓存状态）。
#[derive(Debug, Clone)]
pub struct SpatialIndex {
    source: Option<PathBuf>,
    tree: RTree,
    from_cache: bool,
    cache_path: Option<PathBuf>,
    fingerprint: Option<IndexFingerprint>,
}

impl SpatialIndex {
    /// 纯内存构建（默认节点容量）。
    pub fn from_collection(collection: &FeatureCollection) -> Self {
        Self {
            source: None,
            tree: RTree::from_geometries(collection),
            from_cache: false,
            cache_path: None,
            fingerprint: None,
        }
    }

    /// 包装已有 R-tree（纯内存）。
    pub fn from_rtree(tree: RTree) -> Self {
        Self {
            source: None,
            tree,
            from_cache: false,
            cache_path: None,
            fingerprint: None,
        }
    }

    /// 打开或构建空间索引：
    /// 1. 由源文件与要素集合计算指纹；
    /// 2. 启用缓存且缓存存在且指纹/结构/校验和全部匹配时直接复用（`from_cache = true`）；
    /// 3. 否则由要素集合批量构建 R-tree，并在启用缓存时写入 `.hgisindex`。
    pub fn open_or_build(
        collection: &FeatureCollection,
        source: impl AsRef<Path>,
        options: &IndexOptions,
    ) -> Result<Self> {
        let source = source.as_ref();
        let fingerprint =
            IndexFingerprint::for_source(source, options.key(), collection.len() as u64)?;
        let mut cache_path = None;
        if options.cache_enabled() {
            let path = index_cache_path(source, options);
            if path.exists() {
                if let Some(tree) = read_hgisindex(&path, &fingerprint) {
                    return Ok(Self {
                        source: Some(source.to_path_buf()),
                        tree,
                        from_cache: true,
                        cache_path: Some(path),
                        fingerprint: Some(fingerprint),
                    });
                }
            }
            cache_path = Some(path);
        }
        let tree = RTree::from_geometries_with_node_size(collection, options.node_size());
        if let Some(path) = &cache_path {
            write_hgisindex(path, &fingerprint, &tree)?;
        }
        Ok(Self {
            source: Some(source.to_path_buf()),
            tree,
            from_cache: false,
            cache_path,
            fingerprint: Some(fingerprint),
        })
    }

    /// 删除源文件对应的默认缓存（`<源文件>.hgisindex`）；返回是否删除。
    pub fn invalidate_cache(source: &Path) -> Result<bool> {
        remove_index_cache(&cache_path_for_source(source))
    }

    /// R-tree 引用。
    pub fn tree(&self) -> &RTree {
        &self.tree
    }

    /// 是否来自已有缓存（未重新构建）。
    pub fn from_cache(&self) -> bool {
        self.from_cache
    }

    /// 缓存文件路径（未启用缓存时为 `None`）。
    pub fn cache_path(&self) -> Option<&Path> {
        self.cache_path.as_deref()
    }

    /// 构建时使用的指纹。
    pub fn fingerprint(&self) -> Option<&IndexFingerprint> {
        self.fingerprint.as_ref()
    }

    /// 源文件路径。
    pub fn source(&self) -> Option<&Path> {
        self.source.as_deref()
    }

    /// 索引条目数量。
    pub fn len(&self) -> usize {
        self.tree.len()
    }

    /// 是否没有索引任何条目。
    pub fn is_empty(&self) -> bool {
        self.tree.is_empty()
    }

    /// 外包框查询（按 id 升序返回相交条目）。
    pub fn query(&self, bbox: &Extent) -> Vec<u32> {
        self.tree.query(bbox)
    }
}
