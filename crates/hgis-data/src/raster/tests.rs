use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use hgis_geom::Extent;
use tiff::encoder::compression::{CompressionAlgorithm, Deflate, Lzw};

use crate::error::DataError;
use crate::raster::overview::{cache_path_for, fnv1a64};
use crate::raster::range::{ByteRangeSource, FileRangeSource, HttpRangeSource, RangeReader};
use crate::raster::{
    ChunkKind, GeoTiff, GeoTransform, OverviewOptions, RasterData, RasterDataType, RasterTile,
    RasterWindow, Resampling,
};

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let path =
            std::env::temp_dir().join(format!("hgis-raster-{tag}-{}-{nanos}", std::process::id()));
        fs::create_dir_all(&path).expect("创建临时目录");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

// ---------------------------------------------------------------------------
// 测试用最小 TIFF 构造器（小端、支持未压缩/Deflate/LZW、条带/瓦片/平面/多 IFD/任意标签）
// ---------------------------------------------------------------------------

const COMPRESSION_NONE: u16 = 1;
const COMPRESSION_LZW: u16 = 5;
const COMPRESSION_DEFLATE: u16 = 8;

/// 用 `tiff` 编码器自带的压缩实现压缩单个块（不引入额外依赖）。
fn compress_chunk(compression: u16, raw: &[u8]) -> Vec<u8> {
    match compression {
        COMPRESSION_NONE => raw.to_vec(),
        COMPRESSION_DEFLATE => {
            let mut compressed = Vec::new();
            Deflate::default()
                .write_to(&mut compressed, raw)
                .expect("Deflate 压缩测试块");
            compressed
        }
        COMPRESSION_LZW => {
            let mut compressed = Vec::new();
            Lzw.write_to(&mut compressed, raw).expect("LZW 压缩测试块");
            compressed
        }
        other => panic!("不支持的测试压缩方式: {other}"),
    }
}

/// 读取首个 IFD 中指定 SHORT 标签的值（用于断言压缩标签确实写入）。
fn first_ifd_short_tag(bytes: &[u8], tag: u16) -> Option<u16> {
    let ifd_offset = u32::from_le_bytes(bytes.get(4..8)?.try_into().ok()?) as usize;
    let count =
        u16::from_le_bytes(bytes.get(ifd_offset..ifd_offset + 2)?.try_into().ok()?) as usize;
    for index in 0..count {
        let entry = ifd_offset + 2 + index * 12;
        let entry_tag = u16::from_le_bytes(bytes.get(entry..entry + 2)?.try_into().ok()?);
        if entry_tag == tag {
            let ty = u16::from_le_bytes(bytes.get(entry + 2..entry + 4)?.try_into().ok()?);
            if ty == 3 {
                return Some(u16::from_le_bytes(
                    bytes.get(entry + 8..entry + 10)?.try_into().ok()?,
                ));
            }
            return None;
        }
    }
    None
}

#[derive(Clone)]
enum TagValue {
    Short(Vec<u16>),
    Double(Vec<f64>),
    Ascii(String),
}

#[derive(Clone)]
struct TestIfd {
    width: u32,
    height: u32,
    bands: u16,
    data_type: RasterDataType,
    values: Vec<f64>,
    tiled: Option<(u32, u32)>,
    rows_per_strip: u32,
    compression: u16,
    planar: bool,
    new_subfile_type: u32,
    sample_format_override: Option<u16>,
    extra_tags: Vec<(u16, TagValue)>,
}

impl TestIfd {
    fn strips(
        width: u32,
        height: u32,
        bands: u16,
        data_type: RasterDataType,
        values: Vec<f64>,
        rows_per_strip: u32,
    ) -> Self {
        Self {
            width,
            height,
            bands,
            data_type,
            values,
            tiled: None,
            rows_per_strip,
            compression: COMPRESSION_NONE,
            planar: false,
            new_subfile_type: 0,
            sample_format_override: None,
            extra_tags: Vec::new(),
        }
    }

    fn tiles(
        width: u32,
        height: u32,
        bands: u16,
        data_type: RasterDataType,
        values: Vec<f64>,
        tile_width: u32,
        tile_height: u32,
    ) -> Self {
        Self {
            tiled: Some((tile_width, tile_height)),
            rows_per_strip: height.max(1),
            ..Self::strips(width, height, bands, data_type, values, height.max(1))
        }
    }

    fn planar(mut self) -> Self {
        self.planar = true;
        self
    }

    /// 设置 TIFF Compression 标签（1 未压缩 / 5 LZW / 8 Deflate），写入块时按同一方式压缩。
    fn compression(mut self, compression: u16) -> Self {
        self.compression = compression;
        self
    }

    fn new_subfile_type(mut self, value: u32) -> Self {
        self.new_subfile_type = value;
        self
    }

    fn sample_format(mut self, format: u16) -> Self {
        self.sample_format_override = Some(format);
        self
    }

    fn tags(mut self, tags: Vec<(u16, TagValue)>) -> Self {
        self.extra_tags = tags;
        self
    }
}

struct RawEntry {
    tag: u16,
    ty: u16,
    count: u32,
    data: Vec<u8>,
}

impl RawEntry {
    fn new(tag: u16, ty: u16, count: u32, data: Vec<u8>) -> Self {
        Self {
            tag,
            ty,
            count,
            data,
        }
    }

    fn short(tag: u16, values: &[u16]) -> Self {
        let mut data = Vec::with_capacity(values.len() * 2);
        for value in values {
            data.extend_from_slice(&value.to_le_bytes());
        }
        Self::new(tag, 3, values.len() as u32, data)
    }

    fn long(tag: u16, values: &[u32]) -> Self {
        let mut data = Vec::with_capacity(values.len() * 4);
        for value in values {
            data.extend_from_slice(&value.to_le_bytes());
        }
        Self::new(tag, 4, values.len() as u32, data)
    }

    fn double(tag: u16, values: &[f64]) -> Self {
        let mut data = Vec::with_capacity(values.len() * 8);
        for value in values {
            data.extend_from_slice(&value.to_le_bytes());
        }
        Self::new(tag, 12, values.len() as u32, data)
    }

    fn ascii(tag: u16, text: &str) -> Self {
        let mut data = text.as_bytes().to_vec();
        data.push(0);
        Self::new(tag, 2, data.len() as u32, data)
    }

    fn from_tag_value(tag: u16, value: &TagValue) -> Self {
        match value {
            TagValue::Short(values) => Self::short(tag, values),
            TagValue::Double(values) => Self::double(tag, values),
            TagValue::Ascii(text) => Self::ascii(tag, text),
        }
    }
}

fn sample_format_of(data_type: RasterDataType) -> u16 {
    match data_type {
        RasterDataType::UInt8 | RasterDataType::UInt16 | RasterDataType::UInt32 => 1,
        RasterDataType::Int8 | RasterDataType::Int16 | RasterDataType::Int32 => 2,
        RasterDataType::Float32 | RasterDataType::Float64 => 3,
    }
}

