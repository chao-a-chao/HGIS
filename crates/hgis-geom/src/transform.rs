//! 动态投影变换管线（T0013）。
//!
//! - [`TransformPipeline`] 是 `Send + Sync` 的共享管线：缓存 CRS 解析结果与变换元数据
//!   （操作名称、精度、警告），可被多个工作线程同时共享；
//! - [`TransformSession`] 绑定单个线程与一个 `ProjContext`，缓存已编译的 PROJ 变换对象，
//!   批量变换时避免重复编译；`!Send`，每个线程各自创建；
//! - [`TransformWarning`] 把「只能 ballpark 变换 / 缺少网格 / 变换不可实例化 / 无可用操作」
//!   等警告随 [`TransformOutcome`] 一起返回，供上层透传到 UI；
//! - 网格缺失时可通过 [`TransformPipeline::grid_cache`] 按需下载（见 `proj::GridCache`）。

use std::collections::HashMap;
use std::ffi::{CStr, CString};
use std::os::raw::c_char;
use std::ptr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};

use proj_sys as sys;

use crate::coord::Coord;
use crate::crs::Crs;
use crate::error::{GeomError, Result};
use crate::proj::{GridCache, ProjContext, ProjPaths, Transform};

/// 变换警告（可透传到 UI 展示）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TransformWarning {
    /// 只能使用近似（ballpark）变换，结果可能有米级或更大的偏差。
    BallparkTransformation,
    /// 所需网格文件缺失（需配置 `HGIS_PROJ_DATA` 或用 `GridCache::ensure` 下载）。
    MissingGrid { name: String, url: Option<String> },
    /// 最佳变换当前不可实例化（通常由缺失网格或参数引起）。
    NotInstantiable,
    /// 源与目标之间没有可用的坐标操作。
    NoOperation,
}

impl TransformWarning {
    /// 稳定警告码（写入日志 / 结果记录 / UI 绑定）。
    pub const fn code(&self) -> &'static str {
        match self {
            Self::BallparkTransformation => "BALLPARK_TRANSFORMATION",
            Self::MissingGrid { .. } => "MISSING_GRID",
            Self::NotInstantiable => "NOT_INSTANTIABLE",
            Self::NoOperation => "NO_OPERATION",
        }
    }

    /// 面向用户的中文文案。
    pub fn message(&self) -> String {
        match self {
            Self::BallparkTransformation => {
                "未找到精确变换，已使用近似变换，结果精度可能较低".to_string()
            }
            Self::MissingGrid { name, url } => match url {
                Some(url) => format!("缺少网格文件 {name}，请配置数据目录或从 {url} 下载"),
                None => format!("缺少网格文件 {name}，请配置 HGIS_PROJ_DATA 或下载到缓存目录"),
            },
            Self::NotInstantiable => "当前变换不可用（缺少网格或参数）".to_string(),
            Self::NoOperation => "源与目标坐标系之间没有可用的变换".to_string(),
        }
    }
}

/// 变换元数据（由管线缓存）。
#[derive(Debug, Clone, PartialEq)]
pub struct TransformInfo {
    pub source: Crs,
    pub target: Crs,
    /// 最佳坐标操作名称（如 `Inverse of UTM zone 50N`）。
    pub operation_name: Option<String>,
    /// 标称精度（米）；`None` 表示未知或不适用。
    pub accuracy_meters: Option<f64>,
    /// 是否 ballpark（近似）变换。
    pub ballpark: bool,
    /// 警告列表。
    pub warnings: Vec<TransformWarning>,
}

/// 一次批量变换的结果。
#[derive(Debug, Clone, PartialEq)]
pub struct TransformOutcome {
    /// 成功变换的坐标数。
    pub transformed: usize,
    /// 输入坐标总数。
    pub total: usize,
    /// 变换元数据（含警告）。
    pub info: TransformInfo,
    /// 警告列表（与 `info.warnings` 相同，便于直接透传）。
    pub warnings: Vec<TransformWarning>,
}

impl TransformOutcome {
    /// 是否存在警告。
    pub fn has_warnings(&self) -> bool {
        !self.warnings.is_empty()
    }
}

/// 管线缓存统计（用于验证缓存命中）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TransformStats {
    pub crs_hits: u64,
    pub crs_misses: u64,
    pub spec_hits: u64,
    pub spec_misses: u64,
    /// 各会话累计编译的 PROJ 变换对象数量。
    pub transforms_compiled: u64,
    /// 批量变换调用次数。
    pub transform_calls: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct TransformKey {
    source: String,
    target: String,
}

