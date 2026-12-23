//! CRS 类型与解析（T0012）。
//!
//! 统一封装地理 CRS、投影 CRS、垂直 CRS、复合 CRS 与自定义 CRS：
//! - 输入形式：`EPSG:xxxx`（或纯数字）、WKT1/WKT2、ESRI WKT、PROJ 字符串、`.prj` 文件内容；
//! - 解析与校验交给 PROJ（`proj_create`），并提取名称、类型、权威编码、WKT2 与 PROJ 字符串；
//! - 无效输入返回带原因的可读错误（[`GeomError::Crs`]）。

use std::ffi::{CStr, CString};
use std::os::raw::c_char;
use std::path::Path;

use proj_sys as sys;

use crate::error::{GeomError, Result};
use crate::proj::ProjContext;

/// CRS 大类。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CrsKind {
    /// 地理坐标系（经纬度）。
    Geographic,
    /// 投影坐标系（平面）。
    Projected,
    /// 垂直坐标系（高程）。
    Vertical,
    /// 复合坐标系（水平 + 垂直）。
    Compound,
    /// 工程/局部坐标系。
    Engineering,
    /// 其他/未知类型。
    Other,
}

impl CrsKind {
    /// 中文名称（用于 UI 与错误信息）。
    pub const fn label(self) -> &'static str {
        match self {
            Self::Geographic => "地理坐标系",
            Self::Projected => "投影坐标系",
            Self::Vertical => "垂直坐标系",
            Self::Compound => "复合坐标系",
            Self::Engineering => "工程坐标系",
            Self::Other => "其他坐标系",
        }
    }
}

/// 输入定义的方言。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CrsDialect {
    /// `EPSG:xxxx` 或纯数字。
    Epsg,
    /// OGC WKT1。
    Wkt1,
    /// ESRI WKT1（ArcGIS `.prj` 常见格式）。
    EsriWkt,
    /// OGC WKT2。
    Wkt2,
    /// PROJ 字符串（`+proj=...`）。
    ProjString,
    /// 其他/未识别。
    Other,
}

/// 坐标参考系（值对象，可克隆比较）。
#[derive(Debug, Clone)]
pub struct Crs {
    name: String,
    kind: CrsKind,
    authority: Option<String>,
    code: Option<u32>,
    dialect: CrsDialect,
    original: String,
    wkt: String,
    proj_string: String,
}

impl PartialEq for Crs {
    fn eq(&self, other: &Self) -> bool {
        self.kind == other.kind
            && self.authority == other.authority
            && self.code == other.code
            && self.proj_string == other.proj_string
    }
}

impl Eq for Crs {}

impl Crs {
    /// 由 EPSG 代码构造（如 `4326`、`3857`、`4490`、`5703`）。
    pub fn from_epsg(code: u32) -> Result<Self> {
        let mut ctx = ProjContext::from_env()?;
        Self::parse_epsg_with(&mut ctx, code)
    }

    /// 在已有上下文中由 EPSG 代码构造（复用 `proj.db` 连接）。
    pub fn parse_epsg_with(ctx: &mut ProjContext, code: u32) -> Result<Self> {
        let definition = format!("EPSG:{code}");
        Self::parse_in(ctx, &definition, &definition, CrsDialect::Epsg)
            .map_err(|err| GeomError::Crs(format!("未知的 EPSG 代码 {code}: {err}")))
    }

    /// 解析用户输入：`EPSG:xxxx` / 纯数字 / WKT1 / WKT2 / ESRI WKT / PROJ 字符串。
    pub fn from_user_input(input: &str) -> Result<Self> {
        let mut ctx = ProjContext::from_env()?;
        Self::parse_with(&mut ctx, input)
    }