fn build_tiff(ifds: &[TestIfd]) -> Vec<u8> {
    let mut bytes: Vec<u8> = Vec::new();
    bytes.extend_from_slice(b"II");
    bytes.extend_from_slice(&42u16.to_le_bytes());
    bytes.extend_from_slice(&0u32.to_le_bytes());
    let mut prev_next_ptr: Option<usize> = Some(4);

    for ifd in ifds {
        let bands = ifd.bands as usize;
        let bit_depth = (ifd.data_type.bytes_per_sample() * 8) as u16;
        let sample_format = ifd
            .sample_format_override
            .unwrap_or_else(|| sample_format_of(ifd.data_type));
        let mut chunk_offsets: Vec<u32> = Vec::new();
        let mut chunk_counts: Vec<u32> = Vec::new();
        let planes = if ifd.planar { bands } else { 1 };

        match ifd.tiled {
            Some((tile_w, tile_h)) => {
                let across = ifd.width.div_ceil(tile_w);
                let down = ifd.height.div_ceil(tile_h);
                for plane in 0..planes {
                    for ty in 0..down {
                        for tx in 0..across {
                            let tile_samples = if ifd.planar {
                                (tile_w * tile_h) as usize
                            } else {
                                (tile_w * tile_h) as usize * bands
                            };
                            let mut tile_values = vec![0.0f64; tile_samples];
                            for row in 0..tile_h {
                                let y = ty * tile_h + row;
                                if y >= ifd.height {
                                    break;
                                }
                                for col in 0..tile_w {
                                    let x = tx * tile_w + col;
                                    if x >= ifd.width {
                                        break;
                                    }
                                    let pixel =
                                        (y as usize * ifd.width as usize + x as usize) * bands;
                                    let dst =
                                        (row as usize * tile_w as usize + col as usize) * bands;
                                    if ifd.planar {
                                        tile_values
                                            [row as usize * tile_w as usize + col as usize] =
                                            ifd.values[pixel + plane];
                                    } else {
                                        tile_values[dst..dst + bands]
                                            .copy_from_slice(&ifd.values[pixel..pixel + bands]);
                                    }
                                }
                            }
                            let raw = compress_chunk(
                                ifd.compression,
                                &RasterData::from_f64_values(ifd.data_type, &tile_values)
                                    .to_le_bytes(),
                            );
                            chunk_offsets.push(bytes.len() as u32);
                            chunk_counts.push(raw.len() as u32);
                            bytes.extend_from_slice(&raw);
                        }
                    }
                }
            }
            None => {
                let rows_per_strip = ifd.rows_per_strip.max(1);
                let strips_per_plane = ifd.height.div_ceil(rows_per_strip);
                for plane in 0..planes {
                    for strip in 0..strips_per_plane {
                        let y0 = strip * rows_per_strip;
                        let rows = (ifd.height - y0).min(rows_per_strip) as usize;
                        let mut strip_values = if ifd.planar {
                            vec![0.0f64; rows * ifd.width as usize]
                        } else {
                            vec![0.0f64; rows * ifd.width as usize * bands]
                        };
                        for row in 0..rows {
                            for x in 0..ifd.width {
                                let src =
                                    ((y0 as usize + row) * ifd.width as usize + x as usize) * bands;
                                if ifd.planar {
                                    strip_values[row * ifd.width as usize + x as usize] =
                                        ifd.values[src + plane];
                                } else {
                                    let dst = (row * ifd.width as usize + x as usize) * bands;
                                    strip_values[dst..dst + bands]
                                        .copy_from_slice(&ifd.values[src..src + bands]);
                                }
                            }
                        }
                        let raw = compress_chunk(
                            ifd.compression,
                            &RasterData::from_f64_values(ifd.data_type, &strip_values)
                                .to_le_bytes(),
                        );
                        chunk_offsets.push(bytes.len() as u32);
                        chunk_counts.push(raw.len() as u32);
                        bytes.extend_from_slice(&raw);
                    }
                }
            }
        }

        let bits: Vec<u16> = vec![bit_depth; bands];
        let formats: Vec<u16> = vec![sample_format; bands];
        let photometric: u16 = if bands >= 3 { 2 } else { 1 };
        let mut entries: Vec<RawEntry> = vec![
            RawEntry::long(256, &[ifd.width]),
            RawEntry::long(257, &[ifd.height]),
            RawEntry::short(258, &bits),
            RawEntry::short(259, &[ifd.compression]),
            RawEntry::short(262, &[photometric]),
            RawEntry::short(277, &[ifd.bands]),
            RawEntry::short(284, &[if ifd.planar { 2 } else { 1 }]),
            RawEntry::short(339, &formats),
        ];
        if ifd.new_subfile_type != 0 {
            entries.push(RawEntry::long(254, &[ifd.new_subfile_type]));
        }
        if ifd.tiled.is_some() {
            let (tile_w, tile_h) = ifd.tiled.unwrap_or((1, 1));
            entries.push(RawEntry::long(322, &[tile_w]));
            entries.push(RawEntry::long(323, &[tile_h]));
            entries.push(RawEntry::long(324, &chunk_offsets));
            entries.push(RawEntry::long(325, &chunk_counts));
        } else {
            entries.push(RawEntry::long(273, &chunk_offsets));
            entries.push(RawEntry::long(278, &[ifd.rows_per_strip.max(1)]));
            entries.push(RawEntry::long(279, &chunk_counts));
        }
        for (tag, value) in &ifd.extra_tags {
            entries.push(RawEntry::from_tag_value(*tag, value));
        }
        entries.sort_by_key(|entry| entry.tag);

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
        ifd_bytes.extend_from_slice(&0u32.to_le_bytes());
        let ifd_offset = bytes.len() as u32;
        bytes.extend_from_slice(&ifd_bytes);
        if let Some(pointer) = prev_next_ptr {
            bytes[pointer..pointer + 4].copy_from_slice(&ifd_offset.to_le_bytes());
        }
        prev_next_ptr = Some(ifd_offset as usize + 2 + 12 * entries.len());
    }
    bytes
}

fn pixel_scale(scale_x: f64, scale_y: f64) -> (u16, TagValue) {
    (33550, TagValue::Double(vec![scale_x, scale_y, 0.0]))
}

fn tiepoint(i: f64, j: f64, x: f64, y: f64) -> (u16, TagValue) {
    (33922, TagValue::Double(vec![i, j, 0.0, x, y, 0.0]))
}

fn geokeys(keys: &[(u16, u16)]) -> (u16, TagValue) {
    let mut values = vec![1u16, 1, 0, keys.len() as u16];
    for (id, value) in keys {
        values.extend_from_slice(&[*id, 0, 1, *value]);
    }
    (34735, TagValue::Short(values))
}

fn nodata_tag(text: &str) -> (u16, TagValue) {
    (42113, TagValue::Ascii(text.to_string()))
}

fn geo_tags(origin_x: f64, origin_y: f64, pixel: f64, keys: &[(u16, u16)]) -> Vec<(u16, TagValue)> {
    vec![
        pixel_scale(pixel, pixel),
        tiepoint(0.0, 0.0, origin_x, origin_y),
        geokeys(keys),
    ]
}

fn image_values(width: u32, height: u32, bands: u16, f: impl Fn(u32, u32, u16) -> f64) -> Vec<f64> {
    let mut values = Vec::with_capacity(width as usize * height as usize * bands as usize);
    for y in 0..height {
        for x in 0..width {
            for band in 0..bands {
                values.push(f(x, y, band));
            }
        }
    }
    values
}

fn write_file(dir: &TempDir, name: &str, bytes: &[u8]) -> PathBuf {
    let path = dir.path().join(name);
    fs::write(&path, bytes).expect("写入测试文件");
    path
}

fn tile_values(tile: &RasterTile) -> Vec<f64> {
    tile.data.to_f64_vec()
}

fn approx(left: f64, right: f64) -> bool {
    (left - right).abs() <= 1e-9
}

// ---------------------------------------------------------------------------
// 地理变换
// ---------------------------------------------------------------------------

