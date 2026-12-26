//! hgis-bench CLI：运行 P0 百万要素基准并写出报告，或生成可复现的合成数据集。
//!
//! 用法：
//! - hgis-bench p0 [--out PATH] [--seed N] [--points N] [--polygons N] [--vertices N]
//! - hgis-bench gpkg [--out PATH] [--dataset-dir DIR] [--seed N] [--features N] [--text-bytes N] [--min-size-mb N] [--page-size N] [--pages N]
//! - hgis-bench generate [--out DIR] [--seed N] [--points N] [--polygons N] [--vertices N]
//!
//! 退出码：0 表示命令成功且（p0/gpkg）达标；1 表示失败或未达标。

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Instant;

use hgis_bench::gpkg::{
    DEFAULT_GPKG_EXTENT, DEFAULT_GPKG_FEATURE_COUNT, DEFAULT_GPKG_SEED, DEFAULT_GPKG_TEXT_BYTES,
    GPKG_DEFAULT_DATASET_DIR, GPKG_DEFAULT_REPORT_PATH, GpkgBenchConfig, GpkgDatasetConfig,
    run_gpkg_bench,
};
use hgis_bench::scenario::{
    DEFAULT_MEASURED_ROUNDS, DEFAULT_PAN_FRAMES, DEFAULT_WARMUP_ROUNDS, DEFAULT_ZOOM_FRAMES,
};
use hgis_bench::synth::{
    DEFAULT_EXTENT, DEFAULT_POINT_COUNT, DEFAULT_POLYGON_COUNT, DEFAULT_POLYGON_VERTICES,
    DEFAULT_SEED,
};
use hgis_bench::{ScenarioConfig, SynthConfig, SynthDataset, run_p0};

const DEFAULT_REPORT_PATH: &str = "target/bench-results/p0-report.json";
const DEFAULT_DATASET_DIR: &str = "target/bench-results/p0-dataset";

/// 解析后的命令行参数。
struct Options {
    out: PathBuf,
    seed: u64,
    points: usize,
    polygons: usize,
    vertices: usize,
}

fn print_usage() {
    println!(
        "hgis-bench — HGIS 百万要素基准工具\n\
         \n用法:\n\
         \x20 hgis-bench p0 [--out PATH] [--seed N] [--points N] [--polygons N] [--vertices N]\n\
         \x20  默认生成 100 万点 + 100 万面（各 5 边、1920×1080、固定种子）数据集，\n\
         \x20  对 100 万点图层运行平移/缩放基准并写出 JSON 与同名 Markdown 报告\n\
         \x20  （默认 {DEFAULT_REPORT_PATH}）；面数据集参与校验和与内存统计。\n\
         \x20 hgis-bench gpkg [--out PATH] [--dataset-dir DIR] [--seed N] [--features N]\n\
         \x20   [--text-bytes N] [--min-size-mb N] [--page-size N] [--pages N]\n\
         \x20  生成/复用 500MB 级 GeoPackage，测量打开、首屏（< 2s）与属性分页耗时，\n\
         \x20  并测量 UI 心跳最大停顿，写出 JSON 与同名 Markdown 报告（默认 {GPKG_DEFAULT_REPORT_PATH}）。\n\
         \x20 hgis-bench generate [--out DIR] [--seed N] [--points N] [--polygons N] [--vertices N]\n\
         \x20  写出 points.csv、polygons.ndjson 与 metadata.json（默认 {DEFAULT_DATASET_DIR}）。\n\
         \n选项:\n\
         \x20 --seed N        随机种子（十进制或 0x 十六进制，默认 p0 {DEFAULT_SEED:#x}，gpkg {DEFAULT_GPKG_SEED:#x}）\n\
         \x20 --points N      点要素数量（默认 {DEFAULT_POINT_COUNT}）\n\
         \x20 --polygons N    面要素数量（默认 {DEFAULT_POLYGON_COUNT}）\n\
         \x20 --vertices N    单个面外环顶点数（3..=64，默认 {DEFAULT_POLYGON_VERTICES}）\n\
         \x20 --features N    gpkg 要素数量（默认 {DEFAULT_GPKG_FEATURE_COUNT}）\n\
         \x20 --text-bytes N  gpkg 描述文本字节数（默认 {DEFAULT_GPKG_TEXT_BYTES}）\n\
         \x20 --dataset-dir D gpkg 数据集目录（默认 {GPKG_DEFAULT_DATASET_DIR}）\n\
         \x20 --min-size-mb N gpkg 数据集大小目标（MiB，默认 500）\n\
         \x20 --page-size N   gpkg 属性分页页大小（默认 200）\n\
         \x20 --pages N       gpkg 属性分页页数（默认 10）\n\
         \x20 -h, --help      显示本帮助"
    );
}

