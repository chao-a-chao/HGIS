//! 合成百万点/面数据集生成器（T0060）。
//!
//! 全部随机量来自确定性种子（SplitMix64），坐标、要素顺序与校验和在相同配置下
//! 逐位一致；生成器既提供内存中的 `Geometry` 列表供基准使用，也可流式写出
//! `points.csv`（`id,x,y`）与 `polygons.ndjson`（GeoJSON Feature 行）供数据层
//! 打开与人工核对。

use std::fmt::Write as _;
use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};

use hgis_geom::{Coord, Geometry, LineString, Point, Polygon};
use serde::{Deserialize, Serialize};

use crate::{BenchError, BenchResult};

/// 默认随机种子（"HGIS" + P0 标记，固定值保证报告可复现）。
pub const DEFAULT_SEED: u64 = 0x4847_4953_5030_0001;
/// 默认点要素数量（100 万）。
pub const DEFAULT_POINT_COUNT: usize = 1_000_000;
/// 默认面要素数量（100 万）。
pub const DEFAULT_POLYGON_COUNT: usize = 1_000_000;
/// 默认单个面外环顶点数（不含闭合重复点）。
pub const DEFAULT_POLYGON_VERTICES: usize = 5;
/// 默认合成范围：1920×1080 世界单位（与 1080p、scale=1 的 LOD 基准一致）。
pub const DEFAULT_EXTENT: [f64; 4] = [0.0, 0.0, 1920.0, 1080.0];
/// 面外环顶点数上限。
pub const MAX_POLYGON_VERTICES: usize = 64;

/// 合成数据集配置（可序列化，写入报告与 `metadata.json`）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SynthConfig {
    /// 随机种子。
    pub seed: u64,
    /// 点要素数量。
    pub point_count: usize,
    /// 面要素数量。
    pub polygon_count: usize,
    /// 单个面外环顶点数（不含闭合重复点，3..=64）。
    pub polygon_vertices: usize,
    /// 合成范围 `[min_x, min_y, max_x, max_y]`（世界单位）。
    pub extent: [f64; 4],
}

impl Default for SynthConfig {
    fn default() -> Self {
        Self {
            seed: DEFAULT_SEED,
            point_count: DEFAULT_POINT_COUNT,
            polygon_count: DEFAULT_POLYGON_COUNT,
            polygon_vertices: DEFAULT_POLYGON_VERTICES,
            extent: DEFAULT_EXTENT,
        }
    }
}

impl SynthConfig {
    /// 校验配置合法性（数量、顶点数、范围）。
    pub fn validate(&self) -> BenchResult<()> {
        if self.polygon_vertices < 3 || self.polygon_vertices > MAX_POLYGON_VERTICES {
            return Err(BenchError::Config(format!(
                "polygon_vertices 必须在 3..={MAX_POLYGON_VERTICES}，实际 {}",
                self.polygon_vertices
            )));
        }
        let [min_x, min_y, max_x, max_y] = self.extent;
        if ![min_x, min_y, max_x, max_y]
            .iter()
            .all(|value| value.is_finite())
        {
            return Err(BenchError::Config("extent 不能包含非有限数值".to_string()));
        }
        if min_x >= max_x || min_y >= max_y {
            return Err(BenchError::Config(format!(
                "extent 必须满足 min < max，实际 [{min_x}, {min_y}, {max_x}, {max_y}]"
            )));
        }
        Ok(())
    }

    /// 宽度。
    pub fn width(&self) -> f64 {
        self.extent[2] - self.extent[0]
    }

    /// 高度。
    pub fn height(&self) -> f64 {
        self.extent[3] - self.extent[1]
    }
}

/// SplitMix64 伪随机数发生器（跨平台、跨版本输出一致）。
#[derive(Debug, Clone)]
struct SplitMix64 {
    state: u64,
}

impl SplitMix64 {
    fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// `[0, 1)` 均匀分布浮点数。
    fn next_f64(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / (1u64 << 53) as f64
    }
}

/// FNV-1a 64 位校验和（对坐标位模式计数，跨平台稳定）。
#[derive(Debug, Clone)]
struct Fnv1a64 {
    hash: u64,
}

impl Fnv1a64 {
    fn new() -> Self {
        Self {
            hash: 0xCBF2_9CE4_8422_2325,
        }
    }

    fn write_bytes(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.hash ^= u64::from(byte);
            self.hash = self.hash.wrapping_mul(0x0000_0100_0000_01B3);
        }
    }

    fn write_u64(&mut self, value: u64) {
        self.write_bytes(&value.to_le_bytes());
    }

    fn write_f64(&mut self, value: f64) {
        self.write_u64(value.to_bits());
    }

    fn finish(&self) -> u64 {
        self.hash
    }
}

