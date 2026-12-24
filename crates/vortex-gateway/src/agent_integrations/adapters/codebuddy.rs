//! CodeBuddy（腾讯）适配器
//!
//! 负责检测和配置 CodeBuddy（IDE 与 CLI 共用用户级配置）。
//!
//! 配置文件：`~/.codebuddy/models.json`
//! - `models`：自定义模型数组，每项包含 `id` / `name` / `vendor` / `apiKey` /
//!   `url` / `maxInputTokens` / `maxOutputTokens` / `supportsToolCall` 等字段；
//!   **`url` 必须填完整路径（含 `/chat/completions`）**，CodeBuddy 不会自动拼接。
//! - `availableModels`（可选）：控制模型下拉列表，仅展示其中列出的 id。
//!
//! 配置文件支持热重载，写入后无需重启 CodeBuddy。

use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::agent_integrations::backup::BackupManager;
use crate::agent_integrations::detect;
use crate::agent_integrations::safe_write;
use crate::agent_integrations::{
    AgentAdapter, AgentKind, ConfigPreview, ConfigResult, DetectContext, DetectedAgent, FileChange,
    FileOperation, RestoreResult, VortexConfigStatus, VortexGatewayConfig,
};

/// 写入模型的 vendor 标识，用于识别由 Vortex 管理的条目
const VENDOR: &str = "Vortex";

/// CodeBuddy 默认上下文窗口（配置未指定 context_window 时使用）
const DEFAULT_MAX_INPUT_TOKENS: u64 = 128_000;
/// CodeBuddy 默认最大输出 token
const DEFAULT_MAX_OUTPUT_TOKENS: u64 = 16_384;

/// CodeBuddy 适配器
pub struct CodeBuddyAdapter;

impl CodeBuddyAdapter {
    /// 创建新的适配器
    pub fn new() -> Self {
        Self
    }

    /// 获取 CodeBuddy 配置目录
    fn get_codebuddy_home(home: &Path) -> PathBuf {
        detect::resolve_agent_home("CODEBUDDY_HOME", home, ".codebuddy")
    }

    /// 配置文件路径 `~/.codebuddy/models.json`
    fn config_file(codebuddy_home: &Path) -> PathBuf {
        codebuddy_home.join("models.json")
    }

    /// Vortex 在 CodeBuddy 中的完整接口地址
    ///
    /// CodeBuddy 不会自动拼接 `/chat/completions`，必须写完整路径。
    fn chat_completions_url(config: &VortexGatewayConfig) -> String {
        let base = config.openai_base_url.trim_end_matches('/');
        if base.ends_with("/chat/completions") {
            base.to_string()
        } else {
            format!("{}/chat/completions", base)
        }
    }

    /// 检查是否已有指向 Vortex 的模型
    fn check_vortex_configured(
        config_path: &Path,
        ctx: &DetectContext,
    ) -> Result<bool, String> {
        if !config_path.exists() {
            return Ok(false);
        }

        let content = std::fs::read_to_string(config_path)
            .map_err(|e| format!("读取配置文件失败: {}", e))?;

        let json: Value =
            serde_json::from_str(&content).map_err(|e| format!("解析 JSON 失败: {}", e))?;

        let Some(models) = json.get("models").and_then(|m| m.as_array()) else {
            return Ok(false);
        };

        Ok(models.iter().any(|m| Self::is_vortex_model(m, ctx)))
    }

    /// 判断模型条目是否属于 Vortex（vendor 命中或 url 指向网关）
    fn is_vortex_model(model: &Value, ctx: &DetectContext) -> bool {
        let by_vendor = model
            .get("vendor")
            .and_then(|v| v.as_str())
            .map(|v| v.eq_ignore_ascii_case(VENDOR))
            .unwrap_or(false);
        let by_url = model
            .get("url")
            .and_then(|v| v.as_str())
            .map(|u| ctx.is_gateway_url(u))
            .unwrap_or(false);
        by_vendor || by_url
    }

