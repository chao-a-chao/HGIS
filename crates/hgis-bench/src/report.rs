//! P0 基准报告：帧率统计、内存快照与可复现 JSON/Markdown 输出。

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::synth::SynthManifest;
use crate::{BenchError, BenchResult};

/// 报告结构标识（字段变更时递增）。
pub const REPORT_SCHEMA: &str = "hgis.p0-bench.v1";
/// 平移/缩放帧率验收阈值（fps）。
pub const TARGET_FPS: f64 = 60.0;
/// 单帧预算（毫秒，60fps）。
pub const FRAME_BUDGET_MS: f64 = 1000.0 / TARGET_FPS;
/// 文档中的空闲内存目标（字节，仅作报告参考，不计入本任务通过判定）。
pub const IDLE_MEMORY_TARGET_BYTES: u64 = 300 * 1024 * 1024;

/// 场景配置摘要（与 `scenario::ScenarioConfig` 对应，写入报告）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScenarioSummary {
    /// 视口宽度（像素）。
    pub width: f64,
    /// 视口高度（像素）。
    pub height: f64,
    /// LOD 瓦片边长（像素）。
    pub tile_size: f64,
    /// 四叉树最大层级。
    pub max_level: u32,
    /// LOD 内存缓存预算（字节）。
    pub memory_budget_bytes: usize,
    /// 后台瓦片构建线程数。
    pub workers: usize,
    /// 平移路径帧数（每轮）。
    pub pan_frames: usize,
    /// 缩放路径帧数（每轮）。
    pub zoom_frames: usize,
    /// 预热轮数（不计入统计）。
    pub warmup_rounds: usize,
    /// 正式测量轮数。
    pub measured_rounds: usize,
    /// 帧率场景渲染的点要素数。
    pub render_points: usize,
    /// 帧率场景渲染的面要素数（T0060 默认 0，面数据集仅参与生成/内存统计）。
    pub render_polygons: usize,
}

/// 数据集摘要（直接复用生成器 manifest）。
pub type DatasetSummary = SynthManifest;

/// 帧耗时统计（毫秒；分位数为 nearest-rank，确定性）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FrameStats {
    /// 样本数（帧数）。
    pub frames: usize,
    /// 平均帧耗时（毫秒）。
    pub mean_ms: f64,
    /// 最小帧耗时（毫秒）。
    pub min_ms: f64,
    /// P50 帧耗时（毫秒）。
    pub p50_ms: f64,
    /// P95 帧耗时（毫秒）。
    pub p95_ms: f64,
    /// P99 帧耗时（毫秒）。
    pub p99_ms: f64,
    /// 最大帧耗时（毫秒）。
    pub max_ms: f64,
    /// 平均帧率（`1000 / mean_ms`）。
    pub mean_fps: f64,
    /// 最低瞬时帧率（`1000 / max_ms`）。
    pub min_fps: f64,
}

impl FrameStats {
    /// 由逐帧耗时（毫秒）计算统计；空样本返回 `None`。
    pub fn from_samples(samples_ms: &[f64]) -> Option<Self> {
        if samples_ms.is_empty() {
            return None;
        }
        let mut sorted: Vec<f64> = samples_ms
            .iter()
            .copied()
            .filter(|value| value.is_finite())
            .collect();
        if sorted.is_empty() {
            return None;
        }
        sorted.sort_by(f64::total_cmp);
        let count = sorted.len();
        let mean_ms = sorted.iter().sum::<f64>() / count as f64;
        let percentile = |percent: f64| -> f64 {
            let rank = ((percent / 100.0) * count as f64).ceil() as usize;
            let index = rank.saturating_sub(1).min(count - 1);
            sorted[index]
        };
        let min_ms = sorted[0];
        let max_ms = sorted[count - 1];
        Some(Self {
            frames: count,
            mean_ms,
            min_ms,
            p50_ms: percentile(50.0),
            p95_ms: percentile(95.0),
            p99_ms: percentile(99.0),
            max_ms,
            mean_fps: fps_from_ms(mean_ms),
            min_fps: fps_from_ms(max_ms),
        })
    }
}

/// 毫秒帧耗时 → 帧率（非法/非正数返回 0）。
pub fn fps_from_ms(ms: f64) -> f64 {
    if ms > 0.0 && ms.is_finite() {
        1000.0 / ms
    } else {
        0.0
    }
}

