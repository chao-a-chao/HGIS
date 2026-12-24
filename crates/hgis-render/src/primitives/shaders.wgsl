// HGIS 基础图元着色器（T0032）：实例化点、GPU 线扩展、连接三角形、面带洞填充。
// 坐标约定：输入为像素坐标（左上角原点，x 向右、y 向下），由 viewport 统一转换为 NDC。
// 解析 AA：所有片段着色器基于像素单位的带符号距离做 1px 线性覆盖（coverage = clamp(0.5 - d, 0, 1)）。

struct Viewport {
    size: vec2<f32>,
    _pad: vec2<f32>,
};

@group(0) @binding(0)
var<uniform> viewport: Viewport;

fn to_clip(p: vec2<f32>) -> vec4<f32> {
    let w = max(viewport.size.x, 1.0);
    let h = max(viewport.size.y, 1.0);
    return vec4<f32>(p.x / w * 2.0 - 1.0, 1.0 - p.y / h * 2.0, 0.0, 1.0);
}

fn perp(v: vec2<f32>) -> vec2<f32> {
    return vec2<f32>(-v.y, v.x);
}

// ---------------------------------------------------------------------------
// 点：实例化四边形 + 圆 SDF 解析 AA
// ---------------------------------------------------------------------------

struct PointIn {
    @location(0) color: vec4<f32>,
    @location(1) position: vec2<f32>,
    @location(2) size: f32,
    @location(3) rotation: f32,
};

struct PointOut {
    @builtin(position) position: vec4<f32>,
    @location(0) local: vec2<f32>,
    @location(1) color: vec4<f32>,
    @location(2) @interpolate(flat) radius: f32,
};

@vertex
fn vs_point(in: PointIn, @builtin(vertex_index) vi: u32) -> PointOut {
    let radius = in.size * 0.5;
    let pad = 1.0;
    let corners = array<vec2<f32>, 6>(
        vec2<f32>(-1.0, -1.0), vec2<f32>(1.0, -1.0), vec2<f32>(-1.0, 1.0),
        vec2<f32>(-1.0, 1.0), vec2<f32>(1.0, -1.0), vec2<f32>(1.0, 1.0),
    );
    let local = corners[vi] * (radius + pad);
    let cs = cos(in.rotation);
    let sn = sin(in.rotation);
    let rotated = vec2<f32>(local.x * cs - local.y * sn, local.x * sn + local.y * cs);
    var out: PointOut;
    out.position = to_clip(in.position + rotated);
    out.local = local;
    out.color = in.color;
    out.radius = radius;
    return out;
}

@fragment
fn fs_point(in: PointOut) -> @location(0) vec4<f32> {
    let d = length(in.local) - in.radius;
    let coverage = clamp(0.5 - d, 0.0, 1.0);
    return vec4<f32>(in.color.rgb, in.color.a * coverage);
}

// ---------------------------------------------------------------------------
// 线段：顶点着色器按屏幕像素扩展宽度/端点；片段着色器计算盒/胶囊 SDF 解析 AA
// ---------------------------------------------------------------------------

struct SegmentIn {
    @location(0) color: vec4<f32>,
    @location(1) p0: vec2<f32>,
    @location(2) p1: vec2<f32>,
    @location(3) half_width: f32,
    @location(4) caps: vec2<f32>,
    @location(5) dash: vec4<f32>,
};

struct SegmentOut {
    @builtin(position) position: vec4<f32>,
    @location(0) local: vec2<f32>,
    @location(1) color: vec4<f32>,
    @location(2) @interpolate(flat) seg_len: f32,
    @location(3) @interpolate(flat) half_width: f32,
    @location(4) @interpolate(flat) caps: vec2<f32>,
    @location(5) @interpolate(flat) dash: vec4<f32>,
};

