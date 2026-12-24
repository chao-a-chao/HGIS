//! `.prj` 坐标系文件解析：读取 WKT/ESRI WKT 并归一化为 CRS 定义字符串。

use hgis_geom::Crs;

/// 解析 `.prj` 文件字节内容（UTF-8 优先，非法时按 Windows-1252 解码）。
pub fn parse_prj_bytes(bytes: &[u8]) -> std::result::Result<Crs, String> {
    let text = match std::str::from_utf8(bytes) {
        Ok(text) => text.to_string(),
        Err(_) => {
            let (decoded, _) = encoding_rs::WINDOWS_1252.decode_without_bom_handling(bytes);
            decoded.into_owned()
        }
    };
    Crs::parse_prj(&text).map_err(|err| err.to_string())
}

/// 将 CRS 归一化为可存入要素集合的定义字符串（优先 `EPSG:xxxx`，否则 PROJ 字符串/WKT）。
///
/// 部分 `.prj`（如无 `AUTHORITY` 的 ESRI WKT）经 PROJ 解析后没有权威代码，
/// 此时按 PROJ 字符串对常见地理坐标系做有限识别，仍无法识别则保留 PROJ 字符串/WKT。
pub fn crs_definition(crs: &Crs) -> String {
    if let Some(code) = crs.epsg() {
        return format!("EPSG:{code}");
    }
    let proj = crs.to_proj_string();
    if let Some(code) = known_epsg_from_proj(proj) {
        return format!("EPSG:{code}");
    }
    if !proj.is_empty() {
        proj.to_string()
    } else {
        crs.to_wkt().to_string()
    }
}

/// 对常见地理坐标系 PROJ 字符串的有限识别（仅用于无权威代码的 `.prj`）。
fn known_epsg_from_proj(proj: &str) -> Option<u32> {
    if !proj.contains("+proj=longlat") {
        return None;
    }
    if proj.contains("+datum=WGS84") || proj.contains("+ellps=WGS84") {
        return Some(4326);
    }
    if proj.contains("+datum=CGCS2000") {
        return Some(4490);
    }
    if proj.contains("+ellps=krass") {
        return Some(4214);
    }
    if proj.contains("+ellps=IAU76") {
        return Some(4610);
    }
    None
}