/// 单条路径（平移或缩放）的测量报告。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PhaseReport {
    /// 每轮帧数。
    pub frames_per_round: usize,
    /// 测量轮数。
    pub rounds: usize,
    /// 帧预算（毫秒）。
    pub frame_budget_ms: f64,
    /// 目标帧率（fps）。
    pub target_fps: f64,
    /// 是否达标：P95 帧耗时 ≤ 帧预算且平均帧率 ≥ 目标。
    pub meets_target: bool,
    /// 汇总统计（全部轮次样本合并）。
    pub stats: FrameStats,
    /// 每轮平均帧率（fps，按轮次顺序）。
    pub round_mean_fps: Vec<f64>,
    /// 逐帧耗时（毫秒，按轮次顺序拼接，便于复算与对比）。
    pub samples_ms: Vec<f64>,
}

impl PhaseReport {
    /// 由每轮逐帧耗时构造报告（空轮次返回 `None`）。
    pub fn from_rounds(rounds: &[Vec<f64>], target_fps: f64) -> Option<Self> {
        let samples_ms: Vec<f64> = rounds.iter().flatten().copied().collect();
        let stats = FrameStats::from_samples(&samples_ms)?;
        let frames_per_round = rounds.first().map_or(0, Vec::len);
        let budget = 1000.0 / target_fps.max(f64::EPSILON);
        let round_mean_fps = rounds
            .iter()
            .map(|samples| {
                let mean = samples.iter().sum::<f64>() / samples.len().max(1) as f64;
                fps_from_ms(mean)
            })
            .collect();
        let meets_target = stats.p95_ms <= budget && stats.mean_fps >= target_fps;
        Some(Self {
            frames_per_round,
            rounds: rounds.len(),
            frame_budget_ms: budget,
            target_fps,
            meets_target,
            stats,
            round_mean_fps,
            samples_ms,
        })
    }
}

/// 最后一帧的 LOD 统计摘要。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LodSummary {
    /// 目标层级。
    pub level: u32,
    /// 待绘制瓦片数。
    pub tiles: usize,
    /// 缓存命中瓦片数。
    pub ready: usize,
    /// 后台构建中瓦片数。
    pub pending: usize,
    /// 回退瓦片数。
    pub fallbacks: usize,
    /// 内存缓存瓦片数。
    pub memory_tiles: usize,
    /// 内存缓存占用（字节）。
    pub memory_bytes: usize,
    /// 绘制批次数。
    pub batches: usize,
    /// draw call 数。
    pub draw_calls: u32,
    /// 本帧绘制要素部件数。
    pub features: usize,
}

/// 渲染/帧率测量结果。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RenderReport {
    /// 是否有可用 GPU 适配器。
    pub gpu_available: bool,
    /// 适配器名称。
    pub adapter: Option<String>,
    /// 后端名称（如 `Metal`）。
    pub backend: Option<String>,
    /// 跳过原因（GPU 不可用时）。
    pub skipped_reason: Option<String>,
    /// 平移路径报告。
    pub pan: Option<PhaseReport>,
    /// 缩放路径报告。
    pub zoom: Option<PhaseReport>,
    /// 最后一帧 LOD 摘要。
    pub lod: Option<LodSummary>,
}

/// 内存快照（RSS 采样点 + 数据集/LOD 缓存估算）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MemoryReport {
    /// 生成数据集前的 RSS。
    pub baseline_rss_bytes: Option<u64>,
    /// 生成数据集后的 RSS。
    pub after_generate_rss_bytes: Option<u64>,
    /// 预热完成后的 RSS。
    pub after_warm_rss_bytes: Option<u64>,
    /// 测量完成后的 RSS。
    pub after_bench_rss_bytes: Option<u64>,
    /// 各采样点与数据集估算的最大值。
    pub peak_rss_bytes: Option<u64>,
    /// 合成数据集估算字节数。
    pub dataset_estimated_bytes: usize,
    /// LOD 内存缓存占用（字节）。
    pub lod_cache_bytes: usize,
    /// 文档空闲内存目标（字节，仅参考）。
    pub idle_target_bytes: u64,
    /// 采样口径说明。
    pub note: String,
}

/// 运行环境信息。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EnvironmentReport {
    /// 操作系统（`std::env::consts::OS`）。
    pub os: String,
    /// CPU 架构（`std::env::consts::ARCH`）。
    pub arch: String,
    /// CPU 型号（可读）。
    pub cpu: Option<String>,
    /// 逻辑 CPU 数。
    pub logical_cpus: Option<usize>,
}