struct TransformSpec {
    info: TransformInfo,
    source_proj: String,
    target_proj: String,
}

#[derive(Default)]
struct Counters {
    crs_hits: AtomicU64,
    crs_misses: AtomicU64,
    spec_hits: AtomicU64,
    spec_misses: AtomicU64,
    transforms_compiled: AtomicU64,
    transform_calls: AtomicU64,
}

struct PipelineInner {
    paths: ProjPaths,
    crs_cache: RwLock<HashMap<String, Arc<Crs>>>,
    spec_cache: RwLock<HashMap<TransformKey, Arc<TransformSpec>>>,
    counters: Counters,
}

/// 共享的投影变换管线（`Send + Sync`，可跨线程共享）。
#[derive(Clone)]
pub struct TransformPipeline {
    inner: Arc<PipelineInner>,
}

impl TransformPipeline {
    /// 使用指定路径配置创建管线。
    pub fn new(paths: ProjPaths) -> Result<Self> {
        // 先验证上下文/数据路径可用
        let _probe = ProjContext::new(paths.clone())?;
        Ok(Self {
            inner: Arc::new(PipelineInner {
                paths,
                crs_cache: RwLock::new(HashMap::new()),
                spec_cache: RwLock::new(HashMap::new()),
                counters: Counters::default(),
            }),
        })
    }

    /// 使用环境变量/自动发现配置创建管线。
    pub fn from_env() -> Result<Self> {
        Self::new(ProjPaths::from_env())
    }

    /// 路径配置。
    pub fn paths(&self) -> &ProjPaths {
        &self.inner.paths
    }

    /// 网格缓存（按需下载缺失网格）。
    pub fn grid_cache(&self) -> GridCache {
        GridCache::new(self.inner.paths.clone())
    }

    /// 缓存统计快照。
    pub fn stats(&self) -> TransformStats {
        let c = &self.inner.counters;
        TransformStats {
            crs_hits: c.crs_hits.load(Ordering::Relaxed),
            crs_misses: c.crs_misses.load(Ordering::Relaxed),
            spec_hits: c.spec_hits.load(Ordering::Relaxed),
            spec_misses: c.spec_misses.load(Ordering::Relaxed),
            transforms_compiled: c.transforms_compiled.load(Ordering::Relaxed),
            transform_calls: c.transform_calls.load(Ordering::Relaxed),
        }
    }

