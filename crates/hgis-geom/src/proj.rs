//! PROJ 静态链接接入（T0011，`feature = "proj"`）。
//!
//! - 通过 `proj-sys` 的 `bundled_proj` 特性从源码静态构建 PROJ（不依赖系统 libproj）；
//! - [`ProjPaths`] 管理 `proj.db` / 网格数据目录与运行时缓存目录，可用环境变量覆盖；
//! - [`ProjContext`] 封装 `PJ_CONTEXT`，提供 EPSG/WKT/PROJ 字符串解析与坐标变换；
//! - [`GridCache`] 在本地缺少网格时按需从 `HGIS_PROJ_GRID_URL`（默认 `https://cdn.proj.org`）下载到缓存目录。
//!
//! 线程模型：`PJ_CONTEXT` 不是线程安全的，[`ProjContext`] 与 [`Transform`] 均为 `!Send + !Sync`，
//! 每个工作线程各自创建上下文（T0013 会加入按线程的变换管线缓存）。

use std::ffi::{CStr, CString};
use std::io::Read;
use std::os::raw::c_char;
use std::path::{Path, PathBuf};
use std::ptr;
use std::rc::Rc;
use std::time::Duration;

use proj_sys as sys;

use crate::coord::Coord;
use crate::error::{GeomError, Result};

/// 默认网格下载基地址。
pub const DEFAULT_GRID_URL: &str = "https://cdn.proj.org";

/// 单个网格文件最大体积（256 MiB），防止异常响应写爆磁盘。
const MAX_GRID_BYTES: u64 = 256 * 1024 * 1024;

/// 数据目录与缓存目录配置。
///
/// 环境变量（[`ProjPaths::from_env`]）：
/// - `HGIS_PROJ_DATA`：数据目录列表（`:` 分隔），应包含 `proj.db` 与网格；
/// - `HGIS_PROJ_DB`：`proj.db` 文件路径（其所在目录会加入数据目录）；
/// - `HGIS_PROJ_CACHE`：运行时缓存目录（按需下载的网格写到这里）；
/// - `HGIS_PROJ_GRID_URL`：网格下载基地址。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjPaths {
    /// 只读数据目录（打包资源 / proj-data），按顺序查找 `proj.db` 与网格。
    pub data_dirs: Vec<PathBuf>,
    /// 可写缓存目录。
    pub cache_dir: PathBuf,
    /// 网格下载基地址。
    pub grid_url: String,
}

impl ProjPaths {
    /// 从环境变量读取配置；未设置的项使用 [`ProjPaths::discover`] 的默认值。
    pub fn from_env() -> Self {
        let mut paths = Self::discover();
        if let Ok(data) = std::env::var("HGIS_PROJ_DATA")
            && !data.trim().is_empty()
        {
            paths.data_dirs = data
                .split(':')
                .filter(|part| !part.trim().is_empty())
                .map(PathBuf::from)
                .collect();
        }
        if let Ok(db) = std::env::var("HGIS_PROJ_DB")
            && !db.trim().is_empty()
        {
            let db_path = PathBuf::from(db);
            if let Some(parent) = db_path.parent() {
                paths.data_dirs.insert(0, parent.to_path_buf());
            }
        }
        if let Ok(cache) = std::env::var("HGIS_PROJ_CACHE")
            && !cache.trim().is_empty()
        {
            paths.cache_dir = PathBuf::from(cache);
        }
        if let Ok(url) = std::env::var("HGIS_PROJ_GRID_URL")
            && !url.trim().is_empty()
        {
            paths.grid_url = url;
        }
        paths
    }

    /// 自动发现数据目录：打包资源目录（`Contents/Resources/proj`）、开发期 `target` 下
    /// proj-sys 的构建输出、以及用户数据目录。
    pub fn discover() -> Self {
        let mut data_dirs = Vec::new();
        if let Some(bundled) = Self::bundled_data_dir() {
            data_dirs.push(bundled);
        }
        for dir in Self::dev_data_dirs() {
            if !data_dirs.contains(&dir) {
                data_dirs.push(dir);
            }
        }
        if let Some(user) = Self::user_data_dir()
            && !data_dirs.contains(&user)
        {
            data_dirs.push(user);
        }
        Self {
            data_dirs,
            cache_dir: Self::default_cache_dir(),
            grid_url: DEFAULT_GRID_URL.to_string(),
        }
    }

