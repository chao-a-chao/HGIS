//! hgis-bench CLI：运行 P0 百万要素基准并写出报告，或生成可复现的合成数据集。
//!
//! 用法：
//! - hgis-bench p0 [--out PATH] [--seed N] [--points N] [--polygons N] [--vertices N]
//! - hgis-bench generate [--out DIR] [--seed N] [--points N] [--polygons N] [--vertices N]
//!
//! 退出码：0 表示命令成功且（p0）平移/缩放均达标；1 表示失败或未达标。

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Instant;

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
         \x20 hgis-bench generate [--out DIR] [--seed N] [--points N] [--polygons N] [--vertices N]\n\
         \x20  写出 points.csv、polygons.ndjson 与 metadata.json（默认 {DEFAULT_DATASET_DIR}）。\n\
         \n选项:\n\
         \x20 --seed N       随机种子（十进制或 0x 十六进制，默认 {DEFAULT_SEED:#x}）\n\
         \x20 --points N     点要素数量（默认 {DEFAULT_POINT_COUNT}）\n\
         \x20 --polygons N   面要素数量（默认 {DEFAULT_POLYGON_COUNT}）\n\
         \x20 --vertices N   单个面外环顶点数（3..=64，默认 {DEFAULT_POLYGON_VERTICES}）\n\
         \x20 -h, --help     显示本帮助"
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
