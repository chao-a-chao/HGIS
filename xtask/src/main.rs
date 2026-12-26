//! HGIS 工程自动化：`cargo xtask <ci|layering|changed|bench|gen-bindings>`。

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

/// 每个 crate 在分层架构中的层级（见 docs/02-技术路线.md 第 2 节）。
const CRATE_LAYERS: &[(&str, u8)] = &[
    ("hgis-core", 0),
    ("hgis-geom", 1),
    ("hgis-data", 2),
    ("hgis-map", 3),
    ("hgis-analysis", 3),
    ("hgis-render", 3),
    ("hgis-gp", 4),
    ("hgis-bench", 4),
    ("hgis-engine", 5),
    ("hgis-ffi", 6),
    ("hgis-cli", 6),
    ("hgis-mcp", 6),
    ("hgis-python", 6),
];

/// 允许的同层依赖（其余同层依赖视为违规）。
const ALLOWED_SAME_LAYER: &[(&str, &str)] = &[("hgis-render", "hgis-map")];

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("xtask must live under the workspace root")
        .to_path_buf()
}

fn layer_of(name: &str) -> Option<u8> {
    CRATE_LAYERS
        .iter()
        .find(|(crate_name, _)| *crate_name == name)
        .map(|(_, layer)| *layer)
}

/// 读取一个 crate 的内部依赖（`hgis-*`），覆盖 dependencies / dev-dependencies / build-dependencies。
fn internal_deps(crate_dir: &Path) -> Vec<String> {
    let Ok(text) = fs::read_to_string(crate_dir.join("Cargo.toml")) else {
        return Vec::new();
    };
    let mut section = String::new();
    let mut deps = Vec::new();
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            section = line
                .trim_matches(|c| c == '[' || c == ']')
                .trim()
                .to_string();
            continue;
        }
        let dep_name = if let Some(name) = section.strip_prefix("dependencies.") {
            Some(name.trim().to_string())
        } else if matches!(
            section.as_str(),
            "dependencies" | "dev-dependencies" | "build-dependencies"
        ) {
            line.split_once('=').map(|(key, _)| {
                let key = key.trim().trim_matches('"');
                key.strip_suffix(".workspace").unwrap_or(key).to_string()
            })
        } else {
            None
        };
        if let Some(name) = dep_name
            && name.starts_with("hgis-")
        {
            deps.push(name);
        }
    }
    deps
}

fn layering_check() -> Result<String, Vec<String>> {
    let crates_dir = root().join("crates");
    let mut errors = Vec::new();
    let mut checked = 0usize;
    let mut edge_count = 0usize;

    // 1) 目录与登记表一致
    if let Ok(entries) = fs::read_dir(&crates_dir) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if entry.path().is_dir() && layer_of(&name).is_none() {
                errors.push(format!(
                    "crates/{name} 未在 xtask 的 CRATE_LAYERS 中登记层级"
                ));
            }
        }
    }

    // 2) 依赖方向
    for (name, layer) in CRATE_LAYERS {
        let dir = crates_dir.join(name);
        if !dir.join("Cargo.toml").exists() {
            errors.push(format!("缺少 crate：crates/{name}/Cargo.toml"));
            continue;
        }
        checked += 1;
        for dep in internal_deps(&dir) {
            let Some(dep_layer) = layer_of(&dep) else {
                errors.push(format!("{name} 依赖了未登记的 crate：{dep}"));
                continue;
            };
            edge_count += 1;
            if dep_layer > *layer {
                errors.push(format!(
                    "{name} (L{layer}) 不得依赖上层 {dep} (L{dep_layer})"
                ));
            } else if dep_layer == *layer
                && !ALLOWED_SAME_LAYER
                    .iter()
                    .any(|(from, to)| from == name && to == &dep)
            {
                errors.push(format!(
                    "{name} (L{layer}) 与 {dep} (L{dep_layer}) 同层，但不在允许的同层依赖白名单中"
                ));
            }
        }
    }

    if errors.is_empty() {
        Ok(format!(
            "layering: {checked} crates, {edge_count} internal deps, OK"
        ))
    } else {
        Err(errors)
    }
}

