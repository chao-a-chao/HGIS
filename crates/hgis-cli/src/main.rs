//! L6 · 命令行入口：与引擎同构的 headless 入口（T2080 实现）。
//!
//! 当前提供基础的命令行行为（不引入第三方依赖）：
//!
//! - `hgis-cli --help` / `-h`：打印用法、版本、可用子命令占位与退出码约定；
//! - `hgis-cli --version` / `-V`：打印 `hgis-cli <版本>`；
//! - 无参数：打印帮助（退出码 0）；
//! - 未知参数：向 stderr 输出错误与用法，并以退出码 2 退出。
//!
//! 退出码：`0` 成功；`2` 用法错误（与多数 Unix 命令行工具约定一致）。
//! 子命令（`info` / `version`）目前仅作占位并明确提示「尚未实现」，退出码 2；
//! 等 T2080 正式实现后再接入 open/render/run/info/export/commands 等子命令。

use std::ffi::OsString;
use std::fmt::Write as _;
use std::io::{self, Write as _};
use std::process::ExitCode;

/// 程序名（用于用法与版本输出）。
const PROGRAM: &str = "hgis-cli";

/// 成功退出码。
const EXIT_OK: u8 = 0;

/// 用法错误退出码（未知参数 / 未实现的子命令）。
const EXIT_USAGE: u8 = 2;

/// 已注册（但尚未实现）的子命令占位：名称 + 一句话说明。
const SUBCOMMANDS: &[(&str, &str)] = &[
    ("info", "显示工程/数据信息（尚未实现）"),
    ("version", "显示版本与构建信息（尚未实现）"),
];

/// 已依赖的 crate 层级（与占位入口保持同构；用于 `--help` 展示）。
fn dependency_layers() -> [u8; 7] {
    [
        hgis_core::LAYER,
        hgis_geom::LAYER,
        hgis_data::LAYER,
        hgis_map::LAYER,
        hgis_analysis::LAYER,
        hgis_gp::LAYER,
        hgis_engine::LAYER,
    ]
}

/// 帮助文本（`--help` / `-h` 与无参数运行均输出它）。
fn help_text() -> String {
    let layers = dependency_layers();
    let mut out = String::new();
    let _ = writeln!(
        out,
        "{PROGRAM} {} - HGIS 命令行工具",
        env!("CARGO_PKG_VERSION")
    );
    let _ = writeln!(out, "与引擎同构的 headless 入口，目前仅为占位实现。");
    let _ = writeln!(out);
    let _ = writeln!(out, "用法:");
    let _ = writeln!(out, "  {PROGRAM} [选项]");
    let _ = writeln!(out);
    let _ = writeln!(out, "选项:");
    let _ = writeln!(out, "  -h, --help       打印帮助信息");
    let _ = writeln!(out, "  -V, --version    打印版本信息");
    let _ = writeln!(out);
    let _ = writeln!(out, "子命令（占位，尚未实现）:");
    for (name, about) in SUBCOMMANDS {
        let _ = writeln!(out, "  {name:<16} {about}");
    }
    let _ = writeln!(out);
    let _ = writeln!(out, "退出码:");
    let _ = writeln!(out, "  0  成功（--help / --version / 无参数）");
    let _ = writeln!(out, "  2  用法错误（未知参数 / 未实现的子命令）");
    let _ = writeln!(out, "依赖层级: {layers:?}");
    out
}

/// 版本行：`hgis-cli <版本>`。
fn version_line() -> String {
    format!("{PROGRAM} {}", env!("CARGO_PKG_VERSION"))
}

/// 简短的用法提示（错误信息之后输出到 stderr）。
fn usage_hint() -> String {
    format!("用法: {PROGRAM} [选项]\n\n更多信息请运行 `{PROGRAM} --help`。")
}