    /// 在已有上下文中解析用户输入。
    pub fn parse_with(ctx: &mut ProjContext, input: &str) -> Result<Self> {
        let cleaned = clean_definition(input);
        if cleaned.is_empty() {
            return Err(GeomError::Crs(
                "CRS 定义为空（支持 EPSG:xxxx、WKT、ESRI WKT、PROJ 字符串）".to_string(),
            ));
        }
        let dialect = detect_dialect(&cleaned);
        let definition = match dialect {
            CrsDialect::Epsg => normalize_epsg(&cleaned)?,
            CrsDialect::ProjString => normalize_proj_string(&cleaned),
            CrsDialect::Wkt1 | CrsDialect::EsriWkt | CrsDialect::Wkt2 => cleaned.clone(),
            CrsDialect::Other => {
                return Err(GeomError::Crs(format!(
                    "无法识别的 CRS 定义（支持 EPSG:xxxx、WKT1/WKT2、ESRI WKT、PROJ 字符串）: {}",
                    preview(&cleaned)
                )));
            }
        };
        Self::parse_in(ctx, &definition, &cleaned, dialect)
    }

    /// 解析 WKT（自动识别 WKT1 / WKT2 / ESRI WKT）。
    pub fn from_wkt(wkt: &str) -> Result<Self> {
        let cleaned = clean_definition(wkt);
        let dialect = match detect_dialect(&cleaned) {
            CrsDialect::Wkt1 | CrsDialect::EsriWkt | CrsDialect::Wkt2 => detect_dialect(&cleaned),
            _ => {
                return Err(GeomError::Crs(format!(
                    "不是有效的 WKT 定义: {}",
                    preview(&cleaned)
                )));
            }
        };
        let mut ctx = ProjContext::from_env()?;
        Self::parse_in(&mut ctx, &cleaned, &cleaned, dialect)
    }

    /// 按 ESRI WKT 解析（ArcGIS `.prj` 格式）。
    pub fn from_esri_wkt(wkt: &str) -> Result<Self> {
        let cleaned = clean_definition(wkt);
        if cleaned.is_empty() {
            return Err(GeomError::Crs("ESRI WKT 定义为空".to_string()));
        }
        let mut ctx = ProjContext::from_env()?;
        Self::parse_in(&mut ctx, &cleaned, &cleaned, CrsDialect::EsriWkt)
    }

    /// 由 PROJ 字符串解析（自动补全 `+type=crs`）。
    pub fn from_proj_string(definition: &str) -> Result<Self> {
        let cleaned = clean_definition(definition);
        if !cleaned.starts_with('+') {
            return Err(GeomError::Crs(format!(
                "PROJ 字符串应以 '+' 开头: {}",
                preview(&cleaned)
            )));
        }
        let mut ctx = ProjContext::from_env()?;
        let normalized = normalize_proj_string(&cleaned);
        Self::parse_in(&mut ctx, &normalized, &cleaned, CrsDialect::ProjString)
    }

    /// 解析 `.prj` 文件内容（去除 BOM / 首尾空白 / NUL）。
    pub fn parse_prj(content: &str) -> Result<Self> {
        let cleaned = clean_definition(content);
        if cleaned.is_empty() {
            return Err(GeomError::Crs("空的 .prj 文件内容".to_string()));
        }
        Self::from_user_input(&cleaned)
    }

    /// 读取并解析 `.prj` 文件。
    pub fn from_prj_file(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let text = std::fs::read_to_string(path).map_err(|err| {
            GeomError::Crs(format!("读取 .prj 文件失败 {}: {err}", path.display()))
        })?;
        Self::parse_prj(&text)
    }

    fn parse_in(
        ctx: &mut ProjContext,
        definition: &str,
        original: &str,
        dialect: CrsDialect,
    ) -> Result<Self> {
        let def = CString::new(definition)
            .map_err(|_| GeomError::Crs("CRS 定义包含非法 NUL 字节".to_string()))?;
        let raw = unsafe { sys::proj_create(ctx.raw(), def.as_ptr()) };
        if raw.is_null() {
            let reason = ctx.last_error_text("PROJ 无法解析该定义");
            return Err(GeomError::Crs(format!(
                "{reason}; 输入: {}",
                preview(original)
            )));
        }
        let result = Self::extract(ctx, raw, definition, original, dialect);
        unsafe {
            sys::proj_destroy(raw);
        }
        result
    }

