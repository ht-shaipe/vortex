//! ZCode（智谱）适配器
//!
//! 负责检测和配置 ZCode 智能体。
//!
//! 配置文件：`~/.zcode/v2/provider_config.json`
//! - `config.providerOrder`：供应商展示顺序
//! - `config.providerConfigRules.providerRules`：自定义供应商（`providerId` / `providerName` /
//!   `config.access` / `config.api` / `config.personalModelIds` / `config.modelOrder`）
//! - `config.modelConfigRules.providerModelRules`：供应商下的模型启用状态
//!
//! 同时支持桌面 App（`/Applications/ZCode.app`）与 PATH 中的 `zcode` CLI 检测。

use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::agent_integrations::{ DetectContext,
    AgentAdapter, AgentKind, ConfigPreview, ConfigResult, DetectedAgent,
    FileChange, FileOperation, RestoreResult, VortexConfigStatus, VortexGatewayConfig,
};
use crate::agent_integrations::backup::BackupManager;
use crate::agent_integrations::detect;
use crate::agent_integrations::safe_write;

/// Vortex 在 ZCode 中的 providerId
const PROVIDER_ID: &str = "vortex";

/// ZCode 适配器
pub struct ZCodeAdapter;

impl ZCodeAdapter {
    /// 创建新的适配器
    pub fn new() -> Self {
        Self
    }

    /// 获取 ZCode 配置目录
    fn get_zcode_home(home: &Path) -> PathBuf {
        detect::resolve_agent_home("ZCODE_HOME", home, ".zcode")
    }

    /// 解析 provider_config.json 路径
    ///
    /// 新版在 `v2/provider_config.json`；若仅存在旧版根目录文件则兼容之，
    /// 都不存在时默认写 `v2/provider_config.json`。
    fn config_file(zcode_home: &Path) -> PathBuf {
        let v2 = zcode_home.join("v2/provider_config.json");
        if v2.exists() {
            return v2;
        }
        let legacy = zcode_home.join("provider_config.json");
        if legacy.exists() {
            return legacy;
        }
        v2
    }

    /// 检查是否已有指向 Vortex 的供应商
    fn check_vortex_configured(
        config_path: &Path,
        ctx: &DetectContext,
    ) -> Result<bool, String> {
        if !config_path.exists() {
            return Ok(false);
        }

        let content = std::fs::read_to_string(config_path)
            .map_err(|e| format!("读取配置文件失败: {}", e))?;

        let json: Value = serde_json::from_str(&content)
            .map_err(|e| format!("解析 JSON 失败: {}", e))?;

        let Some(rules) = json
            .pointer("/config/providerConfigRules/providerRules")
            .and_then(|r| r.as_array())
        else {
            return Ok(false);
        };

        Ok(rules.iter().any(|rule| {
            let is_vortex_id = rule
                .get("providerId")
                .and_then(|v| v.as_str())
                .map(|id| id == PROVIDER_ID)
                .unwrap_or(false);
            let is_gateway_url = rule
                .pointer("/config/api/baseUrl")
                .and_then(|u| u.as_str())
                .map(|u| ctx.is_gateway_url(u))
                .unwrap_or(false);
            is_vortex_id || is_gateway_url
        }))
    }

    /// 构建 Vortex 供应商规则
    fn build_provider_rule(config: &VortexGatewayConfig) -> Value {
        let mut model_ids: Vec<Value> = config
            .models
            .iter()
            .map(|m| json!(m.id))
            .collect();
        if model_ids.is_empty() {
            model_ids.push(json!("auto"));
        }

        json!({
            "providerId": PROVIDER_ID,
            "providerName": "Vortex",
            "config": {
                "group": "standard-personal",
                "access": {
                    "type": "api-key",
                    "apiKey": &config.token
                },
                "api": {
                    "type": "openai-chat-completions",
                    "baseUrl": &config.openai_base_url
                },
                "personalModelIds": model_ids,
                "modelOrder": model_ids
            }
        })
    }