    /// 构建单个 Vortex 模型条目
    fn build_model_entry(model_id: &str, model_name: &str, config: &VortexGatewayConfig, max_input: u64) -> Value {
        json!({
            "id": model_id,
            "name": model_name,
            "vendor": VENDOR,
            "apiKey": &config.token,
            "url": Self::chat_completions_url(config),
            "maxInputTokens": max_input,
            "maxOutputTokens": DEFAULT_MAX_OUTPUT_TOKENS,
            "supportsToolCall": true,
            "supportsImages": false,
            "supportsReasoning": false
        })
    }

    /// 将 Vortex 模型幂等合并进 models.json
    ///
    /// 保留用户已有的其他模型（vendor 非 Vortex 且 url 不指向网关），
    /// 替换/追加由 Vortex 管理的模型条目，并确保 `availableModels` 包含它们。
    fn merge_models_config(doc: &mut Value, config: &VortexGatewayConfig) {
        if !doc.is_object() {
            *doc = json!({});
        }
        let root = doc.as_object_mut().unwrap();

        let existing = root
            .entry("models".to_string())
            .or_insert_with(|| json!([]));
        if !existing.is_array() {
            *existing = json!([]);
        }
        let arr = existing.as_array_mut().unwrap();

        // 记录旧的 Vortex 模型 id，便于后续清理 availableModels
        let old_ids: Vec<String> = arr
            .iter()
            .filter(|m| {
                let by_vendor = m
                    .get("vendor")
                    .and_then(|v| v.as_str())
                    .map(|v| v.eq_ignore_ascii_case(VENDOR))
                    .unwrap_or(false);
                let by_url = m
                    .get("url")
                    .and_then(|v| v.as_str())
                    .map(|u| u == Self::chat_completions_url(config))
                    .unwrap_or(false);
                by_vendor || by_url
            })
            .filter_map(|m| m.get("id").and_then(|v| v.as_str()).map(|s| s.to_string()))
            .collect();

        // 移除旧的 Vortex 条目（按 vendor 或 url 识别）
        arr.retain(|m| {
            let by_vendor = m
                .get("vendor")
                .and_then(|v| v.as_str())
                .map(|v| v.eq_ignore_ascii_case(VENDOR))
                .unwrap_or(false);
            let by_url = m
                .get("url")
                .and_then(|v| v.as_str())
                .map(|u| u == Self::chat_completions_url(config))
                .unwrap_or(false);
            !(by_vendor || by_url)
        });

        // 构建新条目
        let mut new_ids: Vec<String> = Vec::new();
        if config.models.is_empty() {
            arr.push(Self::build_model_entry(
                "auto",
                "auto",
                config,
                DEFAULT_MAX_INPUT_TOKENS,
            ));
            new_ids.push("auto".to_string());
        } else {
            for m in &config.models {
                let max_input = m.context_window.unwrap_or(DEFAULT_MAX_INPUT_TOKENS);
                arr.push(Self::build_model_entry(&m.id, &m.name, config, max_input));
                new_ids.push(m.id.clone());
            }
        }

        // availableModels：保留原有非 Vortex id，并追加 Vortex 模型 id
        let available = root
            .entry("availableModels".to_string())
            .or_insert_with(|| json!([]));
        if !available.is_array() {
            *available = json!([]);
        }
        if let Some(avail) = available.as_array_mut() {
            // 清理旧的 Vortex 模型 id，并追加本次的模型 id
            avail.retain(|v| {
                v.as_str()
                    .map(|id| !old_ids.iter().any(|o| o == id))
                    .unwrap_or(true)
            });
            for id in &new_ids {
                if !avail.iter().any(|v| v.as_str() == Some(id.as_str())) {
                    avail.push(json!(id));
                }
            }
        }
    }
}

impl AgentAdapter for CodeBuddyAdapter {
    fn kind(&self) -> AgentKind {
        AgentKind::CodeBuddy
    }

