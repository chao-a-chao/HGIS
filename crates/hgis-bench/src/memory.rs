//! 进程内存与环境信息采集（无第三方依赖）。

use std::process::Command;

/// 当前进程常驻内存（RSS，字节）；无法读取时返回 `None`。
///
/// - macOS：`ps -o rss= -p <pid>`（KB）；
/// - Linux：`/proc/self/status` 的 `VmRSS`；
/// - 其他平台：`None`。
pub fn current_rss_bytes() -> Option<u64> {
    #[cfg(target_os = "macos")]
    {
        let output = Command::new("ps")
            .args(["-o", "rss=", "-p", &std::process::id().to_string()])
            .output()
            .ok()?;
        if !output.status.success() {
            return None;
        }
        let text = String::from_utf8_lossy(&output.stdout);
        let kb: u64 = text.trim().parse().ok()?;
        Some(kb.saturating_mul(1024))
    }
    #[cfg(target_os = "linux")]
    {
        let status = std::fs::read_to_string("/proc/self/status").ok()?;
        for line in status.lines() {
            if let Some(rest) = line.strip_prefix("VmRSS:") {
                let mut parts = rest.split_whitespace();
                let kb: u64 = parts.next()?.parse().ok()?;
                return Some(kb.saturating_mul(1024));
            }
        }
        None
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        None
    }
}

/// CPU 型号描述（仅 macOS 通过 `sysctl` 读取；其他平台返回 `None`）。
pub fn cpu_model() -> Option<String> {
    #[cfg(target_os = "macos")]
    {
        let output = Command::new("sysctl")
            .args(["-n", "machdep.cpu.brand_string"])
            .output()
            .ok()?;
        if !output.status.success() {
            return None;
        }
        let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
        (!text.is_empty()).then_some(text)
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rss_is_positive_when_available() {
        if let Some(bytes) = current_rss_bytes() {
            assert!(bytes > 0);
        }
    }
}