    /// 打包后的资源目录：`<可执行文件>/../Resources/proj`（macOS `.app` 布局）。
    pub fn bundled_data_dir() -> Option<PathBuf> {
        let exe = std::env::current_exe().ok()?;
        let dir = exe.parent()?.parent()?.join("Resources").join("proj");
        dir.is_dir().then_some(dir)
    }

    /// 开发期数据目录：在工作区 `target/<profile>/build/proj-sys-*/out` 下查找 `proj.db` 所在目录。
    pub fn dev_data_dirs() -> Vec<PathBuf> {
        let mut roots = Vec::new();
        if let Ok(cwd) = std::env::current_dir() {
            roots.push(cwd);
        }
        roots.push(PathBuf::from(env!("CARGO_MANIFEST_DIR")));
        let mut dirs = Vec::new();
        for root in roots {
            let mut current = Some(root.as_path());
            while let Some(dir) = current {
                let target = dir.join("target");
                if target.is_dir() {
                    collect_proj_data_dirs(&target, &mut dirs);
                    break;
                }
                current = dir.parent();
            }
        }
        dirs
    }

    /// 默认缓存目录：macOS `~/Library/Caches/app.hgis.HGIS/proj`，其余平台 `$XDG_CACHE_HOME/hgis/proj`。
    pub fn default_cache_dir() -> PathBuf {
        if cfg!(target_os = "macos") {
            if let Ok(home) = std::env::var("HOME") {
                return PathBuf::from(home).join("Library/Caches/app.hgis.HGIS/proj");
            }
        }
        if let Ok(cache) = std::env::var("XDG_CACHE_HOME")
            && !cache.trim().is_empty()
        {
            return PathBuf::from(cache).join("hgis/proj");
        }
        std::env::temp_dir().join("hgis-proj-cache")
    }

    /// 用户数据目录：`$XDG_DATA_HOME/hgis/proj` 或 `~/.local/share/hgis/proj`。
    pub fn user_data_dir() -> Option<PathBuf> {
        if let Ok(data) = std::env::var("XDG_DATA_HOME")
            && !data.trim().is_empty()
        {
            return Some(PathBuf::from(data).join("hgis/proj"));
        }
        std::env::var("HOME")
            .ok()
            .map(|home| PathBuf::from(home).join(".local/share/hgis/proj"))
    }

    /// 设置数据目录（覆盖自动发现结果）。
    pub fn with_data_dirs(mut self, data_dirs: Vec<PathBuf>) -> Self {
        self.data_dirs = data_dirs;
        self
    }

    /// 追加一个数据目录。
    pub fn with_data_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.data_dirs.push(dir.into());
        self
    }

    /// 设置缓存目录。
    pub fn with_cache_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.cache_dir = dir.into();
        self
    }

    /// 设置网格下载基地址。
    pub fn with_grid_url(mut self, url: impl Into<String>) -> Self {
        self.grid_url = url.into();
        self
    }

    /// 查找 `proj.db`（数据目录按顺序）。
    pub fn find_proj_db(&self) -> Option<PathBuf> {
        self.data_dirs
            .iter()
            .map(|dir| dir.join("proj.db"))
            .find(|path| path.is_file())
    }

    /// 查找网格文件（先缓存目录，再只读数据目录）。
    pub fn find_grid(&self, name: &str) -> Option<PathBuf> {
        let cache = self.cache_dir.join("grids").join(name);
        if cache.is_file() {
            return Some(cache);
        }
        for dir in &self.data_dirs {
            for candidate in [dir.join(name), dir.join("grids").join(name)] {
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
        None
    }

    /// 创建缓存目录（含 `grids/`）。
    pub fn ensure_cache_dir(&self) -> Result<PathBuf> {
        let grids = self.cache_dir.join("grids");
        std::fs::create_dir_all(&grids).map_err(|err| {
            GeomError::Proj(format!("无法创建缓存目录 {}: {err}", grids.display()))
        })?;
        Ok(self.cache_dir.clone())
    }
}

/// 在 `target/<profile>/build/proj-sys-*/out` 下查找包含 `proj.db` 的目录。
fn collect_proj_data_dirs(target: &Path, out: &mut Vec<PathBuf>) {
    for profile in ["debug", "release"] {
        let build_dir = target.join(profile).join("build");
        let Ok(entries) = std::fs::read_dir(&build_dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if !name.starts_with("proj-sys") {
                continue;
            }
            // 兼容两种 cargo 构建目录布局：build/proj-sys-<hash>/out 与 build/proj-sys/<hash>/out
            let mut out_dirs = Vec::new();
            let direct = entry.path().join("out");
            if direct.is_dir() {
                out_dirs.push(direct);
            }
            if let Ok(sub_entries) = std::fs::read_dir(entry.path()) {
                for sub in sub_entries.flatten() {
                    let out = sub.path().join("out");
                    if out.is_dir() {
                        out_dirs.push(out);
                    }
                }
            }
            for out_dir in out_dirs {
                for candidate in [
                    out_dir.join("share/proj"),
                    out_dir.join("build/data"),
                    out_dir.join("proj"),
                    out_dir.clone(),
                ] {
                    if candidate.join("proj.db").is_file() && !out.contains(&candidate) {
                        out.push(candidate);
                    }
                }
            }
        }
    }
}

/// PROJ 版本信息。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjInfo {
    pub major: i32,
    pub minor: i32,
    pub patch: i32,
    pub release: String,
    pub version: String,
}

