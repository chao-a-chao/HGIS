//! Douglas-Peucker 简化（折线与环），保形、保闭合；阈值单位为地图/世界坐标单位（由调用方按像素换算）。
//!
//! 线段到弦的垂直距离用平方距离比较（避免开方）；递归用显式栈实现，避免长链折线爆栈。

use hgis_geom::{Coord, LineString, Polygon};

/// 默认简化容差（世界单位，0.25px @ 1:1 缩放；调用方通常按 `0.25 / scale` 换算）。
pub const DEFAULT_SIMPLIFY_TOLERANCE: f64 = 0.25;

/// 点到线段 `a-b` 的垂直距离平方（退化线段退化为点到点距离平方）。
fn point_segment_dist_sq(p: Coord, a: Coord, b: Coord) -> f64 {
    let dx = b.x - a.x;
    let dy = b.y - a.y;
    let len_sq = dx * dx + dy * dy;
    if len_sq <= f64::EPSILON {
        let ex = p.x - a.x;
        let ey = p.y - a.y;
        return ex * ex + ey * ey;
    }
    let t = ((p.x - a.x) * dx + (p.y - a.y) * dy) / len_sq;
    let t = t.clamp(0.0, 1.0);
    let px = a.x + t * dx;
    let py = a.y + t * dy;
    let ex = p.x - px;
    let ey = p.y - py;
    ex * ex + ey * ey
}

/// 对已去重（可选闭合）的坐标序列做 Douglas-Peucker；`closed` 为 true 时首尾保持相同。
fn simplify_coords(coords: &[Coord], tolerance: f64, closed: bool) -> Vec<Coord> {
    if coords.len() <= 2 || !tolerance.is_finite() || tolerance <= 0.0 {
        return coords.to_vec();
    }
    let tol_sq = tolerance * tolerance;
    let n = coords.len();
    let mut keep = vec![false; n];
    keep[0] = true;
    keep[n - 1] = true;

    let mut stack: Vec<(usize, usize)> = vec![(0, n - 1)];
    while let Some((start, end)) = stack.pop() {
        if end <= start + 1 {
            continue;
        }
        let mut best = 0.0;
        let mut best_index = None;
        let a = coords[start];
        let b = coords[end];
        for (offset, &p) in coords[start + 1..end].iter().enumerate() {
            let d = point_segment_dist_sq(p, a, b);
            if d > best {
                best = d;
                best_index = Some(start + 1 + offset);
            }
        }
        if best > tol_sq
            && let Some(index) = best_index
        {
            keep[index] = true;
            stack.push((start, index));
            stack.push((index, end));
        }
    }
    let mut out: Vec<Coord> = coords
        .iter()
        .zip(&keep)
        .filter_map(|(&coord, &kept)| kept.then_some(coord))
        .collect();
    if closed && out.len() >= 2 {
        // 闭合环首尾相同，简化后仍闭合
        let first = out[0];
        let last = out[out.len() - 1];
        if first != last {
            out.push(first);
        }
    }
    out
}

/// 简化折线：容差 ≤ 0 或顶点数 ≤ 2 时原样返回。
///
/// 闭合折线（首尾相同）按环处理：把首尾相同点视作同一顶点，额外以「距首尾最远的顶点」拆分两段，
/// 保证环的形状在阈值内。
pub fn simplify_line(line: &LineString, tolerance: f64) -> LineString {
    let coords = &line.coords;
    if coords.len() <= 2 || !tolerance.is_finite() || tolerance <= 0.0 {
        return line.clone();
    }
    let closed = coords.len() >= 4 && coords[0] == coords[coords.len() - 1];
    if !closed {
        return LineString::new(simplify_coords(coords, tolerance, false));
    }
    // 闭合环：先找距首点最远的顶点作为拆分点，分两段简化后拼接
    let first = coords[0];
    let mut far = 0usize;
    let mut far_sq = -1.0;
    for (index, &coord) in coords.iter().enumerate().take(coords.len() - 1) {
        let dx = coord.x - first.x;
        let dy = coord.y - first.y;
        let d = dx * dx + dy * dy;
        if d > far_sq {
            far_sq = d;
            far = index;
        }
    }
    let far = far.max(1).min(coords.len() - 2);
    let first_half = simplify_coords(&coords[..=far], tolerance, false);
    let second_half = simplify_coords(&coords[far..], tolerance, false);
    let mut out = first_half;
    out.extend_from_slice(&second_half[1..]);
    LineString::new(out)
}

/// 简化环（外环/洞）：保留首尾闭合（输入未闭合时输出也不额外闭合，由投影阶段去重）；
/// 简化后不足 3 个不同顶点时退化为原始环。
pub fn simplify_ring(ring: &LineString, tolerance: f64) -> LineString {
    let coords = &ring.coords;
    if coords.len() <= 3 || !tolerance.is_finite() || tolerance <= 0.0 {
        return ring.clone();
    }
    let closed = coords[0] == coords[coords.len() - 1];
    let simplified = simplify_coords(coords, tolerance, closed);
    let distinct = if closed {
        simplified.len().saturating_sub(1)
    } else {
        simplified.len()
    };
    if distinct < 3 {
        ring.clone()
    } else {
        LineString::new(simplified)
    }
}

/// 简化多边形（外环 + 各洞）；洞不足 3 个不同顶点时丢弃该洞。
pub fn simplify_polygon(polygon: &Polygon, tolerance: f64) -> Polygon {
    let exterior = simplify_ring(&polygon.exterior, tolerance);
    let mut interiors = Vec::with_capacity(polygon.interiors.len());
    for ring in &polygon.interiors {
        let simplified = simplify_ring(ring, tolerance);
        let closed = simplified.len() >= 2
            && simplified.coords[0] == simplified.coords[simplified.coords.len() - 1];
        let distinct = if closed {
            simplified.len() - 1
        } else {
            simplified.len()
        };
        if distinct >= 3 {
            interiors.push(simplified);
        }
    }
    Polygon::with_interiors(exterior, interiors)
}
