//! Codex 适配器
//!
//! 负责检测和配置 OpenAI Codex 智能体。

use std::path::{Path, PathBuf};

use toml_edit::{DocumentMut, value, Item, Table};

use crate::agent_integrations::{ DetectContext,
    AgentAdapter, AgentKind, ConfigPreview, ConfigResult, DetectedAgent,
    FileChange, FileOperation, RestoreResult, VortexConfigStatus, VortexGatewayConfig,
};
use crate::agent_integrations::backup::BackupManager;
use crate::agent_integrations::detect;
use crate::agent_integrations::safe_write;

/// Codex 适配器
pub struct CodexAdapter;

impl CodexAdapter {
    /// 创建新的适配器
    pub fn new() -> Self {
        Self
    }

    /// 获取 Codex 配置目录
    fn get_codex_home(home: &Path) -> PathBuf {
        detect::resolve_agent_home("CODEX_HOME", home, ".codex")
    }

    /// 检查 Vortex 提供方是否已配置
    fn check_vortex_configured(config_path: &Path) -> Result<bool, String> {
        if !config_path.exists() {
            return Ok(false);
        }

        let content = std::fs::read_to_string(config_path)
            .map_err(|e| format!("读取配置文件失败: {}", e))?;

        let doc: DocumentMut = content.parse()
            .map_err(|e| format!("解析 TOML 失败: {}", e))?;

        // 新版 Codex（0.1x+）使用顶层 model_provider + [model_providers.vortex]
        if let Some(providers) = doc.get("model_providers").and_then(|p| p.as_table())
            && providers.contains_key("vortex") {
                return Ok(true);
        }
        if doc.get("model_provider").and_then(|m| m.as_str()) == Some("vortex") {
            return Ok(true);
        }

        // 兼容旧版：[provider.vortex] 或 [provider.custom.vortex]
        if let Some(provider) = doc.get("provider")
            && let Some(provider_table) = provider.as_table() {
                // 检查直接子项
                if provider_table.contains_key("vortex") {
                    return Ok(true);
                }

                // 检查 custom 子表
                if let Some(custom) = provider_table.get("custom").and_then(|c| c.as_table())
                    && custom.contains_key("vortex") {
                        return Ok(true);
                    }
            }

        Ok(false)
    }
}

impl AgentAdapter for CodexAdapter {
    fn kind(&self) -> AgentKind {
        AgentKind::Codex
    }

    fn detect(&self, ctx: &DetectContext) -> Result<DetectedAgent, String> {
        let home = &ctx.home;
        // 检测 codex 可执行文件
        let install_path = detect::find_in_path("codex");
        let installed = install_path.is_some();

        // 获取版本
        let version = install_path
            .as_ref()
            .and_then(|p| detect::get_version(p, &["--version"]));

        // 检查配置文件
        let codex_home = Self::get_codex_home(home);
        let config_path = codex_home.join("config.toml");
        let config_exists = config_path.exists();

        // 检查 Vortex 配置状态
        let vortex_status = if config_exists {
            match Self::check_vortex_configured(&config_path) {
                Ok(true) => VortexConfigStatus::Configured,
                Ok(false) => VortexConfigStatus::NotConfigured,
                Err(_) => VortexConfigStatus::Failed,
            }
        } else {
            VortexConfigStatus::NotConfigured
        };

        Ok(DetectedAgent {
            kind: AgentKind::Codex,
            installed,
            install_path,
            version,
            config_exists,
            config_path: if config_exists { Some(config_path) } else { None },
            supports_auto_config: true,
            unsupported_reason: None,
            vortex_status,
        })
    }

    fn preview(
        &self,
        home: &Path,
        _config: &VortexGatewayConfig,
    ) -> Result<ConfigPreview, String> {
        let codex_home = Self::get_codex_home(home);
        let config_path = codex_home.join("config.toml");

        let mut files_to_modify = Vec::new();
        let mut warnings = Vec::new();

        if config_path.exists() {
            files_to_modify.push(FileChange {
                path: config_path.clone(),
                operation: FileOperation::Modify,
                summary: "添加 Vortex 提供方配置".to_string(),
            });
        } else {
            files_to_modify.push(FileChange {
                path: config_path,
                operation: FileOperation::Create,
                summary: "创建配置文件并添加 Vortex 提供方".to_string(),
            });
        }

        warnings.push("请确保已设置环境变量 VORTEX_API_KEY".to_string());
        warnings.push("配置完成后需要重启 Codex 才能生效".to_string());

        Ok(ConfigPreview {
            agent: AgentKind::Codex,
            files_to_modify,
            requires_restart: true,
            warnings,
        })
    }