/// 已解析的 CRS 对象（由 `proj_create` 创建）。
#[derive(Debug)]
pub struct CrsDefinition {
    raw: *mut sys::PJ,
    definition: String,
}

impl CrsDefinition {
    /// 原始定义字符串。
    pub fn definition(&self) -> &str {
        &self.definition
    }
}

impl Drop for CrsDefinition {
    fn drop(&mut self) {
        if !self.raw.is_null() {
            unsafe {
                sys::proj_destroy(self.raw);
            }
        }
    }
}

struct ContextInner {
    raw: *mut sys::PJ_CONTEXT,
    paths: ProjPaths,
}

impl Drop for ContextInner {
    fn drop(&mut self) {
        if !self.raw.is_null() {
            unsafe {
                sys::proj_context_destroy(self.raw);
            }
        }
    }
}

/// PROJ 上下文（内部引用计数；`!Send + !Sync`，每个工作线程各自持有）。
///
/// `Transform` 会克隆内部句柄，因此变换对象可以安全地独立于上下文的变量生命周期存在。
#[derive(Clone)]
pub struct ProjContext {
    inner: Rc<ContextInner>,
}

impl ProjContext {
    /// 创建上下文并应用数据/缓存路径配置。
    pub fn new(paths: ProjPaths) -> Result<Self> {
        paths.ensure_cache_dir()?;
        let raw = unsafe { sys::proj_context_create() };
        if raw.is_null() {
            return Err(GeomError::Proj("无法创建 PROJ 上下文".to_string()));
        }
        let context = Self {
            inner: Rc::new(ContextInner { raw, paths }),
        };
        context.apply_paths()?;
        Ok(context)
    }

    /// 使用自动发现的路径创建上下文（含环境变量覆盖）。
    pub fn from_env() -> Result<Self> {
        Self::new(ProjPaths::from_env())
    }

    fn apply_paths(&self) -> Result<()> {
        let raw = self.inner.raw;
        let paths = &self.inner.paths;
        // 缓存目录作为 PROJ 用户可写目录
        let cache = cstring(&paths.cache_dir.to_string_lossy())?;
        unsafe {
            sys::proj_context_set_user_writable_directory(raw, cache.as_ptr(), 1);
            // 静态构建未启用 CURL/TIFF，禁用 PROJ 内置网络，网格由 GridCache 负责
            sys::proj_context_set_enable_network(raw, 0);
        }

        let mut search: Vec<CString> = Vec::new();
        for dir in &paths.data_dirs {
            if dir.is_dir() {
                search.push(cstring(&dir.to_string_lossy())?);
            }
        }
        search.push(cstring(&paths.cache_dir.to_string_lossy())?);
        let ptrs: Vec<*const c_char> = search.iter().map(|item| item.as_ptr()).collect();
        unsafe {
            sys::proj_context_set_search_paths(raw, ptrs.len() as i32, ptrs.as_ptr());
        }
        Ok(())
    }

    /// 当前路径配置。
    pub fn paths(&self) -> &ProjPaths {
        &self.inner.paths
    }

    /// 原始 `PJ_CONTEXT` 指针（供同 crate 的 CRS / 变换模块使用）。
    pub(crate) fn raw(&self) -> *mut sys::PJ_CONTEXT {
        self.inner.raw
    }