#[test]
fn geotransform_math_and_extent() {
    let transform = GeoTransform::north_up(100.0, 200.0, 10.0, 5.0);
    assert!(transform.is_north_up());
    assert_eq!(transform.to_gdal(), [100.0, 10.0, 0.0, 200.0, 0.0, -5.0]);
    assert_eq!(GeoTransform::from_gdal(transform.to_gdal()), transform);
    assert_eq!(transform.resolution(), (10.0, 5.0));

    assert_eq!(transform.pixel_to_world(0.0, 0.0), (100.0, 200.0));
    assert_eq!(transform.pixel_to_world(4.0, 3.0), (140.0, 185.0));
    let (col, row) = transform.world_to_pixel(140.0, 185.0).expect("可逆");
    assert!(approx(col, 4.0) && approx(row, 3.0));

    let extent = transform.extent(4, 3).expect("范围");
    assert_eq!(extent.to_array(), [100.0, 185.0, 140.0, 200.0]);
    assert!(transform.extent(0, 3).is_none());

    let skewed = GeoTransform::new(10.0, 20.0, 2.0, -3.0, 0.5, 0.25);
    let (x, y) = skewed.pixel_to_world(7.0, 5.0);
    let (back_col, back_row) = skewed.world_to_pixel(x, y).expect("斜切可逆");
    assert!(approx(back_col, 7.0) && approx(back_row, 5.0));
    assert!(!skewed.is_north_up());

    let degenerate = GeoTransform::new(0.0, 0.0, 0.0, -1.0, 0.0, 0.0);
    assert!(degenerate.world_to_pixel(1.0, 1.0).is_none());
    assert_eq!(
        GeoTransform::default().to_gdal(),
        [0.0, 1.0, 0.0, 0.0, 0.0, -1.0]
    );
}

// ---------------------------------------------------------------------------
// GeoTIFF 标签、NoData、多波段
// ---------------------------------------------------------------------------

#[test]
fn geotiff_tags_crs_nodata_and_multiband() {
    let dir = TempDir::new("tags");
    let values = image_values(4, 3, 3, |x, y, band| {
        if x == 3 && y == 2 {
            -9999.0
        } else {
            (y * 10 + x) as f64 + band as f64 * 100.0
        }
    });
    let ifd = TestIfd::strips(4, 3, 3, RasterDataType::Int16, values, 2).tags({
        let mut tags = geo_tags(100.0, 200.0, 10.0, &[(1024, 1), (1025, 1), (3072, 32650)]);
        tags.push(nodata_tag("-9999"));
        tags
    });
    let path = write_file(&dir, "tags.tif", &build_tiff(&[ifd]));

    let raster = GeoTiff::open(&path).expect("打开 GeoTIFF");
    assert_eq!(raster.width(), 4);
    assert_eq!(raster.height(), 3);
    assert_eq!(raster.bands(), 3);
    assert_eq!(raster.data_type(), RasterDataType::Int16);
    assert_eq!(raster.crs(), Some("EPSG:32650"));
    assert_eq!(raster.epsg(), Some(32650));
    assert_eq!(raster.nodata(), Some(-9999.0));
    assert_eq!(
        raster.extent().expect("范围").to_array(),
        [100.0, 170.0, 140.0, 200.0]
    );
    assert!(!raster.has_overviews());
    assert_eq!(raster.tile_size(), (4, 2));
    let layout = raster.chunk_layout();
    assert_eq!(layout.chunks_across, 1);
    assert_eq!(layout.chunks_down, 2);
    assert_eq!(layout.chunk_count(), 2);

    let tile = raster
        .read_window(RasterWindow::new(0, 0, 4, 3))
        .expect("读取全图");
    assert_eq!((tile.width, tile.height, tile.bands), (4, 3, 3));
    assert_eq!(tile.value(0, 1, 1), Some(11.0));
    assert_eq!(tile.value(2, 1, 1), Some(211.0));
    assert!(!tile.is_nodata(0, 1, 1));
    assert!(tile.is_nodata(1, 3, 2));
    assert_eq!(tile.masked_value(1, 3, 2), None);
    assert_eq!(tile.masked_value(1, 2, 2), Some(122.0));

    // 跨条带的部分窗口
    let partial = raster
        .read_window(RasterWindow::new(1, 1, 2, 2))
        .expect("部分窗口");
    assert_eq!((partial.width, partial.height), (2, 2));
    assert_eq!(
        tile_values(&partial),
        vec![
            11.0, 111.0, 211.0, 12.0, 112.0, 212.0, 21.0, 121.0, 221.0, 22.0, 122.0, 222.0
        ]
    );

    // 越界窗口自动裁剪；完全越界返回空瓦片
    let clipped = raster
        .read_window(RasterWindow::new(3, 2, 5, 5))
        .expect("裁剪窗口");
    assert_eq!((clipped.width, clipped.height), (1, 1));
    assert!(clipped.is_nodata(0, 0, 0));
    let outside = raster
        .read_window(RasterWindow::new(10, 10, 2, 2))
        .expect("越界窗口");
    assert_eq!((outside.width, outside.height), (0, 0));
    assert!(outside.is_empty());
    assert!(matches!(
        raster.read_level_window(5, RasterWindow::new(0, 0, 1, 1)),
        Err(DataError::InvalidRaster(_))
    ));
}

#[test]
fn geotiff_model_transformation_and_pixel_is_point() {
    let dir = TempDir::new("georef");
    let values = image_values(4, 3, 1, |x, y, _| (y * 4 + x) as f64);

    // ModelTransformation：带旋转的 2×2 仿射
    let matrix = [
        2.0, 0.5, 0.0, 1000.0, 0.25, -3.0, 0.0, 2000.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0,
    ];
    let ifd = TestIfd::strips(4, 3, 1, RasterDataType::Float32, values.clone(), 3)
        .tags(vec![(34264, TagValue::Double(matrix.to_vec()))]);
    let path = write_file(&dir, "matrix.tif", &build_tiff(&[ifd]));
    let raster = GeoTiff::open(&path).expect("打开矩阵变换 GeoTIFF");
    let transform = raster.base().transform;
    assert_eq!(transform.to_gdal(), [1000.0, 2.0, 0.5, 2000.0, 0.25, -3.0]);
    let extent = raster.extent().expect("范围");
    // 四角: (0,0)->(1000,2000), (4,0)->(1008,2001), (0,3)->(1001.5,1991), (4,3)->(1009.5,1992)
    assert_eq!(extent.to_array(), [1000.0, 1991.0, 1009.5, 2001.0]);

    // PixelIsPoint：原点按半像素平移
    let ifd = TestIfd::strips(4, 3, 1, RasterDataType::UInt8, values, 3).tags(geo_tags(
        100.0,
        200.0,
        10.0,
        &[(1024, 2), (1025, 2), (2048, 4326)],
    ));
    let path = write_file(&dir, "point.tif", &build_tiff(&[ifd]));
    let raster = GeoTiff::open(&path).expect("打开 PixelIsPoint GeoTIFF");
    assert_eq!(raster.crs(), Some("EPSG:4326"));
    assert_eq!(raster.epsg(), Some(4326));
    let transform = raster.base().transform;
    assert_eq!(transform.to_gdal(), [95.0, 10.0, 0.0, 205.0, 0.0, -10.0]);
    assert_eq!(
        raster.extent().expect("范围").to_array(),
        [95.0, 175.0, 135.0, 205.0]
    );

    // 无地理标签：像素坐标系默认变换
    let ifd = TestIfd::strips(2, 2, 1, RasterDataType::UInt8, vec![1.0, 2.0, 3.0, 4.0], 2);
    let path = write_file(&dir, "plain.tif", &build_tiff(&[ifd]));
    let raster = GeoTiff::open(&path).expect("打开无地理标签 TIFF");
    assert_eq!(raster.crs(), None);
    assert_eq!(raster.epsg(), None);
    assert_eq!(raster.base().transform, GeoTransform::default());
    assert_eq!(
        raster.extent().expect("范围").to_array(),
        [0.0, -2.0, 2.0, 0.0]
    );
}

// ---------------------------------------------------------------------------
// 瓦片按需读取与 LRU 缓存
// ---------------------------------------------------------------------------

