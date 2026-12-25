// HGIS 栅格着色器（T0035）：瓦片纹理采样 + 256 级拉伸 LUT 查表。
// 坐标约定：顶点输入为屏幕像素坐标（左上角原点），由 viewport 转换为 NDC；
// 瓦片纹理 Rgba8Unorm：RGB = 按值域归一化的波段值，A = NoData 掩膜（0 = 透明）。
// 模式：mode = 0 单波段 LUT 上色；mode = 1 RGB 直通（波段组合占位）。

struct RasterParams {
    viewport: vec2<f32>,
    mode: u32,
    opacity: f32,
};

@group(0) @binding(0) var tile_texture: texture_2d<f32>;
@group(0) @binding(1) var tile_sampler: sampler;
@group(0) @binding(2) var lut_texture: texture_2d<f32>;
@group(0) @binding(3) var<uniform> params: RasterParams;

struct RasterIn {
    @location(0) position: vec2<f32>,
    @location(1) uv: vec2<f32>,
};

struct RasterOut {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_raster(in: RasterIn) -> RasterOut {
    let w = max(params.viewport.x, 1.0);
    let h = max(params.viewport.y, 1.0);
    var out: RasterOut;
    out.position = vec4<f32>(in.position.x / w * 2.0 - 1.0, 1.0 - in.position.y / h * 2.0, 0.0, 1.0);
    out.uv = in.uv;
    return out;
}

@fragment
fn fs_raster(in: RasterOut) -> @location(0) vec4<f32> {
    let texel = textureSample(tile_texture, tile_sampler, in.uv);
    if (params.mode == 0u) {
        // LUT 查表：索引 = 归一化值（0..1）→ 256 级纹理的条目中心（避免相邻条目插值）。
        let index = clamp(texel.r, 0.0, 1.0);
        let lut_uv = vec2<f32>((index * 255.0 + 0.5) / 256.0, 0.5);
        let lut = textureSampleLevel(lut_texture, tile_sampler, lut_uv, 0.0);
        return vec4<f32>(lut.rgb, lut.a * texel.a * params.opacity);
    }
    return vec4<f32>(texel.rgb, texel.a * params.opacity);
}