@vertex
fn vs_segment(in: SegmentIn, @builtin(vertex_index) vi: u32) -> SegmentOut {
    let delta = in.p1 - in.p0;
    let len = length(delta);
    let dir = select(vec2<f32>(1.0, 0.0), delta / max(len, 1.0e-6), len > 1.0e-6);
    let normal = perp(dir);
    let hw = in.half_width;
    // 圆头(1)/方头(2) 需要在端点外留出半宽；平头(0)与内部端点(3=Open)只留 1px AA 余量
    let start_ext = select(0.0, hw, in.caps.x > 0.5 && in.caps.x < 2.5);
    let end_ext = select(0.0, hw, in.caps.y > 0.5 && in.caps.y < 2.5);
    let pad = 1.0;
    let t_min = -start_ext - pad;
    let t_max = len + end_ext + pad;
    let s_min = -hw - pad;
    let s_max = hw + pad;
    let corners = array<vec2<f32>, 6>(
        vec2<f32>(0.0, 0.0), vec2<f32>(1.0, 0.0), vec2<f32>(0.0, 1.0),
        vec2<f32>(0.0, 1.0), vec2<f32>(1.0, 0.0), vec2<f32>(1.0, 1.0),
    );
    let c = corners[vi];
    let t = mix(t_min, t_max, c.x);
    let s = mix(s_min, s_max, c.y);
    let world = in.p0 + dir * t + normal * s;
    var out: SegmentOut;
    out.position = to_clip(world);
    out.local = vec2<f32>(t, s);
    out.color = in.color;
    out.seg_len = len;
    out.half_width = hw;
    out.caps = in.caps;
    out.dash = in.dash;
    return out;
}

fn sd_box(dx: f32, dy: f32) -> f32 {
    let qx = max(dx, 0.0);
    let qy = max(dy, 0.0);
    return length(vec2<f32>(qx, qy)) + min(max(dx, dy), 0.0);
}

@fragment
fn fs_segment(in: SegmentOut) -> @location(0) vec4<f32> {
    let t = in.local.x;
    let s = in.local.y;
    let hw = in.half_width;
    let len = in.seg_len;
    // 端点编码：0=Butt、1=Round、2=Square、3=Open（内部折点端，不限制该端）
    let open_start = in.caps.x > 2.5;
    let open_end = in.caps.y > 2.5;
    // 核心矩形 [0, len] × [-hw, hw] 的 x 方向带符号距离
    var dx: f32;
    if (open_start && open_end) {
        dx = -1.0e6;
    } else if (open_start) {
        dx = t - len;
    } else if (open_end) {
        dx = -t;
    } else {
        dx = max(-t, t - len);
    }
    var d = sd_box(dx, abs(s) - hw);
    // 方头：沿方向延伸半宽
    if (in.caps.x > 1.5 && in.caps.x < 2.5) {
        d = min(d, sd_box(abs(t + hw * 0.5) - hw * 0.5, abs(s) - hw));
    }
    if (in.caps.y > 1.5 && in.caps.y < 2.5) {
        d = min(d, sd_box(abs(t - len - hw * 0.5) - hw * 0.5, abs(s) - hw));
    }
    // 圆头：端点半圆
    if (in.caps.x > 0.5 && in.caps.x < 1.5) {
        d = min(d, length(vec2<f32>(t, s)) - hw);
    }
    if (in.caps.y > 0.5 && in.caps.y < 1.5) {
        d = min(d, length(vec2<f32>(t - len, s)) - hw);
    }
    // 虚线占位：in.dash = [dash, gap, offset, 0] 已传入，当前未裁剪（后续任务启用）
    let coverage = clamp(0.5 - d, 0.0, 1.0);
    return vec4<f32>(in.color.rgb, in.color.a * coverage);
}

// ---------------------------------------------------------------------------
// 连接：顶点着色器由 prev/curr/next 计算 Bevel/Miter 连接几何，片段仅对外侧边做 AA
// ---------------------------------------------------------------------------

struct JoinIn {
    @location(0) color: vec4<f32>,
    @location(1) prev: vec2<f32>,
    @location(2) curr: vec2<f32>,
    @location(3) next: vec2<f32>,
    @location(4) params: vec4<f32>,
};

struct JoinOut {
    @builtin(position) position: vec4<f32>,
    @location(0) local: vec2<f32>,
    @location(1) color: vec4<f32>,
    @location(2) @interpolate(flat) c0: vec2<f32>,
    @location(3) @interpolate(flat) c1: vec2<f32>,
    @location(4) @interpolate(flat) c2: vec2<f32>,
    @location(5) @interpolate(flat) c3: vec2<f32>,
    @location(6) @interpolate(flat) bevel: f32,
};