fn parse_u64(value: &str, flag: &str) -> Result<u64, String> {
    let trimmed = value.replace('_', "");
    if let Some(hex) = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
    {
        u64::from_str_radix(hex, 16)
    } else {
        trimmed.parse::<u64>()
    }
    .map_err(|_| format!("{flag} 需要无符号整数，实际：{value}"))
}

fn parse_usize(value: &str, flag: &str) -> Result<usize, String> {
    let trimmed = value.replace('_', "");
    trimmed
        .parse::<usize>()
        .map_err(|_| format!("{flag} 需要非负整数，实际：{value}"))
}

fn parse_options(args: &[String], default_out: &str) -> Result<Options, String> {
    let mut options = Options {
        out: PathBuf::from(default_out),
        seed: DEFAULT_SEED,
        points: DEFAULT_POINT_COUNT,
        polygons: DEFAULT_POLYGON_COUNT,
        vertices: DEFAULT_POLYGON_VERTICES,
    };
    let mut index = 0usize;
    while index < args.len() {
        let arg = args[index].as_str();
        let (flag, inline_value) = match arg.split_once('=') {
            Some((flag, value)) => (flag, Some(value)),
            None => (arg, None),
        };
        let mut take_value = |flag: &str| -> Result<String, String> {
            if let Some(value) = inline_value {
                return Ok(value.to_string());
            }
            index += 1;
            args.get(index)
                .cloned()
                .ok_or_else(|| format!("{flag} 缺少参数值"))
        };
        match flag {
            "--out" => options.out = PathBuf::from(take_value(flag)?),
            "--seed" => options.seed = parse_u64(&take_value(flag)?, flag)?,
            "--points" => options.points = parse_usize(&take_value(flag)?, flag)?,
            "--polygons" => options.polygons = parse_usize(&take_value(flag)?, flag)?,
            "--vertices" => options.vertices = parse_usize(&take_value(flag)?, flag)?,
            "-h" | "--help" => return Err(String::new()),
            other => return Err(format!("未知参数：{other}")),
        }
        index += 1;
    }
    Ok(options)
}

fn synth_config(options: &Options) -> SynthConfig {
    SynthConfig {
        seed: options.seed,
        point_count: options.points,
        polygon_count: options.polygons,
        polygon_vertices: options.vertices,
        extent: DEFAULT_EXTENT,
    }
}

fn cmd_p0(args: &[String]) -> Result<bool, String> {
    let options = parse_options(args, DEFAULT_REPORT_PATH)?;
    let config = ScenarioConfig {
        dataset: synth_config(&options),
        pan_frames: DEFAULT_PAN_FRAMES,
        zoom_frames: DEFAULT_ZOOM_FRAMES,
        warmup_rounds: DEFAULT_WARMUP_ROUNDS,
        measured_rounds: DEFAULT_MEASURED_ROUNDS,
        ..ScenarioConfig::default()
    };
    config.validate().map_err(|error| error.to_string())?;

    println!(
        "P0 基准：seed={:#x} 点={} 面={}（{} 边），范围 {:?}，{}×{}",
        config.dataset.seed,
        config.dataset.point_count,
        config.dataset.polygon_count,
        config.dataset.polygon_vertices,
        config.dataset.extent,
        config.width,
        config.height
    );
    let started = Instant::now();
    let report = run_p0(&config).map_err(|error| error.to_string())?;
    let (json_path, md_path) = report
        .write(&options.out)
        .map_err(|error| error.to_string())?;

    println!("数据集校验和：{}", report.dataset.checksum);
    match (&report.render.pan, &report.render.zoom) {
        (Some(pan), Some(zoom)) => {
            println!(
                "平移：{} 帧/轮 × {} 轮，平均 {:.2}ms（{:.1} fps），P95 {:.2}ms，最低 {:.1} fps → {}",
                pan.frames_per_round,
                pan.rounds,
                pan.stats.mean_ms,
                pan.stats.mean_fps,
                pan.stats.p95_ms,
                pan.stats.min_fps,
                if pan.meets_target {
                    "通过"
                } else {
                    "未通过"
                }
            );
            println!(
                "缩放：{} 帧/轮 × {} 轮，平均 {:.2}ms（{:.1} fps），P95 {:.2}ms，最低 {:.1} fps → {}",
                zoom.frames_per_round,
                zoom.rounds,
                zoom.stats.mean_ms,
                zoom.stats.mean_fps,
                zoom.stats.p95_ms,
                zoom.stats.min_fps,
                if zoom.meets_target {
                    "通过"
                } else {
                    "未通过"
                }
            );
        }
        _ => {
            println!(
                "GPU 测量已跳过：{}",
                report
                    .render
                    .skipped_reason
                    .as_deref()
                    .unwrap_or("没有可用的 GPU 适配器")
            );
        }
    }
    if let Some(peak) = report.memory.peak_rss_bytes {
        println!(
            "峰值 RSS：{:.1} MiB（数据集估算 {:.1} MiB，LOD 缓存 {:.1} MiB）",
            peak as f64 / (1024.0 * 1024.0),
            report.memory.dataset_estimated_bytes as f64 / (1024.0 * 1024.0),
            report.memory.lod_cache_bytes as f64 / (1024.0 * 1024.0)
        );
    }
    println!(
        "结论：{}（阈值：平移与缩放 P95 ≤ {:.2}ms 且平均 ≥ {:.0} fps）",
        if report.meets_target {
            "达标"
        } else {
            "未达标"
        },
        report.frame_budget_ms,
        report.target_fps
    );
    println!("耗时：{:.1}s", started.elapsed().as_secs_f64());
    println!("JSON 报告：{}", json_path.display());
    println!("Markdown 报告：{}", md_path.display());
    Ok(report.meets_target)
}