    fn extract(
        ctx: &mut ProjContext,
        raw: *mut sys::PJ,
        definition: &str,
        original: &str,
        dialect: CrsDialect,
    ) -> Result<Self> {
        if unsafe { sys::proj_is_crs(raw) } == 0 {
            return Err(GeomError::Crs(format!(
                "定义不是坐标参考系: {}",
                preview(original)
            )));
        }
        let name = cstr_opt(unsafe { sys::proj_get_name(raw) })
            .filter(|text| !text.is_empty())
            .unwrap_or_else(|| preview(definition));
        let kind = match unsafe { sys::proj_get_type(raw) } {
            sys::PJ_TYPE_PJ_TYPE_GEOGRAPHIC_2D_CRS
            | sys::PJ_TYPE_PJ_TYPE_GEOGRAPHIC_3D_CRS
            | sys::PJ_TYPE_PJ_TYPE_GEOGRAPHIC_CRS
            | sys::PJ_TYPE_PJ_TYPE_GEODETIC_CRS
            | sys::PJ_TYPE_PJ_TYPE_GEOCENTRIC_CRS => CrsKind::Geographic,
            sys::PJ_TYPE_PJ_TYPE_PROJECTED_CRS | sys::PJ_TYPE_PJ_TYPE_DERIVED_PROJECTED_CRS => {
                CrsKind::Projected
            }
            sys::PJ_TYPE_PJ_TYPE_VERTICAL_CRS => CrsKind::Vertical,
            sys::PJ_TYPE_PJ_TYPE_COMPOUND_CRS => CrsKind::Compound,
            sys::PJ_TYPE_PJ_TYPE_ENGINEERING_CRS => CrsKind::Engineering,
            _ => CrsKind::Other,
        };
        let authority =
            cstr_opt(unsafe { sys::proj_get_id_auth_name(raw, 0) }).filter(|text| !text.is_empty());
        let code = cstr_opt(unsafe { sys::proj_get_id_code(raw, 0) })
            .and_then(|text| text.parse::<u32>().ok());

        let wkt = cstr_opt(unsafe {
            sys::proj_as_wkt(
                ctx.raw(),
                raw,
                sys::PJ_WKT_TYPE_PJ_WKT2_2019,
                std::ptr::null(),
            )
        })
        .unwrap_or_default();
        let proj_string = cstr_opt(unsafe {
            sys::proj_as_proj_string(
                ctx.raw(),
                raw,
                sys::PJ_PROJ_STRING_TYPE_PJ_PROJ_5,
                std::ptr::null(),
            )
        })
        .unwrap_or_default();

        Ok(Self {
            name,
            kind,
            authority,
            code,
            dialect,
            original: original.to_string(),
            wkt,
            proj_string,
        })
    }

    /// CRS 名称。
    pub fn name(&self) -> &str {
        &self.name
    }

    /// CRS 大类。
    pub fn kind(&self) -> CrsKind {
        self.kind
    }

    /// 权威机构（如 `EPSG`）。
    pub fn authority(&self) -> Option<&str> {
        self.authority.as_deref()
    }

    /// 权威代码（如 `4326`）。
    pub fn code(&self) -> Option<u32> {
        self.code
    }

    /// 是否为 `EPSG:xxxx` 形式（含权威代码）。
    pub fn epsg(&self) -> Option<u32> {
        match self.authority.as_deref() {
            Some(auth) if auth.eq_ignore_ascii_case("EPSG") => self.code,
            _ => None,
        }
    }

    /// 输入方言。
    pub fn dialect(&self) -> CrsDialect {
        self.dialect
    }

    /// 原始输入（清洗后）。
    pub fn original(&self) -> &str {
        &self.original
    }

    /// WKT2:2019 表示。
    pub fn to_wkt(&self) -> &str {
        &self.wkt
    }

    /// PROJ 字符串表示（可用于 `proj_create_crs_to_crs` 等）。
    pub fn to_proj_string(&self) -> &str {
        &self.proj_string
    }

    /// 是否地理坐标系。
    pub fn is_geographic(&self) -> bool {
        self.kind == CrsKind::Geographic
    }

    /// 是否投影坐标系。
    pub fn is_projected(&self) -> bool {
        self.kind == CrsKind::Projected
    }

    /// 是否垂直坐标系。
    pub fn is_vertical(&self) -> bool {
        self.kind == CrsKind::Vertical
    }

