//! 瓦片裁剪：折线按矩形裁剪（Liang-Barsky），多边形按矩形裁剪（Sutherland-Hodgman 逐边裁剪，保留洞）。
//!
//! 裁剪结果为世界坐标；多边形裁剪后若环退化（< 3 个不同顶点）则丢弃该部件。

use hgis_geom::{Coord, Extent, LineString, Polygon};

/// 裁剪折线到矩形：返回落在矩形内的子段序列（可能为空或多段）。
///
/// 连续落在矩形内的线段合并为一段（共享端点）；离开矩形后再进入则另起一段。
pub fn clip_line(line: &LineString, rect: &Extent) -> Vec<Vec<Coord>> {
    let mut segments: Vec<Vec<Coord>> = Vec::new();
    let mut current: Vec<Coord> = Vec::new();
    for pair in line.coords.windows(2) {
        let (a, b) = (pair[0], pair[1]);
        let Some((t0, t1)) = liang_barsky(a, b, rect) else {
            if current.len() >= 2 {
                segments.push(std::mem::take(&mut current));
            } else {
                current.clear();
            }
            continue;
        };
        let p0 = lerp(a, b, t0);
        let p1 = lerp(a, b, t1);
        // 线段起点在矩形内且当前段未结束：与上一段连续（共享端点）
        if t0 > 0.0 && current.len() >= 2 {
            segments.push(std::mem::take(&mut current));
        }
        if current.is_empty() {
            current.push(p0);
        }
        if current
            .last()
            .is_none_or(|last| (last.x - p1.x).abs() > 1e-12 || (last.y - p1.y).abs() > 1e-12)
        {
            current.push(p1);
        }
        if t1 < 1.0 {
            // 线段终点被裁：当前段到此结束
            if current.len() >= 2 {
                segments.push(std::mem::take(&mut current));
            } else {
                current.clear();
            }
        }
    }
    if current.len() >= 2 {
        segments.push(current);
    }
    segments
}

fn lerp(a: Coord, b: Coord, t: f64) -> Coord {
    Coord::new(a.x + (b.x - a.x) * t, a.y + (b.y - a.y) * t)
}

/// Liang-Barsky 线段裁剪：返回参数区间 `(t0, t1)`（0..=1），不相交返回 `None`。
fn liang_barsky(a: Coord, b: Coord, rect: &Extent) -> Option<(f64, f64)> {
    let dx = b.x - a.x;
    let dy = b.y - a.y;
    let mut t0 = 0.0f64;
    let mut t1 = 1.0f64;
    let checks = [
        (-dx, a.x - rect.min_x),
        (dx, rect.max_x - a.x),
        (-dy, a.y - rect.min_y),
        (dy, rect.max_y - a.y),
    ];
    for (p, q) in checks {
        if p.abs() <= f64::EPSILON {
            if q < 0.0 {
                return None;
            }
        } else {
            let r = q / p;
            if p < 0.0 {
                if r > t1 {
                    return None;
                }
                if r > t0 {
                    t0 = r;
                }
            } else {
                if r < t0 {
                    return None;
                }
                if r < t1 {
                    t1 = r;
                }
            }
        }
    }
    if t0 > t1 { None } else { Some((t0, t1)) }
}

/// 用半平面裁剪环（Sutherland-Hodgman 单边）：`inside(p)` 判断内侧，`intersect(a, b)` 求与边界交点。
fn clip_ring_edge<F, G>(ring: &[Coord], inside: F, intersect: G) -> Vec<Coord>
where
    F: Fn(Coord) -> bool,
    G: Fn(Coord, Coord) -> Coord,
{
    let mut out = Vec::with_capacity(ring.len() + 4);
    if ring.is_empty() {
        return out;
    }
    let mut prev = ring[ring.len() - 1];
    let mut prev_inside = inside(prev);
    for &curr in ring {
        let curr_inside = inside(curr);
        if curr_inside {
            if !prev_inside {
                out.push(intersect(prev, curr));
            }
            out.push(curr);
        } else if prev_inside {
            out.push(intersect(prev, curr));
        }
        prev = curr;
        prev_inside = curr_inside;
    }
    out
}

/// 裁剪环到矩形（返回可能退化的坐标序列；调用方判断是否 ≥ 3 个不同顶点）。
pub fn clip_ring(ring: &LineString, rect: &Extent) -> Vec<Coord> {
    // 输入可能首尾相同（闭合）：去掉重复闭合点后裁剪，输出保持首尾不重复
    let mut coords: Vec<Coord> = ring.coords.clone();
    while coords.len() > 1 && coords[0] == coords[coords.len() - 1] {
        coords.pop();
    }
    if coords.len() < 3 {
        return Vec::new();
    }
    let min_x = rect.min_x;
    let max_x = rect.max_x;
    let min_y = rect.min_y;
    let max_y = rect.max_y;
    let x_at = |a: Coord, b: Coord, x: f64| -> Coord {
        let dx = b.x - a.x;
        let t = if dx.abs() <= f64::EPSILON {
            0.0
        } else {
            (x - a.x) / dx
        };
        Coord::new(x, a.y + (b.y - a.y) * t)
    };
    let y_at = |a: Coord, b: Coord, y: f64| -> Coord {
        let dy = b.y - a.y;
        let t = if dy.abs() <= f64::EPSILON {
            0.0
        } else {
            (y - a.y) / dy
        };
        Coord::new(a.x + (b.x - a.x) * t, y)
    };
    let mut out = clip_ring_edge(&coords, |p| p.x >= min_x, |a, b| x_at(a, b, min_x));
    out = clip_ring_edge(&out, |p| p.x <= max_x, |a, b| x_at(a, b, max_x));
    out = clip_ring_edge(&out, |p| p.y >= min_y, |a, b| y_at(a, b, min_y));
    out = clip_ring_edge(&out, |p| p.y <= max_y, |a, b| y_at(a, b, max_y));
    out
}

fn ring_distinct_count(coords: &[Coord]) -> usize {
    let mut count = 0;
    for (index, &coord) in coords.iter().enumerate() {
        if index == 0 || coord != coords[index - 1] {
            count += 1;
        }
    }
    if count >= 2 && coords[0] == coords[coords.len() - 1] {
        count -= 1;
    }
    count
}

fn ring_area_sq(coords: &[Coord]) -> f64 {
    let n = coords.len();
    if n < 3 {
        return 0.0;
    }
    let mut sum = 0.0;
    for i in 0..n {
        let a = coords[i];
        let b = coords[(i + 1) % n];
        sum += a.x * b.y - b.x * a.y;
    }
    (sum * 0.5).abs()
}

/// 裁剪多边形（外环 + 洞）到矩形；外环退化（< 3 个不同顶点）返回 `None`。
///
/// 洞被裁掉或退化时丢弃；裁剪后外环与洞都保留为「首尾不重复」的环。
pub fn clip_polygon(polygon: &Polygon, rect: &Extent) -> Option<Polygon> {
    let exterior = clip_ring(&polygon.exterior, rect);
    if ring_distinct_count(&exterior) < 3 || ring_area_sq(&exterior) <= 0.0 {
        return None;
    }
    let mut interiors = Vec::new();
    for ring in &polygon.interiors {
        let clipped = clip_ring(ring, rect);
        if ring_distinct_count(&clipped) >= 3 && ring_area_sq(&clipped) > 0.0 {
            interiors.push(LineString::new(clipped));
        }
    }
    Some(Polygon::with_interiors(
        LineString::new(exterior),
        interiors,
    ))
}