    /// 将 Vortex 供应商幂等合并进 provider_config.json
    ///
    /// 保留用户已有的其他供应商与模型规则，仅替换/追加 `providerId == "vortex"` 的条目。
    fn merge_provider_config(doc: &mut Value, config: &VortexGatewayConfig) {
        if !doc.is_object() {
            *doc = json!({});
        }
        let root = doc.as_object_mut().unwrap();
        root.entry("schemaVersion".to_string()).or_insert(json!(1));

        let cfg = root
            .entry("config".to_string())
            .or_insert_with(|| json!({}));
        if !cfg.is_object() {
            *cfg = json!({});
        }

        // providerOrder：确保包含 vortex
        let order = cfg
            .as_object_mut()
            .unwrap()
            .entry("providerOrder".to_string())
            .or_insert_with(|| json!([]));
        if !order.is_array() {
            *order = json!([]);
        }
        if let Some(arr) = order.as_array_mut()
            && !arr.iter().any(|v| v.as_str() == Some(PROVIDER_ID))
        {
            arr.push(json!(PROVIDER_ID));
        }

        // providerRules：替换或追加 vortex 规则
        let provider_rules_obj = cfg
            .as_object_mut()
            .unwrap()
            .entry("providerConfigRules".to_string())
            .or_insert_with(|| json!({}));
        if !provider_rules_obj.is_object() {
            *provider_rules_obj = json!({});
        }
        let rules = provider_rules_obj
            .as_object_mut()
            .unwrap()
            .entry("providerRules".to_string())
            .or_insert_with(|| json!([]));
        if !rules.is_array() {
            *rules = json!([]);
        }
        let new_rule = Self::build_provider_rule(config);
        if let Some(arr) = rules.as_array_mut() {
            if let Some(pos) = arr.iter().position(|r| {
                r.get("providerId").and_then(|v| v.as_str()) == Some(PROVIDER_ID)
            }) {
                arr[pos] = new_rule;
            } else {
                arr.push(new_rule);
            }
        }

        // providerModelRules：为每个模型写入/更新启用规则
        let model_rules_obj = cfg
            .as_object_mut()
            .unwrap()
            .entry("modelConfigRules".to_string())
            .or_insert_with(|| json!({}));
        if !model_rules_obj.is_object() {
            *model_rules_obj = json!({});
        }
        let model_rules = model_rules_obj
            .as_object_mut()
            .unwrap()
            .entry("providerModelRules".to_string())
            .or_insert_with(|| json!([]));
        if !model_rules.is_array() {
            *model_rules = json!([]);
        }

        let model_ids: Vec<String> = if config.models.is_empty() {
            vec!["auto".to_string()]
        } else {
            config.models.iter().map(|m| m.id.clone()).collect()
        };
        if let Some(arr) = model_rules.as_array_mut() {
            for id in model_ids {
                let rule = json!({
                    "modelId": id,
                    "config": { "enabled": true },
                    "providerId": PROVIDER_ID
                });
                if let Some(pos) = arr.iter().position(|r| {
                    r.get("modelId").and_then(|v| v.as_str()) == Some(id.as_str())
                        && r.get("providerId").and_then(|v| v.as_str()) == Some(PROVIDER_ID)
                }) {
                    arr[pos] = rule;
                } else {
                    arr.push(rule);
                }
            }
        }
    }
}

impl AgentAdapter for ZCodeAdapter {
    fn kind(&self) -> AgentKind {
        AgentKind::ZCode
    }