    /// 最近一次 PROJ 错误的可读文本。
    pub(crate) fn last_error_text(&self, context: impl std::fmt::Display) -> String {
        let errno = unsafe { sys::proj_context_errno(self.inner.raw) };
        format!("{context}（{}）", errno_string(errno))
    }

    /// PROJ 使用的 `proj.db` 路径。
    ///
    /// 优先返回本地数据目录中实际存在的 `proj.db`；若 PROJ 以 SQLite URI（`file:...`）方式报告则返回 `None`。
    pub fn database_path(&self) -> Option<PathBuf> {
        if let Some(local) = self.inner.paths.find_proj_db() {
            return Some(local);
        }
        let ptr = unsafe { sys::proj_context_get_database_path(self.inner.raw) };
        if ptr.is_null() {
            return None;
        }
        let text = unsafe { CStr::from_ptr(ptr) }.to_string_lossy().to_string();
        if text.is_empty() || text.starts_with("file:") {
            return None;
        }
        Some(PathBuf::from(text))
    }

    /// PROJ 版本信息。
    pub fn info(&self) -> ProjInfo {
        let info = unsafe { sys::proj_info() };
        let cstr = |ptr: *const c_char| -> String {
            if ptr.is_null() {
                String::new()
            } else {
                unsafe { CStr::from_ptr(ptr) }.to_string_lossy().to_string()
            }
        };
        ProjInfo {
            major: info.major,
            minor: info.minor,
            patch: info.patch,
            release: cstr(info.release),
            version: cstr(info.version),
        }
    }

    /// 解析 CRS 定义（`EPSG:xxxx`、WKT、PROJ 字符串等）。
    pub fn parse(&self, definition: &str) -> Result<CrsDefinition> {
        let def = cstring(definition)?;
        let raw = unsafe { sys::proj_create(self.inner.raw, def.as_ptr()) };
        if raw.is_null() {
            return Err(self.last_error(format!("无法解析 CRS 定义: {definition}")));
        }
        Ok(CrsDefinition {
            raw,
            definition: definition.to_string(),
        })
    }

    /// 创建源 → 目标的坐标变换（已按可视化轴顺序规范化）。
    pub fn transform(&self, source: &str, target: &str) -> Result<Transform> {
        Transform::create(self, source, target)
    }

    /// 批量坐标变换：对每个坐标应用同一变换，返回成功变换的坐标数。
    ///
    /// 任一坐标变换失败时立即返回错误（已变换的坐标保留）。
    pub fn transform_coords(
        &self,
        source: &str,
        target: &str,
        coords: &mut [Coord],
    ) -> Result<usize> {
        let mut transform = self.transform(source, target)?;
        transform.transform_many(coords)
    }

    fn last_error(&self, context: impl std::fmt::Display) -> GeomError {
        let errno = unsafe { sys::proj_context_errno(self.inner.raw) };
        let message = errno_string(errno);
        GeomError::Proj(format!("{context}（{message}）"))
    }
}

/// 坐标变换对象（持有上下文句柄；`!Send + !Sync`，在单个线程内使用）。
pub struct Transform {
    raw: *mut sys::PJ,
    _ctx: Rc<ContextInner>,
}

impl Transform {
    pub(crate) fn create(ctx: &ProjContext, source: &str, target: &str) -> Result<Self> {
        let src = cstring(source)?;
        let dst = cstring(target)?;
        let raw = unsafe {
            sys::proj_create_crs_to_crs(ctx.raw(), src.as_ptr(), dst.as_ptr(), ptr::null_mut())
        };
        if raw.is_null() {
            return Err(ctx.last_error(format!("无法创建变换 {source} -> {target}")));
        }
        let normalized = unsafe { sys::proj_normalize_for_visualization(ctx.raw(), raw) };
        if normalized.is_null() {
            unsafe {
                sys::proj_destroy(raw);
            }
            return Err(ctx.last_error(format!("无法规范化变换轴顺序 {source} -> {target}")));
        }
        unsafe {
            sys::proj_destroy(raw);
        }
        Ok(Self {
            raw: normalized,
            _ctx: Rc::clone(&ctx.inner),
        })
    }