    /// 创建绑定到当前线程的变换会话。
    pub fn session(&self) -> Result<TransformSession<'_>> {
        Ok(TransformSession {
            pipeline: self,
            ctx: ProjContext::new(self.inner.paths.clone())?,
            transforms: HashMap::new(),
        })
    }

    /// 查询源 → 目标的变换元数据与警告（不实际变换坐标）。
    pub fn transform_info(&self, source: &str, target: &str) -> Result<TransformInfo> {
        let ctx = ProjContext::new(self.inner.paths.clone())?;
        let spec = self.spec(&ctx, source, target)?;
        Ok(spec.info.clone())
    }

    /// 便捷批量变换（内部创建临时会话；需要重复调用时请复用 [`TransformSession`]）。
    pub fn transform_many(
        &self,
        source: &str,
        target: &str,
        coords: &mut [Coord],
    ) -> Result<TransformOutcome> {
        let mut session = self.session()?;
        session.transform_many(source, target, coords)
    }

    /// 便捷单点变换。
    pub fn transform_point(&self, source: &str, target: &str, coord: Coord) -> Result<Coord> {
        let mut session = self.session()?;
        session.transform_point(source, target, coord)
    }

    fn crs_for(&self, ctx: &ProjContext, input: &str) -> Result<Arc<Crs>> {
        let key = cache_key(input);
        {
            let guard = self
                .inner
                .crs_cache
                .read()
                .map_err(|_| GeomError::Proj("CRS 缓存锁已损坏".to_string()))?;
            if let Some(crs) = guard.get(&key) {
                self.inner.counters.crs_hits.fetch_add(1, Ordering::Relaxed);
                return Ok(Arc::clone(crs));
            }
        }
        // 持有写锁完成解析，保证并发首次访问只解析一次（single-flight）
        let mut guard = self
            .inner
            .crs_cache
            .write()
            .map_err(|_| GeomError::Proj("CRS 缓存锁已损坏".to_string()))?;
        if let Some(crs) = guard.get(&key) {
            self.inner.counters.crs_hits.fetch_add(1, Ordering::Relaxed);
            return Ok(Arc::clone(crs));
        }
        self.inner
            .counters
            .crs_misses
            .fetch_add(1, Ordering::Relaxed);
        let crs = Arc::new(Crs::parse_with(ctx, input)?);
        guard.insert(key, Arc::clone(&crs));
        Ok(crs)
    }

    fn spec(&self, ctx: &ProjContext, source: &str, target: &str) -> Result<Arc<TransformSpec>> {
        let source_crs = self.crs_for(ctx, source)?;
        let target_crs = self.crs_for(ctx, target)?;
        let source_proj = proj_definition(&source_crs);
        let target_proj = proj_definition(&target_crs);
        let key = TransformKey {
            source: source_proj.clone(),
            target: target_proj.clone(),
        };
        {
            let guard = self
                .inner
                .spec_cache
                .read()
                .map_err(|_| GeomError::Proj("变换缓存锁已损坏".to_string()))?;
            if let Some(spec) = guard.get(&key) {
                self.inner
                    .counters
                    .spec_hits
                    .fetch_add(1, Ordering::Relaxed);
                return Ok(Arc::clone(spec));
            }
        }
        let mut guard = self
            .inner
            .spec_cache
            .write()
            .map_err(|_| GeomError::Proj("变换缓存锁已损坏".to_string()))?;
        if let Some(spec) = guard.get(&key) {
            self.inner
                .counters
                .spec_hits
                .fetch_add(1, Ordering::Relaxed);
            return Ok(Arc::clone(spec));
        }
        self.inner
            .counters
            .spec_misses
            .fetch_add(1, Ordering::Relaxed);
        let analysis = analyze_operation(ctx, &source_proj, &target_proj);
        let spec = Arc::new(TransformSpec {
            info: TransformInfo {
                source: (*source_crs).clone(),
                target: (*target_crs).clone(),
                operation_name: analysis.operation_name,
                accuracy_meters: analysis.accuracy_meters,
                ballpark: analysis.ballpark,
                warnings: analysis.warnings,
            },
            source_proj,
            target_proj,
        });
        guard.insert(key, Arc::clone(&spec));
        Ok(spec)
    }
}

/// 绑定单个线程的变换会话（`!Send`）。
pub struct TransformSession<'a> {
    pipeline: &'a TransformPipeline,
    ctx: ProjContext,
    transforms: HashMap<TransformKey, Transform>,
}

impl TransformSession<'_> {
    /// 批量变换坐标；首次使用某对 CRS 时编译变换对象并缓存在会话内。
    pub fn transform_many(
        &mut self,
        source: &str,
        target: &str,
        coords: &mut [Coord],
    ) -> Result<TransformOutcome> {
        let spec = self.pipeline.spec(&self.ctx, source, target)?;
        let key = TransformKey {
            source: spec.source_proj.clone(),
            target: spec.target_proj.clone(),
        };
        if !self.transforms.contains_key(&key) {
            let compiled = self
                .ctx
                .transform(&spec.source_proj, &spec.target_proj)
                .map_err(|err| match err {
                    GeomError::Proj(message) => GeomError::Proj(format!(
                        "{} -> {}: {message}",
                        spec.info.source.name(),
                        spec.info.target.name()
                    )),
                    other => other,
                })?;
            self.transforms.insert(key.clone(), compiled);
            self.pipeline
                .inner
                .counters
                .transforms_compiled
                .fetch_add(1, Ordering::Relaxed);
        }
        let transform = self.transforms.get_mut(&key).expect("变换对象刚刚插入");
        let transformed = transform.transform_many(coords)?;
        self.pipeline
            .inner
            .counters
            .transform_calls
            .fetch_add(1, Ordering::Relaxed);
        Ok(TransformOutcome {
            transformed,
            total: coords.len(),
            info: spec.info.clone(),
            warnings: spec.info.warnings.clone(),
        })
    }

    /// 变换单个坐标。
    pub fn transform_point(&mut self, source: &str, target: &str, coord: Coord) -> Result<Coord> {
        let mut coords = [coord];
        self.transform_many(source, target, &mut coords)?;
        Ok(coords[0])
    }

    /// 当前会话已编译并缓存的变换数量。
    pub fn compiled_transform_count(&self) -> usize {
        self.transforms.len()
    }

    /// 会话使用的上下文路径配置。
    pub fn paths(&self) -> &ProjPaths {
        self.ctx.paths()
    }
}

