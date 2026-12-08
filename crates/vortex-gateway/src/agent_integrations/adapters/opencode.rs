//! OpenCode 适配器
//!
//! 负责检测和配置 OpenCode 智能体。

use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::agent_integrations::{ DetectContext,
    AgentAdapter, AgentKind, ConfigPreview, ConfigResult, DetectedAgent,
    FileChange, FileOperation, RestoreResult, VortexConfigStatus, VortexGatewayConfig,
};
use crate::agent_integrations::backup::BackupManager;
use crate::agent_integrations::detect;
use crate::agent_integrations::safe_write;

/// OpenCode 适配器
pub struct OpenCodeAdapter;

impl OpenCodeAdapter {
    /// 创建新的适配器
    pub fn new() -> Self {
        Self
    }

    /// 解析 opencode 配置文件路径
    ///
    /// OpenCode 支持 `opencode.json` 与 `opencode.jsonc` 两种文件：
    /// 优先返回已存在的配置，均不存在时默认 `opencode.json`。
    fn config_file(opencode_home: &Path) -> PathBuf {
        let json = opencode_home.join("opencode.json");
        if json.exists() {
            return json;
        }
        let jsonc = opencode_home.join("opencode.jsonc");
        if jsonc.exists() {
            return jsonc;
        }
        json
    }

    /// 剥离 JSONC 行/块注释（字符串感知，避免误伤 "https://" 等字面量）。
    /// 换行保留在原位，便于解析错误的行号定位。
    fn strip_jsonc_comments(content: &str) -> String {
        let mut out = String::with_capacity(content.len());
        let mut chars = content.chars().peekable();
        let mut in_string = false;
        while let Some(c) = chars.next() {
            if in_string {
                out.push(c);
                if c == '\\' {
                    if let Some(&next) = chars.peek() {
                        out.push(next);
                        chars.next();
                    }
                } else if c == '"' {
                    in_string = false;
                }
                continue;
            }
            match c {
                '"' => {
                    in_string = true;
                    out.push(c);
                }
                '/' => match chars.peek() {
                    Some('/') => {
                        for nc in chars.by_ref() {
                            if nc == '\n' {
                                out.push('\n');
                                break;
                            }
                        }
                    }
                    Some('*') => {
                        chars.next();
                        let mut prev = '\0';
                        for nc in chars.by_ref() {
                            if nc == '\n' {
                                out.push('\n');
                            }
                            if prev == '*' && nc == '/' {
                                break;
                            }
                            prev = nc;
                        }
                    }
                    _ => out.push(c),
                },
                _ => out.push(c),
            }
        }
        out
    }

    /// 获取 OpenCode 配置目录
    fn get_opencode_home(home: &Path) -> PathBuf {
        detect::resolve_agent_home("OPENCODE_HOME", home, ".config/opencode")
    }

    /// 检查 Vortex 提供方是否已配置
    fn check_vortex_configured(settings_path: &Path) -> Result<bool, String> {
        if !settings_path.exists() {
            return Ok(false);
        }

        let content = std::fs::read_to_string(settings_path)
            .map_err(|e| format!("读取设置文件失败: {}", e))?;

        // opencode.jsonc 允许携带注释，先剥离再解析
        let json: Value = serde_json::from_str(&Self::strip_jsonc_comments(&content))
            .map_err(|e| format!("解析 JSON 失败: {}", e))?;

        // 检查 providers 对象中是否有 vortex
        if let Some(providers) = json.get("providers").and_then(|p| p.as_object()) {
            return Ok(providers.contains_key("vortex"));
        }

        Ok(false)
    }

    /// 生成 Vortex 提供方配置
    fn generate_provider_config(config: &VortexGatewayConfig) -> Value {
        let mut models = serde_json::Map::new();

        for model in &config.models {
            models.insert(
                model.id.clone(),
                serde_json::json!({
                    "name": model.name,
                    "contextWindow": model.context_window.unwrap_or(200000)
                }),
            );
        }

        serde_json::json!({
            "vortex": {
                "npm": "@vortex-ai/opencode-provider",
                "options": {
                    "baseURL": &config.openai_base_url,
                    "apiKeyEnv": "VORTEX_API_KEY",
                    "models": models
                }
            }
        })
    }
}

impl AgentAdapter for OpenCodeAdapter {
    fn kind(&self) -> AgentKind {
        AgentKind::OpenCode
    }