    /// 正变换单个坐标（源 CRS → 目标 CRS）。
    pub fn transform(&mut self, coord: Coord) -> Result<Coord> {
        unsafe {
            sys::proj_errno_reset(self.raw);
        }
        let input = sys::PJ_COORD {
            xyzt: sys::PJ_XYZT {
                x: coord.x,
                y: coord.y,
                z: 0.0,
                t: f64::INFINITY,
            },
        };
        let output = unsafe { sys::proj_trans(self.raw, sys::PJ_DIRECTION_PJ_FWD, input) };
        let xyzt = unsafe { output.xyzt };
        if !xyzt.x.is_finite() || !xyzt.y.is_finite() {
            let errno = unsafe { sys::proj_errno(self.raw) };
            return Err(GeomError::Proj(format!(
                "坐标变换失败 ({}, {})（{}）",
                coord.x,
                coord.y,
                errno_string(errno)
            )));
        }
        Ok(Coord::new(xyzt.x, xyzt.y))
    }

    /// 批量正变换；返回成功变换的坐标数。
    pub fn transform_many(&mut self, coords: &mut [Coord]) -> Result<usize> {
        let mut count = 0usize;
        for coord in coords.iter_mut() {
            *coord = self.transform(*coord)?;
            count += 1;
        }
        Ok(count)
    }
}

impl Drop for Transform {
    fn drop(&mut self) {
        if !self.raw.is_null() {
            unsafe {
                sys::proj_destroy(self.raw);
            }
        }
    }
}

/// 网格缓存与按需下载。
#[derive(Debug, Clone)]
pub struct GridCache {
    paths: ProjPaths,
}

impl GridCache {
    /// 使用给定路径配置创建。
    pub fn new(paths: ProjPaths) -> Self {
        Self { paths }
    }

    /// 使用环境变量配置创建。
    pub fn from_env() -> Self {
        Self::new(ProjPaths::from_env())
    }

    /// 缓存网格目录（`<cache_dir>/grids`）。
    pub fn grids_dir(&self) -> PathBuf {
        self.paths.cache_dir.join("grids")
    }

    /// 查找本地网格（缓存目录优先，其次只读数据目录）。
    pub fn resolve(&self, name: &str) -> Result<Option<PathBuf>> {
        validate_grid_name(name)?;
        Ok(self.paths.find_grid(name))
    }

    /// 确保网格存在：本地已有则直接返回；否则按需下载到缓存目录。
    pub fn ensure(&self, name: &str) -> Result<PathBuf> {
        validate_grid_name(name)?;
        if let Some(path) = self.paths.find_grid(name) {
            return Ok(path);
        }
        self.download(name)
    }

    fn download(&self, name: &str) -> Result<PathBuf> {
        self.paths.ensure_cache_dir()?;
        let url = format!("{}/{}", self.paths.grid_url.trim_end_matches('/'), name);
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(15))
            .timeout(Duration::from_secs(120))
            .build();
        let response = agent
            .get(&url)
            .call()
            .map_err(|err| GeomError::Proj(format!("下载网格 {name} 失败（{url}）: {err}")))?;
        if let Some(length) = response
            .header("Content-Length")
            .and_then(|value| value.parse::<u64>().ok())
            && length > MAX_GRID_BYTES
        {
            return Err(GeomError::Proj(format!(
                "网格 {name} 体积过大（{length} 字节，上限 {MAX_GRID_BYTES}）"
            )));
        }
        let mut bytes = Vec::new();
        response
            .into_reader()
            .take(MAX_GRID_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|err| GeomError::Proj(format!("读取网格 {name} 失败: {err}")))?;
        if bytes.len() as u64 > MAX_GRID_BYTES {
            return Err(GeomError::Proj(format!(
                "网格 {name} 超过大小上限 {MAX_GRID_BYTES} 字节"
            )));
        }
        if bytes.is_empty() {
            return Err(GeomError::Proj(format!("网格 {name} 内容为空")));
        }

        let dest = self.grids_dir().join(name);
        let tmp = self
            .grids_dir()
            .join(format!(".{name}.{}.part", std::process::id()));
        std::fs::write(&tmp, &bytes).map_err(|err| {
            GeomError::Proj(format!("写入临时网格 {} 失败: {err}", tmp.display()))
        })?;
        if let Err(err) = std::fs::rename(&tmp, &dest) {
            let _ = std::fs::remove_file(&tmp);
            return Err(GeomError::Proj(format!(
                "保存网格 {} 失败: {err}",
                dest.display()
            )));
        }
        Ok(dest)
    }
}