    fn detect(&self, ctx: &DetectContext) -> Result<DetectedAgent, String> {
        let home = &ctx.home;

        // 检测安装：PATH 中的 zcode CLI，或 macOS 桌面应用包
        let mut install_path = detect::find_in_path("zcode");
        let mut version = install_path
            .as_ref()
            .filter(|p| p.is_file())
            .and_then(|p| detect::get_version(p, &["--version"]));
        if install_path.is_none() && cfg!(target_os = "macos") {
            if let Some(app) = detect::find_app_bundle("ZCode.app") {
                version = detect::get_app_version(&app);
                install_path = Some(app);
            }
        }
        let installed = install_path.is_some();

        // 检查配置文件
        let zcode_home = Self::get_zcode_home(home);
        let config_path = Self::config_file(&zcode_home);
        let config_exists = config_path.exists();

        // 检查 Vortex 配置状态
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
            kind: AgentKind::ZCode,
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
        let zcode_home = Self::get_zcode_home(home);
        let config_path = Self::config_file(&zcode_home);

        let mut files_to_modify = Vec::new();
        let mut warnings = Vec::new();

        if config_path.exists() {
            files_to_modify.push(FileChange {
                path: config_path.clone(),
                operation: FileOperation::Modify,
                summary: "添加 Vortex 供应商与模型配置".to_string(),
            });
        } else {
            files_to_modify.push(FileChange {
                path: config_path,
                operation: FileOperation::Create,
                summary: "创建配置文件并添加 Vortex 供应商".to_string(),
            });
        }

        warnings.push("配置完成后需要重启 ZCode 才能生效".to_string());

        Ok(ConfigPreview {
            agent: AgentKind::ZCode,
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
        let zcode_home = Self::get_zcode_home(home);
        let config_path = Self::config_file(&zcode_home);

        if let Some(parent) = config_path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("创建 ZCode 配置目录失败: {}", e))?;
        }

        let backup_manager = BackupManager::new(backup_dir);
        let mut files_to_backup = Vec::new();
        if config_path.exists() {
            files_to_backup.push((config_path.clone(), None));
        }
        let manifest = backup_manager.create_backup(AgentKind::ZCode, &files_to_backup)?;

        let mut doc: Value = if config_path.exists() {
            let content = std::fs::read_to_string(&config_path)
                .map_err(|e| format!("读取现有配置失败: {}", e))?;
            serde_json::from_str(&content).unwrap_or_else(|_| json!({}))
        } else {
            json!({ "schemaVersion": 1, "config": {} })
        };

        Self::merge_provider_config(&mut doc, config);

        let new_content = serde_json::to_string_pretty(&doc)
            .map_err(|e| format!("序列化 JSON 失败: {}", e))?;

        safe_write::atomic_write_with_backup(&config_path, new_content.as_bytes(), backup_dir)?;

        Ok(ConfigResult {
            agent: AgentKind::ZCode,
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
            agent: AgentKind::ZCode,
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
                    context_window: None,
                },
            ],
            None,
            10169,
        )
    }

    #[test]
    fn detects_vortex_by_id_or_gateway_url() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("provider_config.json");
        std::fs::write(
            &path,
            serde_json::to_string(&json!({
                "schemaVersion": 1,
                "config": {
                    "providerConfigRules": {
                        "providerRules": [{
                            "providerId": "new-provider",
                            "providerName": "新供应商",
                            "config": {
                                "access": {"type": "api-key", "apiKey": "k"},
                                "api": {"type": "openai-chat-completions", "baseUrl": "http://localhost:10168/v1"}
                            }
                        }]
                    }
                }
            }))
            .unwrap(),
        )
        .unwrap();
        let ctx = DetectContext::new(dir.path().to_path_buf(), vec!["127.0.0.1:10168".into(), "localhost:10168".into()]);
        assert!(ZCodeAdapter::check_vortex_configured(&path, &ctx).unwrap());

        // 指向外部地址且 providerId 非 vortex → 未配置
        let foreign = dir.path().join("foreign.json");
        std::fs::write(
            &foreign,
            serde_json::to_string(&json!({
                "config": {"providerConfigRules": {"providerRules": [{
                    "providerId": "zhipu",
                    "config": {"api": {"baseUrl": "https://open.bigmodel.cn/api/paas/v4"}}
                }]}}
            }))
            .unwrap(),
        )
        .unwrap();
        assert!(!ZCodeAdapter::check_vortex_configured(&foreign, &ctx).unwrap());
    }

    #[test]
    fn merge_is_idempotent_and_preserves_other_providers() {
        let mut doc = json!({
            "schemaVersion": 1,
            "config": {
                "providerOrder": ["zhipu"],
                "providerConfigRules": {
                    "providerRules": [{
                        "providerId": "zhipu",
                        "providerName": "智谱",
                        "config": {"api": {"type": "openai-chat-completions", "baseUrl": "https://open.bigmodel.cn/api/paas/v4"}}
                    }]
                },
                "modelConfigRules": {
                    "providerModelRules": [{"modelId": "glm-4", "config": {"enabled": true}, "providerId": "zhipu"}],
                    "manualProviderModelRules": [{"modelId": "x"}]
                }
            }
        });
        let cfg = test_config();
        ZCodeAdapter::merge_provider_config(&mut doc, &cfg);
        let once = doc.clone();
        ZCodeAdapter::merge_provider_config(&mut doc, &cfg);
        assert_eq!(once, doc, "重复 apply 应幂等");

        let order = doc.pointer("/config/providerOrder").unwrap().as_array().unwrap();
        assert_eq!(order.len(), 2);
        assert!(order.iter().any(|v| v == "vortex"));

        let rules = doc.pointer("/config/providerConfigRules/providerRules").unwrap().as_array().unwrap();
        assert_eq!(rules.len(), 2, "应保留原有 zhipu 并追加 vortex");
        let vortex = rules.iter().find(|r| r["providerId"] == "vortex").unwrap();
        assert_eq!(vortex["config"]["access"]["apiKey"], "test-token");
        assert_eq!(vortex["config"]["api"]["baseUrl"], "http://127.0.0.1:10168/v1");
        assert_eq!(vortex["config"]["api"]["type"], "openai-chat-completions");
        assert_eq!(vortex["config"]["personalModelIds"], json!(["auto", "xing4.1-preview"]));

        let mrs = doc.pointer("/config/modelConfigRules/providerModelRules").unwrap().as_array().unwrap();
        assert_eq!(mrs.len(), 3, "原有 zhipu 模型规则保留 + 2 个 vortex 模型规则");
        assert!(doc.pointer("/config/modelConfigRules/manualProviderModelRules").is_some());
    }

    #[test]
    fn apply_then_detect_configured() {
        let dir = TempDir::new().unwrap();
        let home = dir.path();
        let v2 = home.join(".zcode/v2");
        std::fs::create_dir_all(&v2).unwrap();
        std::fs::write(v2.join("provider_config.json"), "{}").unwrap();

        let backup = home.join("backup");
        let adapter = ZCodeAdapter::new();
        adapter.apply(home, &test_config(), &backup).unwrap();

        let ctx = DetectContext::new(home.to_path_buf(), vec!["127.0.0.1:10168".into()]);
        let detected = adapter.detect(&ctx).unwrap();
        assert!(detected.config_exists);
        assert_eq!(detected.vortex_status, VortexConfigStatus::Configured);
    }
}
