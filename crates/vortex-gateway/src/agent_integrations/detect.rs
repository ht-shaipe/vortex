//! 智能体检测模块
//!
//! 负责检测本机已安装的 AI 编程智能体，通过 PATH 查找、常见安装目录和包元数据判断。

use std::path::{Path, PathBuf};
use std::process::Command;

/// 检测可执行文件是否在 PATH 中
///
/// 搜索顺序：进程 PATH → 常见用户安装目录 → 系统包管理目录 → 已知桌面应用内置 CLI。
/// 为什么需要最后两类：桌面端从 Finder/Launchpad 启动时 PATH 往往只有
/// `/usr/bin:/bin:/usr/sbin:/sbin`，而 Codex（ChatGPT.app 内置）与
/// DeepSeek Harness（DeepSeek Harness.app 内置）的可执行文件都不在 PATH 里，
/// 只查 PATH 会误报“未检测到安装”。
pub fn find_in_path(name: &str) -> Option<PathBuf> {
    // 常见 PATH 目录
    let path_dirs = std::env::var("PATH")
        .ok()
        .map(|p| std::env::split_paths(&p).collect::<Vec<_>>())
        .unwrap_or_default();

    // 补充常见用户安装目录与包管理目录
    let home = std::env::var("HOME").ok().map(PathBuf::from);
    let mut extra_dirs = vec![
        PathBuf::from("/opt/homebrew/bin"),
        PathBuf::from("/usr/local/bin"),
        PathBuf::from("/opt/local/bin"),
    ];

    if let Some(ref h) = home {
        extra_dirs.push(h.join(".local/bin"));
        extra_dirs.push(h.join(".npm-global/bin"));
        extra_dirs.push(h.join(".nvm/current/bin"));
        extra_dirs.push(h.join(".bun/bin"));
        extra_dirs.push(h.join("Library/pnpm"));
        extra_dirs.push(h.join(".cargo/bin"));
        extra_dirs.push(h.join(".opencode/bin"));
        extra_dirs.push(h.join(".qoder/entry"));
        extra_dirs.push(h.join(".codeartsdoer/installers"));
        extra_dirs.push(h.join(".tools"));
        extra_dirs.push(h.join(".dsh/bin"));

        // nvm 版本目录
        let nvm_dir = h.join(".nvm/versions/node");
        if nvm_dir.exists()
            && let Ok(entries) = std::fs::read_dir(&nvm_dir) {
                for entry in entries.flatten() {
                    let bin_dir = entry.path().join("bin");
                    if bin_dir.exists() {
                        extra_dirs.push(bin_dir);
                    }
                }
            }
    }

    // 合并搜索路径
    let all_dirs: Vec<&Path> = path_dirs
        .iter()
        .map(|p| p.as_path())
        .chain(extra_dirs.iter().map(|p| p.as_path()))
        .collect();

    for dir in all_dirs {
        let candidate = dir.join(name);
        if candidate.is_file() && is_executable(&candidate) {
            return Some(candidate);
        }
    }

    // 已知桌面应用内置 CLI（macOS 应用包）
    for candidate in known_app_paths(name) {
        if candidate.is_file() && is_executable(&candidate) {
            return Some(candidate);
        }
    }

    None
}

/// 查找 macOS 桌面应用包（`/Applications` 与 `~/Applications`）
///
/// 仅用于“确认应用已安装”的检测场景（如 ZCode 只有桌面 App、CLI 不一定在 PATH 中）。
pub fn find_app_bundle(app_name: &str) -> Option<PathBuf> {
    let mut dirs = vec![PathBuf::from("/Applications")];
    if let Some(home) = std::env::var("HOME").ok().map(PathBuf::from) {
        dirs.push(home.join("Applications"));
    }
    dirs.into_iter()
        .map(|d| d.join(app_name))
        .find(|p| p.is_dir())
}

/// 读取 macOS 应用包 `Info.plist` 中的 `CFBundleShortVersionString`
///
/// 只解析 XML 格式 plist（绝大多数 Electron 应用都是 XML），二进制 plist 返回 None。
pub fn get_app_version(app_path: &Path) -> Option<String> {
    let plist = std::fs::read_to_string(app_path.join("Contents/Info.plist")).ok()?;
    let key = "<key>CFBundleShortVersionString</key>";
    let pos = plist.find(key)?;
    let rest = &plist[pos + key.len()..];
    let start = rest.find("<string>")? + "<string>".len();
    let end = rest[start..].find("</string>")?;
    let version = rest[start..start + end].trim();
    if version.is_empty() {
        None
    } else {
        Some(version.to_string())
    }
}

/// 桌面应用内置 CLI 的已知绝对路径
///
/// 这些可执行文件不在任何常规 PATH 目录中，但用户确实“已安装”了对应客户端。
fn known_app_paths(name: &str) -> Vec<PathBuf> {
    let mut paths = Vec::new();

    #[cfg(target_os = "macos")]
    {
        let mut app_dirs = vec![PathBuf::from("/Applications")];
        if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
            app_dirs.push(home.join("Applications"));
        }
        for dir in &app_dirs {
            match name {
                // ChatGPT.app 内置 Codex CLI
                "codex" => paths.push(dir.join(
                    "ChatGPT.app/Contents/Resources/codex-cli/CodexCLI.app/Contents/MacOS/codex",
                )),
                // DeepSeek Harness.app 内置 CLI 入口脚本
                "dsh" => paths.push(dir.join(
                    "DeepSeek Harness.app/Contents/Resources/runtime/cli/bin/dsh",
                )),
                _ => {}
            }
        }
    }

    #[cfg(not(target_os = "macos"))]
    let _ = name;

    paths
}

