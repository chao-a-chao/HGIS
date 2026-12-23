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
        if !run_step("test", "cargo", &["nextest", "run", "--workspace"]) {
            failed.push("test");
        }
    } else {
        println!("\n==> test: cargo-nextest 未安装，回退到 cargo test");
        if !run_step("test", "cargo", &["test", "--workspace"]) {
            failed.push("test");
        }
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

fn cmd_bench() -> ExitCode {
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
        println!("bench: 尚无基准（T0006 将加入 criterion 基准框架）");
        return ExitCode::SUCCESS;
    }
    if run_step("bench", "cargo", &["bench", "--workspace"]) {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

fn print_help() {
    println!(
        "HGIS xtask\n\n用法: cargo xtask <command>\n\n命令:\n  ci             fmt + clippy + test + layering + deny\n  layering       检查 crate 依赖方向（L0–L6）\n  changed        列出工作区改动涉及的 crate\n  bench          运行基准（尚无基准时直接返回）\n  gen-bindings   生成 UniFFI Swift 绑定（T0004 实现）"
    );
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("ci") => cmd_ci(),
        Some("layering") => cmd_layering(),
        Some("changed") => cmd_changed(),
        Some("bench") => cmd_bench(),
        Some("gen-bindings") => {
            eprintln!("gen-bindings: UniFFI 绑定生成尚未接入（T0004 实现）");
            ExitCode::FAILURE
        }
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