    /// 是否复合坐标系。
    pub fn is_compound(&self) -> bool {
        self.kind == CrsKind::Compound
    }

    /// 判断两个 CRS 是否语义等价（忽略轴顺序差异）。
    pub fn is_equivalent(&self, other: &Crs) -> Result<bool> {
        let ctx = ProjContext::from_env()?;
        let left = CString::new(self.proj_string.as_str())
            .map_err(|_| GeomError::Crs("CRS 定义包含非法 NUL 字节".to_string()))?;
        let right = CString::new(other.proj_string.as_str())
            .map_err(|_| GeomError::Crs("CRS 定义包含非法 NUL 字节".to_string()))?;
        let a = unsafe { sys::proj_create(ctx.raw(), left.as_ptr()) };
        if a.is_null() {
            return Err(GeomError::Crs(ctx.last_error_text("无法重建左侧 CRS")));
        }
        let b = unsafe { sys::proj_create(ctx.raw(), right.as_ptr()) };
        if b.is_null() {
            unsafe { sys::proj_destroy(a) };
            return Err(GeomError::Crs(ctx.last_error_text("无法重建右侧 CRS")));
        }
        let equivalent = unsafe {
            sys::proj_is_equivalent_to(
                a,
                b,
                sys::PJ_COMPARISON_CRITERION_PJ_COMP_EQUIVALENT_EXCEPT_AXIS_ORDER_GEOGCRS,
            )
        };
        unsafe {
            sys::proj_destroy(a);
            sys::proj_destroy(b);
        }
        Ok(equivalent != 0)
    }
}

/// 清洗输入：去掉 UTF-8 BOM、首尾空白与结尾 NUL。
fn clean_definition(input: &str) -> String {
    input
        .trim_start_matches('\u{feff}')
        .trim_matches(|ch: char| ch.is_whitespace() || ch == '\0')
        .to_string()
}

/// 识别输入方言。
fn detect_dialect(input: &str) -> CrsDialect {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return CrsDialect::Other;
    }
    if trimmed
        .get(..5)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("EPSG:"))
        || (!trimmed.is_empty() && trimmed.chars().all(|ch| ch.is_ascii_digit()))
    {
        return CrsDialect::Epsg;
    }
    if trimmed.starts_with('+') {
        return CrsDialect::ProjString;
    }
    let upper = trimmed.to_ascii_uppercase();
    if upper.starts_with("PROJCRS[")
        || upper.starts_with("GEOGCRS[")
        || upper.starts_with("GEODCRS[")
        || upper.starts_with("VERTCRS[")
        || upper.starts_with("COMPOUNDCRS[")
        || upper.starts_with("ENGCRS[")
        || upper.starts_with("BOUNDCRS[")
        || upper.starts_with("DERIVEDPROJCRS[")
    {
        return CrsDialect::Wkt2;
    }
    if upper.starts_with("PROJCS[")
        || upper.starts_with("GEOGCS[")
        || upper.starts_with("GEOCCS[")
        || upper.starts_with("VERT_CS[")
        || upper.starts_with("COMPD_CS[")
        || upper.starts_with("LOCAL_CS[")
    {
        // ESRI WKT1 特征：GCS_/D_ 前缀名称，或 ArcGIS 特有投影参数
        if upper.contains("GCS_")
            || upper.contains("D_")
            || upper.contains("MERCATOR_AUXILIARY_SPHERE")
            || upper.contains("AUXILIARY_SPHERE_TYPE")
            || upper.contains("CGCS2000")
        {
            return CrsDialect::EsriWkt;
        }
        return CrsDialect::Wkt1;
    }
    CrsDialect::Other
}

/// 规范化 EPSG 输入为 `EPSG:<code>`。
fn normalize_epsg(input: &str) -> Result<String> {
    let code_text = input
        .get(..5)
        .filter(|prefix| prefix.eq_ignore_ascii_case("EPSG:"))
        .map(|_| input[5..].trim())
        .unwrap_or(input.trim());
    let code: u32 = code_text
        .parse()
        .map_err(|_| GeomError::Crs(format!("EPSG 代码无效: {input}")))?;
    if code == 0 {
        return Err(GeomError::Crs("EPSG 代码无效: 0".to_string()));
    }
    Ok(format!("EPSG:{code}"))
}