    fn detect(&self, ctx: &DetectContext) -> Result<DetectedAgent, String> {
        let home = &ctx.home;
        // 检测 opencode 可执行文件
        let install_path = detect::find_in_path("opencode");
        let installed = install_path.is_some();

        // 获取版本
        let version = install_path
            .as_ref()
            .and_then(|p| detect::get_version(p, &["--version"]));

        // 检查配置文件
        let opencode_home = Self::get_opencode_home(home);
        let settings_path = Self::config_file(&opencode_home);
        let config_exists = settings_path.exists();

        // 检查 Vortex 配置状态
        let vortex_status = if config_exists {
            match Self::check_vortex_configured(&settings_path) {
                Ok(true) => VortexConfigStatus::Configured,
                Ok(false) => VortexConfigStatus::NotConfigured,
                Err(_) => VortexConfigStatus::Failed,
            }
        } else {
            VortexConfigStatus::NotConfigured
        };

        Ok(DetectedAgent {
            kind: AgentKind::OpenCode,
            installed,
            install_path,
            version,
            config_exists,
            config_path: if config_exists { Some(settings_path) } else { None },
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
        let opencode_home = Self::get_opencode_home(home);
        let settings_path = Self::config_file(&opencode_home);

        let mut files_to_modify = Vec::new();
        let mut warnings = Vec::new();

        // 检查 opencode.json
        if settings_path.exists() {
            files_to_modify.push(FileChange {
                path: settings_path.clone(),
                operation: FileOperation::Modify,
                summary: "添加 Vortex 提供方配置".to_string(),
            });
        } else {
            files_to_modify.push(FileChange {
                path: settings_path,
                operation: FileOperation::Create,
                summary: "创建设置文件并添加 Vortex 提供方".to_string(),
            });
        }

        warnings.push("请确保已设置环境变量 VORTEX_API_KEY".to_string());
        warnings.push("配置完成后需要重启 OpenCode 才能生效".to_string());

        Ok(ConfigPreview {
            agent: AgentKind::OpenCode,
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
        let opencode_home = Self::get_opencode_home(home);
        let settings_path = Self::config_file(&opencode_home);

        // 确保 OpenCode 目录存在
        std::fs::create_dir_all(&opencode_home)
            .map_err(|e| format!("创建 OpenCode 目录失败: {}", e))?;

        // 创建备份管理器
        let backup_manager = BackupManager::new(backup_dir);

        // 准备要备份的文件
        let mut files_to_backup = Vec::new();
        if settings_path.exists() {
            files_to_backup.push((settings_path.clone(), None));
        }

        // 创建备份
        let manifest = backup_manager.create_backup(AgentKind::OpenCode, &files_to_backup)?;

        // 读取或创建现有配置
        let mut settings: Value = if settings_path.exists() {
            let content = std::fs::read_to_string(&settings_path)
                .map_err(|e| format!("读取现有设置失败: {}", e))?;
            serde_json::from_str(&Self::strip_jsonc_comments(&content))
                .map_err(|e| format!("解析 JSON 失败: {}", e))?
        } else {
            serde_json::json!({})
        };

        // 生成 Vortex 提供方配置
        let vortex_provider = Self::generate_provider_config(config);

        // 添加或更新 providers 对象
        if let Some(providers) = settings.get_mut("providers").and_then(|p| p.as_object_mut()) {
            // 合并 vortex 配置
            if let Some(vortex_obj) = vortex_provider.as_object() {
                for (key, value) in vortex_obj {
                    providers.insert(key.clone(), value.clone());
                }
            }
        } else {
            // 创建 providers 对象
            settings["providers"] = vortex_provider;
        }

        // 写入配置文件
        let new_content = serde_json::to_string_pretty(&settings)
            .map_err(|e| format!("序列化 JSON 失败: {}", e))?;

        safe_write::atomic_write_with_backup(&settings_path, new_content.as_bytes(), backup_dir)?;

        Ok(ConfigResult {
            agent: AgentKind::OpenCode,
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
            agent: AgentKind::OpenCode,
            success: true,
            error: None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_strip_jsonc_comments() {
        // 行注释、块注释被剥离；字符串内的 "//"（URL）保留
        let src = r#"{
  // 行注释
  "url": "https://loc.htui.cc:10169/v1",
  /* 块
     注释 */
  "name": "vortex"
}
"#;
        let stripped = OpenCodeAdapter::strip_jsonc_comments(src);
        assert!(!stripped.contains("行注释"));
        assert!(!stripped.contains("块\n     注释"));
        assert!(stripped.contains("\"https://loc.htui.cc:10169/v1\""));
        assert!(stripped.contains("\"name\": \"vortex\""));
        // 剥离后仍是合法 JSON
        let v: Value = serde_json::from_str(&stripped).unwrap();
        assert_eq!(v["url"], "https://loc.htui.cc:10169/v1");
    }

    #[test]
    fn test_strip_jsonc_preserves_newlines() {
        let src = "{\n// c1\n\"a\": 1 /* c2 */\n}\n";
        let stripped = OpenCodeAdapter::strip_jsonc_comments(src);
        assert_eq!(stripped.matches('\n').count(), src.matches('\n').count());
        let v: Value = serde_json::from_str(&stripped).unwrap();
        assert_eq!(v["a"], 1);
    }

    #[test]
    fn test_check_vortex_configured_jsonc_with_comments() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("opencode.jsonc");
        std::fs::write(
            &path,
            r#"{
  // OpenCode 配置
  "$schema": "https://opencode.ai/config.json",
  "providers": {
    "vortex": { "npm": "@vortex-ai/opencode-provider" }
  }
}"#,
        )
        .unwrap();
        assert!(OpenCodeAdapter::check_vortex_configured(&path).unwrap());

        // 无 vortex 提供方
        let path2 = dir.path().join("opencode2.jsonc");
        std::fs::write(
            &path2,
            r#"{
  // 只有 schema
  "$schema": "https://opencode.ai/config.json"
}"#,
        )
        .unwrap();
        assert!(!OpenCodeAdapter::check_vortex_configured(&path2).unwrap());
    }

    #[test]
    fn test_config_file_prefers_existing_jsonc() {
        let dir = tempfile::TempDir::new().unwrap();
        // 均不存在 → 默认 opencode.json
        assert!(OpenCodeAdapter::config_file(dir.path()).ends_with("opencode.json"));
        // 仅 jsonc 存在 → 选中 jsonc
        let jsonc = dir.path().join("opencode.jsonc");
        std::fs::write(&jsonc, "{}\n").unwrap();
        assert!(OpenCodeAdapter::config_file(dir.path()).ends_with("opencode.jsonc"));
        // json 也存在 → 优先 json
        let json = dir.path().join("opencode.json");
        std::fs::write(&json, "{}\n").unwrap();
        assert!(OpenCodeAdapter::config_file(dir.path()).ends_with("opencode.json"));
    }
}