#[test]
fn geotiff_tiled_reads_only_intersecting_chunks_and_caches() {
    let dir = TempDir::new("tiled");
    let values = image_values(8, 8, 1, |x, y, _| (y * 100 + x) as f64);
    let ifd = TestIfd::tiles(8, 8, 1, RasterDataType::UInt16, values, 4, 4).tags(geo_tags(
        0.0,
        8.0,
        1.0,
        &[(1024, 1), (3072, 32650)],
    ));
    let path = write_file(&dir, "tiled.tif", &build_tiff(&[ifd]));

    let raster = GeoTiff::open(&path).expect("打开瓦片 GeoTIFF");
    let layout = raster.chunk_layout();
    assert_eq!((layout.chunk_width, layout.chunk_height), (4, 4));
    assert_eq!((layout.chunks_across, layout.chunks_down), (2, 2));
    assert_eq!(layout.chunk_count(), 4);

    let first = raster
        .read_window(RasterWindow::new(1, 1, 2, 2))
        .expect("读取窗口");
    assert_eq!(tile_values(&first), vec![101.0, 102.0, 201.0, 202.0]);
    let stats = raster.cache_stats();
    assert_eq!(stats.misses, 1);
    assert_eq!(stats.hits, 0);
    assert_eq!(stats.cached_chunks, 1);
    assert_eq!(stats.cached_bytes, 4 * 4 * 2);
    assert_eq!(
        stats.capacity_bytes,
        crate::raster::DEFAULT_TILE_CACHE_BYTES
    );

    let again = raster
        .read_window(RasterWindow::new(2, 2, 2, 2))
        .expect("重复读取");
    assert_eq!(tile_values(&again), vec![202.0, 203.0, 302.0, 303.0]);
    let stats = raster.cache_stats();
    assert_eq!(stats.misses, 1);
    assert_eq!(stats.hits, 1);

    // 跨越 4 个瓦片的窗口只解码剩余 3 个瓦片
    let spanning = raster
        .read_window(RasterWindow::new(3, 3, 2, 2))
        .expect("跨瓦片窗口");
    assert_eq!(tile_values(&spanning), vec![303.0, 304.0, 403.0, 404.0]);
    let stats = raster.cache_stats();
    assert_eq!(stats.misses, 4);
    assert_eq!(stats.hits, 2);
    assert_eq!(stats.cached_chunks, 4);
    assert_eq!(stats.cached_bytes, 4 * 32);

    // 容量只够 1 个瓦片：LRU 淘汰
    raster.set_cache_capacity(32);
    let stats = raster.cache_stats();
    assert_eq!(stats.evictions, 3);
    assert_eq!(stats.cached_chunks, 1);
    assert_eq!(stats.cached_bytes, 32);
    let _ = raster
        .read_window(RasterWindow::new(0, 0, 2, 2))
        .expect("读取左上瓦片");
    let stats = raster.cache_stats();
    assert_eq!(stats.cached_chunks, 1);
    assert_eq!(stats.evictions, 4);
    assert_eq!(stats.misses, 5);
    assert_eq!(stats.hits, 2);
    assert!(stats.cached_bytes <= stats.capacity_bytes);

    raster.clear_cache();
    assert_eq!(raster.cache_stats().cached_chunks, 0);
    assert_eq!(raster.cache_stats().cached_bytes, 0);

    // 小容量打开时不会缓存超过容量的块
    let tiny = GeoTiff::open_with_cache(&path, 16).expect("小缓存打开");
    assert_eq!(tiny.cache_stats().capacity_bytes, 16);
    let tile = tiny
        .read_window(RasterWindow::new(0, 0, 2, 2))
        .expect("读取窗口");
    assert_eq!(tile_values(&tile), vec![0.0, 1.0, 100.0, 101.0]);
    assert_eq!(tiny.cache_stats().cached_chunks, 0);
    assert_eq!(tiny.cache_stats().misses, 1);
}

// ---------------------------------------------------------------------------
// 平面存储、浮点与 NaN NoData
// ---------------------------------------------------------------------------

#[test]
fn geotiff_planar_multiband_and_float_nodata() {
    let dir = TempDir::new("planar");
    let values = image_values(4, 4, 3, |x, y, band| {
        if x == 0 && y == 0 && band == 1 {
            f64::NAN
        } else {
            (y * 4 + x) as f64 + band as f64 * 1000.0
        }
    });
    let ifd = TestIfd::strips(4, 4, 3, RasterDataType::Float32, values, 2)
        .planar()
        .tags({
            let mut tags = geo_tags(0.0, 4.0, 1.0, &[(1024, 1), (3072, 32650)]);
            tags.push(nodata_tag("nan"));
            tags
        });
    let path = write_file(&dir, "planar.tif", &build_tiff(&[ifd]));

    let raster = GeoTiff::open(&path).expect("打开平面 GeoTIFF");
    assert_eq!(raster.bands(), 3);
    assert_eq!(raster.data_type(), RasterDataType::Float32);
    assert!(raster.nodata().is_some_and(f64::is_nan));

    let full = raster
        .read_window(RasterWindow::new(0, 0, 4, 4))
        .expect("读取全图");
    assert_eq!((full.width, full.height, full.bands), (4, 4, 3));
    assert!(full.is_nodata(1, 0, 0));
    assert_eq!(full.masked_value(1, 0, 0), None);
    assert_eq!(full.value(1, 0, 0).map(f64::is_nan), Some(true));
    assert_eq!(full.value(0, 0, 0), Some(0.0));
    assert_eq!(full.value(2, 3, 3), Some(15.0 + 2000.0));
    assert_eq!(full.masked_value(1, 2, 1), Some(6.0 + 1000.0));

    // 跨条带、跨波段平面的部分窗口
    let partial = raster
        .read_window(RasterWindow::new(1, 1, 2, 3))
        .expect("部分窗口");
    assert_eq!((partial.width, partial.height), (2, 3));
    for y in 0..3u32 {
        for x in 0..2u32 {
            let sx = x + 1;
            let sy = y + 1;
            for band in 0..3u16 {
                let expected = (sy * 4 + sx) as f64 + band as f64 * 1000.0;
                let actual = partial.value(band, x, y).expect("样本");
                assert!(
                    approx(actual, expected),
                    "({x},{y},{band}) => {actual} != {expected}"
                );
            }
        }
    }

    // 缓存命中计数（3 个平面 × 2 个条带，读取部分窗口后命中）
    let stats = raster.cache_stats();
    assert!(stats.hits > 0);
    assert!(stats.cached_chunks > 0);
}

// ---------------------------------------------------------------------------
// 内嵌概览与视口选层
// ---------------------------------------------------------------------------