/// 数据集摘要（生成后随几何体积一并保留，供报告/转移几何所有权后使用）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SynthManifest {
    /// 生成配置。
    pub config: SynthConfig,
    /// 几何坐标与数量的 FNV-1a 64 校验和（16 位十六进制）。
    pub checksum: String,
    /// 点要素数量。
    pub point_count: usize,
    /// 面要素数量。
    pub polygon_count: usize,
    /// 面外环顶点数（不含闭合重复点）。
    pub polygon_vertices: usize,
    /// 范围 `[min_x, min_y, max_x, max_y]`。
    pub extent: [f64; 4],
    /// 几何数据内存占用估算（字节，含枚举/向量结构开销）。
    pub estimated_bytes: usize,
}

/// 内存中的合成数据集。
#[derive(Debug, Clone)]
pub struct SynthDataset {
    /// 生成配置。
    pub config: SynthConfig,
    /// 点要素（`Geometry::Point`）。
    pub points: Vec<Geometry>,
    /// 面要素（`Geometry::Polygon`，外环闭合）。
    pub polygons: Vec<Geometry>,
    /// 生成时累计的校验和。
    pub checksum: u64,
}

impl SynthDataset {
    /// 按配置确定性生成点/面数据集。
    pub fn generate(config: SynthConfig) -> BenchResult<Self> {
        config.validate()?;
        let mut rng = SplitMix64::new(config.seed);
        let mut hash = Fnv1a64::new();
        hash.write_u64(config.seed);
        hash.write_u64(config.point_count as u64);
        hash.write_u64(config.polygon_count as u64);
        hash.write_u64(config.polygon_vertices as u64);

        let (min_x, min_y) = (config.extent[0], config.extent[1]);
        let (width, height) = (config.width(), config.height());

        let mut points = Vec::with_capacity(config.point_count);
        if config.point_count > 0 {
            let (cols, rows) = grid_shape(config.point_count, width, height);
            let cell_w = width / cols as f64;
            let cell_h = height / rows as f64;
            for index in 0..config.point_count {
                let col = index % cols;
                let row = index / cols;
                // 稳定网格 + 单元格内抖动，避免共线退化并覆盖整个范围。
                let x = min_x + (col as f64 + 0.15 + 0.7 * rng.next_f64()) * cell_w;
                let y = min_y + (row as f64 + 0.15 + 0.7 * rng.next_f64()) * cell_h;
                let x = x.clamp(min_x, config.extent[2]);
                let y = y.clamp(min_y, config.extent[3]);
                hash.write_f64(x);
                hash.write_f64(y);
                points.push(Geometry::Point(Point::new(x, y)));
            }
        }

        let mut polygons = Vec::with_capacity(config.polygon_count);
        if config.polygon_count > 0 {
            let (cols, rows) = grid_shape(config.polygon_count, width, height);
            let cell_w = width / cols as f64;
            let cell_h = height / rows as f64;
            // 星形凸多边形半径限制在半格内，保证相邻网格单元互不重叠。
            let base_radius = cell_w.min(cell_h) * 0.42;
            let step = std::f64::consts::TAU / config.polygon_vertices as f64;
            for index in 0..config.polygon_count {
                let col = index % cols;
                let row = index / cols;
                let center_x = min_x + (col as f64 + 0.5) * cell_w;
                let center_y = min_y + (row as f64 + 0.5) * cell_h;
                let start_angle = rng.next_f64() * std::f64::consts::TAU;
                let mut coords = Vec::with_capacity(config.polygon_vertices + 1);
                for vertex in 0..config.polygon_vertices {
                    let angle = start_angle + vertex as f64 * step;
                    // 半径 0.75..1.0 倍、角度严格递增且间隔 < π，多边形对中心星形可见且简单。
                    let radius = base_radius * (0.75 + 0.25 * rng.next_f64());
                    let x = (center_x + angle.cos() * radius).clamp(min_x, config.extent[2]);
                    let y = (center_y + angle.sin() * radius).clamp(min_y, config.extent[3]);
                    hash.write_f64(x);
                    hash.write_f64(y);
                    coords.push(Coord::new(x, y));
                }
                // 闭合外环：首尾同点。
                if let Some(first) = coords.first().copied() {
                    hash.write_f64(first.x);
                    hash.write_f64(first.y);
                    coords.push(first);
                }
                polygons.push(Geometry::Polygon(Polygon::new(LineString::new(coords))));
            }
        }

        Ok(Self {
            checksum: hash.finish(),
            config,
            points,
            polygons,
        })
    }

