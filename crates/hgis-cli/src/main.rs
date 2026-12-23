//! L6 · 命令行入口：与引擎同构的 headless 入口（T2080 实现）。

fn main() {
    let layers = [
        hgis_core::LAYER,
        hgis_geom::LAYER,
        hgis_data::LAYER,
        hgis_map::LAYER,
        hgis_analysis::LAYER,
        hgis_gp::LAYER,
        hgis_engine::LAYER,
    ];
    println!(
        "hgis-cli {} (layers: {layers:?}, not implemented yet)",
        env!("CARGO_PKG_VERSION")
    );
}