@vertex
fn vs_join(in: JoinIn, @builtin(vertex_index) vi: u32) -> JoinOut {
    let hw = in.params.x;
    let miter_limit = in.params.y;
    let kind = in.params.z;
    let d0 = normalize(in.curr - in.prev);
    let d1 = normalize(in.next - in.curr);
    let cross = d0.x * d1.y - d0.y * d1.x;
    let outer = -sign(cross);
    let n0 = perp(d0) * outer;
    let n1 = perp(d1) * outer;
    let a_out = in.curr + n0 * hw;
    let b_out = in.curr + n1 * hw;

    var miter_active = kind > 0.5;
    var m = in.curr;
    if (miter_active) {
        let bis = normalize(n0 + n1);
        let denom = dot(bis, n1);
        if (denom > 1.0e-4) {
            let t = hw / denom;
            if (t <= hw * miter_limit) {
                m = in.curr + bis * t;
            } else {
                miter_active = false;
            }
        } else {
            miter_active = false;
        }
    }

    let miter_indices = array<u32, 6>(0u, 1u, 2u, 0u, 2u, 3u);
    let bevel_indices = array<u32, 6>(0u, 1u, 3u, 3u, 3u, 3u);
    let corner_index = select(bevel_indices[vi], miter_indices[vi], miter_active);
    let corners = array<vec2<f32>, 4>(in.curr, a_out, m, b_out);
    let pos = corners[corner_index];

    var out: JoinOut;
    out.position = to_clip(pos);
    out.local = pos;
    out.color = in.color;
    out.c0 = in.curr;
    out.c1 = a_out;
    out.c2 = m;
    out.c3 = b_out;
    out.bevel = select(1.0, 0.0, miter_active);
    return out;
}

// 点到有向边 a→b 的带符号距离；以 inside_ref 所在侧为正（正数表示在内部）
fn edge_inside(p: vec2<f32>, a: vec2<f32>, b: vec2<f32>, inside_ref: vec2<f32>) -> f32 {
    let e = b - a;
    let l = length(e);
    if (l < 1.0e-6) {
        return 1.0e6;
    }
    let cp = e.x * (p.y - a.y) - e.y * (p.x - a.x);
    let cr = e.x * (inside_ref.y - a.y) - e.y * (inside_ref.x - a.x);
    let s = select(-1.0, 1.0, cr >= 0.0);
    return s * cp / l;
}

@fragment
fn fs_join(in: JoinOut) -> @location(0) vec4<f32> {
    var d: f32;
    if (in.bevel > 0.5) {
        // 斜切：仅外侧边 A_out→B_out 参与 AA；朝向 curr 的一侧与线段重叠，不做 AA 以免产生内部细缝
        d = edge_inside(in.local, in.c1, in.c3, in.c0);
    } else {
        // 尖角：外侧两条边 A_out→M 与 M→B_out 参与 AA
        d = min(
            edge_inside(in.local, in.c1, in.c2, in.c0),
            edge_inside(in.local, in.c2, in.c3, in.c0),
        );
    }
    let coverage = clamp(d + 0.5, 0.0, 1.0);
    return vec4<f32>(in.color.rgb, in.color.a * coverage);
}

// ---------------------------------------------------------------------------
// 面：earcut 三角形 + 边界边距离属性解析 AA
// ---------------------------------------------------------------------------

struct PolygonIn {
    @location(0) color: vec4<f32>,
    @location(1) position: vec2<f32>,
    @location(2) edge_dist: vec3<f32>,
};

struct PolygonOut {
    @builtin(position) position: vec4<f32>,
    @location(0) color: vec4<f32>,
    @location(1) edge_dist: vec3<f32>,
};

@vertex
fn vs_polygon(in: PolygonIn) -> PolygonOut {
    var out: PolygonOut;
    out.position = to_clip(in.position);
    out.color = in.color;
    out.edge_dist = in.edge_dist;
    return out;
}

@fragment
fn fs_polygon(in: PolygonOut) -> @location(0) vec4<f32> {
    let d = min(in.edge_dist.x, min(in.edge_dist.y, in.edge_dist.z));
    let coverage = clamp(d + 0.5, 0.0, 1.0);
    return vec4<f32>(in.color.rgb, in.color.a * coverage);
}