    fn detect(&self, ctx: &DetectContext) -> Result<DetectedAgent, String> {
        let home = &ctx.home;

        // 检测安装：PATH / nvm 等目录中的 codebuddy CLI，或 macOS 桌面应用
        let mut install_path = detect::find_in_path("codebuddy");
        let mut version = install_path
            .as_ref()
            .filter(|p| p.is_file())
            .and_then(|p| detect::get_version(p, &["--version"]));
        if install_path.is_none() && cfg!(target_os = "macos") {
            for app_name in ["CodeBuddy.app", "CodeBuddy CN.app"] {
                if let Some(app) = detect::find_app_bundle(app_name) {
                    version = detect::get_app_version(&app);
                    install_path = Some(app);
                    break;
                }
            }
        }
        let installed = install_path.is_some();

        let codebuddy_home = Self::get_codebuddy_home(home);
        let config_path = Self::config_file(&codebuddy_home);
        let config_exists = config_path.exists();

        let vortex_status = if config_exists {
            match Self::check_vortex_configured(&config_path, ctx) {
                Ok(true) => VortexConfigStatus::Configured,
                Ok(false) => VortexConfigStatus::NotConfigured,
                Err(_) => VortexConfigStatus::Failed,
            }
        } else {
            VortexConfigStatus::NotConfigured
        };

        Ok(DetectedAgent {
            kind: AgentKind::CodeBuddy,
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
        let codebuddy_home = Self::get_codebuddy_home(home);
        let config_path = Self::config_file(&codebuddy_home);

        let mut files_to_modify = Vec::new();
        if config_path.exists() {
            files_to_modify.push(FileChange {
                path: config_path.clone(),
                operation: FileOperation::Modify,
                summary: "添加 Vortex 自定义模型配置".to_string(),
            });
        } else {
            files_to_modify.push(FileChange {
                path: config_path,
                operation: FileOperation::Create,
                summary: "创建 models.json 并添加 Vortex 模型".to_string(),
            });
        }

        Ok(ConfigPreview {
            agent: AgentKind::CodeBuddy,
            files_to_modify,
            requires_restart: false,
            warnings: vec!["CodeBuddy 会自动热加载 models.json，无需重启".to_string()],
        })
    }

    fn apply(
        &self,
        home: &Path,
        config: &VortexGatewayConfig,
        backup_dir: &Path,
    ) -> Result<ConfigResult, String> {
        let codebuddy_home = Self::get_codebuddy_home(home);
        let config_path = Self::config_file(&codebuddy_home);

        if let Some(parent) = config_path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("创建 CodeBuddy 配置目录失败: {}", e))?;
        }

        let backup_manager = BackupManager::new(backup_dir);
        let mut files_to_backup = Vec::new();
        if config_path.exists() {
            files_to_backup.push((config_path.clone(), None));
        }
        let manifest = backup_manager.create_backup(AgentKind::CodeBuddy, &files_to_backup)?;

        let mut doc: Value = if config_path.exists() {
            let content = std::fs::read_to_string(&config_path)
                .map_err(|e| format!("读取现有配置失败: {}", e))?;
            serde_json::from_str(&content).unwrap_or_else(|_| json!({}))
        } else {
            json!({ "models": [] })
        };

        Self::merge_models_config(&mut doc, config);

        let new_content = serde_json::to_string_pretty(&doc)
            .map_err(|e| format!("序列化 JSON 失败: {}", e))?;

        safe_write::atomic_write_with_backup(&config_path, new_content.as_bytes(), backup_dir)?;

        Ok(ConfigResult {
            agent: AgentKind::CodeBuddy,
            success: true,
            error: None,
            backup_id: Some(manifest.id),
            requires_restart: false,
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
            agent: AgentKind::CodeBuddy,
            success: true,
            error: None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_integrations::ModelInfo;
    use tempfile::TempDir;

    fn test_config() -> VortexGatewayConfig {
        VortexGatewayConfig::new(
            10168,
            "test-token".to_string(),
            vec![
                ModelInfo {
                    id: "auto".to_string(),
                    name: "auto".to_string(),
                    provider: "vortex".to_string(),
                    context_window: None,
                },
                ModelInfo {
                    id: "xing4.1-preview".to_string(),
                    name: "xing4.1-preview".to_string(),
                    provider: "custom-openai".to_string(),
                    context_window: Some(200_000),
                },
            ],
            None,
            10169,
        )
    }

    #[test]
    fn detects_vortex_by_vendor_or_url() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("models.json");
        std::fs::write(
            &path,
            serde_json::to_string(&json!({
                "models": [{
                    "id": "my-model",
                    "vendor": "Custom",
                    "url": "http://localhost:10168/v1/chat/completions"
                }]
            }))
            .unwrap(),
        )
        .unwrap();
        let ctx = DetectContext::new(
            dir.path().to_path_buf(),
            vec!["127.0.0.1:10168".into(), "localhost:10168".into()],
        );
        assert!(CodeBuddyAdapter::check_vortex_configured(&path, &ctx).unwrap());

        let foreign = dir.path().join("foreign.json");
        std::fs::write(
            &foreign,
            serde_json::to_string(&json!({
                "models": [{
                    "id": "gpt-4",
                    "vendor": "OpenAI",
                    "url": "https://api.openai.com/v1/chat/completions"
                }]
            }))
            .unwrap(),
        )
        .unwrap();
        assert!(!CodeBuddyAdapter::check_vortex_configured(&foreign, &ctx).unwrap());
    }

    #[test]
    fn merge_is_idempotent_and_preserves_other_models() {
        let mut doc = json!({
            "models": [{
                "id": "gpt-4",
                "name": "GPT-4",
                "vendor": "OpenAI",
                "apiKey": "sk-xxx",
                "url": "https://api.openai.com/v1/chat/completions"
            }],
            "availableModels": ["gpt-4"]
        });
        let cfg = test_config();
        CodeBuddyAdapter::merge_models_config(&mut doc, &cfg);
        let once = doc.clone();
        CodeBuddyAdapter::merge_models_config(&mut doc, &cfg);
        assert_eq!(once, doc, "重复 apply 应幂等");

        let models = doc.get("models").unwrap().as_array().unwrap();
        assert_eq!(models.len(), 3, "保留 gpt-4 + 2 个 Vortex 模型");
        let vortex = models.iter().find(|m| m["id"] == "auto").unwrap();
        assert_eq!(vortex["vendor"], "Vortex");
        assert_eq!(vortex["apiKey"], "test-token");
        assert_eq!(
            vortex["url"],
            "http://127.0.0.1:10168/v1/chat/completions"
        );
        assert_eq!(vortex["supportsToolCall"], true);
        assert_eq!(vortex["maxInputTokens"], 128000);

        let preview = models.iter().find(|m| m["id"] == "xing4.1-preview").unwrap();
        assert_eq!(preview["maxInputTokens"], 200000);

        let avail = doc.get("availableModels").unwrap().as_array().unwrap();
        assert!(avail.iter().any(|v| v == "gpt-4"));
        assert!(avail.iter().any(|v| v == "auto"));
        assert!(avail.iter().any(|v| v == "xing4.1-preview"));
    }

    #[test]
    fn apply_then_detect_configured() {
        let dir = TempDir::new().unwrap();
        let home = dir.path();
        let cb = home.join(".codebuddy");
        std::fs::create_dir_all(&cb).unwrap();
        std::fs::write(cb.join("models.json"), "{}").unwrap();

        let backup = home.join("backup");
        let adapter = CodeBuddyAdapter::new();
        adapter.apply(home, &test_config(), &backup).unwrap();

        let ctx = DetectContext::new(home.to_path_buf(), vec!["127.0.0.1:10168".into()]);
        let detected = adapter.detect(&ctx).unwrap();
        assert!(detected.config_exists);
        assert_eq!(detected.vortex_status, VortexConfigStatus::Configured);
    }
}