/// 校验网格名：仅允许字母数字与 `. _ -`，禁止路径分隔符与 `..`。
fn validate_grid_name(name: &str) -> Result<()> {
    let valid = !name.is_empty()
        && name.len() <= 255
        && name != "."
        && name != ".."
        && !name.contains("..")
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'));
    if valid {
        Ok(())
    } else {
        Err(GeomError::Proj(format!("非法网格名: {name}")))
    }
}

fn cstring(value: &str) -> Result<CString> {
    CString::new(value).map_err(|_| GeomError::Proj(format!("字符串包含 NUL 字节: {value}")))
}

fn errno_string(errno: i32) -> String {
    if errno == 0 {
        return "未知错误".to_string();
    }
    let ptr = unsafe { sys::proj_errno_string(errno) };
    if ptr.is_null() {
        format!("错误码 {errno}")
    } else {
        unsafe { CStr::from_ptr(ptr) }.to_string_lossy().to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::net::TcpListener;

    fn test_paths(cache: &Path) -> ProjPaths {
        ProjPaths::discover().with_cache_dir(cache.to_path_buf())
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "hgis-proj-test-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn bundled_proj_version_and_database() {
        let cache = temp_dir("version");
        let ctx = ProjContext::new(test_paths(&cache)).unwrap();
        let info = ctx.info();
        assert!(info.major >= 9, "PROJ 主版本应 >= 9，实际 {}", info.version);
        // gdal-src 0.3 固定依赖 proj-sys 0.27（内置 PROJ 9.6.x），与 workspace 统一为该版本。
        assert!(
            info.major > 9 || info.minor >= 6,
            "PROJ 版本应 >= 9.6，实际 {}",
            info.version
        );

        let db = ctx.database_path().expect("应找到 proj.db");
        assert!(db.is_file(), "proj.db 不存在: {}", db.display());

        let crs = ctx.parse("EPSG:4326").expect("EPSG:4326 应可解析");
        assert_eq!(crs.definition(), "EPSG:4326");
        let _ = std::fs::remove_dir_all(cache);
    }

    #[test]
    fn epsg_parse_and_offline_transform() {
        let cache = temp_dir("transform");
        let ctx = ProjContext::new(test_paths(&cache)).unwrap();

        // EPSG:4326 -> EPSG:3857（球面墨卡托），与解析公式对照
        let (lon, lat) = (116.391_f64, 39.907_f64);
        let out = {
            let mut transform = ctx.transform("EPSG:4326", "EPSG:3857").unwrap();
            transform.transform(Coord::new(lon, lat)).unwrap()
        };
        let expected_x = lon * 20_037_508.342_789_244 / 180.0;
        let expected_y = ((90.0 + lat) * std::f64::consts::PI / 360.0).tan().ln() * 6_378_137.0;
        assert!((out.x - expected_x).abs() < 0.01, "x = {}", out.x);
        assert!((out.y - expected_y).abs() < 0.01, "y = {}", out.y);

        // EPSG:4326 -> EPSG:32650（WGS84 / UTM 50N）往返
        let utm = {
            let mut forward = ctx.transform("EPSG:4326", "EPSG:32650").unwrap();
            forward.transform(Coord::new(117.0, 40.0)).unwrap()
        };
        assert!(
            (utm.x - 500_000.0).abs() < 1e-6,
            "中央经线东偏移 = {}",
            utm.x
        );
        assert!(
            (4_400_000.0..4_450_000.0).contains(&utm.y),
            "UTM 北偏移异常: {}",
            utm.y
        );
        let back = {
            let mut inverse = ctx.transform("EPSG:32650", "EPSG:4326").unwrap();
            inverse.transform(utm).unwrap()
        };
        assert!((back.x - 117.0).abs() < 1e-9, "经度往返误差: {}", back.x);
        assert!((back.y - 40.0).abs() < 1e-9, "纬度往返误差: {}", back.y);

        let _ = std::fs::remove_dir_all(cache);
    }

    #[test]
    fn transform_many_batch() {
        let cache = temp_dir("batch");
        let ctx = ProjContext::new(test_paths(&cache)).unwrap();
        let mut coords: Vec<Coord> = (0..1000)
            .map(|i| Coord::new(100.0 + (i as f64) * 0.01, 20.0 + (i as f64) * 0.005))
            .collect();
        let original = coords.clone();
        let count = ctx
            .transform_coords("EPSG:4326", "EPSG:3857", &mut coords)
            .unwrap();
        assert_eq!(count, 1000);
        let back_count = ctx
            .transform_coords("EPSG:3857", "EPSG:4326", &mut coords)
            .unwrap();
        assert_eq!(back_count, 1000);
        for (got, want) in coords.iter().zip(original.iter()) {
            assert!((got.x - want.x).abs() < 1e-9);
            assert!((got.y - want.y).abs() < 1e-9);
        }
        let _ = std::fs::remove_dir_all(cache);
    }

    #[test]
    fn invalid_crs_and_coordinates_report_errors() {
        let cache = temp_dir("invalid");
        let ctx = ProjContext::new(test_paths(&cache)).unwrap();
        let err = ctx.parse("EPSG:999999").unwrap_err();
        assert!(matches!(err, GeomError::Proj(_)));
        let err = ctx.transform("EPSG:999999", "EPSG:4326").err().unwrap();
        assert!(matches!(err, GeomError::Proj(_)));
        let err = ctx.parse("not a crs").unwrap_err();
        assert!(err.to_string().contains("无法解析"));
        let _ = std::fs::remove_dir_all(cache);
    }

    #[test]
    fn paths_configuration_and_grid_resolution() {
        let root = temp_dir("paths");
        let data = root.join("data");
        let cache = root.join("cache");
        std::fs::create_dir_all(&data).unwrap();
        std::fs::write(data.join("proj.db"), b"fake").unwrap();
        std::fs::write(data.join("test_grid.tif"), b"grid").unwrap();

        let paths = ProjPaths::discover()
            .with_data_dirs(vec![data.clone()])
            .with_cache_dir(&cache)
            .with_grid_url("http://127.0.0.1:9");
        assert_eq!(paths.find_proj_db().unwrap(), data.join("proj.db"));
        assert_eq!(
            paths.find_grid("test_grid.tif").unwrap(),
            data.join("test_grid.tif")
        );

        let grid = GridCache::new(paths.clone());
        // 只读数据目录已有网格时无需联网
        assert_eq!(
            grid.ensure("test_grid.tif").unwrap(),
            data.join("test_grid.tif")
        );
        assert!(grid.ensure("../evil.tif").is_err());
        assert!(grid.ensure("nested/evil.tif").is_err());
        assert!(grid.ensure("").is_err());
        assert!(ProjPaths::default_cache_dir().ends_with("proj"));

        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn grid_cache_downloads_on_demand_and_caches() {
        let root = temp_dir("download");
        let cache = root.join("cache");
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let body = b"GRID-CONTENT-12345".to_vec();
        let server_body = body.clone();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0u8; 1024];
            let read = stream.read(&mut request).unwrap_or(0);
            let request_text = String::from_utf8_lossy(&request[..read]).to_string();
            let header = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                server_body.len()
            );
            let _ = stream.write_all(header.as_bytes());
            let _ = stream.write_all(&server_body);
            let _ = stream.flush();
            request_text
        });

        let paths = ProjPaths::discover()
            .with_data_dirs(Vec::new())
            .with_cache_dir(&cache)
            .with_grid_url(format!("http://{addr}"));
        let grid = GridCache::new(paths);
        let path = grid.ensure("us_noaa_conus.tif").unwrap();
        let request = server.join().unwrap();
        assert!(
            request.contains("GET /us_noaa_conus.tif"),
            "请求: {request}"
        );
        assert_eq!(std::fs::read(&path).unwrap(), body);
        assert_eq!(path, cache.join("grids/us_noaa_conus.tif"));

        // 第二次命中缓存，不会再次联网（服务端只接受一次连接）
        assert_eq!(grid.ensure("us_noaa_conus.tif").unwrap(), path);

        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn grid_download_failure_is_reported() {
        let root = temp_dir("fail");
        let paths = ProjPaths::discover()
            .with_data_dirs(Vec::new())
            .with_cache_dir(root.join("cache"))
            .with_grid_url("http://127.0.0.1:1");
        let grid = GridCache::new(paths);
        let err = grid.ensure("missing.tif").unwrap_err();
        assert!(matches!(err, GeomError::Proj(_)));
        assert!(err.to_string().contains("下载网格"));
        let _ = std::fs::remove_dir_all(root);
    }
}