fn cmd_layering() -> ExitCode {
    match layering_check() {
        Ok(msg) => {
            println!("{msg}");
            ExitCode::SUCCESS
        }
        Err(errors) => {
            eprintln!("layering FAILED ({} problem(s)):", errors.len());
            for err in errors {
                eprintln!("  - {err}");
            }
            ExitCode::FAILURE
        }
    }
}

fn run_step(name: &str, cmd: &str, args: &[&str]) -> bool {
    println!("\n==> {name}: {cmd} {}", args.join(" "));
    match Command::new(cmd).args(args).current_dir(root()).status() {
        Ok(status) if status.success() => true,
        Ok(status) => {
            eprintln!("step failed: {name} ({status})");
            false
        }
        Err(err) => {
            eprintln!("step failed: {name}: {err}");
            false
        }
    }
}

fn has_cargo_subcommand(subcommand: &str) -> bool {
    Command::new("cargo")
        .args([subcommand, "--version"])
        .current_dir(root())
        .output()
        .map(|out| out.status.success())
        .unwrap_or(false)
}

fn cmd_ci() -> ExitCode {
    let mut failed = Vec::new();

    if !run_step("fmt", "cargo", &["fmt", "--all", "--", "--check"]) {
        failed.push("fmt");
    }
    if !run_step(
        "clippy",
        "cargo",
        &[
            "clippy",
            "--workspace",
            "--all-targets",
            "--",
            "-D",
            "warnings",
        ],
    ) {
        failed.push("clippy");
    }

    if has_cargo_subcommand("nextest") {
        if !run_step(
            "test",
            "cargo",
            &["nextest", "run", "--workspace", "--profile", "ci"],
        ) {
            failed.push("test");
        }
    } else {
        println!("\n==> test: cargo-nextest 未安装，回退到 cargo test");
        if !run_step("test", "cargo", &["test", "--workspace"]) {
            failed.push("test");
        }
    }

    if !run_step(
        "bench-compile",
        "cargo",
        &["bench", "--workspace", "--no-run"],
    ) {
        failed.push("bench-compile");
    }

    // T0012 起 hgis-geom 默认启用 proj 特性（上面的 clippy/test 已覆盖），
    // 这里额外确认关闭默认特性时的轻量几何库仍可独立编译与测试。
    if !run_step(
        "test-geom-min",
        "cargo",
        &["test", "-p", "hgis-geom", "--no-default-features"],
    ) {
        failed.push("test-geom-min");
    }

    println!("\n==> layering");
    match layering_check() {
        Ok(msg) => println!("{msg}"),
        Err(errors) => {
            for err in &errors {
                eprintln!("  - {err}");
            }
            failed.push("layering");
        }
    }

    if has_cargo_subcommand("deny") {
        if !run_step("deny", "cargo", &["deny", "check"]) {
            failed.push("deny");
        }
    } else {
        println!("\n==> deny: cargo-deny 未安装，跳过（deny.toml 已就绪）");
    }

    if failed.is_empty() {
        println!("\nci: all checks passed");
        ExitCode::SUCCESS
    } else {
        eprintln!("\nci: FAILED ({})", failed.join(", "));
        ExitCode::FAILURE
    }
}