#[test]
fn geotiff_embedded_overviews_and_view_selection() {
    let dir = TempDir::new("overview");
    let base_values = image_values(16, 16, 1, |x, y, _| (y * 16 + x) as f64);
    let overview_values = image_values(8, 8, 1, |x, y, _| 1000.0 + (y * 8 + x) as f64);
    let small_values = image_values(4, 4, 1, |x, y, _| 2000.0 + (y * 4 + x) as f64);
    let tags = geo_tags(0.0, 16.0, 1.0, &[(1024, 1), (3072, 32650)]);

    let base =
        TestIfd::strips(16, 16, 1, RasterDataType::Float32, base_values, 8).tags(tags.clone());
    let overview = TestIfd::strips(8, 8, 1, RasterDataType::Float32, overview_values, 8)
        .new_subfile_type(1)
        .tags(tags.clone());
    let small = TestIfd::strips(4, 4, 1, RasterDataType::Float32, small_values, 4)
        .new_subfile_type(1)
        .tags(tags);
    let path = write_file(&dir, "pyramid.tif", &build_tiff(&[base, overview, small]));

    let raster = GeoTiff::open(&path).expect("打开带内嵌概览的 GeoTIFF");
    assert!(raster.has_overviews());
    assert_eq!(raster.levels().len(), 3);
    assert_eq!(raster.levels()[0].scale, 1.0);
    assert!(!raster.levels()[0].is_overview());
    assert_eq!(raster.levels()[1].scale, 0.5);
    assert!(raster.levels()[1].is_overview());
    assert!(raster.levels()[1].embedded);
    assert!(!raster.levels()[1].from_cache);
    assert_eq!(raster.levels()[2].scale, 0.25);
    assert!(raster.levels()[2].is_overview());
    // 概览层变换按比例放大像素、原点不变
    let level1 = &raster.levels()[1];
    assert_eq!(level1.transform.to_gdal(), [0.0, 2.0, 0.0, 16.0, 0.0, -2.0]);
    let level2 = &raster.levels()[2];
    assert_eq!(level2.transform.to_gdal(), [0.0, 4.0, 0.0, 16.0, 0.0, -4.0]);
    assert_eq!(
        level1.extent().expect("范围").to_array(),
        [0.0, 0.0, 16.0, 16.0]
    );
    assert_eq!(
        level2.extent().expect("范围").to_array(),
        [0.0, 0.0, 16.0, 16.0]
    );

    let full = raster.extent().expect("基础层范围");

    // 输出 4×4：需要 scale = 0.25 → 命中最小概览层
    let view = raster.view(full, 4, 4).expect("构造视图");
    assert_eq!(view.level(), 2);
    assert!(view.is_overview_hit());
    assert_eq!(view.window(), RasterWindow::new(0, 0, 4, 4));
    assert_eq!(view.requested_size(), (4, 4));
    let tile = view.read().expect("读取概览");
    assert_eq!(
        tile_values(&tile),
        (0..16)
            .map(|index| 2000.0 + index as f64)
            .collect::<Vec<_>>()
    );

    // 输出 8×8：需要 scale = 0.5 → 命中第一层概览
    let view = raster.view(full, 8, 8).expect("构造视图");
    assert_eq!(view.level(), 1);
    let tile = view.read().expect("读取概览");
    assert_eq!(tile.value(0, 0, 0), Some(1000.0));
    assert_eq!(tile.value(0, 7, 7), Some(1063.0));

    // 输出 16×16：需要 scale = 1 → 基础层
    let view = raster.view(full, 16, 16).expect("构造视图");
    assert_eq!(view.level(), 0);
    assert!(!view.is_overview_hit());
    let tile = view.read().expect("读取基础层");
    assert_eq!(tile.value(0, 15, 15), Some(255.0));

    // 放大超过基础层分辨率：仍选基础层
    let view = raster.view(full, 64, 64).expect("构造视图");
    assert_eq!(view.level(), 0);
    assert_eq!(view.window(), RasterWindow::new(0, 0, 16, 16));

    // 局部范围（左上 4×4 像素）：输出 4×4 → 需要 scale = 1 → 基础层窗口 (0,0,4,4)
    let partial_extent = Extent::new(0.0, 12.0, 4.0, 16.0).expect("局部范围");
    let view = raster.view(partial_extent, 4, 4).expect("构造视图");
    assert_eq!(view.level(), 0);
    assert_eq!(view.window(), RasterWindow::new(0, 0, 4, 4));
    let tile = view.read().expect("读取局部");
    assert_eq!(
        tile_values(&tile),
        vec![
            0.0, 1.0, 2.0, 3.0, 16.0, 17.0, 18.0, 19.0, 32.0, 33.0, 34.0, 35.0, 48.0, 49.0, 50.0,
            51.0
        ]
    );

    // 局部范围放大 4 倍到 16×16：仍基础层
    let view = raster.view(partial_extent, 16, 16).expect("构造视图");
    assert_eq!(view.level(), 0);

    // 范围与栅格不相交：空窗口（选中层级窗口被裁剪为空）
    let far = Extent::new(100.0, 100.0, 120.0, 120.0).expect("外部范围");
    let view = raster.view(far, 4, 4).expect("构造视图");
    assert!(view.window().is_empty());
    let tile = view.read().expect("空读取");
    assert!(tile.is_empty());

    // 视图参数校验
    assert!(matches!(
        raster.view(full, 0, 4),
        Err(DataError::InvalidRaster(_))
    ));
    let zero_extent = Extent::new(1.0, 1.0, 1.0, 2.0).expect("退化范围");
    assert!(matches!(
        raster.view(zero_extent, 4, 4),
        Err(DataError::InvalidRaster(_))
    ));
}

// ---------------------------------------------------------------------------
// 概览生成、缓存复用与失效
// ---------------------------------------------------------------------------

fn overview_base_values() -> Vec<f64> {
    image_values(8, 8, 1, |x, y, _| {
        if x == 0 && y == 0 {
            -1.0
        } else {
            (y * 8 + x) as f64
        }
    })
}

#[test]
fn overviews_generated_average_cache_and_reuse() {
    let dir = TempDir::new("overview-cache");
    let tags = {
        let mut tags = geo_tags(0.0, 8.0, 1.0, &[(1024, 1), (3072, 32650)]);
        tags.push(nodata_tag("-1"));
        tags
    };
    let base = TestIfd::strips(8, 8, 1, RasterDataType::Float32, overview_base_values(), 8)
        .tags(tags.clone());
    let path = write_file(&dir, "dem.tif", &build_tiff(&[base]));

    let mut raster = GeoTiff::open(&path).expect("打开 GeoTIFF");
    assert!(!raster.has_overviews());
    let options = OverviewOptions::new()
        .with_resampling(Resampling::Average)
        .with_factor(2)
        .with_min_size(1);
    let info = raster.ensure_overviews(&options).expect("生成概览");
    let cache_path = cache_path_for(&path);
    assert_eq!(cache_path, dir.path().join("dem.tif.hgisovr"));
    assert_eq!(info.cache_path.as_deref(), Some(cache_path.as_path()));
    assert!(!info.from_cache);
    assert_eq!(info.generated, 3);
    assert_eq!(info.total_levels, 4);
    assert_eq!(info.levels.len(), 4);
    assert!(!info.levels[0].from_cache);
    assert!(info.levels[1..].iter().all(|level| level.from_cache));
    assert!(cache_path.exists());
    assert_eq!(raster.overview_cache_path(), Some(cache_path.as_path()));
    assert_eq!(raster.levels().len(), 4);
    assert_eq!(raster.levels()[1].scale, 0.5);
    assert_eq!(raster.levels()[2].scale, 0.25);
    assert_eq!(raster.levels()[3].scale, 0.125);
    assert!(!raster.levels()[1].embedded);
    assert!(raster.levels()[1].from_cache);
    assert_eq!(
        raster.levels()[1].transform.to_gdal(),
        [0.0, 2.0, 0.0, 8.0, 0.0, -2.0]
    );
    assert_eq!(
        raster.levels()[2].transform.to_gdal(),
        [0.0, 4.0, 0.0, 8.0, 0.0, -4.0]
    );
    assert_eq!(
        raster.levels()[3].transform.to_gdal(),
        [0.0, 8.0, 0.0, 8.0, 0.0, -8.0]
    );

    // 4×4 概览：均值重采样，NoData 不参与平均；全 NoData 窗口写 NoData
    let level1 = raster
        .read_level_window(1, RasterWindow::new(0, 0, 4, 4))
        .expect("读取概览层");
    assert_eq!((level1.width, level1.height), (4, 4));
    let values = tile_values(&level1);
    // (0,0) 源窗口 {(-1),1,8,9} → (1+8+9)/3 = 6
    assert!(approx(values[0], 6.0), "首格 {}", values[0]);
    // (1,0) 源窗口 {2,3,10,11} → 6.5
    assert!(approx(values[1], 6.5), "次格 {}", values[1]);
    // (3,3) 源窗口 {54,55,62,63} → 58.5
    assert!(approx(values[15], 58.5), "末格 {}", values[15]);
    assert!(!level1.is_nodata(0, 0, 0));

    // 2×2 与 1×1 概览（逐层 2×2 均值）
    let level2 = raster
        .read_level_window(2, RasterWindow::new(0, 0, 2, 2))
        .expect("读取概览层");
    assert_eq!((level2.width, level2.height), (2, 2));
    let level2_values = tile_values(&level2);
    assert!(
        approx(level2_values[0], 13.875),
        "2×2 首格 {}",
        level2_values[0]
    );
    assert!(
        approx(level2_values[1], 17.5),
        "2×2 次格 {}",
        level2_values[1]
    );
    assert!(
        approx(level2_values[2], 45.5),
        "2×2 三格 {}",
        level2_values[2]
    );
    assert!(
        approx(level2_values[3], 49.5),
        "2×2 四格 {}",
        level2_values[3]
    );
    let level3 = raster
        .read_level_window(3, RasterWindow::new(0, 0, 1, 1))
        .expect("读取概览层");
    assert_eq!((level3.width, level3.height), (1, 1));
    assert!(approx(level3.value(0, 0, 0).expect("样本"), 31.59375));

    // 视口命中生成的概览层
    let view = raster
        .view(raster.extent().expect("范围"), 4, 4)
        .expect("构造视图");
    assert_eq!(view.level(), 1);
    assert!(view.is_overview_hit());
    let view_tile = view.read().expect("读取视图");
    assert!(approx(view_tile.value(0, 0, 0).expect("样本"), 6.0));

    // 再次 ensure_overviews：命中已有概览，不重复生成
    let again = raster.ensure_overviews(&options).expect("复用概览");
    assert!(again.from_cache);
    assert_eq!(again.generated, 0);
    assert_eq!(again.total_levels, 4);
    assert_eq!(again.cache_path.as_deref(), Some(cache_path.as_path()));

    // 重新打开文件：从 .hgisovr 缓存加载
    let mut reopened = GeoTiff::open(&path).expect("重新打开");
    let info = reopened.ensure_overviews(&options).expect("加载缓存");
    assert!(info.from_cache);
    assert_eq!(info.generated, 0);
    assert_eq!(info.total_levels, 4);
    assert_eq!(info.cache_path.as_deref(), Some(cache_path.as_path()));
    assert!(reopened.levels()[1].from_cache);
    let cached = reopened
        .read_level_window(1, RasterWindow::new(0, 0, 4, 4))
        .expect("读取缓存概览");
    assert!(approx(cached.value(0, 0, 0).expect("样本"), 6.0));
    assert!(approx(cached.value(0, 3, 3).expect("样本"), 58.5));
    // 读取局部窗口（跨原始行块边界以外的普通窗口）
    let cached_partial = reopened
        .read_level_window(1, RasterWindow::new(1, 1, 2, 2))
        .expect("局部缓存读取");
    assert!(approx(cached_partial.value(0, 0, 0).expect("样本"), 22.5));
    assert!(approx(cached_partial.value(0, 1, 1).expect("样本"), 40.5));

    // 源文件被替换（尺寸变化）：指纹失效并重新生成
    let replacement = TestIfd::strips(
        4,
        4,
        1,
        RasterDataType::Float32,
        image_values(4, 4, 1, |x, y, _| (y * 4 + x) as f64),
        4,
    )
    .tags(geo_tags(0.0, 4.0, 1.0, &[(1024, 1), (3072, 32650)]));
    fs::write(&path, build_tiff(&[replacement])).expect("替换源文件");
    let mut replaced = GeoTiff::open(&path).expect("重新打开替换后的文件");
    let info = replaced.ensure_overviews(&options).expect("重建概览");
    assert!(!info.from_cache);
    assert_eq!(info.generated, 2);
    assert_eq!(info.total_levels, 3);
    let overview = replaced
        .read_level_window(1, RasterWindow::new(0, 0, 2, 2))
        .expect("读取重建概览");
    assert!(approx(overview.value(0, 0, 0).expect("样本"), 2.5));
    assert!(approx(overview.value(0, 1, 1).expect("样本"), 12.5));
}

