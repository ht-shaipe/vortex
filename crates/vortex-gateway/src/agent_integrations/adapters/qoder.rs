//! Qoder 适配器
//!
//! 负责检测和配置 Qoder 智能体（Electron 系 AI IDE）。
//!
//! Qoder 的模型接入配置存于 `~/.qoder/settings.json` 的 `providers` 对象，
//! 每个自定义提供方以 `qoder-custom-<uuid>` 为键，`baseUrl` 指向 OpenAI
//! 兼容端点。一键配置会写入固定的 `qoder-custom-vortex-<uuid>` 条目，
//! 保留其余键（hooks、enabledPlugins 等）不变。

use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::agent_integrations::{
    AgentAdapter, AgentKind, ConfigPreview, ConfigResult, DetectContext,
    DetectedAgent, FileChange, FileOperation, RestoreResult, VortexConfigStatus,
    VortexGatewayConfig,
};
use crate::agent_integrations::backup::BackupManager;
use crate::agent_integrations::detect;
use crate::agent_integrations::safe_write;

/// Vortex 提供方的固定键（uuid 固定以保证重复应用时幂等更新）
const VORTEX_PROVIDER_KEY: &str = "qoder-custom-7f3a2c1d-4e5b-4a6f-8d9c-0b1a2c3d4e5f";

/// Qoder 适配器
pub struct QoderAdapter;

impl QoderAdapter {
    /// 创建新的适配器
    pub fn new() -> Self {
        Self
    }

    /// 获取 Qoder 配置目录
    fn get_qoder_home(home: &Path) -> PathBuf {
        detect::resolve_agent_home("QODER_HOME", home, ".qoder")
    }

    /// 检查 providers 中是否有 baseUrl 指向本网关的条目
    fn check_vortex_configured(
        settings_path: &Path,
        ctx: &DetectContext,
    ) -> Result<bool, String> {
        if !settings_path.exists() {
            return Ok(false);
        }

        let content = std::fs::read_to_string(settings_path)
            .map_err(|e| format!("读取设置文件失败: {}", e))?;

        let json: Value = serde_json::from_str(&content)
            .map_err(|e| format!("解析 JSON 失败: {}", e))?;

        if let Some(providers) = json.get("providers").and_then(|p| p.as_object()) {
            return Ok(providers.values().any(|entry| {
                entry
                    .get("baseUrl")
                    .and_then(|u| u.as_str())
                    .map(|u| ctx.is_gateway_url(u))
                    .unwrap_or(false)
            }));
        }

        Ok(false)
    }

    /// 生成 Vortex 提供方配置
    fn generate_provider_config(config: &VortexGatewayConfig) -> Value {
        let mut models: Vec<Value> = Vec::new();

        // auto 模型（网关自动路由）置顶
        models.push(serde_json::json!({
            "model": "auto",
            "displayName": "Auto",
            "contextWindow": 200000,
            "maxOutputTokens": 8192,
            "capabilities": {
                "vision": false,
                "thinking": { "modes": [], "supportsEffort": false, "supportedEffortLevels": [] }
            }
        }));

        for m in &config.models {
            models.push(serde_json::json!({
                "model": m.id,
                "displayName": m.name,
                "contextWindow": m.context_window.unwrap_or(200000),
                "maxOutputTokens": 8192,
                "capabilities": {
                    "vision": false,
                    "thinking": { "modes": [], "supportsEffort": false, "supportedEffortLevels": [] }
                }
            }));
        }

        serde_json::json!({
            "baseUrl": &config.openai_base_url,
            "apiKey": &config.token,
            "type": "openai-compatible",
            "protocol": "openai",
            "authType": "bearer",
            "model": "auto",
            "models": models
        })
    }
}

impl AgentAdapter for QoderAdapter {
    fn kind(&self) -> AgentKind {
        AgentKind::Qoder
    }