    /// 数据集摘要（校验和、数量与内存估算）。
    pub fn manifest(&self) -> SynthManifest {
        SynthManifest {
            config: self.config.clone(),
            checksum: format!("{:016x}", self.checksum),
            point_count: self.points.len(),
            polygon_count: self.polygons.len(),
            polygon_vertices: self.config.polygon_vertices,
            extent: self.config.extent,
            estimated_bytes: estimate_bytes(&self.points, &self.polygons),
        }
    }

    /// 拆出几何列表与摘要（避免基准场景额外克隆百万几何）。
    pub fn into_parts(self) -> (Vec<Geometry>, Vec<Geometry>, SynthManifest) {
        let manifest = self.manifest();
        (self.points, self.polygons, manifest)
    }

    /// 把数据集写出到目录：`points.csv`、`polygons.ndjson` 与 `metadata.json`。
    pub fn write_to_dir(&self, dir: &Path) -> BenchResult<Vec<PathBuf>> {
        fs::create_dir_all(dir).map_err(|source| BenchError::Io {
            path: dir.to_path_buf(),
            source,
        })?;
        let points_path = dir.join("points.csv");
        let polygons_path = dir.join("polygons.ndjson");
        let metadata_path = dir.join("metadata.json");
        self.write_points_csv(&points_path)?;
        self.write_polygons_ndjson(&polygons_path)?;
        let manifest = self.manifest();
        let json = serde_json::to_string_pretty(&manifest)
            .map_err(|error| BenchError::Config(format!("序列化 metadata 失败：{error}")))?;
        fs::write(&metadata_path, json).map_err(|source| BenchError::Io {
            path: metadata_path.clone(),
            source,
        })?;
        Ok(vec![points_path, polygons_path, metadata_path])
    }