#[test]
fn overviews_nearest_memory_and_options() {
    let dir = TempDir::new("overview-memory");
    let base = TestIfd::strips(8, 8, 1, RasterDataType::Float32, overview_base_values(), 8).tags({
        let mut tags = geo_tags(0.0, 8.0, 1.0, &[(1024, 1), (3072, 32650)]);
        tags.push(nodata_tag("-1"));
        tags
    });
    let path = write_file(&dir, "nearest.tif", &build_tiff(&[base]));

    // 最近邻 + 关闭缓存：概览层驻留内存
    let mut raster = GeoTiff::open(&path).expect("打开 GeoTIFF");
    let options = OverviewOptions::new()
        .with_resampling(Resampling::Nearest)
        .with_factor(2)
        .with_min_size(4)
        .with_max_levels(4)
        .with_cache(false);
    let info = raster.ensure_overviews(&options).expect("生成内存概览");
    assert_eq!(info.generated, 1);
    assert!(info.cache_path.is_none());
    assert!(!info.from_cache);
    assert_eq!(info.total_levels, 2);
    assert!(!raster.levels()[1].from_cache);
    assert!(!raster.levels()[1].embedded);
    assert!(!cache_path_for(&path).exists());
    let overview = raster
        .read_level_window(1, RasterWindow::new(0, 0, 4, 4))
        .expect("读取内存概览");
    let values = tile_values(&overview);
    // 最近邻取源窗口左上角：首格为 NoData(-1)，次格为 (2,0)=2，末格为 (6,6)=54
    assert!(approx(values[0], -1.0));
    assert!(approx(values[1], 2.0));
    assert!(approx(values[15], 54.0));
    assert!(overview.is_nodata(0, 0, 0));
    // 最近邻概览层数据长度与范围
    let extent = raster.levels()[1].extent().expect("范围");
    assert_eq!(extent.to_array(), [0.0, 0.0, 8.0, 8.0]);

    // 自定义缓存路径 + 最大层数限制
    let custom_path = dir.path().join("custom.hgisovr");
    let options = OverviewOptions::new()
        .with_resampling(Resampling::Average)
        .with_factor(2)
        .with_min_size(1)
        .with_max_levels(2)
        .with_cache_path(&custom_path);
    let mut raster = GeoTiff::open(&path).expect("打开 GeoTIFF");
    let info = raster.ensure_overviews(&options).expect("生成自定义缓存");
    assert_eq!(info.generated, 2);
    assert_eq!(info.total_levels, 3);
    assert_eq!(info.cache_path.as_deref(), Some(custom_path.as_path()));
    assert!(custom_path.exists());
    assert!(!cache_path_for(&path).exists());

    // 因子校验
    let mut raster = GeoTiff::open(&path).expect("打开 GeoTIFF");
    let bad = OverviewOptions::new().with_factor(1);
    assert!(matches!(
        raster.ensure_overviews(&bad),
        Err(DataError::InvalidRaster(_))
    ));

    // 默认选项覆盖：缓存开关与容量字段
    let defaults = OverviewOptions::default();
    assert_eq!(defaults.resampling(), Resampling::Average);
    assert_eq!(defaults.factor(), 2);
    assert_eq!(defaults.min_size(), 256);
    assert_eq!(defaults.max_levels(), 8);
    assert!(defaults.cache_enabled());
    assert!(defaults.cache_path().is_none());
    assert_eq!(
        defaults.cache_bytes(),
        crate::raster::DEFAULT_TILE_CACHE_BYTES
    );
    assert_eq!(Resampling::Nearest.label(), "nearest");
    assert_eq!(Resampling::Average.label(), "average");
}

// ---------------------------------------------------------------------------
// 字节范围数据源、COG 占位与错误路径
// ---------------------------------------------------------------------------

