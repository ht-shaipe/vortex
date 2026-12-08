//! 仅检测适配器
//!
//! 用于暂不支持自动配置的智能体，只提供检测功能。

use std::path::Path;

use crate::agent_integrations::{ DetectContext,
    AgentAdapter, AgentKind, ConfigPreview, ConfigResult, DetectedAgent,
    RestoreResult, VortexConfigStatus, VortexGatewayConfig,
};
use crate::agent_integrations::detect;

/// 仅检测适配器
pub struct DetectOnlyAdapter {
    kind: AgentKind,
    reason: &'static str,
}

impl DetectOnlyAdapter {
    /// 创建新的仅检测适配器
    pub fn new(kind: AgentKind, reason: &'static str) -> Self {
        Self { kind, reason }
    }

    /// GitHub Copilot 特殊检测：检查 VS Code / Cursor 扩展目录
    fn detect_copilot(&self, home: &Path) -> DetectedAgent {
        let extension_dirs = [
            home.join(".vscode/extensions"),
            home.join(".cursor/extensions"),
        ];
        let mut found_path = None;
        for dir in &extension_dirs {
            if dir.exists()
                && let Ok(entries) = std::fs::read_dir(dir) {
                    for entry in entries.flatten() {
                        let name = entry.file_name().to_string_lossy().to_string();
                        if name.starts_with("github.copilot") {
                            found_path = Some(entry.path());
                            break;
                        }
                    }
                }
            if found_path.is_some() {
                break;
            }
        }
        // 也检查 CLI 可执行文件
        if found_path.is_none() {
            found_path = detect::find_in_path("copilot");
        }

        DetectedAgent {
            kind: self.kind,
            installed: found_path.is_some(),
            install_path: found_path.clone(),
            version: None,
            config_exists: false,
            config_path: None,
            supports_auto_config: false,
            unsupported_reason: Some(self.reason.to_string()),
            vortex_status: VortexConfigStatus::NotConfigured,
        }
    }
}

impl AgentAdapter for DetectOnlyAdapter {
    fn kind(&self) -> AgentKind {
        self.kind
    }

    fn detect(&self, ctx: &DetectContext) -> Result<DetectedAgent, String> {
        let home = &ctx.home;
        // 根据智能体类型确定可执行文件名
        let exe_name = match self.kind {
            AgentKind::Windsurf => "windsurf",
            AgentKind::Copilot => "copilot",
            AgentKind::Zed => "zed",
            _ => return Err(format!("不支持的智能体类型: {:?}", self.kind)),
        };

        // GitHub Copilot 特殊检测：检查 VS Code 扩展目录
        if self.kind == AgentKind::Copilot {
            return Ok(self.detect_copilot(home));
        }

        // 检测可执行文件
        let install_path = detect::find_in_path(exe_name);
        let installed = install_path.is_some();

        // 获取版本
        let version = install_path
            .as_ref()
            .and_then(|p| detect::get_version(p, &["--version"]));

        // 检查配置文件
        let config_paths = self.kind.config_paths();
        let config_path = config_paths
            .first()
            .map(|p| home.join(p))
            .filter(|p| p.exists());

        // 检查配置文件内容是否提及 Vortex（如 Zed 手动配置
        // language_models.openai_compatible.Vortex）。
        // Zed 的 settings.json 是 JSONC（含注释），无法可靠解析为 JSON，
        // 故用文本包含判断
        let vortex_status = config_path
            .as_deref()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .map_or(VortexConfigStatus::NotConfigured, |content| {
                if content.to_lowercase().contains("vortex") {
                    VortexConfigStatus::Configured
                } else {
                    VortexConfigStatus::NotConfigured
                }
            });

        Ok(DetectedAgent {
            kind: self.kind,
            installed,
            install_path,
            version,
            config_exists: config_path.is_some(),
            config_path,
            supports_auto_config: false,
            unsupported_reason: Some(self.reason.to_string()),
            vortex_status,
        })
    }

    fn preview(
        &self,
        _home: &Path,
        _config: &VortexGatewayConfig,
    ) -> Result<ConfigPreview, String> {
        Err(format!(
            "{} 暂不支持自动配置: {}",
            self.kind.display_name(),
            self.reason
        ))
    }

    fn apply(
        &self,
        _home: &Path,
        _config: &VortexGatewayConfig,
        _backup_dir: &Path,
    ) -> Result<ConfigResult, String> {
        Err(format!(
            "{} 暂不支持自动配置: {}",
            self.kind.display_name(),
            self.reason
        ))
    }

    fn restore(
        &self,
        _home: &Path,
        _backup_id: &str,
        _backup_dir: &Path,
    ) -> Result<RestoreResult, String> {
        Err(format!(
            "{} 暂不支持自动配置: {}",
            self.kind.display_name(),
            self.reason
        ))
    }
}
