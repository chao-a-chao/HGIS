//! L6 · MCP 服务器入口：stdio JSON-RPC（T2081 实现）。

fn main() {
    let layers = [hgis_core::LAYER, hgis_gp::LAYER, hgis_engine::LAYER];
    println!(
        "hgis-mcp {} (layers: {layers:?}, not implemented yet)",
        env!("CARGO_PKG_VERSION")
    );
}