#[test]
fn geotiff_range_sources_and_errors() {
    let dir = TempDir::new("range");
    let values = image_values(2, 2, 1, |x, y, _| (y * 2 + x) as f64);
    let ifd = TestIfd::strips(2, 2, 1, RasterDataType::UInt8, values, 2).tags(geo_tags(
        0.0,
        2.0,
        1.0,
        &[(1024, 1), (3072, 32650)],
    ));
    let bytes = build_tiff(&[ifd]);
    let path = write_file(&dir, "range.tif", &bytes);

    // FileRangeSource 定位读取
    let source = FileRangeSource::open(&path).expect("打开文件源");
    assert_eq!(source.len(), bytes.len() as u64);
    assert!(!source.is_empty());
    assert_eq!(source.label(), "file");
    assert_eq!(source.size(), Some(bytes.len() as u64));
    let head = source.read_range(0, 4).expect("读取头部");
    assert_eq!(head, &bytes[0..4]);
    assert_eq!(
        source
            .read_range(bytes.len() as u64 - 2, 10)
            .expect("越过末尾"),
        &bytes[bytes.len() - 2..]
    );
    assert!(
        source
            .read_range(bytes.len() as u64, 4)
            .expect("偏移越界")
            .is_empty()
    );

    // RangeReader 的 Read + Seek
    let mut reader = RangeReader::new(Arc::new(FileRangeSource::open(&path).expect("打开文件源")));
    use std::io::{Read, Seek, SeekFrom};
    assert_eq!(reader.position(), 0);
    reader.seek(SeekFrom::End(-2)).expect("从末尾定位");
    assert_eq!(reader.position(), bytes.len() as u64 - 2);
    let mut tail = Vec::new();
    reader.read_to_end(&mut tail).expect("读取末尾");
    assert_eq!(tail, &bytes[bytes.len() - 2..]);

    // 经自定义字节范围源打开（同一解码路径）
    let raster = GeoTiff::open_source(Arc::new(FileRangeSource::open(&path).expect("打开文件源")))
        .expect("按源打开");
    assert!(raster.path().is_none());
    let tile = raster
        .read_window(RasterWindow::new(0, 0, 2, 2))
        .expect("读取");
    assert_eq!(tile_values(&tile), vec![0.0, 1.0, 2.0, 3.0]);

    // COG HTTP Range 占位
    let http = HttpRangeSource::new("https://example.com/dem.tif");
    assert_eq!(http.url(), "https://example.com/dem.tif");
    assert_eq!(http.size(), None);
    let err = http.read_range(0, 8).expect_err("占位读取应失败");
    assert!(
        matches!(err, DataError::UnsupportedRaster(ref message) if message.contains("COG Range") && message.contains("dem.tif"))
    );
    let err = GeoTiff::open_source(Arc::new(HttpRangeSource::new(
        "https://example.com/cog.tif",
    )))
    .expect_err("占位源打开应失败");
    match err {
        DataError::UnsupportedRaster(message) => {
            assert!(message.contains("COG Range"), "错误信息: {message}");
            assert!(message.contains("cog.tif"), "错误信息: {message}");
        }
        other => panic!("期望 UnsupportedRaster，实际 {other:?}"),
    }

    // 非法文件与缺失文件
    let invalid = write_file(&dir, "invalid.tif", b"not a tiff at all");
    assert!(matches!(
        GeoTiff::open(&invalid),
        Err(DataError::InvalidRaster(_))
    ));
    let missing = dir.path().join("missing.tif");
    assert!(matches!(
        GeoTiff::open(&missing),
        Err(DataError::InvalidRaster(_))
    ));

    // 不支持的样本类型（64 位无符号整数）
    let unsupported = TestIfd::strips(2, 2, 1, RasterDataType::Float64, vec![0.0; 4], 2)
        .sample_format(1)
        .tags(geo_tags(0.0, 2.0, 1.0, &[(1024, 1)]));
    let path = write_file(&dir, "unsupported.tif", &build_tiff(&[unsupported]));
    assert!(matches!(
        GeoTiff::open(&path),
        Err(DataError::UnsupportedRaster(_))
    ));

    // 纯数学辅助
    assert_eq!(fnv1a64(b""), 0xcbf2_9ce4_8422_2325);
    assert_eq!(fnv1a64(b"a"), 0xaf63_dc4c_8601_ec8c);
}

// ---------------------------------------------------------------------------
// 压缩 GeoTIFF（Deflate / LZW）：元数据、跨块窗口与缓存统计
// ---------------------------------------------------------------------------

fn compressed_sample(x: u32, y: u32, band: u16) -> f64 {
    (y * 100 + x * 10) as f64 + f64::from(band)
}

#[test]
fn geotiff_deflate_strips_metadata_windows_and_cache() {
    let dir = TempDir::new("deflate-strips");
    let (width, height, bands) = (9u32, 7u32, 3u16);
    let nodata = -9999.0;
    let values = image_values(width, height, bands, |x, y, band| {
        if x == 4 && y == 3 && band == 1 {
            nodata
        } else {
            compressed_sample(x, y, band)
        }
    });
    let ifd = TestIfd::strips(width, height, bands, RasterDataType::Int16, values, 3)
        .compression(COMPRESSION_DEFLATE)
        .tags({
            let mut tags = geo_tags(
                500_000.0,
                4_000_000.0,
                10.0,
                &[(1024, 1), (1025, 1), (3072, 32650)],
            );
            tags.push(nodata_tag("-9999"));
            tags
        });
    let bytes = build_tiff(&[ifd]);
    // 确认文件确实标记为 Deflate（tag 259 = 8），而不是未压缩回退
    assert_eq!(first_ifd_short_tag(&bytes, 259), Some(COMPRESSION_DEFLATE));
    let path = write_file(&dir, "deflate_strips.tif", &bytes);

    let raster = GeoTiff::open(&path).expect("打开 Deflate 条带 GeoTIFF");
    assert_eq!(raster.width(), width);
    assert_eq!(raster.height(), height);
    assert_eq!(raster.bands(), bands);
    assert_eq!(raster.data_type(), RasterDataType::Int16);
    assert_eq!(raster.crs(), Some("EPSG:32650"));
    assert_eq!(raster.epsg(), Some(32650));
    assert_eq!(raster.nodata(), Some(nodata));
    assert_eq!(
        raster.extent().expect("范围").to_array(),
        [500_000.0, 3_999_930.0, 500_090.0, 4_000_000.0]
    );
    assert!(!raster.has_overviews());
    let layout = raster.chunk_layout();
    assert_eq!(layout.kind, ChunkKind::Strip);
    assert_eq!((layout.chunk_width, layout.chunk_height), (width, 3));
    assert_eq!((layout.chunks_across, layout.chunks_down), (1, 3));
    assert_eq!(layout.chunk_count(), 3);
    assert_eq!(raster.tile_size(), (width, 3));

    // 全图读取：3 个 Deflate 压缩条带全部解码
    let full = raster
        .read_window(RasterWindow::new(0, 0, width, height))
        .expect("读取全图");
    assert_eq!(
        (full.width, full.height, full.bands),
        (width, height, bands)
    );
    for y in 0..height {
        for x in 0..width {
            for band in 0..bands {
                if x == 4 && y == 3 && band == 1 {
                    assert!(full.is_nodata(band, x, y));
                    assert_eq!(full.masked_value(band, x, y), None);
                    assert_eq!(full.value(band, x, y), Some(nodata));
                } else {
                    assert!(!full.is_nodata(band, x, y));
                    let expected = compressed_sample(x, y, band);
                    assert_eq!(
                        full.value(band, x, y),
                        Some(expected),
                        "全图 ({x},{y}) 波段 {band}"
                    );
                }
            }
        }
    }
    // 条带高度 3、3、1：解码字节数 9×3×3×2×2 + 9×1×3×2 = 378
    let stats = raster.cache_stats();
    assert_eq!(stats.misses, 3);
    assert_eq!(stats.hits, 0);
    assert_eq!(stats.cached_chunks, 3);
    assert_eq!(stats.cached_bytes, 378);

    // 跨条带边界窗口（第 1 行到第 5 行）：两个条带已缓存，只命中不重新解码
    let partial = raster
        .read_window(RasterWindow::new(2, 1, 5, 5))
        .expect("跨条带窗口");
    assert_eq!(
        (partial.width, partial.height, partial.bands),
        (5, 5, bands)
    );
    for y in 0..5u32 {
        for x in 0..5u32 {
            for band in 0..bands {
                let sx = x + 2;
                let sy = y + 1;
                if sx == 4 && sy == 3 && band == 1 {
                    assert!(partial.is_nodata(band, x, y));
                    assert_eq!(partial.masked_value(band, x, y), None);
                } else {
                    let expected = compressed_sample(sx, sy, band);
                    assert_eq!(
                        partial.value(band, x, y),
                        Some(expected),
                        "窗口 ({x},{y}) 波段 {band}"
                    );
                }
            }
        }
    }
    let stats = raster.cache_stats();
    assert_eq!(stats.misses, 3);
    assert_eq!(stats.hits, 2);
    assert_eq!(stats.cached_chunks, 3);

    // 末条带（仅 1 行）单独窗口：命中缓存
    let last_strip = raster
        .read_window(RasterWindow::new(0, 6, width, 1))
        .expect("末条带窗口");
    assert_eq!((last_strip.width, last_strip.height), (width, 1));
    assert_eq!(last_strip.value(2, 8, 0), Some(compressed_sample(8, 6, 2)));
    let stats = raster.cache_stats();
    assert_eq!(stats.misses, 3);
    assert_eq!(stats.hits, 3);

    // 清空缓存后仅重新解码命中的末条带
    raster.clear_cache();
    let stats = raster.cache_stats();
    assert_eq!(stats.cached_chunks, 0);
    assert_eq!(stats.cached_bytes, 0);
    let reloaded = raster
        .read_window(RasterWindow::new(0, 6, width, 1))
        .expect("重新读取末条带");
    assert_eq!(reloaded.value(0, 0, 0), Some(compressed_sample(0, 6, 0)));
    let stats = raster.cache_stats();
    assert_eq!(stats.misses, 4);
    assert_eq!(stats.hits, 3);
    assert_eq!(stats.cached_chunks, 1);
    assert_eq!(stats.cached_bytes, 54);
}

