//! hgis-data 基准：属性表分页/排序、R-tree 构建/查询、GeoTIFF 窗口读取。
//!
//! 运行方式：
//! - 全部：`cargo bench -p hgis-data --bench data_bench`
//! - 快速验证：`cargo bench -p hgis-data --bench data_bench -- --quick`
//! - 仅某组：`cargo bench -p hgis-data --bench data_bench -- data/table`
//! - 汇总全部基准：`cargo xtask bench`（结果写入 `target/bench-results/summary.json`）
//!
//! 所有基准数据均在内存或临时目录内自生成，不依赖外部数据文件；临时 TIFF 在进程结束时删除。
//! 数据构造均在计时区间之外完成；需要“冷路径”的用例在迭代内显式清空缓存。

use std::fs;
use std::hint::black_box;
use std::path::PathBuf;
use std::time::Duration;

use criterion::{BenchmarkId, Criterion, Throughput, criterion_group, criterion_main};
use hgis_data::model::{
    Bitmap, Column, CoordBuffer, CoordDim, FeatureCollection, Float64Array, GeometryArray,
    Int32Array, Int64Array, PointArray, Schema,
};
use hgis_data::model::{Field, FieldType};
use hgis_data::{GeoTiff, RTree, RasterWindow, SortKey, Table, TableQuery};
use hgis_geom::{Extent, GeoArrowType};

// ---------------------------------------------------------------------------
// table：100 万行分页与单列数值排序
// ---------------------------------------------------------------------------

fn performance_table(n: usize) -> Table {
    let schema = Schema::new(
        vec![
            Field::new("id", FieldType::Int64),
            Field::new("bucket", FieldType::Int32),
            Field::new("value", FieldType::Float64),
        ],
        GeoArrowType::Point,
    )
    .expect("Schema");
    let coords = CoordBuffer::new(vec![0.0; n * 2], CoordDim::Xy).expect("坐标缓冲");
    let geometry =
        GeometryArray::Point(PointArray::new(coords, Bitmap::new(n, true)).expect("点数组"));
    let columns = vec![
        Column::Int64(Int64Array::from_values((0..n as i64).collect())),
        Column::Int32(Int32Array::from_values(
            (0..n).map(|index| (index % 100) as i32).collect(),
        )),
        Column::Float64(Float64Array::from_values(
            (0..n)
                .map(|index| (((index * 37) % n) as f64) * 0.25)
                .collect(),
        )),
    ];
    let collection = FeatureCollection::new(schema, geometry, columns).expect("列式集合");
    Table::from_collection(collection)
}

fn bench_table(c: &mut Criterion) {
    const N: usize = 1_000_000;
    let table = performance_table(N);
    assert_eq!(table.len(), N);

    let mut page_group = c.benchmark_group("data/table/page");
    page_group.throughput(Throughput::Elements(50));
    page_group.bench_function("first_page_50", |b| {
        b.iter(|| black_box(table.page(0, 50).expect("首屏分页")));
    });
    page_group.bench_function("deep_page_50", |b| {
        b.iter(|| black_box(table.page(12_345, 50).expect("深分页")));
    });
    page_group.finish();

    let sorted_query = TableQuery::new()
        .with_sort(SortKey::asc("value"))
        .with_page(0)
        .with_page_size(50);

    // 首次排序：每次迭代前清空排序缓存，计时包含排序索引构建
    let mut sort_group = c.benchmark_group("data/table/sort");
    sort_group.throughput(Throughput::Elements(50));
    sort_group.sample_size(10);
    sort_group.measurement_time(Duration::from_secs(3));
    sort_group.bench_function("first_sort_asc_value", |b| {
        b.iter(|| {
            table.clear_sort_cache();
            black_box(table.query(&sorted_query).expect("排序查询"))
        });
    });
    sort_group.finish();

    // 缓存命中：预热一次排序缓存，仅测查询与分页拼装
    let warm = table.query(&sorted_query).expect("预热排序");
    assert_eq!(warm.rows.len(), 50);
    assert_eq!(table.sort_cache_entries(), 1);
    let mut cached_group = c.benchmark_group("data/table/sort");
    cached_group.throughput(Throughput::Elements(50));
    cached_group.bench_function("cached_sort_asc_value", |b| {
        b.iter(|| black_box(table.query(&sorted_query).expect("缓存排序查询")));
    });
    cached_group.finish();
}

// ---------------------------------------------------------------------------
// index：100 万网格条目 R-tree 批量构建与小窗口查询
// ---------------------------------------------------------------------------

fn grid_entries(side: u32) -> Vec<(u32, Extent)> {
    let count = side * side;
    let mut entries = Vec::with_capacity(count as usize);
    for id in 0..count {
        let x = f64::from(id % side);
        let y = f64::from(id / side);
        entries.push((id, Extent::new(x, y, x, y).expect("点范围")));
    }
    entries
}