struct OperationAnalysis {
    operation_name: Option<String>,
    accuracy_meters: Option<f64>,
    ballpark: bool,
    warnings: Vec<TransformWarning>,
}

/// 查询源 → 目标的最佳坐标操作，提取名称、精度、网格可用性与警告。
fn analyze_operation(ctx: &ProjContext, source_def: &str, target_def: &str) -> OperationAnalysis {
    let mut analysis = OperationAnalysis {
        operation_name: None,
        accuracy_meters: None,
        ballpark: false,
        warnings: Vec::new(),
    };
    let (Ok(src), Ok(dst)) = (CString::new(source_def), CString::new(target_def)) else {
        return analysis;
    };
    let raw_ctx = ctx.raw();
    unsafe {
        let src_pj = sys::proj_create(raw_ctx, src.as_ptr());
        let dst_pj = sys::proj_create(raw_ctx, dst.as_ptr());
        if src_pj.is_null() || dst_pj.is_null() {
            if !src_pj.is_null() {
                sys::proj_destroy(src_pj);
            }
            if !dst_pj.is_null() {
                sys::proj_destroy(dst_pj);
            }
            analysis.warnings.push(TransformWarning::NoOperation);
            return analysis;
        }
        let factory = sys::proj_create_operation_factory_context(raw_ctx, ptr::null());
        if factory.is_null() {
            sys::proj_destroy(src_pj);
            sys::proj_destroy(dst_pj);
            analysis.warnings.push(TransformWarning::NoOperation);
            return analysis;
        }
        // 忽略网格可用性，列出候选操作（缺失网格由后面逐个检查并作为警告上报）
        sys::proj_operation_factory_context_set_grid_availability_use(
            raw_ctx,
            factory,
            sys::PROJ_GRID_AVAILABILITY_USE_PROJ_GRID_AVAILABILITY_IGNORED,
        );
        sys::proj_operation_factory_context_set_allow_ballpark_transformations(raw_ctx, factory, 1);

        let list = sys::proj_create_operations(raw_ctx, src_pj, dst_pj, factory);
        if list.is_null() || sys::proj_list_get_count(list) <= 0 {
            analysis.warnings.push(TransformWarning::NoOperation);
        } else {
            let op = sys::proj_list_get(raw_ctx, list, 0);
            if op.is_null() {
                analysis.warnings.push(TransformWarning::NoOperation);
            } else {
                analysis.operation_name =
                    cstr_opt(sys::proj_get_name(op)).filter(|name| !name.is_empty());
                let instantiable = sys::proj_coordoperation_is_instantiable(raw_ctx, op) != 0;
                let ballpark =
                    sys::proj_coordoperation_has_ballpark_transformation(raw_ctx, op) != 0;
                let accuracy = sys::proj_coordoperation_get_accuracy(raw_ctx, op);
                if accuracy.is_finite() && (0.0..1.0e9).contains(&accuracy) {
                    analysis.accuracy_meters = Some(accuracy);
                }
                analysis.ballpark = ballpark;

                let grid_count = sys::proj_coordoperation_get_grid_used_count(raw_ctx, op);
                for index in 0..grid_count.max(0) {
                    let mut short_name: *const c_char = ptr::null();
                    let mut full_name: *const c_char = ptr::null();
                    let mut package_name: *const c_char = ptr::null();
                    let mut url: *const c_char = ptr::null();
                    let mut direct_download: i32 = 0;
                    let mut open_license: i32 = 0;
                    let mut available: i32 = 0;
                    let ok = sys::proj_coordoperation_get_grid_used(
                        raw_ctx,
                        op,
                        index,
                        &mut short_name,
                        &mut full_name,
                        &mut package_name,
                        &mut url,
                        &mut direct_download,
                        &mut open_license,
                        &mut available,
                    );
                    if ok != 0 && available == 0 {
                        let name = cstr_opt(short_name)
                            .filter(|text| !text.is_empty())
                            .or_else(|| cstr_opt(full_name))
                            .unwrap_or_else(|| format!("grid#{index}"));
                        let url = cstr_opt(url).filter(|text| !text.is_empty());
                        analysis
                            .warnings
                            .push(TransformWarning::MissingGrid { name, url });
                    }
                }
                if !instantiable {
                    analysis.warnings.push(TransformWarning::NotInstantiable);
                }
                if ballpark {
                    analysis
                        .warnings
                        .push(TransformWarning::BallparkTransformation);
                }
                sys::proj_destroy(op);
            }
            sys::proj_list_destroy(list);
        }
        sys::proj_operation_factory_context_destroy(factory);
        sys::proj_destroy(src_pj);
        sys::proj_destroy(dst_pj);
    }
    analysis
}