    /// 写出点 CSV（表头 `id,x,y`）。
    pub fn write_points_csv(&self, path: &Path) -> BenchResult<()> {
        let file = File::create(path).map_err(|source| BenchError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        let mut writer = BufWriter::new(file);
        writeln!(writer, "id,x,y").map_err(|source| BenchError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        for (index, geometry) in self.points.iter().enumerate() {
            let Geometry::Point(point) = geometry else {
                continue;
            };
            writeln!(writer, "{index},{},{}", point.x(), point.y()).map_err(|source| {
                BenchError::Io {
                    path: path.to_path_buf(),
                    source,
                }
            })?;
        }
        writer.flush().map_err(|source| BenchError::Io {
            path: path.to_path_buf(),
            source,
        })
    }

    /// 写出面 NDJSON（每行一个 GeoJSON Feature，坐标闭合）。
    pub fn write_polygons_ndjson(&self, path: &Path) -> BenchResult<()> {
        let file = File::create(path).map_err(|source| BenchError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        let mut writer = BufWriter::new(file);
        for (index, geometry) in self.polygons.iter().enumerate() {
            let Geometry::Polygon(polygon) = geometry else {
                continue;
            };
            let mut line = String::new();
            write!(
                line,
                "{{\"type\":\"Feature\",\"properties\":{{\"id\":{index}}},\"geometry\":{{\"type\":\"Polygon\",\"coordinates\":[["
            )
            .map_err(|error| BenchError::Config(format!("格式化 NDJSON 失败：{error}")))?;
            for (vertex, coord) in polygon.exterior.coords.iter().enumerate() {
                if vertex > 0 {
                    line.push(',');
                }
                write!(line, "[{},{}]", coord.x, coord.y)
                    .map_err(|error| BenchError::Config(format!("格式化 NDJSON 失败：{error}")))?;
            }
            line.push_str("]]}}");
            line.push('\n');
            writer
                .write_all(line.as_bytes())
                .map_err(|source| BenchError::Io {
                    path: path.to_path_buf(),
                    source,
                })?;
        }
        writer.flush().map_err(|source| BenchError::Io {
            path: path.to_path_buf(),
            source,
        })
    }
}

/// 网格行列数：按给定宽高比尽量铺满，行数为向上取整。
fn grid_shape(count: usize, width: f64, height: f64) -> (usize, usize) {
    let aspect = (width / height).max(0.01);
    let cols = ((count as f64 * aspect).sqrt().ceil() as usize).max(1);
    let rows = count.div_ceil(cols).max(1);
    (cols, rows)
}

/// 几何数据内存占用估算（含枚举标签、点载荷、面外环坐标与向量结构开销）。
pub fn estimate_bytes(points: &[Geometry], polygons: &[Geometry]) -> usize {
    let enum_size = std::mem::size_of::<Geometry>();
    let point_payload = std::mem::size_of::<Point>();
    let polygon_overhead = std::mem::size_of::<Polygon>() + std::mem::size_of::<LineString>();
    let coord_size = std::mem::size_of::<Coord>();

    let points_bytes = points.len() * (enum_size + point_payload);
    let polygons_bytes: usize = polygons
        .iter()
        .map(|geometry| match geometry {
            Geometry::Polygon(polygon) => {
                enum_size + polygon_overhead + polygon.exterior.coords.len() * coord_size
            }
            _ => enum_size,
        })
        .sum();
    points_bytes + polygons_bytes
}

#[cfg(test)]
mod tests {
    use super::*;

    fn small_config() -> SynthConfig {
        SynthConfig {
            seed: 42,
            point_count: 100,
            polygon_count: 40,
            polygon_vertices: 5,
            extent: [0.0, 0.0, 1920.0, 1080.0],
        }
    }

    #[test]
    fn generation_is_deterministic_and_within_extent() {
        let first = SynthDataset::generate(small_config()).expect("生成");
        let second = SynthDataset::generate(small_config()).expect("再次生成");
        assert_eq!(first.checksum, second.checksum);
        assert_eq!(first.points, second.points);
        assert_eq!(first.polygons, second.polygons);
        assert_eq!(first.points.len(), 100);
        assert_eq!(first.polygons.len(), 40);

        for geometry in &first.points {
            let Geometry::Point(point) = geometry else {
                panic!("应为点");
            };
            assert!((0.0..=1920.0).contains(&point.x()));
            assert!((0.0..=1080.0).contains(&point.y()));
        }
        for geometry in &first.polygons {
            let Geometry::Polygon(polygon) = geometry else {
                panic!("应为面");
            };
            assert!(polygon.exterior.is_closed());
            assert_eq!(polygon.exterior.coords.len(), 6);
            assert!(polygon.interiors.is_empty());
            for coord in &polygon.exterior.coords {
                assert!((0.0..=1920.0).contains(&coord.x));
                assert!((0.0..=1080.0).contains(&coord.y));
            }
        }
    }

    #[test]
    fn different_seed_changes_checksum() {
        let mut other = small_config();
        other.seed = 43;
        let a = SynthDataset::generate(small_config()).expect("生成");
        let b = SynthDataset::generate(other).expect("生成");
        assert_ne!(a.checksum, b.checksum);
    }

    #[test]
    fn invalid_config_is_rejected() {
        let mut bad = small_config();
        bad.polygon_vertices = 2;
        assert!(SynthDataset::generate(bad).is_err());

        let mut bad = small_config();
        bad.extent = [10.0, 0.0, 5.0, 1.0];
        assert!(SynthDataset::generate(bad).is_err());

        let mut bad = small_config();
        bad.extent = [0.0, f64::NAN, 10.0, 10.0];
        assert!(SynthDataset::generate(bad).is_err());
    }

    #[test]
    fn manifest_and_files_are_consistent() {
        let dataset = SynthDataset::generate(small_config()).expect("生成");
        let manifest = dataset.manifest();
        assert_eq!(manifest.checksum.len(), 16);
        assert_eq!(manifest.point_count, 100);
        assert_eq!(manifest.polygon_count, 40);
        assert!(manifest.estimated_bytes > 0);

        let dir = std::env::temp_dir().join(format!(
            "hgis-bench-synth-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |duration| duration.as_nanos())
        ));
        let files = dataset.write_to_dir(&dir).expect("写出");
        assert_eq!(files.len(), 3);
        let csv = fs::read_to_string(dir.join("points.csv")).expect("读取 CSV");
        let lines: Vec<&str> = csv.lines().collect();
        assert_eq!(lines.len(), 101);
        assert_eq!(lines[0], "id,x,y");
        assert!(lines[1].starts_with("0,"));
        let ndjson = fs::read_to_string(dir.join("polygons.ndjson")).expect("读取 NDJSON");
        assert_eq!(ndjson.lines().count(), 40);
        let first: serde_json::Value =
            serde_json::from_str(ndjson.lines().next().expect("首行")).expect("JSON");
        assert_eq!(first["geometry"]["type"], "Polygon");
        assert_eq!(first["properties"]["id"], 0);
        let metadata = fs::read_to_string(dir.join("metadata.json")).expect("读取 metadata");
        let parsed: SynthManifest = serde_json::from_str(&metadata).expect("metadata JSON");
        assert_eq!(parsed, manifest);
        let _ = fs::remove_dir_all(&dir);
    }
}