fn bench_index(c: &mut Criterion) {
    const SIDE: u32 = 1000;
    const N: u32 = SIDE * SIDE;
    let entries = grid_entries(SIDE);

    // 批量构建：每次迭代重新构建 100 万条目的 STR R-tree
    let mut build_group = c.benchmark_group("data/index/rtree_build");
    build_group.throughput(Throughput::Elements(u64::from(N)));
    build_group.sample_size(10);
    build_group.measurement_time(Duration::from_secs(3));
    build_group.bench_function("million_grid", |b| {
        b.iter(|| {
            let tree = RTree::build(entries.iter().copied());
            black_box(tree.len())
        });
    });
    build_group.finish();

    // 查询：树只构建一次，循环查询多个小窗口
    let tree = RTree::build(entries.iter().copied());
    assert_eq!(tree.len(), N as usize);
    let queries: Vec<Extent> = (0..16u32)
        .map(|index| {
            let x0 = f64::from((index * 37) % 980);
            let y0 = f64::from((index * 91) % 980);
            let width = f64::from((index % 4) + 1);
            let height = f64::from((index % 3) + 1);
            Extent::new(x0 + 0.5, y0 + 0.5, x0 + width + 0.5, y0 + height + 0.5).expect("查询范围")
        })
        .collect();

    let mut query_group = c.benchmark_group("data/index/bbox_query");
    for (label, window) in [
        ("4x4_cells", 4u32),
        ("16x16_cells", 16),
        ("64x64_cells", 64),
    ] {
        let boxes: Vec<Extent> = queries
            .iter()
            .enumerate()
            .map(|(index, _)| {
                let base_x = f64::from((index as u32 * 37) % 900);
                let base_y = f64::from((index as u32 * 91) % 900);
                let side = f64::from(window);
                Extent::new(base_x, base_y, base_x + side, base_y + side).expect("查询范围")
            })
            .collect();
        query_group.throughput(Throughput::Elements(boxes.len() as u64));
        query_group.bench_with_input(BenchmarkId::from_parameter(label), &boxes, |b, boxes| {
            b.iter(|| {
                let mut total = 0usize;
                for query in boxes {
                    total += black_box(tree.query(query)).len();
                }
                black_box(total)
            });
        });
    }
    // 单点精确查询（最坏情况剪枝路径之一）
    query_group.bench_function("single_point", |b| {
        b.iter(|| black_box(tree.query(&queries[0]).len()));
    });
    query_group.finish();
}

// ---------------------------------------------------------------------------
// raster：自生成小尺寸 tiled GeoTIFF 上的窗口读取
// ---------------------------------------------------------------------------

const TIFF_WIDTH: u32 = 256;
const TIFF_HEIGHT: u32 = 256;
const TILE_SIZE: u32 = 64;