fn cmd_changed() -> ExitCode {
    let output = Command::new("git")
        .args(["status", "--porcelain"])
        .current_dir(root())
        .output();
    let Ok(output) = output else {
        println!("changed: git 不可用");
        return ExitCode::SUCCESS;
    };
    if !output.status.success() {
        println!("changed: 当前目录不是 git 仓库");
        return ExitCode::SUCCESS;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let mut touched = BTreeSet::new();
    for line in text.lines() {
        let path = line.get(3..).unwrap_or("").trim();
        if path.is_empty() {
            continue;
        }
        if let Some(rest) = path.strip_prefix("crates/")
            && let Some(name) = rest.split('/').next()
        {
            touched.insert(name.to_string());
        } else if let Some(rest) = path.strip_prefix("apps/")
            && let Some(name) = rest.split('/').next()
        {
            touched.insert(format!("apps/{name}"));
        } else if let Some(rest) = path.strip_prefix("docs/") {
            touched.insert(format!("docs/{rest}"));
        } else {
            touched.insert(path.to_string());
        }
    }
    if touched.is_empty() {
        println!("changed: 工作区干净");
    } else {
        println!("changed:");
        for item in touched {
            println!("  - {item}");
        }
    }
    ExitCode::SUCCESS
}

/// 递归收集 criterion 的 `*/new/estimates.json`，汇总为 `target/bench-results/summary.json`。
fn collect_bench_summary() -> Result<PathBuf, String> {
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), String> {
        let entries =
            fs::read_dir(dir).map_err(|err| format!("读取 {} 失败: {err}", dir.display()))?;
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, out)?;
            } else if path
                .file_name()
                .is_some_and(|name| name == "estimates.json")
                && path
                    .parent()
                    .and_then(Path::file_name)
                    .is_some_and(|name| name == "new")
            {
                out.push(path);
            }
        }
        Ok(())
    }

    let criterion_dir = root().join("target/criterion");
    if !criterion_dir.is_dir() {
        return Err("找不到 target/criterion（基准未运行？）".to_string());
    }
    let mut files = Vec::new();
    walk(&criterion_dir, &mut files)?;
    files.sort();

    let mut benchmarks = Vec::new();
    for file in files {
        let relative = file
            .strip_prefix(&criterion_dir)
            .map_err(|err| err.to_string())?;
        let name = relative
            .to_string_lossy()
            .trim_end_matches("/new/estimates.json")
            .to_string();
        let text = fs::read_to_string(&file)
            .map_err(|err| format!("读取 {} 失败: {err}", file.display()))?;
        let value: serde_json::Value = serde_json::from_str(&text)
            .map_err(|err| format!("解析 {} 失败: {err}", file.display()))?;
        let point = |key: &str| -> Option<f64> {
            value
                .get(key)
                .and_then(|node| node.get("point_estimate"))
                .and_then(serde_json::Value::as_f64)
        };
        benchmarks.push(serde_json::json!({
            "name": name,
            "mean_ns": point("mean"),
            "median_ns": point("median"),
            "std_dev_ns": point("std_dev"),
        }));
    }

    let summary = serde_json::json!({
        "tool": "criterion",
        "benchmark_count": benchmarks.len(),
        "benchmarks": benchmarks,
    });
    let out_dir = root().join("target/bench-results");
    fs::create_dir_all(&out_dir)
        .map_err(|err| format!("创建 {} 失败: {err}", out_dir.display()))?;
    let out_path = out_dir.join("summary.json");
    let pretty = serde_json::to_string_pretty(&summary).map_err(|err| err.to_string())?;
    fs::write(&out_path, pretty)
        .map_err(|err| format!("写入 {} 失败: {err}", out_path.display()))?;
    Ok(out_path)
}