    fn detect(&self, ctx: &DetectContext) -> Result<DetectedAgent, String> {
        let home = &ctx.home;

        // 检测安装：PATH 中的 qoder CLI / ~/.qoder/entry/qoder / macOS 应用包
        let mut install_path = detect::find_in_path("qoder");
        if install_path.is_none() {
            let entry_cli = home.join(".qoder/entry/qoder");
            if entry_cli.is_file() {
                install_path = Some(entry_cli);
            }
        }
        if install_path.is_none() && cfg!(target_os = "macos") {
            let app = PathBuf::from("/Applications/Qoder.app");
            if app.is_dir() {
                install_path = Some(app);
            }
        }
        let installed = install_path.is_some();

        // 获取版本
        let version = install_path
            .as_ref()
            .filter(|p| p.is_file())
            .and_then(|p| detect::get_version(p, &["--version"]));

        // 检查配置文件
        let qoder_home = Self::get_qoder_home(home);
        let settings_path = qoder_home.join("settings.json");
        let config_exists = settings_path.exists();

        // 检查 Vortex 配置状态
        let vortex_status = if config_exists {
            match Self::check_vortex_configured(&settings_path, ctx) {
                Ok(true) => VortexConfigStatus::Configured,
                Ok(false) => VortexConfigStatus::NotConfigured,
                Err(_) => VortexConfigStatus::Failed,
            }
        } else {
            VortexConfigStatus::NotConfigured
        };

        Ok(DetectedAgent {
            kind: AgentKind::Qoder,
            installed,
            install_path,
            version,
            config_exists,
            config_path: if config_exists {
                Some(settings_path)
            } else {
                None
            },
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
        let qoder_home = Self::get_qoder_home(home);
        let settings_path = qoder_home.join("settings.json");

        let mut files_to_modify = Vec::new();
        if settings_path.exists() {
            files_to_modify.push(FileChange {
                path: settings_path,
                operation: FileOperation::Modify,
                summary: "添加 Vortex 模型提供方".to_string(),
            });
        } else {
            files_to_modify.push(FileChange {
                path: settings_path,
                operation: FileOperation::Create,
                summary: "创建设置文件并添加 Vortex 模型提供方".to_string(),
            });
        }

        Ok(ConfigPreview {
            agent: AgentKind::Qoder,
            files_to_modify,
            requires_restart: true,
            warnings: vec![
                "配置完成后需要重启 Qoder 才能生效".to_string(),
                "若之前手动添加过指向 Vortex 的自定义提供方，建议删除旧条目".to_string(),
            ],
        })
    }

    fn apply(
        &self,
        home: &Path,
        config: &VortexGatewayConfig,
        backup_dir: &Path,
    ) -> Result<ConfigResult, String> {
        let qoder_home = Self::get_qoder_home(home);
        let settings_path = qoder_home.join("settings.json");

        // 确保 Qoder 目录存在
        std::fs::create_dir_all(&qoder_home)
            .map_err(|e| format!("创建 Qoder 目录失败: {}", e))?;

        // 创建备份管理器
        let backup_manager = BackupManager::new(backup_dir);

        // 准备要备份的文件
        let mut files_to_backup = Vec::new();
        if settings_path.exists() {
            files_to_backup.push((settings_path.clone(), None));
        }

        // 创建备份
        let manifest = backup_manager.create_backup(AgentKind::Qoder, &files_to_backup)?;

        // 读取或创建现有配置（保留 hooks、enabledPlugins 等其余键）
        let mut settings: Value = if settings_path.exists() {
            let content = std::fs::read_to_string(&settings_path)
                .map_err(|e| format!("读取现有设置失败: {}", e))?;
            serde_json::from_str(&content)
                .map_err(|e| format!("解析 JSON 失败: {}", e))?
        } else {
            serde_json::json!({})
        };

        // 添加或更新 Vortex 提供方（固定键，重复应用幂等）
        let vortex_provider = Self::generate_provider_config(config);
        if !settings.is_object() {
            return Err("settings.json 根节点不是 JSON 对象".to_string());
        }
        if settings.get_mut("providers").and_then(|p| p.as_object_mut()).is_none() {
            settings["providers"] = Value::Object(serde_json::Map::new());
        }
        settings
            .get_mut("providers")
            .and_then(|p| p.as_object_mut())
            .expect("providers 已确保为对象")
            .insert(VORTEX_PROVIDER_KEY.to_string(), vortex_provider);

        // 写入配置文件
        let new_content = serde_json::to_string_pretty(&settings)
            .map_err(|e| format!("序列化 JSON 失败: {}", e))?;

        safe_write::atomic_write_with_backup(&settings_path, new_content.as_bytes(), backup_dir)?;

        Ok(ConfigResult {
            agent: AgentKind::Qoder,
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
            agent: AgentKind::Qoder,
            success: true,
            error: None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx(home: &Path) -> DetectContext {
        DetectContext::new(
            home.to_path_buf(),
            vec![
                "127.0.0.1:10168".to_string(),
                "loc.htui.cc:10169".to_string(),
            ],
        )
    }

    #[test]
    fn test_check_vortex_configured_matches_gateway_url() {
        let dir = tempfile::TempDir::new().unwrap();
        let settings = dir.path().join("settings.json");
        std::fs::write(
            &settings,
            r#"{
  "providers": {
    "qoder-custom-9353d211-3086-49e1-b675-f42b0dedb8bf": {
      "baseUrl": "https://loc.htui.cc:10169/v1",
      "apiKey": "d2d814c42d4c38329a4cf6e07854586d"
    }
  }
}"#,
        )
        .unwrap();
        assert!(QoderAdapter::check_vortex_configured(&settings, &ctx(dir.path())).unwrap());
    }

    #[test]
    fn test_check_vortex_configured_rejects_foreign_url() {
        let dir = tempfile::TempDir::new().unwrap();
        let settings = dir.path().join("settings.json");
        std::fs::write(
            &settings,
            r#"{
  "providers": {
    "qoder-custom-x": { "baseUrl": "https://api.openai.com/v1" }
  }
}"#,
        )
        .unwrap();
        assert!(!QoderAdapter::check_vortex_configured(&settings, &ctx(dir.path())).unwrap());
    }

    #[test]
    fn test_detect_qoder_configured() {
        let dir = tempfile::TempDir::new().unwrap();
        let qoder_home = dir.path().join(".qoder");
        std::fs::create_dir_all(qoder_home.join("entry")).unwrap();
        // 模拟 entry CLI，保证 installed 检测跨平台成立
        std::fs::write(qoder_home.join("entry/qoder"), "#!/bin/sh\n").unwrap();
        std::fs::write(
            qoder_home.join("settings.json"),
            r#"{"providers": {"qoder-custom-x": {"baseUrl": "http://127.0.0.1:10168/v1"}}}"#,
        )
        .unwrap();

        let adapter = QoderAdapter::new();
        let detected = adapter.detect(&ctx(dir.path())).unwrap();
        assert!(detected.installed); // entry CLI 存在
        assert!(detected.config_exists);
        assert_eq!(detected.vortex_status, VortexConfigStatus::Configured);
    }

    #[test]
    fn test_apply_preserves_other_keys_and_idempotent() {
        let dir = tempfile::TempDir::new().unwrap();
        let backup_dir = dir.path().join("backups");
        let qoder_home = dir.path().join(".qoder");
        std::fs::create_dir_all(&qoder_home).unwrap();
        std::fs::write(
            qoder_home.join("settings.json"),
            r#"{"enabledPlugins": {"office-docx@qoder-marketplace": true}}"#,
        )
        .unwrap();

        let config = VortexGatewayConfig::new(
            10168,
            "test-token".to_string(),
            vec![],
            Some("loc.htui.cc"),
            10169,
        );
        let adapter = QoderAdapter::new();

        // 第一次应用
        adapter
            .apply(dir.path(), &config, &backup_dir)
            .unwrap();
        let applied: Value = serde_json::from_str(
            &std::fs::read_to_string(qoder_home.join("settings.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(
            applied["enabledPlugins"]["office-docx@qoder-marketplace"],
            true
        );
        assert_eq!(
            applied["providers"][VORTEX_PROVIDER_KEY]["baseUrl"],
            "https://loc.htui.cc:10169/v1"
        );
        assert_eq!(applied["providers"][VORTEX_PROVIDER_KEY]["apiKey"], "test-token");

        // 第二次应用（幂等，条目不重复）
        adapter
            .apply(dir.path(), &config, &backup_dir)
            .unwrap();
        let reapplied: Value = serde_json::from_str(
            &std::fs::read_to_string(qoder_home.join("settings.json")).unwrap(),
        )
        .unwrap();
        let providers = reapplied["providers"].as_object().unwrap();
        assert_eq!(providers.len(), 1);
    }
}