/// 生成带地理标签（EPSG:32650、1 m 像素）的 256×256 UInt16 瓦片 GeoTIFF。
fn build_tiled_geotiff() -> Vec<u8> {
    let across = TIFF_WIDTH.div_ceil(TILE_SIZE);
    let down = TIFF_HEIGHT.div_ceil(TILE_SIZE);
    let tile_count = (across * down) as usize;

    let mut bytes: Vec<u8> = Vec::new();
    bytes.extend_from_slice(b"II");
    bytes.extend_from_slice(&42u16.to_le_bytes());
    bytes.extend_from_slice(&0u32.to_le_bytes()); // 首 IFD 偏移稍后回填

    let mut tile_offsets: Vec<u32> = Vec::with_capacity(tile_count);
    let mut tile_counts: Vec<u32> = Vec::with_capacity(tile_count);
    let mut tile = vec![0u16; (TILE_SIZE * TILE_SIZE) as usize];
    for ty in 0..down {
        for tx in 0..across {
            for row in 0..TILE_SIZE {
                for col in 0..TILE_SIZE {
                    let x = tx * TILE_SIZE + col;
                    let y = ty * TILE_SIZE + row;
                    tile[(row * TILE_SIZE + col) as usize] = ((y * TIFF_WIDTH + x) % 60_000) as u16;
                }
            }
            let raw: Vec<u8> = tile.iter().flat_map(|value| value.to_le_bytes()).collect();
            tile_offsets.push(bytes.len() as u32);
            tile_counts.push(raw.len() as u32);
            bytes.extend_from_slice(&raw);
        }
    }

    // IFD 条目：(tag, type, count, data)；type 3=SHORT, 4=LONG, 12=DOUBLE
    struct Entry {
        tag: u16,
        ty: u16,
        count: u32,
        data: Vec<u8>,
    }
    fn short_entry(tag: u16, values: &[u16]) -> Entry {
        Entry {
            tag,
            ty: 3,
            count: values.len() as u32,
            data: values
                .iter()
                .flat_map(|value| value.to_le_bytes())
                .collect(),
        }
    }
    fn long_entry(tag: u16, values: &[u32]) -> Entry {
        Entry {
            tag,
            ty: 4,
            count: values.len() as u32,
            data: values
                .iter()
                .flat_map(|value| value.to_le_bytes())
                .collect(),
        }
    }
    fn double_entry(tag: u16, values: &[f64]) -> Entry {
        Entry {
            tag,
            ty: 12,
            count: values.len() as u32,
            data: values
                .iter()
                .flat_map(|value| value.to_le_bytes())
                .collect(),
        }
    }
    let mut geo_keys: Vec<u16> = vec![1, 1, 0, 3];
    for (id, value) in [(1024u16, 1u16), (1025, 1), (3072, 32650)] {
        geo_keys.extend_from_slice(&[id, 0, 1, value]);
    }
    let entries = vec![
        long_entry(256, &[TIFF_WIDTH]),
        long_entry(257, &[TIFF_HEIGHT]),
        short_entry(258, &[16]),
        short_entry(259, &[1]),
        short_entry(262, &[1]),
        short_entry(277, &[1]),
        short_entry(284, &[1]),
        long_entry(322, &[TILE_SIZE]),
        long_entry(323, &[TILE_SIZE]),
        long_entry(324, &tile_offsets),
        long_entry(325, &tile_counts),
        short_entry(339, &[1]),
        double_entry(33550, &[1.0, 1.0, 0.0]),
        double_entry(33922, &[0.0, 0.0, 0.0, 0.0, f64::from(TIFF_HEIGHT), 0.0]),
        short_entry(34735, &geo_keys),
    ];

    let mut ifd_bytes: Vec<u8> = Vec::new();
    ifd_bytes.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    for entry in &entries {
        ifd_bytes.extend_from_slice(&entry.tag.to_le_bytes());
        ifd_bytes.extend_from_slice(&entry.ty.to_le_bytes());
        ifd_bytes.extend_from_slice(&entry.count.to_le_bytes());
        if entry.data.len() <= 4 {
            let mut inline = [0u8; 4];
            inline[..entry.data.len()].copy_from_slice(&entry.data);
            ifd_bytes.extend_from_slice(&inline);
        } else {
            let offset = bytes.len() as u32;
            bytes.extend_from_slice(&entry.data);
            if bytes.len() % 2 == 1 {
                bytes.push(0);
            }
            ifd_bytes.extend_from_slice(&offset.to_le_bytes());
        }
    }
    ifd_bytes.extend_from_slice(&0u32.to_le_bytes()); // 无下一个 IFD
    let ifd_offset = bytes.len() as u32;
    bytes.extend_from_slice(&ifd_bytes);
    bytes[4..8].copy_from_slice(&ifd_offset.to_le_bytes());
    bytes
}

/// 临时 TIFF 文件，Drop 时删除。
struct TempTiff {
    path: PathBuf,
}

impl TempTiff {
    fn new(bytes: &[u8]) -> Self {
        let path = std::env::temp_dir().join(format!(
            "hgis-data-bench-{}-{}.tif",
            std::process::id(),
            bytes.len()
        ));
        fs::write(&path, bytes).expect("写入临时 TIFF");
        Self { path }
    }

    fn path(&self) -> &std::path::Path {
        &self.path
    }
}

impl Drop for TempTiff {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

fn bench_raster(c: &mut Criterion) {
    let file = TempTiff::new(&build_tiled_geotiff());
    let raster = GeoTiff::open(file.path()).expect("打开基准 GeoTIFF");
    assert_eq!((raster.width(), raster.height()), (TIFF_WIDTH, TIFF_HEIGHT));
    let window = RasterWindow::new(40, 40, 96, 96); // 跨 2×2 瓦片
    let full = RasterWindow::new(0, 0, TIFF_WIDTH, TIFF_HEIGHT);

    let mut group = c.benchmark_group("data/raster/window_read");
    group.throughput(Throughput::Elements(1));
    group.bench_function("cold_96x96", |b| {
        b.iter(|| {
            raster.clear_cache();
            black_box(raster.read_window(window).expect("冷路径窗口读取"))
        });
    });
    // 预热缓存后测命中路径
    let warm = raster.read_window(window).expect("预热窗口");
    assert_eq!((warm.width, warm.height), (96, 96));
    group.bench_function("cached_96x96", |b| {
        b.iter(|| black_box(raster.read_window(window).expect("缓存窗口读取")));
    });
    group.bench_function("cold_full_256x256", |b| {
        b.iter(|| {
            raster.clear_cache();
            black_box(raster.read_window(full).expect("全图读取"))
        });
    });
    group.finish();
}

criterion_group!(benches, bench_table, bench_index, bench_raster);
criterion_main!(benches);