#[test]
fn geotiff_lzw_tiles_cross_boundary_and_cache() {
    let dir = TempDir::new("lzw-tiles");
    let (width, height, bands) = (10u32, 8u32, 2u16);
    let nodata = -1.0;
    let values = image_values(width, height, bands, |x, y, band| {
        if x == 9 && y == 7 && band == 1 {
            nodata
        } else {
            (y * 10 + x) as f64 + band as f64 * 1000.0
        }
    });
    let ifd = TestIfd::tiles(width, height, bands, RasterDataType::Float32, values, 4, 4)
        .compression(COMPRESSION_LZW)
        .tags({
            let mut tags = geo_tags(100.0, 200.0, 0.5, &[(1024, 1), (1025, 1), (2048, 4326)]);
            tags.push(nodata_tag("-1"));
            tags
        });
    let bytes = build_tiff(&[ifd]);
    // 确认文件确实标记为 LZW（tag 259 = 5），而不是未压缩回退
    assert_eq!(first_ifd_short_tag(&bytes, 259), Some(COMPRESSION_LZW));
    let path = write_file(&dir, "lzw_tiles.tif", &bytes);

    let raster = GeoTiff::open(&path).expect("打开 LZW 瓦片 GeoTIFF");
    assert_eq!(raster.width(), width);
    assert_eq!(raster.height(), height);
    assert_eq!(raster.bands(), bands);
    assert_eq!(raster.data_type(), RasterDataType::Float32);
    assert_eq!(raster.crs(), Some("EPSG:4326"));
    assert_eq!(raster.epsg(), Some(4326));
    assert_eq!(raster.nodata(), Some(nodata));
    assert_eq!(
        raster.extent().expect("范围").to_array(),
        [100.0, 196.0, 105.0, 200.0]
    );
    assert!(!raster.has_overviews());
    let layout = raster.chunk_layout();
    assert_eq!(layout.kind, ChunkKind::Tile);
    assert_eq!((layout.chunk_width, layout.chunk_height), (4, 4));
    assert_eq!((layout.chunks_across, layout.chunks_down), (3, 2));
    assert_eq!(layout.chunk_count(), 6);
    assert_eq!(raster.tile_size(), (4, 4));

    // 跨 4 个瓦片的窗口：x 2..7、y 2..6
    let spanning = raster
        .read_window(RasterWindow::new(2, 2, 5, 4))
        .expect("跨瓦片窗口");
    assert_eq!(
        (spanning.width, spanning.height, spanning.bands),
        (5, 4, bands)
    );
    for y in 0..4u32 {
        for x in 0..5u32 {
            for band in 0..bands {
                let sx = x + 2;
                let sy = y + 2;
                let expected = (sy * 10 + sx) as f64 + band as f64 * 1000.0;
                assert!(
                    approx(spanning.value(band, x, y).expect("样本"), expected),
                    "跨瓦片 ({x},{y}) 波段 {band}"
                );
            }
        }
    }
    // 4 个 4×4 瓦片，每瓦片 4×4×2 波段×4 字节 = 128 字节
    let stats = raster.cache_stats();
    assert_eq!(stats.misses, 4);
    assert_eq!(stats.hits, 0);
    assert_eq!(stats.cached_chunks, 4);
    assert_eq!(stats.cached_bytes, 512);

    // 重叠窗口：完全命中已解码的 4 个瓦片
    let overlap = raster
        .read_window(RasterWindow::new(3, 3, 2, 2))
        .expect("重叠窗口");
    assert_eq!((overlap.width, overlap.height), (2, 2));
    // 窗口 (3,3,2,2) 的右下角为源像素 (4,4)：4×10+4=44
    assert!(approx(overlap.value(1, 1, 1).expect("样本"), 44.0 + 1000.0));
    let stats = raster.cache_stats();
    assert_eq!(stats.misses, 4);
    assert_eq!(stats.hits, 4);
    assert_eq!(stats.cached_chunks, 4);
    assert_eq!(stats.cached_bytes, 512);

    // 右下角瓦片（宽 2 × 高 4，跨边界裁剪）：仅新增 1 个瓦片解码
    let corner = raster
        .read_window(RasterWindow::new(8, 6, 2, 2))
        .expect("右下角窗口");
    assert_eq!((corner.width, corner.height), (2, 2));
    // 源像素 (8,6)、(9,6)、(8,7)、(9,7)
    assert!(approx(corner.value(0, 0, 0).expect("样本"), 68.0));
    assert!(approx(corner.value(0, 1, 0).expect("样本"), 69.0));
    assert!(approx(corner.value(1, 0, 1).expect("样本"), 78.0 + 1000.0));
    assert!(corner.is_nodata(1, 1, 1));
    assert_eq!(corner.masked_value(1, 1, 1), None);
    let stats = raster.cache_stats();
    assert_eq!(stats.misses, 5);
    assert_eq!(stats.hits, 4);
    assert_eq!(stats.cached_chunks, 5);
    assert_eq!(stats.cached_bytes, 512 + 2 * 4 * 2 * 4);

    // 全图读取：补齐右上角瓦片，其余 5 个瓦片命中缓存
    let full = raster
        .read_window(RasterWindow::new(0, 0, width, height))
        .expect("读取全图");
    assert_eq!(
        (full.width, full.height, full.bands),
        (width, height, bands)
    );
    for y in 0..height {
        for x in 0..width {
            for band in 0..bands {
                if x == 9 && y == 7 && band == 1 {
                    assert!(full.is_nodata(band, x, y));
                    assert_eq!(full.masked_value(band, x, y), None);
                    assert!(approx(full.value(band, x, y).expect("样本"), nodata));
                } else {
                    let expected = (y * 10 + x) as f64 + band as f64 * 1000.0;
                    assert!(
                        approx(full.value(band, x, y).expect("样本"), expected),
                        "全图 ({x},{y}) 波段 {band}"
                    );
                }
            }
        }
    }
    let stats = raster.cache_stats();
    assert_eq!(stats.misses, 6);
    assert_eq!(stats.hits, 9);
    assert_eq!(stats.cached_chunks, 6);
    assert_eq!(stats.cached_bytes, 640);
}
