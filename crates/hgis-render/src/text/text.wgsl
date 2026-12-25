// HGIS 文字 SDF 着色器（T0036）：字形图集（R8Unorm SDF）采样 + 屏幕空间导数抗锯齿。
// 顶点：每字形一个实例（四个屏幕像素角点 TL/TR/BL/BR + UV 矩形 + 颜色），
// 四个顶点组成三角带四边形；片元以 fwidth 估计屏幕像素在 SDF 中的变化率，
// 并用 UV 导数给出的解析下界兜底（避免 2×2 像素块局部导数偏小造成硬跳变），
// 用 smoothstep 重建平滑边缘，因此缩放/旋转下保持抗锯齿。

struct TextParams {
    // x, y = 目标视口像素尺寸；z, w 预留。
    viewport: vec4<f32>,
    // x, y = 图集纹理尺寸；z = SDF 外扩（基础字号像素）；w 预留。
    atlas: vec4<f32>,
};

@group(0) @binding(0) var atlas_texture: texture_2d<f32>;
@group(0) @binding(1) var atlas_sampler: sampler;
@group(0) @binding(2) var<uniform> params: TextParams;

struct TextIn {
    // 角点选择：TL(0,0)、TR(1,0)、BL(0,1)、BR(1,1)。
    @location(0) corner: vec2<f32>,
};

struct GlyphIn {
    @location(1) p0: vec2<f32>,
    @location(2) p1: vec2<f32>,
    @location(3) p2: vec2<f32>,
    @location(4) p3: vec2<f32>,
    // uv = (u0, v0, u1, v1)。
    @location(5) uv: vec4<f32>,
    @location(6) color: vec4<f32>,
};

struct TextOut {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) color: vec4<f32>,
};

@vertex
fn vs_text(in: TextIn, inst: GlyphIn) -> TextOut {
    let top = mix(inst.p0, inst.p1, in.corner.x);
    let bottom = mix(inst.p2, inst.p3, in.corner.x);
    let p = mix(top, bottom, in.corner.y);
    let w = max(params.viewport.x, 1.0);
    let h = max(params.viewport.y, 1.0);
    var out: TextOut;
    out.position = vec4<f32>(p.x / w * 2.0 - 1.0, 1.0 - p.y / h * 2.0, 0.0, 1.0);
    out.uv = vec2<f32>(mix(inst.uv.x, inst.uv.z, in.corner.x), mix(inst.uv.y, inst.uv.w, in.corner.y));
    out.color = inst.color;
    return out;
}

@fragment
fn fs_text(in: TextOut) -> @location(0) vec4<f32> {
    // R8Unorm 图集：r 为归一化 SDF（0.5 为轮廓边缘，1 为内部）。
    let sdf = textureSample(atlas_texture, atlas_sampler, in.uv).r;
    // 屏幕像素在图集中的移动量（纹素数/像素）：与旋转、缩放无关，由 UV 导数精确给出。
    let dx = dpdx(in.uv) * params.atlas.xy;
    let dy = dpdy(in.uv) * params.atlas.xy;
    let texels_per_px = max(length(dx), length(dy));
    // 解析下界：SDF 归一化梯度上限为 1/(2·spread)（每基础字号像素），
    // 即每屏幕像素最多变化 texels_per_px/(2·spread)；0.75 系数使边缘更锐利。
    let analytic = texels_per_px / (2.0 * max(params.atlas.z, 1e-4)) * 0.75;
    // 2×2 像素块导数在局部平坦区域可能低估梯度，取两者较大值保证块边界不出现硬跳变。
    let w = max(max(fwidth(sdf) * 0.75, analytic), 1e-4);
    let coverage = smoothstep(0.5 - w, 0.5 + w, sdf);
    return vec4<f32>(in.color.rgb, in.color.a * coverage);
}