    fn apply(
        &self,
        home: &Path,
        config: &VortexGatewayConfig,
        backup_dir: &Path,
    ) -> Result<ConfigResult, String> {
        let codex_home = Self::get_codex_home(home);
        let config_path = codex_home.join("config.toml");

        // 确保 Codex 目录存在
        std::fs::create_dir_all(&codex_home)
            .map_err(|e| format!("创建 Codex 目录失败: {}", e))?;

        // 创建备份管理器
        let backup_manager = BackupManager::new(backup_dir);

        // 准备要备份的文件
        let mut files_to_backup = Vec::new();
        if config_path.exists() {
            files_to_backup.push((config_path.clone(), None));
        }

        // 创建备份
        let manifest = backup_manager.create_backup(AgentKind::Codex, &files_to_backup)?;

        // 读取或创建现有配置
        let mut doc: DocumentMut = if config_path.exists() {
            let content = std::fs::read_to_string(&config_path)
                .map_err(|e| format!("读取现有配置失败: {}", e))?;
            content.parse()
                .map_err(|e| format!("解析 TOML 失败: {}", e))?
        } else {
            DocumentMut::new()
        };

        // 新版 Codex 配置格式：顶层 model_provider + [model_providers.vortex]。
        // 旧实现写 [provider.custom.vortex]，Codex 并不识别该段，配置不会生效。
        if doc.get("model_providers").is_none() {
            doc["model_providers"] = Item::Table(Table::new());
        }
        let providers = doc["model_providers"].as_table_mut().unwrap();

        let mut vortex_table = Table::new();
        vortex_table["name"] = value("Vortex");
        vortex_table["base_url"] = value(&config.openai_base_url);
        // Codex 新版默认且仅支持 responses 协议，Vortex 提供 /v1/responses
        vortex_table["wire_api"] = value("responses");
        vortex_table["env_key"] = value("VORTEX_API_KEY");
        providers["vortex"] = Item::Table(vortex_table);

        // 未指定默认提供方/模型时，指向 vortex 与第一个可用模型
        if doc.get("model_provider").is_none() {
            doc["model_provider"] = value("vortex");
        }
        if doc.get("model").is_none()
            && let Some(first_model) = config.models.first() {
                doc["model"] = value(first_model.id.as_str());
            }

        // 写入配置文件
        let new_content = doc.to_string();

        safe_write::atomic_write_with_backup(&config_path, new_content.as_bytes(), backup_dir)?;

        Ok(ConfigResult {
            agent: AgentKind::Codex,
            success: true,
            error: None,
            backup_id: Some(manifest.id),
            requires_restart: true,
        })
    }

    fn restore(
        &self,
        _home: &Path,
        backup_id: &str,
        backup_dir: &Path,
    ) -> Result<RestoreResult, String> {
        let backup_manager = BackupManager::new(backup_dir);
        let manifest = backup_manager.load_manifest(backup_id)?;

        if !backup_manager.verify_backup(backup_id)? {
            return Err("备份文件不完整或已损坏".to_string());
        }

        for file in &manifest.files {
            if file.existed {
                std::fs::copy(&file.backup_path, &file.original_path)
                    .map_err(|e| format!("恢复文件失败 {}: {}", file.original_path.display(), e))?;
            } else if file.original_path.exists() {
                std::fs::remove_file(&file.original_path)
                    .map_err(|e| format!("删除文件失败 {}: {}", file.original_path.display(), e))?;
            }
        }

        Ok(RestoreResult {
            agent: AgentKind::Codex,
            success: true,
            error: None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_integrations::{ModelInfo, VortexGatewayConfig};
    use tempfile::TempDir;

    #[test]
    fn detects_model_providers_vortex_config() {
        let dir = TempDir::new().unwrap();
        let cfg = dir.path().join("config.toml");
        std::fs::write(
            &cfg,
            "model_provider = \"vortex\"\nmodel = \"xing4.1\"\n\n[model_providers.vortex]\nname = \"vortex\"\nbase_url = \"http://127.0.0.1:10168/v1\"\nwire_api = \"responses\"\n",
        )
        .unwrap();
        assert!(CodexAdapter::check_vortex_configured(&cfg).unwrap());
    }

    #[test]
    fn apply_writes_model_providers_section() {
        let dir = TempDir::new().unwrap();
        let home = dir.path();
        let backup = home.join("backup");
        let config = VortexGatewayConfig::new(
            10168,
            "test-token".to_string(),
            vec![ModelInfo {
                id: "xing4.1".to_string(),
                name: "xing4.1".to_string(),
                provider: "custom-openai".to_string(),
                context_window: None,
            }],
            None,
            10169,
        );
        CodexAdapter.apply(home, &config, &backup).unwrap();
        let cfg = home.join(".codex/config.toml");
        let text = std::fs::read_to_string(&cfg).unwrap();
        assert!(text.contains("[model_providers.vortex]"), "{text}");
        assert!(text.contains("wire_api = \"responses\""), "{text}");
        assert!(text.contains("model_provider = \"vortex\""), "{text}");
        assert!(CodexAdapter::check_vortex_configured(&cfg).unwrap());
    }
}