fn cmd_bench(args: &[String]) -> ExitCode {
    if let Some(mode @ ("p0" | "gpkg")) = args.first().map(String::as_str) {
        let mut run_args: Vec<&str> = vec!["run", "--release", "-p", "hgis-bench", "--", mode];
        run_args.extend(args[1..].iter().map(String::as_str));
        let label = format!("bench {mode}");
        return if run_inherit(&label, "cargo", &run_args) {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        };
    }
    if !args.is_empty() {
        eprintln!(
            "bench: 未知子命令：{}（支持 bench、bench p0 或 bench gpkg）",
            args.join(" ")
        );
        return ExitCode::FAILURE;
    }
    let has_bench = fs::read_dir(root().join("crates"))
        .map(|entries| {
            entries.flatten().any(|entry| {
                entry.path().is_dir()
                    && fs::read_dir(entry.path().join("benches"))
                        .map(|mut benches| benches.next().is_some())
                        .unwrap_or(false)
            })
        })
        .unwrap_or(false);
    if !has_bench {
        println!("bench: 尚无基准（在 crates/<crate>/benches/ 添加 criterion 基准）");
        return ExitCode::SUCCESS;
    }
    if !run_step("bench", "cargo", &["bench", "--workspace"]) {
        return ExitCode::FAILURE;
    }
    match collect_bench_summary() {
        Ok(path) => {
            println!("\nbench summary: {}", path.display());
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("bench: 汇总结果失败: {err}");
            ExitCode::FAILURE
        }
    }
}

fn run_inherit(name: &str, cmd: &str, args: &[&str]) -> bool {
    println!("\n==> {name}: {cmd} {}", args.join(" "));
    match Command::new(cmd).args(args).current_dir(root()).status() {
        Ok(status) if status.success() => true,
        Ok(status) => {
            eprintln!("step failed: {name} ({status})");
            false
        }
        Err(err) => {
            eprintln!("step failed: {name}: {err}");
            false
        }
    }
}

/// 仅在内容变化时写入文件；返回是否发生了更新。
fn write_if_changed(dest: &Path, bytes: &[u8]) -> Result<bool, String> {
    if let Ok(existing) = fs::read(dest)
        && existing == bytes
    {
        return Ok(false);
    }
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)
            .map_err(|err| format!("创建目录失败 {}: {err}", parent.display()))?;
    }
    fs::write(dest, bytes).map_err(|err| format!("写入失败 {}: {err}", dest.display()))?;
    Ok(true)
}