/// gpkg 子命令参数。
struct GpkgOptions {
    out: PathBuf,
    dataset_dir: PathBuf,
    seed: u64,
    features: usize,
    text_bytes: usize,
    min_size_mb: u64,
    page_size: usize,
    pages: usize,
}

fn parse_gpkg_options(args: &[String]) -> Result<GpkgOptions, String> {
    let mut options = GpkgOptions {
        out: PathBuf::from(GPKG_DEFAULT_REPORT_PATH),
        dataset_dir: PathBuf::from(GPKG_DEFAULT_DATASET_DIR),
        seed: DEFAULT_GPKG_SEED,
        features: DEFAULT_GPKG_FEATURE_COUNT,
        text_bytes: DEFAULT_GPKG_TEXT_BYTES,
        min_size_mb: 500,
        page_size: 200,
        pages: 10,
    };
    let mut index = 0usize;
    while index < args.len() {
        let arg = args[index].as_str();
        let (flag, inline_value) = match arg.split_once('=') {
            Some((flag, value)) => (flag, Some(value)),
            None => (arg, None),
        };
        let mut take_value = |flag: &str| -> Result<String, String> {
            if let Some(value) = inline_value {
                return Ok(value.to_string());
            }
            index += 1;
            args.get(index)
                .cloned()
                .ok_or_else(|| format!("{flag} 缺少参数值"))
        };
        match flag {
            "--out" => options.out = PathBuf::from(take_value(flag)?),
            "--dataset-dir" => options.dataset_dir = PathBuf::from(take_value(flag)?),
            "--seed" => options.seed = parse_u64(&take_value(flag)?, flag)?,
            "--features" => options.features = parse_usize(&take_value(flag)?, flag)?,
            "--text-bytes" => options.text_bytes = parse_usize(&take_value(flag)?, flag)?,
            "--min-size-mb" => options.min_size_mb = parse_u64(&take_value(flag)?, flag)?,
            "--page-size" => options.page_size = parse_usize(&take_value(flag)?, flag)?,
            "--pages" => options.pages = parse_usize(&take_value(flag)?, flag)?,
            "-h" | "--help" => return Err(String::new()),
            other => return Err(format!("未知参数：{other}")),
        }
        index += 1;
    }
    Ok(options)
}