/// T0060 P0 基准完整报告。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct P0Report {
    /// 报告结构标识。
    pub schema: String,
    /// 数据集摘要（含种子、配置、校验和）。
    pub dataset: DatasetSummary,
    /// 场景配置摘要。
    pub scenario: ScenarioSummary,
    /// 目标帧率（fps）。
    pub target_fps: f64,
    /// 单帧预算（毫秒）。
    pub frame_budget_ms: f64,
    /// 总体是否达标（平移与缩放均达标且 GPU 可用）。
    pub meets_target: bool,
    /// 渲染/帧率结果。
    pub render: RenderReport,
    /// 内存快照。
    pub memory: MemoryReport,
    /// 运行环境。
    pub environment: EnvironmentReport,
}

impl P0Report {
    /// 序列化为格式化的 JSON 文本（字段顺序固定）。
    pub fn to_json(&self) -> BenchResult<String> {
        serde_json::to_string_pretty(self)
            .map(|mut text| {
                text.push('\n');
                text
            })
            .map_err(|error| BenchError::Config(format!("序列化 P0 报告失败：{error}")))
    }

    /// 从 JSON 文本还原报告。
    pub fn from_json(text: &str) -> BenchResult<Self> {
        serde_json::from_str(text)
            .map_err(|error| BenchError::Config(format!("解析 P0 报告失败：{error}")))
    }

    /// 生成人类可读的 Markdown 报告。
    pub fn to_markdown(&self) -> String {
        let mut out = String::new();
        out.push_str("# HGIS P0 百万要素基准报告（T0060）\n\n");
        out.push_str(&format!("- 结构：`{}`\n", self.schema));
        out.push_str(&format!(
            "- 判定：{}（平移/缩放 P95 ≤ {:.2}ms 且平均 ≥ {:.0}fps）\n\n",
            if self.meets_target {
                "达标"
            } else {
                "未达标"
            },
            self.frame_budget_ms,
            self.target_fps
        ));
        out.push_str("## 数据集\n\n");
        out.push_str("| 项 | 值 |\n| --- | --- |\n");
        out.push_str(&format!("| 种子 | `{:#x}` |\n", self.dataset.config.seed));
        out.push_str(&format!("| 点要素 | {} |\n", self.dataset.point_count));
        out.push_str(&format!(
            "| 面要素 | {}（{} 边） |\n",
            self.dataset.polygon_count, self.dataset.polygon_vertices
        ));
        out.push_str(&format!(
            "| 范围 | [{:.0}, {:.0}, {:.0}, {:.0}] |\n",
            self.dataset.extent[0],
            self.dataset.extent[1],
            self.dataset.extent[2],
            self.dataset.extent[3]
        ));
        out.push_str(&format!("| 校验和 | `{}` |\n", self.dataset.checksum));
        out.push_str(&format!(
            "| 估算几何内存 | {} MiB |\n\n",
            self.dataset.estimated_bytes / (1024 * 1024)
        ));

        out.push_str("## 帧率（平移/缩放 ≥ 60fps）\n\n");
        out.push_str(&format!(
            "场景：{}×{}，瓦片 {:.0}px，层级 ≤ {}，每轮平移 {} 帧 / 缩放 {} 帧，预热 {} 轮、测量 {} 轮。\n\n",
            self.scenario.width,
            self.scenario.height,
            self.scenario.tile_size,
            self.scenario.max_level,
            self.scenario.pan_frames,
            self.scenario.zoom_frames,
            self.scenario.warmup_rounds,
            self.scenario.measured_rounds
        ));
        out.push_str(&format!(
            "帧率场景渲染要素：点 {}、面 {}；面数据集参与数据集校验和与内存统计，不计入帧率判定。\n\n",
            self.scenario.render_points, self.scenario.render_polygons
        ));
        if !self.render.gpu_available {
            out.push_str(&format!(
                "> 跳过 GPU 测量：{}\n\n",
                self.render
                    .skipped_reason
                    .as_deref()
                    .unwrap_or("没有可用的 GPU 适配器")
            ));
        } else {
            out.push_str("| 路径 | 帧数 | 平均 ms | P50 | P95 | P99 | 最大 ms | 平均 fps | 最低 fps | 结果 |\n");
            out.push_str("| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |\n");
            for (label, phase) in [("平移", &self.render.pan), ("缩放", &self.render.zoom)] {
                if let Some(phase) = phase {
                    let stats = &phase.stats;
                    out.push_str(&format!(
                        "| {} | {} | {:.2} | {:.2} | {:.2} | {:.2} | {:.2} | {:.1} | {:.1} | {} |\n",
                        label,
                        stats.frames,
                        stats.mean_ms,
                        stats.p50_ms,
                        stats.p95_ms,
                        stats.p99_ms,
                        stats.max_ms,
                        stats.mean_fps,
                        stats.min_fps,
                        if phase.meets_target { "通过" } else { "未通过" }
                    ));
                }
            }
            out.push('\n');
            if let Some(lod) = &self.render.lod {
                out.push_str(&format!(
                    "最后一帧 LOD：level {}，瓦片 {}（就绪 {}，待构建 {}，回退 {}），批次数 {}，draw call {}，要素 {}，内存缓存 {} MiB / {} 瓦片。\n\n",
                    lod.level,
                    lod.tiles,
                    lod.ready,
                    lod.pending,
                    lod.fallbacks,
                    lod.batches,
                    lod.draw_calls,
                    lod.features,
                    lod.memory_bytes / (1024 * 1024),
                    lod.memory_tiles
                ));
            }
        }

        out.push_str("## 内存与环境\n\n");
        out.push_str("| 项 | 值 |\n| --- | --- |\n");
        let mib = |bytes: Option<u64>| match bytes {
            Some(value) => format!("{:.1} MiB", value as f64 / (1024.0 * 1024.0)),
            None => "不可用".to_string(),
        };
        out.push_str(&format!(
            "| 生成前 RSS | {} |\n",
            mib(self.memory.baseline_rss_bytes)
        ));
        out.push_str(&format!(
            "| 生成后 RSS | {} |\n",
            mib(self.memory.after_generate_rss_bytes)
        ));
        out.push_str(&format!(
            "| 预热后 RSS | {} |\n",
            mib(self.memory.after_warm_rss_bytes)
        ));
        out.push_str(&format!(
            "| 测量后 RSS | {} |\n",
            mib(self.memory.after_bench_rss_bytes)
        ));
        out.push_str(&format!(
            "| 峰值采样 RSS | {} |\n",
            mib(self.memory.peak_rss_bytes)
        ));
        out.push_str(&format!(
            "| 数据集估算 | {:.1} MiB |\n",
            self.memory.dataset_estimated_bytes as f64 / (1024.0 * 1024.0)
        ));
        out.push_str(&format!(
            "| LOD 缓存 | {:.1} MiB |\n",
            self.memory.lod_cache_bytes as f64 / (1024.0 * 1024.0)
        ));
        out.push_str(&format!(
            "| 系统 | {} / {} |\n",
            self.environment.os, self.environment.arch
        ));
        out.push_str(&format!(
            "| CPU | {} |\n",
            self.environment.cpu.as_deref().unwrap_or("未知")
        ));
        out.push_str(&format!(
            "| 逻辑 CPU | {} |\n",
            self.environment
                .logical_cpus
                .map_or_else(|| "未知".to_string(), |value| value.to_string())
        ));
        out.push_str(&format!(
            "| GPU | {} |\n\n",
            self.render.adapter.as_deref().unwrap_or("不可用")
        ));
        out.push_str(&format!("> 内存口径：{}\n", self.memory.note));
        out
    }