/// CRS 传给 PROJ 的定义：优先 PROJ 字符串，空则退回 WKT2。
fn proj_definition(crs: &Crs) -> String {
    if crs.to_proj_string().is_empty() {
        crs.to_wkt().to_string()
    } else {
        crs.to_proj_string().to_string()
    }
}

/// 缓存键规范化：`epsg:4326` / ` 4326 ` 统一为 `EPSG:4326`，其余去除首尾空白。
fn cache_key(input: &str) -> String {
    let trimmed = input.trim();
    if trimmed.chars().all(|ch| ch.is_ascii_digit()) && !trimmed.is_empty() {
        return format!("EPSG:{trimmed}");
    }
    if trimmed.len() > 5 && trimmed[..5].eq_ignore_ascii_case("EPSG:") {
        return format!("EPSG:{}", trimmed[5..].trim());
    }
    trimmed.to_string()
}

fn cstr_opt(ptr: *const c_char) -> Option<String> {
    if ptr.is_null() {
        None
    } else {
        Some(unsafe { CStr::from_ptr(ptr) }.to_string_lossy().to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    fn temp_cache(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "hgis-transform-test-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn pipeline(tag: &str) -> (TransformPipeline, std::path::PathBuf) {
        let cache = temp_cache(tag);
        let paths = ProjPaths::discover().with_cache_dir(cache.clone());
        (TransformPipeline::new(paths).unwrap(), cache)
    }

    #[test]
    fn pipeline_is_send_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<TransformPipeline>();
    }

    #[test]
    fn transform_pipeline_caches_crs_and_spec() {
        let (pipeline, cache) = pipeline("cache");
        let mut session = pipeline.session().unwrap();

        let mut coords: Vec<Coord> = (0..10)
            .map(|i| Coord::new(100.0 + i as f64, 25.0 + i as f64))
            .collect();
        let outcome = session
            .transform_many("EPSG:4326", "EPSG:3857", &mut coords)
            .unwrap();
        assert_eq!(outcome.transformed, 10);
        assert_eq!(outcome.total, 10);
        assert!(!outcome.has_warnings());
        assert_eq!(session.compiled_transform_count(), 1);

        let stats = pipeline.stats();
        assert_eq!(stats.crs_misses, 2);
        assert_eq!(stats.crs_hits, 0);
        assert_eq!(stats.spec_misses, 1);
        assert_eq!(stats.spec_hits, 0);
        assert_eq!(stats.transforms_compiled, 1);
        assert_eq!(stats.transform_calls, 1);

        // 同一会话：复用已编译变换，CRS 命中缓存
        let mut coords2: Vec<Coord> = (0..10)
            .map(|i| Coord::new(100.0 + i as f64, 25.0 + i as f64))
            .collect();
        let outcome2 = session
            .transform_many("4326", "epsg:3857", &mut coords2)
            .unwrap();
        assert_eq!(outcome2.transformed, 10);
        assert_eq!(session.compiled_transform_count(), 1);
        let stats = pipeline.stats();
        assert_eq!(stats.crs_hits, 2);
        assert_eq!(stats.crs_misses, 2);
        assert_eq!(stats.spec_hits, 1);
        assert_eq!(stats.spec_misses, 1);
        assert_eq!(stats.transforms_compiled, 1);
        assert_eq!(stats.transform_calls, 2);

        // 新会话（模拟另一线程）：共享 CRS 与元数据缓存，但重新编译自己的变换对象
        let mut session2 = pipeline.session().unwrap();
        let mut coords3: Vec<Coord> = (0..10)
            .map(|i| Coord::new(100.0 + i as f64, 25.0 + i as f64))
            .collect();
        session2
            .transform_many("EPSG:4326", "EPSG:3857", &mut coords3)
            .unwrap();
        assert_eq!(session2.compiled_transform_count(), 1);
        let stats = pipeline.stats();
        assert_eq!(stats.crs_hits, 4);
        assert_eq!(stats.spec_hits, 2);
        assert_eq!(stats.transforms_compiled, 2);
        assert_eq!(stats.transform_calls, 3);

        let _ = std::fs::remove_dir_all(cache);
    }

    #[test]
    fn ten_thousand_points_batch_is_fast() {
        let (pipeline, cache) = pipeline("perf");
        let mut session = pipeline.session().unwrap();
        let mut coords: Vec<Coord> = (0..10_000)
            .map(|i| {
                Coord::new(
                    73.0 + (i % 100) as f64 * 0.6,
                    18.0 + (i / 100) as f64 * 0.35,
                )
            })
            .collect();
        let original = coords.clone();

        let start = Instant::now();
        let outcome = session
            .transform_many("EPSG:4326", "EPSG:3857", &mut coords)
            .unwrap();
        let elapsed = start.elapsed();
        eprintln!(
            "10k EPSG:4326 -> EPSG:3857: {:?} ({:.0} pts/s)",
            elapsed,
            10_000.0 / elapsed.as_secs_f64()
        );
        assert_eq!(outcome.transformed, 10_000);
        assert_eq!(outcome.total, 10_000);
        // 验收目标：万点批量转换在调试构建下也应在 200ms 内完成（约 5 万点/秒以上）
        assert!(
            elapsed.as_millis() < 200,
            "万点批量转换耗时过长: {elapsed:?}"
        );

        // 往返精度：变换回 4326 后与原坐标误差 < 1e-9 度
        let back = session
            .transform_many("EPSG:3857", "EPSG:4326", &mut coords)
            .unwrap();
        assert_eq!(back.transformed, 10_000);
        for (got, want) in coords.iter().zip(original.iter()) {
            assert!(
                (got.x - want.x).abs() < 1e-9,
                "经度误差: {} vs {}",
                got.x,
                want.x
            );
            assert!(
                (got.y - want.y).abs() < 1e-9,
                "纬度误差: {} vs {}",
                got.y,
                want.y
            );
        }
        let _ = std::fs::remove_dir_all(cache);
    }

    #[test]
    fn warnings_are_returned_with_outcome() {
        let (pipeline, cache) = pipeline("warnings");

        // WGS84 -> ED50 没有可用的基准转换，只能 ballpark 变换
        let info = pipeline.transform_info("EPSG:4326", "EPSG:4230").unwrap();
        assert!(info.ballpark, "info = {info:?}");
        assert_eq!(
            info.warnings,
            vec![TransformWarning::BallparkTransformation]
        );
        let mut coords = [Coord::new(10.0, 50.0)];
        let outcome = pipeline
            .transform_many("EPSG:4326", "EPSG:4230", &mut coords)
            .unwrap();
        assert_eq!(outcome.transformed, 1);
        assert_eq!(outcome.warnings, outcome.info.warnings);
        assert!(
            outcome
                .warnings
                .iter()
                .any(|warning| warning.code() == "BALLPARK_TRANSFORMATION"),
            "warnings = {:?}",
            outcome.warnings
        );
        let messages: Vec<String> = outcome
            .warnings
            .iter()
            .map(TransformWarning::message)
            .collect();
        assert!(messages.iter().all(|message| !message.is_empty()));
        assert!(messages[0].contains("近似变换"), "messages = {messages:?}");

        // 2D 地理 CRS -> 纯垂直 CRS：没有可用操作
        let no_op = pipeline.transform_info("EPSG:4326", "EPSG:5703").unwrap();
        assert_eq!(no_op.warnings, vec![TransformWarning::NoOperation]);
        assert_eq!(TransformWarning::NoOperation.code(), "NO_OPERATION");

        let _ = std::fs::remove_dir_all(cache);
    }

    #[test]
    fn missing_grids_are_reported() {
        let (pipeline, cache) = pipeline("grids");
        // WGS 84 -> NAD27 需要加拿大 NTv2 网格（未随 proj.db 分发）
        let info = pipeline.transform_info("EPSG:4326", "EPSG:4267").unwrap();
        assert!(
            info.warnings
                .iter()
                .any(|warning| matches!(warning, TransformWarning::MissingGrid { .. })),
            "warnings = {:?}",
            info.warnings
        );
        assert!(
            info.warnings.contains(&TransformWarning::NotInstantiable),
            "warnings = {:?}",
            info.warnings
        );
        assert!(!info.ballpark);
        for warning in &info.warnings {
            assert!(!warning.code().is_empty());
            assert!(!warning.message().is_empty());
        }
        if let Some(TransformWarning::MissingGrid { name, url }) = info
            .warnings
            .iter()
            .find(|warning| matches!(warning, TransformWarning::MissingGrid { .. }))
        {
            assert!(!name.is_empty());
            if let Some(url) = url {
                assert!(url.starts_with("http"), "url = {url}");
            }
        }
        let _ = std::fs::remove_dir_all(cache);
    }

    #[test]
    fn shared_pipeline_is_thread_safe() {
        let (pipeline, cache) = pipeline("threads");
        let pipeline = Arc::new(pipeline);
        let threads = 4;
        let per_thread = 2_000usize;

        std::thread::scope(|scope| {
            let mut handles = Vec::new();
            for thread_id in 0..threads {
                let pipeline = Arc::clone(&pipeline);
                handles.push(scope.spawn(move || {
                    let mut session = pipeline.session().unwrap();
                    let mut coords: Vec<Coord> = (0..per_thread)
                        .map(|i| {
                            Coord::new(110.0 + i as f64 * 0.001, 30.0 + thread_id as f64 * 0.1)
                        })
                        .collect();
                    let outcome = session
                        .transform_many("EPSG:4326", "EPSG:3857", &mut coords)
                        .unwrap();
                    assert_eq!(outcome.transformed, per_thread);
                    assert!(
                        coords
                            .iter()
                            .all(|coord| coord.x.is_finite() && coord.y.is_finite())
                    );
                    // 往返验证
                    session
                        .transform_many("EPSG:3857", "EPSG:4326", &mut coords)
                        .unwrap();
                    let first = coords[0];
                    assert!((first.x - 110.0).abs() < 1e-9);
                    assert!((first.y - (30.0 + thread_id as f64 * 0.1)).abs() < 1e-9);
                }));
            }
            for handle in handles {
                handle.join().unwrap();
            }
        });

        let stats = pipeline.stats();
        // 首次访问单飞：CRS 与元数据只解析/分析一次，各线程各自编译一份变换
        assert_eq!(stats.crs_misses, 2); // 4326、3857 各解析一次
        assert_eq!(stats.crs_hits, 14); // 8 次调用 × 2 个 CRS - 2 次未命中
        assert_eq!(stats.spec_misses, 2); // 4326->3857 与 3857->4326
        assert_eq!(stats.spec_hits, 6); // 8 次调用 - 2 次未命中
        assert_eq!(stats.transforms_compiled, threads as u64 * 2);
        assert_eq!(stats.transform_calls, threads as u64 * 2);
        let _ = std::fs::remove_dir_all(cache);
    }

    #[test]
    fn transform_errors_propagate() {
        let (pipeline, cache) = pipeline("errors");
        let mut coords = [Coord::new(0.0, 0.0)];
        let err = pipeline
            .transform_many("EPSG:999999", "EPSG:3857", &mut coords)
            .unwrap_err();
        assert!(matches!(err, GeomError::Crs(_)));

        // Web Mercator 纬度超过 90° 时变换失败，返回可读错误
        let mut bad = [Coord::new(0.0, 95.0)];
        let err = pipeline
            .transform_many("EPSG:4326", "EPSG:3857", &mut bad)
            .unwrap_err();
        assert!(matches!(err, GeomError::Proj(_)), "err = {err:?}");
        assert!(err.to_string().contains("坐标变换失败"), "err = {err}");
        let _ = std::fs::remove_dir_all(cache);
    }

    #[test]
    fn session_point_helper_and_metadata() {
        let (pipeline, cache) = pipeline("point");
        let mut session = pipeline.session().unwrap();
        let point = session
            .transform_point("EPSG:4326", "EPSG:32650", Coord::new(117.0, 40.0))
            .unwrap();
        assert!((point.x - 500_000.0).abs() < 1e-6);
        assert_eq!(session.compiled_transform_count(), 1);
        let info = pipeline.transform_info("EPSG:4326", "EPSG:32650").unwrap();
        assert_eq!(info.source.epsg(), Some(4326));
        assert_eq!(info.target.epsg(), Some(32650));
        assert!(info.operation_name.is_some());
        assert!(info.accuracy_meters.is_none_or(|acc| acc >= 0.0));
        assert_eq!(session.paths(), pipeline.paths());
        let _ = std::fs::remove_dir_all(cache);
    }
}