fn cmd_gpkg(args: &[String]) -> Result<bool, String> {
    let options = parse_gpkg_options(args)?;
    let config = GpkgBenchConfig {
        dataset: GpkgDatasetConfig {
            seed: options.seed,
            feature_count: options.features,
            text_bytes: options.text_bytes,
            extent: DEFAULT_GPKG_EXTENT,
        },
        dataset_dir: options.dataset_dir,
        min_size_bytes: options.min_size_mb.saturating_mul(1024 * 1024),
        pagination_page_size: options.page_size,
        pagination_pages: options.pages,
        ..GpkgBenchConfig::default()
    };
    config.validate().map_err(|error| error.to_string())?;

    println!(
        "GeoPackage 基准：seed={:#x} 要素={} 文本={}B 数据集目录={}",
        config.dataset.seed,
        config.dataset.feature_count,
        config.dataset.text_bytes,
        config.dataset_dir.display()
    );
    let started = Instant::now();
    let report = run_gpkg_bench(&config).map_err(|error| error.to_string())?;
    let (json_path, md_path) = report
        .write(&options.out)
        .map_err(|error| error.to_string())?;

    println!(
        "数据集：{:.1} MiB（目标 ≥ {:.1} MiB），要素 {}，校验和 {}，{}",
        report.dataset.size_bytes as f64 / (1024.0 * 1024.0),
        report.dataset.min_size_bytes as f64 / (1024.0 * 1024.0),
        report.dataset.feature_count,
        report.dataset.checksum,
        if report.dataset.reused {
            "复用已有文件".to_string()
        } else {
            format!(
                "新生成 {:.1}ms",
                report.dataset.generation_ms.unwrap_or_default()
            )
        }
    );
    println!(
        "打开：{} 轮，冷启动 {:.2}ms，P50 {:.2}ms，P95 {:.2}ms（图层 {}）",
        report.open.rounds,
        report.open.cold_ms,
        report.open.stats.p50_ms,
        report.open.stats.p95_ms,
        report.open.layer_count
    );
    println!(
        "首屏：{} 轮，平均 {:.2}ms，P95 {:.2}ms，返回 {} 要素（阈值 < {:.0}ms）→ {}",
        report.first_screen.rounds,
        report.first_screen.stats.mean_ms,
        report.first_screen.stats.p95_ms,
        report.first_screen.features_returned,
        report.first_screen.budget_ms,
        if report.first_screen.meets_target {
            "通过"
        } else {
            "未通过"
        }
    );
    println!(
        "属性分页：{} 页 × {} 行（实际 {} 行），平均 {:.2}ms，P95 {:.2}ms，最大 {:.2}ms",
        report.attribute_pagination.pages,
        report.attribute_pagination.page_size,
        report.attribute_pagination.rows,
        report.attribute_pagination.stats.mean_ms,
        report.attribute_pagination.stats.p95_ms,
        report.attribute_pagination.stats.max_ms
    );
    println!(
        "UI 心跳：{} 次（间隔 {:.1}ms），最大停顿 {:.2}ms（预算 {:.0}ms）→ {}",
        report.ui_blocking.ticks,
        report.ui_blocking.heartbeat_interval_ms,
        report.ui_blocking.max_stall_ms,
        report.ui_blocking.budget_ms,
        if report.ui_blocking.blocked {
            "阻塞"
        } else {
            "无阻塞"
        }
    );
    println!(
        "结论：{}（数据集大小、首屏 < 2s 与 UI 无阻塞均需达标）",
        if report.meets_target {
            "达标"
        } else {
            "未达标"
        }
    );
    println!("耗时：{:.1}s", started.elapsed().as_secs_f64());
    println!("JSON 报告：{}", json_path.display());
    println!("Markdown 报告：{}", md_path.display());
    Ok(report.meets_target)
}

fn cmd_generate(args: &[String]) -> Result<bool, String> {
    let options = parse_options(args, DEFAULT_DATASET_DIR)?;
    let config = synth_config(&options);
    let dataset = SynthDataset::generate(config).map_err(|error| error.to_string())?;
    let manifest = dataset.manifest();
    let files = dataset
        .write_to_dir(&options.out)
        .map_err(|error| error.to_string())?;
    println!(
        "已生成合成数据集：点 {}，面 {}（{} 边），校验和 {}",
        manifest.point_count, manifest.polygon_count, manifest.polygon_vertices, manifest.checksum
    );
    for file in files {
        println!("  {}", file.display());
    }
    Ok(true)
}

fn run(args: &[String]) -> Result<bool, String> {
    if args.iter().any(|arg| arg == "-h" || arg == "--help") {
        print_usage();
        return Ok(true);
    }
    let Some(subcommand) = args.first().map(String::as_str) else {
        print_usage();
        return Err("缺少子命令".to_string());
    };
    match subcommand {
        "p0" => cmd_p0(&args[1..]),
        "gpkg" => cmd_gpkg(&args[1..]),
        "generate" => cmd_generate(&args[1..]),
        "help" | "-h" | "--help" => {
            print_usage();
            Ok(true)
        }
        other => {
            print_usage();
            Err(format!("未知子命令：{other}"))
        }
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(message) => {
            if !message.is_empty() {
                eprintln!("hgis-bench: {message}");
            }
            ExitCode::FAILURE
        }
    }
}