/// 检查文件是否可执行
fn is_executable(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(meta) = std::fs::metadata(path) {
            return meta.permissions().mode() & 0o111 != 0;
        }
    }
    #[cfg(windows)]
    {
        // Windows 上检查扩展名
        if let Some(ext) = path.extension() {
            let ext = ext.to_string_lossy().to_lowercase();
            return matches!(ext.as_str(), "exe" | "cmd" | "bat" | "com");
        }
    }
    false
}

/// 获取可执行文件版本
pub fn get_version(path: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new(path)
        .args(args)
        .output()
        .ok()?;

    if !output.status.success() {
        return None;
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let combined = format!("{}\n{}", stdout, stderr);

    // 尝试从输出中提取版本号
    extract_version_from_output(&combined)
}

/// 从命令输出中提取版本号
fn extract_version_from_output(output: &str) -> Option<String> {
    // 常见版本格式：x.y.z, vX.Y.Z, x.y.z-beta.1 等
    for line in output.lines() {
        // 查找包含版本号的行
        if let Some(pos) = line.find(|c: char| c.is_ascii_digit()) {
            let rest = &line[pos..];
            // 匹配版本号模式
            let version_chars: String = rest
                .chars()
                .take_while(|c| c.is_ascii_digit() || *c == '.' || *c == '-' || *c == '+' || c.is_alphanumeric())
                .collect();

            // 验证版本号格式
            if version_chars.contains('.') && version_chars.chars().next()?.is_ascii_digit() {
                // 清理版本号
                let cleaned = version_chars.trim_end_matches(|c: char| !c.is_ascii_digit() && c != '.');
                if !cleaned.is_empty() && cleaned.contains('.') {
                    return Some(cleaned.to_string());
                }
            }
        }
    }
    None
}

/// 获取用户主目录
pub fn get_home_dir() -> Option<PathBuf> {
    std::env::var("HOME")
        .ok()
        .map(PathBuf::from)
        .or({
            #[cfg(target_os = "windows")]
            {
                std::env::var("USERPROFILE").ok().map(PathBuf::from)
            }
            #[cfg(not(target_os = "windows"))]
            None
        })
}

/// 解析智能体特定的 HOME 目录
///
/// 优先使用环境变量指定的目录（须存在），否则基于传入的 `home`
/// 拼接默认相对路径。`home` 由调用方显式传入（测试隔离要求：
/// 不得隐式读取进程 HOME，否则测试会污染真实用户目录）。
pub fn resolve_agent_home(env_var: &str, home: &Path, default_relative: &str) -> PathBuf {
    // 优先使用环境变量
    if let Ok(val) = std::env::var(env_var) {
        let path = PathBuf::from(val);
        if path.exists() {
            return path;
        }
    }

    home.join(default_relative)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_extract_version() {
        assert_eq!(
            extract_version_from_output("v1.2.3"),
            Some("1.2.3".to_string())
        );
        assert_eq!(
            extract_version_from_output("version 2.0.1-beta"),
            Some("2.0.1".to_string())
        );
        assert_eq!(
            extract_version_from_output("codex-cli 0.142.4"),
            Some("0.142.4".to_string())
        );
    }

    /// DeepSeek Harness CLI 的 `--version` 会先在 stderr 打一行 Electron 错误，
    /// 版本号在第二行，必须能正确跳过第一行的数字（日期/时间）
    #[test]
    fn test_extract_version_with_leading_stderr_noise() {
        let out = "[1224/080132.912125:ERROR:electron/shell/app/node_main.cc:154] Node.js environment variables are disabled because this process is invoked by other apps.\n0.3.0-rc.5\n";
        assert_eq!(extract_version_from_output(out), Some("0.3.0-rc.5".to_string()));
    }

    /// macOS 桌面应用内置 CLI 应被纳入已知安装路径（Finder 启动时 PATH 不含这些目录）
    #[cfg(target_os = "macos")]
    #[test]
    fn test_known_app_paths_cover_bundled_cli() {
        let codex = known_app_paths("codex");
        assert!(codex.iter().any(|p| p.to_string_lossy().ends_with(
            "ChatGPT.app/Contents/Resources/codex-cli/CodexCLI.app/Contents/MacOS/codex"
        )));
        let dsh = known_app_paths("dsh");
        assert!(dsh.iter().any(|p| p.to_string_lossy().ends_with(
            "DeepSeek Harness.app/Contents/Resources/runtime/cli/bin/dsh"
        )));
    }

    /// 本机装了 ChatGPT.app / DeepSeek Harness.app 时，即使 PATH 不含应用包内目录也应能检测到
    #[cfg(target_os = "macos")]
    #[test]
    fn test_find_in_path_detects_bundled_apps() {
        if Path::new("/Applications/ChatGPT.app").exists() {
            assert!(find_in_path("codex").is_some(), "应检测到 ChatGPT.app 内置 codex");
        }
        if Path::new("/Applications/DeepSeek Harness.app").exists() {
            assert!(find_in_path("dsh").is_some(), "应检测到 DeepSeek Harness.app 内置 dsh");
        }
    }
}