/// 解析命令行参数（不含程序名）并返回 `(标准输出, 标准错误, 退出码)`。
///
/// 只解析第一个参数：`--help`/`--version` 等无副作用的选项按惯例立即返回；
/// 其余任何参数（包括多余参数）都视为用法错误。把 IO 与解析分离，便于单元测试。
fn run(args: &[OsString]) -> (String, String, u8) {
    let Some(first) = args.first() else {
        // 无参数：打印帮助并成功退出（在测试中固定该行为）。
        return (help_text(), String::new(), EXIT_OK);
    };

    match first.to_str() {
        Some("-h" | "--help") => (help_text(), String::new(), EXIT_OK),
        Some("-V" | "--version") => (format!("{}\n", version_line()), String::new(), EXIT_OK),
        Some(arg) => {
            // 已登记的占位子命令：明确提示尚未实现。
            if let Some((name, _)) = SUBCOMMANDS.iter().find(|(name, _)| *name == arg) {
                let err = format!(
                    "错误: 子命令 `{name}` 尚未实现（T2080 规划中）。\n\n{}",
                    usage_hint()
                );
                return (String::new(), err, EXIT_USAGE);
            }
            let err = format!("错误: 未知参数 `{arg}`。\n\n{}", usage_hint());
            (String::new(), err, EXIT_USAGE)
        }
        None => {
            // 非 UTF-8 参数：同样按未知参数处理，避免 panic。
            let shown = first.to_string_lossy();
            let err = format!("错误: 未知参数 `{shown}`。\n\n{}", usage_hint());
            (String::new(), err, EXIT_USAGE)
        }
    }
}

fn main() -> ExitCode {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    let (stdout, stderr, code) = run(&args);
    if !stdout.is_empty() {
        let _ = io::stdout().write_all(stdout.as_bytes());
    }
    if !stderr.is_empty() {
        let _ = io::stderr().write_all(stderr.as_bytes());
    }
    ExitCode::from(code)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn os_args(args: &[&str]) -> Vec<OsString> {
        args.iter().map(OsString::from).collect()
    }

    #[test]
    fn cli_help_long_and_short_print_usage_and_exit_zero() {
        for flag in ["--help", "-h"] {
            let (out, err, code) = run(&os_args(&[flag]));
            assert_eq!(code, EXIT_OK, "{flag} 应成功退出");
            assert!(err.is_empty(), "{flag} 不应写 stderr");
            assert!(out.contains("用法:"), "帮助应包含用法: {out}");
            assert!(out.contains("hgis-cli"), "帮助应包含程序名");
            assert!(out.contains("--version"), "帮助应列出 --version 选项");
            assert!(out.contains("info"), "帮助应列出 info 子命令占位");
            assert!(out.contains("尚未实现"), "帮助应明确提示子命令尚未实现");
        }
    }

    #[test]
    fn cli_version_long_and_short_print_name_and_version() {
        let expected = format!("hgis-cli {}\n", env!("CARGO_PKG_VERSION"));
        for flag in ["--version", "-V"] {
            let (out, err, code) = run(&os_args(&[flag]));
            assert_eq!(code, EXIT_OK, "{flag} 应成功退出");
            assert!(err.is_empty(), "{flag} 不应写 stderr");
            assert_eq!(out, expected, "{flag} 输出应为 `hgis-cli <版本>`");
        }
    }

    #[test]
    fn cli_no_args_prints_help_and_exit_zero() {
        let (out, err, code) = run(&[]);
        assert_eq!(code, EXIT_OK);
        assert!(err.is_empty());
        assert_eq!(out, help_text(), "无参数应打印帮助");
    }

    #[test]
    fn cli_unknown_arg_reports_error_to_stderr_and_exit_nonzero() {
        let (out, err, code) = run(&os_args(&["--nope"]));
        assert_ne!(code, EXIT_OK, "未知参数应非零退出");
        assert!(out.is_empty(), "未知参数不应写 stdout");
        assert!(err.contains("未知参数"), "stderr 应说明未知参数: {err}");
        assert!(err.contains("--nope"), "stderr 应回显参数名: {err}");
        assert!(err.contains("用法:"), "stderr 应附带用法: {err}");
    }

    #[test]
    fn cli_placeholder_subcommands_report_not_implemented() {
        for name in ["info", "version"] {
            let (out, err, code) = run(&os_args(&[name]));
            assert_eq!(code, EXIT_USAGE, "占位子命令 {name} 应以用法错误退出");
            assert!(out.is_empty());
            assert!(err.contains("尚未实现"), "应提示尚未实现: {err}");
            assert!(err.contains(name), "应回显子命令名: {err}");
        }
    }

    #[test]
    fn cli_unknown_option_with_trailing_args_is_rejected() {
        // 选项按第一个参数处理；多余参数不应被静默忽略。
        let (_, err, code) = run(&os_args(&["--nope", "--help"]));
        assert_eq!(code, EXIT_USAGE);
        assert!(err.contains("未知参数"));
    }
}