    /// 写出 JSON 与同名 Markdown 报告；返回 `(json_path, md_path)`。
    pub fn write(&self, json_path: &Path) -> BenchResult<(PathBuf, PathBuf)> {
        if let Some(parent) = json_path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent).map_err(|source| BenchError::Io {
                path: parent.to_path_buf(),
                source,
            })?;
        }
        let json = self.to_json()?;
        fs::write(json_path, json).map_err(|source| BenchError::Io {
            path: json_path.to_path_buf(),
            source,
        })?;
        let md_path = json_path.with_extension("md");
        fs::write(&md_path, self.to_markdown()).map_err(|source| BenchError::Io {
            path: md_path.clone(),
            source,
        })?;
        Ok((json_path.to_path_buf(), md_path))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_stats_use_nearest_rank_percentiles() {
        let samples: Vec<f64> = (1..=100).map(|value| value as f64).collect();
        let stats = FrameStats::from_samples(&samples).expect("统计");
        assert_eq!(stats.frames, 100);
        assert_eq!(stats.min_ms, 1.0);
        assert_eq!(stats.max_ms, 100.0);
        assert_eq!(stats.p50_ms, 50.0);
        assert_eq!(stats.p95_ms, 95.0);
        assert_eq!(stats.p99_ms, 99.0);
        assert!((stats.mean_ms - 50.5).abs() < 1e-9);
        assert!((stats.mean_fps - 1000.0 / 50.5).abs() < 1e-9);
        assert_eq!(FrameStats::from_samples(&[]), None);
    }

    #[test]
    fn phase_report_applies_threshold() {
        let fast = PhaseReport::from_rounds(&[vec![10.0, 12.0, 11.0]], TARGET_FPS).expect("报告");
        assert!(fast.meets_target);
        // P95 超预算：18 帧 10ms + 2 帧 20ms（20 帧中 P95 取第 19 个 = 20ms > 16.67ms），
        // 平均 11ms（约 91fps）高于 60fps 仍判不通过。
        let spike = PhaseReport::from_rounds(
            &[vec![10.0; 18].into_iter().chain([20.0; 2]).collect()],
            TARGET_FPS,
        )
        .expect("报告");
        assert!(!spike.meets_target);
        assert_eq!(spike.stats.p95_ms, 20.0);
        // 平均低于目标
        let slow = PhaseReport::from_rounds(&[vec![20.0; 10]], TARGET_FPS).expect("报告");
        assert!(!slow.meets_target);
    }

    fn sample_report() -> P0Report {
        let dataset = SynthManifest {
            config: crate::synth::SynthConfig {
                seed: 7,
                point_count: 10,
                polygon_count: 5,
                polygon_vertices: 5,
                extent: [0.0, 0.0, 100.0, 100.0],
            },
            checksum: "0123456789abcdef".to_string(),
            point_count: 10,
            polygon_count: 5,
            polygon_vertices: 5,
            extent: [0.0, 0.0, 100.0, 100.0],
            estimated_bytes: 4096,
        };
        let pan = PhaseReport::from_rounds(&[vec![8.0, 9.0, 10.0]], TARGET_FPS);
        let zoom = PhaseReport::from_rounds(&[vec![7.0, 8.0, 9.0]], TARGET_FPS);
        P0Report {
            schema: REPORT_SCHEMA.to_string(),
            dataset,
            scenario: ScenarioSummary {
                width: 1920.0,
                height: 1080.0,
                tile_size: 512.0,
                max_level: 12,
                memory_budget_bytes: 512 * 1024 * 1024,
                workers: 4,
                pan_frames: 3,
                zoom_frames: 3,
                warmup_rounds: 1,
                measured_rounds: 1,
                render_points: 10,
                render_polygons: 0,
            },
            target_fps: TARGET_FPS,
            frame_budget_ms: FRAME_BUDGET_MS,
            meets_target: true,
            render: RenderReport {
                gpu_available: true,
                adapter: Some("Test GPU".to_string()),
                backend: Some("Metal".to_string()),
                skipped_reason: None,
                pan: pan.clone(),
                zoom: zoom.clone(),
                lod: Some(LodSummary {
                    level: 2,
                    tiles: 16,
                    ready: 16,
                    pending: 0,
                    fallbacks: 0,
                    memory_tiles: 16,
                    memory_bytes: 1024,
                    batches: 1,
                    draw_calls: 2,
                    features: 15,
                }),
            },
            memory: MemoryReport {
                baseline_rss_bytes: Some(1024),
                after_generate_rss_bytes: Some(2048),
                after_warm_rss_bytes: Some(3072),
                after_bench_rss_bytes: Some(4096),
                peak_rss_bytes: Some(4096),
                dataset_estimated_bytes: 4096,
                lod_cache_bytes: 1024,
                idle_target_bytes: IDLE_MEMORY_TARGET_BYTES,
                note: "测试".to_string(),
            },
            environment: EnvironmentReport {
                os: "macos".to_string(),
                arch: "aarch64".to_string(),
                cpu: Some("Test CPU".to_string()),
                logical_cpus: Some(8),
            },
        }
    }

    #[test]
    fn json_round_trip_and_markdown() {
        let report = sample_report();
        let json = report.to_json().expect("JSON");
        let parsed = P0Report::from_json(&json).expect("解析");
        assert_eq!(parsed, report);
        let markdown = report.to_markdown();
        assert!(markdown.contains("HGIS P0 百万要素基准报告"));
        assert!(markdown.contains("0123456789abcdef"));
        assert!(markdown.contains("平移"));
        assert!(markdown.contains("Test GPU"));
    }

    #[test]
    fn write_outputs_json_and_markdown() {
        let dir = std::env::temp_dir().join(format!(
            "hgis-bench-report-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |duration| duration.as_nanos())
        ));
        let path = dir.join("p0-report.json");
        let (json_path, md_path) = sample_report().write(&path).expect("写出");
        assert_eq!(json_path, path);
        assert_eq!(md_path, dir.join("p0-report.md"));
        let parsed =
            P0Report::from_json(&fs::read_to_string(&json_path).expect("读取")).expect("解析");
        assert_eq!(parsed.schema, REPORT_SCHEMA);
        assert!(fs::read_to_string(&md_path).expect("读取").contains("达标"));
        let _ = fs::remove_dir_all(&dir);
    }
}