/// 为 PROJ 字符串补全 `+type=crs`（PROJ 9 要求）。
fn normalize_proj_string(input: &str) -> String {
    let trimmed = input.trim();
    if trimmed.contains("type=crs") {
        trimmed.to_string()
    } else {
        format!("{trimmed} +type=crs")
    }
}

fn preview(input: &str) -> String {
    let mut text: String = input.chars().take(60).collect();
    if input.chars().count() > 60 {
        text.push('…');
    }
    text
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

    const ESRI_WGS84_GEOG: &str = r#"GEOGCS["GCS_WGS_1984",DATUM["D_WGS_1984",SPHEROID["WGS_1984",6378137.0,298.257223563]],PRIMEM["Greenwich",0.0],UNIT["Degree",0.0174532925199433]]"#;

    const ESRI_WEB_MERCATOR: &str = r#"PROJCS["WGS_1984_Web_Mercator_Auxiliary_Sphere",GEOGCS["GCS_WGS_1984",DATUM["D_WGS_1984",SPHEROID["WGS_1984",6378137.0,298.257223563]],PRIMEM["Greenwich",0.0],UNIT["Degree",0.0174532925199433]],PROJECTION["Mercator_Auxiliary_Sphere"],PARAMETER["False_Easting",0.0],PARAMETER["False_Northing",0.0],PARAMETER["Central_Meridian",0.0],PARAMETER["Standard_Parallel_1",0.0],PARAMETER["Auxiliary_Sphere_Type",0.0],UNIT["Meter",1.0]]"#;

    const ESRI_CGCS2000_GK_114E: &str = r#"PROJCS["CGCS2000_3_Degree_GK_CM_114E",GEOGCS["GCS_China_Geodetic_Coordinate_System_2000",DATUM["D_China_2000",SPHEROID["CGCS2000",6378137.0,298.257222101]],PRIMEM["Greenwich",0.0],UNIT["Degree",0.0174532925199433]],PROJECTION["Gauss_Kruger"],PARAMETER["False_Easting",500000.0],PARAMETER["False_Northing",0.0],PARAMETER["Central_Meridian",114.0],PARAMETER["Scale_Factor",1.0],PARAMETER["Latitude_Of_Origin",0.0],UNIT["Meter",1.0]]"#;

    #[test]
    fn epsg_common_codes_parse() {
        let wgs84 = Crs::from_epsg(4326).unwrap();
        assert_eq!(wgs84.kind(), CrsKind::Geographic);
        assert_eq!(wgs84.authority(), Some("EPSG"));
        assert_eq!(wgs84.code(), Some(4326));
        assert_eq!(wgs84.epsg(), Some(4326));
        assert!(wgs84.name().contains("WGS 84"), "name = {}", wgs84.name());
        assert!(wgs84.to_proj_string().contains("longlat"));
        assert!(
            wgs84.to_wkt().starts_with("GEOGCRS["),
            "wkt = {}",
            wgs84.to_wkt()
        );

        let web = Crs::from_epsg(3857).unwrap();
        assert_eq!(web.kind(), CrsKind::Projected);
        assert!(web.is_projected());
        assert_eq!(web.epsg(), Some(3857));
        assert!(web.to_proj_string().contains("3857") || web.to_proj_string().contains("merc"));

        let utm50 = Crs::from_epsg(32650).unwrap();
        assert_eq!(utm50.kind(), CrsKind::Projected);
        assert_eq!(utm50.epsg(), Some(32650));
        assert!(
            utm50.to_proj_string().contains("utm"),
            "{}",
            utm50.to_proj_string()
        );

        let cgcs2000 = Crs::from_epsg(4490).unwrap();
        assert_eq!(cgcs2000.kind(), CrsKind::Geographic);
        assert_eq!(cgcs2000.epsg(), Some(4490));
        assert!(cgcs2000.name().contains("CGCS2000") || cgcs2000.name().contains("China"));
    }

    #[test]
    fn epsg_input_forms_are_equivalent() {
        let by_code = Crs::from_epsg(4326).unwrap();
        let by_upper = Crs::from_user_input("EPSG:4326").unwrap();
        let by_lower = Crs::from_user_input("epsg:4326").unwrap();
        let by_digits = Crs::from_user_input(" 4326 ").unwrap();
        assert_eq!(by_code, by_upper);
        assert_eq!(by_code, by_lower);
        assert_eq!(by_code, by_digits);
        assert_eq!(by_digits.dialect(), CrsDialect::Epsg);
        assert_eq!(by_digits.original(), "4326");
    }

    #[test]
    fn vertical_crs_parses() {
        // EPSG:5773 = EGM96 height；EPSG:5703 = NAVD88 height
        let egm96 = Crs::from_epsg(5773).unwrap();
        assert_eq!(egm96.kind(), CrsKind::Vertical);
        assert!(egm96.is_vertical());
        assert!(egm96.name().contains("EGM96"), "name = {}", egm96.name());
        assert!(
            egm96.to_wkt().starts_with("VERTCRS["),
            "wkt = {}",
            egm96.to_wkt()
        );
        assert_eq!(egm96.epsg(), Some(5773));

        let navd88 = Crs::from_epsg(5703).unwrap();
        assert_eq!(navd88.kind(), CrsKind::Vertical);
        assert!(navd88.name().contains("NAVD88"), "name = {}", navd88.name());
    }

    #[test]
    fn compound_crs_parses() {
        // NAD83 + NAVD88 height
        let compound = Crs::from_epsg(5498).unwrap();
        assert_eq!(compound.kind(), CrsKind::Compound);
        assert!(compound.is_compound());
        assert_eq!(compound.epsg(), Some(5498));
    }

    #[test]
    fn esri_wkt_geographic_parses() {
        let crs = Crs::from_user_input(ESRI_WGS84_GEOG).unwrap();
        assert_eq!(crs.kind(), CrsKind::Geographic);
        assert_eq!(crs.dialect(), CrsDialect::EsriWkt);
        assert!(crs.name().contains("WGS"), "name = {}", crs.name());
        assert!(
            crs.to_proj_string().contains("longlat"),
            "{}",
            crs.to_proj_string()
        );
        assert!(crs.is_equivalent(&Crs::from_epsg(4326).unwrap()).unwrap());

        let explicit = Crs::from_esri_wkt(ESRI_WGS84_GEOG).unwrap();
        assert_eq!(explicit.kind(), CrsKind::Geographic);
        assert_eq!(explicit.dialect(), CrsDialect::EsriWkt);
    }

    #[test]
    fn esri_wkt_projected_parses() {
        let crs = Crs::from_user_input(ESRI_WEB_MERCATOR).unwrap();
        assert_eq!(crs.kind(), CrsKind::Projected);
        assert_eq!(crs.dialect(), CrsDialect::EsriWkt);
        assert!(crs.name().contains("Mercator"), "name = {}", crs.name());
        assert!(
            crs.is_equivalent(&Crs::from_epsg(3857).unwrap()).unwrap(),
            "ESRI Web Mercator 应与 EPSG:3857 等价"
        );
        assert!(
            crs.to_proj_string().contains("merc"),
            "{}",
            crs.to_proj_string()
        );
        assert!(crs.is_projected());
    }

    #[test]
    fn esri_wkt_cgcs2000_gk_usable_for_transform() {
        let crs = Crs::from_user_input(ESRI_CGCS2000_GK_114E).unwrap();
        assert_eq!(crs.kind(), CrsKind::Projected);
        assert_eq!(crs.dialect(), CrsDialect::EsriWkt);
        assert!(crs.name().contains("CGCS2000"), "name = {}", crs.name());
        assert!(
            crs.to_proj_string().contains("tmerc"),
            "proj = {}",
            crs.to_proj_string()
        );

        // 用解析出的 ESRI WKT 做真实变换：中央经线 114°E 上东偏移应为 500000
        let mut ctx = ProjContext::from_env().unwrap();
        let mut transform = ctx
            .transform("EPSG:4490", crs.to_proj_string())
            .expect("应能建立变换");
        let out = transform.transform(crate::Coord::new(114.0, 30.0)).unwrap();
        assert!((out.x - 500_000.0).abs() < 1e-3, "easting = {}", out.x);
        assert!(out.y.is_finite());
    }

    #[test]
    fn wkt2_round_trip_and_equivalence() {
        let utm50 = Crs::from_epsg(32650).unwrap();
        assert!(
            utm50.to_wkt().starts_with("PROJCRS["),
            "wkt = {}",
            utm50.to_wkt()
        );

        let parsed = Crs::from_wkt(utm50.to_wkt()).unwrap();
        assert_eq!(parsed.kind(), CrsKind::Projected);
        assert_eq!(parsed.dialect(), CrsDialect::Wkt2);
        assert_eq!(parsed.epsg(), Some(32650));
        assert!(parsed.is_equivalent(&utm50).unwrap());
        assert_eq!(parsed, utm50);

        let geographic = Crs::from_epsg(4326).unwrap();
        let parsed_geo = Crs::from_wkt(geographic.to_wkt()).unwrap();
        assert_eq!(parsed_geo.kind(), CrsKind::Geographic);
        assert!(parsed_geo.is_equivalent(&geographic).unwrap());
    }

    #[test]
    fn custom_proj_string_parses() {
        let utm =
            Crs::from_user_input("+proj=utm +zone=50 +datum=WGS84 +units=m +no_defs").unwrap();
        assert_eq!(utm.kind(), CrsKind::Projected);
        assert_eq!(utm.dialect(), CrsDialect::ProjString);
        assert!(utm.to_proj_string().contains("utm"));

        let geo = Crs::from_proj_string("+proj=longlat +datum=WGS84 +no_defs").unwrap();
        assert_eq!(geo.kind(), CrsKind::Geographic);
        assert!(geo.to_proj_string().contains("longlat"));

        let err = Crs::from_proj_string("EPSG:4326").unwrap_err();
        assert!(err.to_string().contains("PROJ 字符串"));
    }

    #[test]
    fn prj_content_and_file_parse() {
        let content = format!("\u{feff}  {ESRI_WGS84_GEOG}\r\n\0");
        let crs = Crs::parse_prj(&content).unwrap();
        assert_eq!(crs.kind(), CrsKind::Geographic);
        assert_eq!(crs.dialect(), CrsDialect::EsriWkt);

        let dir = std::env::temp_dir().join(format!("hgis-crs-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("sample.prj");
        std::fs::write(&path, ESRI_CGCS2000_GK_114E).unwrap();
        let from_file = Crs::from_prj_file(&path).unwrap();
        assert_eq!(from_file.kind(), CrsKind::Projected);
        assert!(from_file.name().contains("CGCS2000"));

        let missing = Crs::from_prj_file(dir.join("missing.prj")).unwrap_err();
        assert!(missing.to_string().contains("读取 .prj 文件失败"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn invalid_inputs_report_readable_errors() {
        let err = Crs::from_epsg(999_999).unwrap_err();
        assert!(matches!(err, GeomError::Crs(_)));
        let text = err.to_string();
        assert!(text.contains("999999"), "text = {text}");

        let err = Crs::from_user_input("not a crs").unwrap_err();
        let text = err.to_string();
        assert!(text.contains("无法识别"), "text = {text}");
        assert!(text.contains("EPSG"), "text = {text}");

        let err = Crs::from_user_input("   ").unwrap_err();
        assert!(err.to_string().contains("为空"));

        let err = Crs::from_user_input("EPSG:abc").unwrap_err();
        assert!(err.to_string().contains("EPSG 代码无效"));

        let err = Crs::from_user_input("GEOGCS[\"broken\"").unwrap_err();
        assert!(matches!(err, GeomError::Crs(_)));
        assert!(err.to_string().contains("PROJ 无法解析"), "text = {err}");

        let err = Crs::from_wkt("+proj=longlat").unwrap_err();
        assert!(err.to_string().contains("不是有效的 WKT"));

        let err = Crs::parse_prj("\u{feff}  ").unwrap_err();
        assert!(err.to_string().contains("空的 .prj"));
    }
}