/// 生成 UniFFI Swift 绑定（可重复执行：内容未变时不改写文件），并把静态库放到 SwiftPM 链接目录。
fn cmd_gen_bindings(args: &[String]) -> ExitCode {
    let release = args.iter().any(|arg| arg == "--release");
    let profile = if release { "release" } else { "debug" };
    let repo = root();

    let mut lib_args: Vec<&str> = vec!["build", "-p", "hgis-ffi"];
    if release {
        lib_args.push("--release");
    }
    if !run_inherit("ffi-lib", "cargo", &lib_args) {
        return ExitCode::FAILURE;
    }

    let mut bindgen_args: Vec<&str> = vec![
        "build",
        "-p",
        "hgis-ffi",
        "--features",
        "cli",
        "--bin",
        "uniffi-bindgen",
    ];
    if release {
        bindgen_args.push("--release");
    }
    if !run_inherit("uniffi-bindgen", "cargo", &bindgen_args) {
        return ExitCode::FAILURE;
    }

    let target_dir = repo.join("target").join(profile);
    let dylib = target_dir.join("libhgis_ffi.dylib");
    let staticlib = target_dir.join("libhgis_ffi.a");
    let bindgen = target_dir.join("uniffi-bindgen");
    if !dylib.exists() {
        eprintln!("gen-bindings: 找不到动态库 {}", dylib.display());
        return ExitCode::FAILURE;
    }

    let tmp_dir = repo.join("target").join("bindings-tmp");
    let _ = fs::remove_dir_all(&tmp_dir);
    if let Err(err) = fs::create_dir_all(&tmp_dir) {
        eprintln!("gen-bindings: 创建临时目录失败: {err}");
        return ExitCode::FAILURE;
    }

    let out_dir_arg = tmp_dir.to_string_lossy().to_string();
    let dylib_arg = dylib.to_string_lossy().to_string();
    let bindgen_arg = bindgen.to_string_lossy().to_string();
    if !run_inherit(
        "generate",
        &bindgen_arg,
        &[
            "generate",
            "--library",
            &dylib_arg,
            "--language",
            "swift",
            "--out-dir",
            &out_dir_arg,
        ],
    ) {
        return ExitCode::FAILURE;
    }

    // 生成物落位：
    //   apps/HGIS/Sources/HGISFFI/hgis_ffi.swift         Swift 绑定（HGISFFI target）
    //   apps/HGIS/Sources/hgis_ffiFFI/include/hgis_ffiFFI.h  C 头文件（hgis_ffiFFI C target）
    let swift_dest = repo.join("apps/HGIS/Sources/HGISFFI/hgis_ffi.swift");
    let header_dest = repo.join("apps/HGIS/Sources/hgis_ffiFFI/include/hgis_ffiFFI.h");

    let copies: [(&Path, &Path, &str); 2] = [
        (&tmp_dir.join("hgis_ffi.swift"), &swift_dest, "Swift 绑定"),
        (&tmp_dir.join("hgis_ffiFFI.h"), &header_dest, "C 头文件"),
    ];
    for (src, dest, label) in copies {
        let bytes = match fs::read(src) {
            Ok(bytes) => bytes,
            Err(err) => {
                eprintln!("gen-bindings: 读取 {} 失败: {err}", src.display());
                return ExitCode::FAILURE;
            }
        };
        match write_if_changed(dest, &bytes) {
            Ok(true) => println!("updated  {label}: {}", dest.display()),
            Ok(false) => println!("unchanged {label}: {}", dest.display()),
            Err(err) => {
                eprintln!("gen-bindings: {err}");
                return ExitCode::FAILURE;
            }
        }
    }

    // 把静态库放到独立链接目录，避免与同目录下的 .dylib 冲突（ld 会优先选 dylib）。
    let link_dir = repo.join("target/ffi-link").join(profile);
    if let Err(err) = fs::create_dir_all(&link_dir) {
        eprintln!("gen-bindings: 创建链接目录失败: {err}");
        return ExitCode::FAILURE;
    }
    let link_lib = link_dir.join("libhgis_ffi.a");
    if !staticlib.exists() {
        eprintln!("gen-bindings: 找不到静态库 {}", staticlib.display());
        return ExitCode::FAILURE;
    }
    let same = match (fs::metadata(&staticlib), fs::metadata(&link_lib)) {
        (Ok(src_meta), Ok(dst_meta)) => {
            src_meta.len() == dst_meta.len() && src_meta.modified().ok() == dst_meta.modified().ok()
        }
        _ => false,
    };
    if !same && let Err(err) = fs::copy(&staticlib, &link_lib) {
        eprintln!("gen-bindings: 复制静态库失败: {err}");
        return ExitCode::FAILURE;
    }
    println!("link     staticlib: {}", link_lib.display());

    println!("\ngen-bindings: OK ({profile})");
    ExitCode::SUCCESS
}

fn print_help() {
    println!(
        "HGIS xtask\n\n用法: cargo xtask <command>\n\n命令:\n  ci                       fmt + clippy + test + layering + bench-compile + deny\n  layering                 检查 crate 依赖方向（L0–L6）\n  changed                  列出工作区改动涉及的 crate\n  bench [p0|gpkg]         运行全部基准并产出 target/bench-results/summary.json；bench p0 运行百万要素基准（p0-report.json/.md）；bench gpkg 运行 500MB GeoPackage 打开基准（gpkg-report.json/.md）\n  gen-bindings [--release] 生成 UniFFI Swift 绑定并准备链接用静态库"
    );
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("ci") => cmd_ci(),
        Some("layering") => cmd_layering(),
        Some("changed") => cmd_changed(),
        Some("bench") => cmd_bench(&args[1..]),
        Some("gen-bindings") => cmd_gen_bindings(&args[1..]),
        Some("help" | "--help" | "-h") | None => {
            print_help();
            ExitCode::SUCCESS
        }
        Some(other) => {
            eprintln!("未知子命令：{other}");
            print_help();
            ExitCode::FAILURE
        }
    }
}
