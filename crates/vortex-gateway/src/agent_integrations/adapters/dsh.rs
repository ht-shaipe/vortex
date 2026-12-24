//! DeepSeek Harness 适配器
//!
//! 负责检测和配置 DeepSeek Harness 智能体。
//!
//! 配置布局（0.3+，当前版本）：
//! - `~/.dsh/profiles/<profile>/cordis.patch.yml`：顶层 YAML 数组，按 `- id:` 条目组织，
//!   LLM 提供方位于 `- id: llm-pi-ai` 条目的 `config.providers.<name>` 下。
//! - `~/.dsh/.credentials.yaml`：`refs` 中保存 `VORTEX_API_KEY` 等凭据。
//!
//! 同时兼容旧版单文件 `~/.dsh/settings.yaml`（`llm-pi-ai.providers`）。

use std::path::{Path, PathBuf};

use crate::agent_integrations::{ DetectContext,
    AgentAdapter, AgentKind, ConfigPreview, ConfigResult, DetectedAgent,
    FileChange, FileOperation, RestoreResult, VortexConfigStatus, VortexGatewayConfig,
};
use crate::agent_integrations::backup::BackupManager;
use crate::agent_integrations::detect;
use crate::agent_integrations::safe_write;

/// 已知 profile 的优先顺序（桌面端为主）
const PROFILE_ORDER: &[&str] = &["desktop", "web", "acp"];

/// 前导空格数（用于解析 YAML 缩进层级）
fn leading_spaces(line: &str) -> usize {
    line.chars().take_while(|c| *c == ' ').count()
}

/// 判断一行是否是顶层 `- id: llm-pi-ai` 条目
fn is_llm_pi_ai_entry(line: &str) -> bool {
    let t = line.trim_start();
    line.starts_with("- ")
        && t.starts_with("- id:")
        && t["- id:".len()..]
            .trim()
            .trim_matches(|c| c == '"' || c == '\'')
            == "llm-pi-ai"
}

/// 在 `llm-pi-ai` 配置块内查找 `vortex:` 提供方，且其子块包含 `baseURL:`
fn block_has_vortex(block: &[&str]) -> bool {
    let mut i = 0;
    while i < block.len() {
        let line = block[i];
        if line.trim_start().starts_with("vortex:") {
            let base_indent = leading_spaces(line);
            let mut j = i + 1;
            while j < block.len() {
                let l = block[j];
                if l.trim().is_empty() {
                    j += 1;
                    continue;
                }
                if leading_spaces(l) <= base_indent {
                    break;
                }
                if l.trim_start().starts_with("baseURL:") {
                    return true;
                }
                j += 1;
            }
        }
        i += 1;
    }
    false
}

/// 判断配置内容是否已配置 Vortex 提供方。
///
/// 同时支持新版 profile patch（`- id: llm-pi-ai` 数组条目）与旧版
/// `settings.yaml`（顶层 `llm-pi-ai:` 映射）。
fn has_vortex_provider(content: &str) -> bool {
    let lines: Vec<&str> = content.lines().collect();
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        let trimmed = line.trim_start();
        if is_llm_pi_ai_entry(line) {
            let mut end = i + 1;
            while end < lines.len() && !lines[end].starts_with("- ") {
                end += 1;
            }
            if block_has_vortex(&lines[i..end]) {
                return true;
            }
            i = end;
            continue;
        }
        if trimmed == "llm-pi-ai:" && leading_spaces(line) == 0 {
            let mut end = i + 1;
            while end < lines.len() {
                let l = lines[end];
                if !l.trim().is_empty() && leading_spaces(l) == 0 {
                    break;
                }
                end += 1;
            }
            if block_has_vortex(&lines[i..end]) {
                return true;
            }
            i = end;
            continue;
        }
        i += 1;
    }
    false
}

/// 列出已存在的 profile patch 文件（desktop 优先，其余按名字排序）
fn existing_profile_patch_files(dsh_home: &Path) -> Vec<PathBuf> {
    let profiles_dir = dsh_home.join("profiles");
    let mut found = Vec::new();
    for name in PROFILE_ORDER {
        let p = profiles_dir.join(name).join("cordis.patch.yml");
        if p.exists() {
            found.push(p);
        }
    }
    if let Ok(entries) = std::fs::read_dir(&profiles_dir) {
        let mut others: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path().join("cordis.patch.yml"))
            .filter(|p| p.exists() && !found.contains(p))
            .collect();
        others.sort();
        found.extend(others);
    }
    found
}

/// 检测用配置文件列表：有 profile patch 用新版，否则回退旧版 settings.yaml
fn config_files_for_detect(dsh_home: &Path) -> Vec<PathBuf> {
    let patches = existing_profile_patch_files(dsh_home);
    if !patches.is_empty() {
        return patches;
    }
    vec![dsh_home.join("settings.yaml")]
}

/// 写入目标文件列表：存在 profiles 目录时写各 profile 的 cordis.patch.yml
/// （不存在则创建），否则回退旧版 settings.yaml
fn apply_target_files(dsh_home: &Path) -> Vec<PathBuf> {
    let profiles_dir = dsh_home.join("profiles");
    let mut targets = Vec::new();
    if let Ok(entries) = std::fs::read_dir(&profiles_dir) {
        let mut dirs: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_dir() && p.join("cordis.yml").exists())
            .collect();
        dirs.sort_by_key(|p| {
            let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
            PROFILE_ORDER
                .iter()
                .position(|n| *n == name)
                .unwrap_or(PROFILE_ORDER.len())
        });
        for dir in dirs {
            targets.push(dir.join("cordis.patch.yml"));
        }
    }
    if targets.is_empty() {
        targets.push(dsh_home.join("settings.yaml"));
    }
    targets
}

/// YAML 标量安全输出（含特殊字符时加双引号）
fn yaml_scalar(s: &str) -> String {
    let needs_quote = s.is_empty()
        || s.starts_with(' ')
        || s.ends_with(' ')
        || s.ends_with(':')
        || s.contains(": ")
        || s.chars().any(|c| {
            matches!(
                c,
                '#' | '{' | '}' | '[' | ']' | ',' | '&' | '*' | '!' | '|' | '>' | '\''
                    | '"' | '%' | '@' | '`'
            )
        });
    if needs_quote {
        format!("{:?}", s)
    } else {
        s.to_string()
    }
}

/// 生成 vortex 提供方的 YAML 行（含指定缩进）
fn vortex_provider_lines(config: &VortexGatewayConfig, indent: usize) -> Vec<String> {
    let pad = " ".repeat(indent);
    let mut lines = vec![
        format!("{pad}vortex:"),
        format!("{pad}  apiKeyEnv: VORTEX_API_KEY"),
        format!("{pad}  api: openai-completions"),
        format!("{pad}  baseURL: {}", yaml_scalar(&config.openai_base_url)),
        format!("{pad}  models:"),
    ];
    for model in &config.models {
        lines.push(format!("{pad}    - id: {}", yaml_scalar(&model.id)));
        let name = if model.name.is_empty() { &model.id } else { &model.name };
        lines.push(format!("{pad}      name: {}", yaml_scalar(name)));
        if let Some(ctx) = model.context_window {
            lines.push(format!("{pad}      contextWindow: {}", ctx));
        }
    }
    lines
}

/// 在 `cordis.patch.yml`（顶层 YAML 数组）中合并 vortex 提供方配置。
///
/// - 已有 `- id: llm-pi-ai` 条目且含 `providers.vortex`：整体替换该子块（幂等）
/// - 有 `llm-pi-ai` 条目但无 vortex：在 `providers:` 下插入
/// - 没有 `llm-pi-ai` 条目：追加完整条目
/// 其余条目与注释原样保留。
fn merge_cordis_patch(existing: &str, config: &VortexGatewayConfig) -> String {
    let mut lines: Vec<String> = existing.lines().map(|l| l.to_string()).collect();
    // 空文件 / 空数组占位：清掉 `[]`，避免产出非法 YAML
    lines.retain(|l| l.trim() != "[]");

    let entry_start = lines.iter().position(|l| is_llm_pi_ai_entry(l));
    let Some(start) = entry_start else {
        let mut block = vec![
            "- id: llm-pi-ai".to_string(),
            "  name: \"@deepseek-ai/dsh-llm-pi-ai\"".to_string(),
            "  config:".to_string(),
            "    providers:".to_string(),
        ];
        block.extend(vortex_provider_lines(config, 6));
        lines.extend(block);
        return lines.join("\n") + "\n";
    };

    // 条目范围：到下一个顶层序列项为止
    let mut end = start + 1;
    while end < lines.len() && !lines[end].starts_with("- ") {
        end += 1;
    }

    let providers_idx = (start..end).find(|&i| lines[i].trim_start().starts_with("providers:"));
    match providers_idx {
        Some(pidx) => {
            let p_indent = leading_spaces(&lines[pidx]);
            let vortex_idx = (pidx + 1..end).find(|&i| {
                lines[i].trim_start().starts_with("vortex:")
                    && leading_spaces(&lines[i]) > p_indent
            });
            if let Some(vidx) = vortex_idx {
                let v_indent = leading_spaces(&lines[vidx]);
                let mut vend = vidx + 1;
                while vend < end {
                    if !lines[vend].trim().is_empty() && leading_spaces(&lines[vend]) <= v_indent {
                        break;
                    }
                    vend += 1;
                }
                lines.splice(vidx..vend, vortex_provider_lines(config, v_indent));
            } else {
                let insert_at = pidx + 1;
                lines.splice(insert_at..insert_at, vortex_provider_lines(config, p_indent + 2));
            }
        }
        None => {
            let config_idx = (start..end).find(|&i| lines[i].trim_start().starts_with("config:"));
            let (insert_at, base_indent) = match config_idx {
                Some(ci) => (ci + 1, leading_spaces(&lines[ci]) + 2),
                None => (end, 2),
            };
            let mut block = Vec::new();
            if config_idx.is_none() {
                block.push(format!("{}config:", " ".repeat(base_indent)));
            }
            block.push(format!("{}providers:", " ".repeat(base_indent)));
            block.extend(vortex_provider_lines(config, base_indent + 2));
            lines.splice(insert_at..insert_at, block);
        }
    }

    lines.join("\n") + "\n"
}

/// DeepSeek Harness 适配器
pub struct DshAdapter;

impl DshAdapter {
    /// 创建新的适配器
    pub fn new() -> Self {
        Self
    }

    /// 获取 DSH 配置目录
    fn get_dsh_home(home: &Path) -> PathBuf {
        detect::resolve_agent_home("DSH_HOME", home, ".dsh")
    }

    /// 检查 Vortex 提供方是否已配置（支持新版 profile patch 与旧版 settings.yaml）
    fn check_vortex_configured(config_path: &Path) -> Result<bool, String> {
        if !config_path.exists() {
            return Ok(false);
        }

        let content = std::fs::read_to_string(config_path)
            .map_err(|e| format!("读取设置文件失败: {}", e))?;

        Ok(has_vortex_provider(&content))
    }

    /// 生成旧版 settings.yaml 的 Vortex 提供方配置
    fn generate_provider_config(config: &VortexGatewayConfig) -> String {
        let mut yaml = String::new();

        yaml.push_str("llm-pi-ai:\n");
        yaml.push_str("  providers:\n");
        for line in vortex_provider_lines(config, 4) {
            yaml.push_str(&line);
            yaml.push('\n');
        }

        yaml
    }

    /// 生成凭据配置
    fn generate_credentials_config(token: &str) -> String {
        format!(
            "version: 1\nrefs:\n  VORTEX_API_KEY: {}\n",
            token
        )
    }
}

impl AgentAdapter for DshAdapter {
    fn kind(&self) -> AgentKind {
        AgentKind::Dsh
    }

    fn detect(&self, ctx: &DetectContext) -> Result<DetectedAgent, String> {
        let home = &ctx.home;
        // 检测 dsh 可执行文件
        let install_path = detect::find_in_path("dsh");
        let installed = install_path.is_some();

        // 获取版本
        let version = install_path
            .as_ref()
            .and_then(|p| detect::get_version(p, &["--version"]));

        // 检查配置文件：新版 profile patch 优先，旧版 settings.yaml 兜底
        let dsh_home = Self::get_dsh_home(home);
        let existing: Vec<PathBuf> = config_files_for_detect(&dsh_home)
            .into_iter()
            .filter(|p| p.exists())
            .collect();
        let config_exists = !existing.is_empty();
        let config_path = existing.first().cloned();

        // 检查 Vortex 配置状态：任意一个配置文件已配置即视为已配置
        let vortex_status = if !config_exists {
            VortexConfigStatus::NotConfigured
        } else {
            let mut configured = false;
            let mut read_failed = false;
            for path in &existing {
                match Self::check_vortex_configured(path) {
                    Ok(true) => {
                        configured = true;
                        break;
                    }
                    Ok(false) => {}
                    Err(_) => read_failed = true,
                }
            }
            if configured {
                VortexConfigStatus::Configured
            } else if read_failed {
                VortexConfigStatus::Failed
            } else {
                VortexConfigStatus::NotConfigured
            }
        };

        Ok(DetectedAgent {
            kind: AgentKind::Dsh,
            installed,
            install_path,
            version,
            config_exists,
            config_path,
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
        let dsh_home = Self::get_dsh_home(home);
        let credentials_path = dsh_home.join(".credentials.yaml");

        let mut files_to_modify = Vec::new();
        let mut warnings = Vec::new();

        for path in apply_target_files(&dsh_home) {
            let (operation, summary) = if path.exists() {
                (FileOperation::Modify, "添加 Vortex 提供方配置".to_string())
            } else {
                (FileOperation::Create, "创建配置并添加 Vortex 提供方".to_string())
            };
            files_to_modify.push(FileChange {
                path,
                operation,
                summary,
            });
        }

        // 检查凭据文件
        if credentials_path.exists() {
            files_to_modify.push(FileChange {
                path: credentials_path.clone(),
                operation: FileOperation::Modify,
                summary: "添加 VORTEX_API_KEY 凭据引用".to_string(),
            });
        } else {
            files_to_modify.push(FileChange {
                path: credentials_path,
                operation: FileOperation::Create,
                summary: "创建凭据文件并添加 VORTEX_API_KEY".to_string(),
            });
        }

        let requires_restart = true; // DSH 需要重启才能加载新配置
        warnings.push("配置完成后需要重启 DeepSeek Harness 才能生效".to_string());

        Ok(ConfigPreview {
            agent: AgentKind::Dsh,
            files_to_modify,
            requires_restart,
            warnings,
        })
    }

    fn apply(
        &self,
        home: &Path,
        config: &VortexGatewayConfig,
        backup_dir: &Path,
    ) -> Result<ConfigResult, String> {
        let dsh_home = Self::get_dsh_home(home);
        let credentials_path = dsh_home.join(".credentials.yaml");
        let targets = apply_target_files(&dsh_home);

        // 确保 DSH 目录存在
        std::fs::create_dir_all(&dsh_home)
            .map_err(|e| format!("创建 DSH 目录失败: {}", e))?;

        // 创建备份管理器
        let backup_manager = BackupManager::new(backup_dir);

        // 准备要备份的文件
        let mut files_to_backup = Vec::new();
        for path in &targets {
            if path.exists() {
                files_to_backup.push((path.clone(), None));
            }
        }
        if credentials_path.exists() {
            files_to_backup.push((credentials_path.clone(), None));
        }

        // 创建备份
        let manifest = backup_manager.create_backup(AgentKind::Dsh, &files_to_backup)?;

        // 生成新的凭据内容（已存在则替换，避免重复 key）
        let credentials_config = Self::generate_credentials_config(&config.token);
        let credentials_content = if credentials_path.exists() {
            let existing = std::fs::read_to_string(&credentials_path)
                .map_err(|e| format!("读取现有凭据失败: {}", e))?;
            merge_credentials(&existing, &config.token)?
        } else {
            credentials_config
        };

        // 使用事务写入
        let mut tx = safe_write::WriteTransaction::new(backup_dir);
        for path in &targets {
            let is_legacy = path.file_name().and_then(|n| n.to_str()) == Some("settings.yaml");
            let content = if path.exists() {
                let existing = std::fs::read_to_string(path)
                    .map_err(|e| format!("读取现有设置失败: {}", e))?;
                if is_legacy {
                    merge_yaml_config(&existing, &Self::generate_provider_config(config))?
                } else {
                    merge_cordis_patch(&existing, config)
                }
            } else if is_legacy {
                Self::generate_provider_config(config)
            } else {
                merge_cordis_patch("", config)
            };
            tx.add_write(path.clone(), content.into_bytes());
        }
        tx.add_write(credentials_path, credentials_content.into_bytes());

        tx.commit()?;

        Ok(ConfigResult {
            agent: AgentKind::Dsh,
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

        // 验证备份完整性
        if !backup_manager.verify_backup(backup_id)? {
            return Err("备份文件不完整或已损坏".to_string());
        }

        // 恢复每个文件
        for file in &manifest.files {
            if file.existed {
                // 恢复原文件
                std::fs::copy(&file.backup_path, &file.original_path)
                    .map_err(|e| format!("恢复文件失败 {}: {}", file.original_path.display(), e))?;
            } else {
                // 删除新创建的文件
                if file.original_path.exists() {
                    std::fs::remove_file(&file.original_path)
                        .map_err(|e| format!("删除文件失败 {}: {}", file.original_path.display(), e))?;
                }
            }
        }

        Ok(RestoreResult {
            agent: AgentKind::Dsh,
            success: true,
            error: None,
        })
    }
}

/// 合并旧版 YAML 配置（简化版本）
fn merge_yaml_config(existing: &str, new_provider: &str) -> Result<String, String> {
    // 如果现有配置已包含 llm-pi-ai.providers，尝试合并
    if existing.contains("llm-pi-ai:") && existing.contains("providers:") {
        // 简化处理：在 providers 部分末尾添加新的提供方
        let mut result = existing.to_string();

        // 查找 providers 部分的结尾
        if let Some(pos) = result.find("providers:") {
            // 在 providers: 后面插入新配置
            let insert_pos = pos + "providers:".len();
            let new_part = &new_provider[new_provider.find("providers:").unwrap() + "providers:".len()..];
            result.insert_str(insert_pos, new_part);
            return Ok(result);
        }
    }

    // 如果没有找到现有配置，直接返回新配置
    Ok(new_provider.to_string())
}

/// 合并凭据配置（幂等：已有 VORTEX_API_KEY 时替换，不重复追加）
fn merge_credentials(existing: &str, token: &str) -> Result<String, String> {
    let mut lines: Vec<String> = existing.lines().map(|l| l.to_string()).collect();

    if let Some(idx) = lines
        .iter()
        .position(|l| l.trim_start().starts_with("VORTEX_API_KEY:"))
    {
        let indent: String = lines[idx].chars().take_while(|c| *c == ' ').collect();
        lines[idx] = format!("{}VORTEX_API_KEY: {}", indent, token);
        return Ok(lines.join("\n") + "\n");
    }

    if let Some(pos) = lines.iter().position(|l| l.trim_end() == "refs:") {
        lines.insert(pos + 1, format!("  VORTEX_API_KEY: {}", token));
        return Ok(lines.join("\n") + "\n");
    }

    // 否则创建新的凭据文件
    Ok(format!("version: 1\nrefs:\n  VORTEX_API_KEY: {}\n", token))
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
            vec![ModelInfo {
                id: "auto".to_string(),
                name: "auto".to_string(),
                provider: "vortex".to_string(),
                context_window: None,
            }],
            None,
            10169,
        )
    }

    const PATCH_SAMPLE: &str = r#"# patch layer
- id: ui-theme
  name: "@deepseek-ai/dsh-client-ui-theme"
  config:
    preference: system
- id: llm-pi-ai
  name: "@deepseek-ai/dsh-llm-pi-ai"
  config:
    providers:
      vortex:
        apiKeyEnv: VORTEX_API_KEY
        api: openai-completions
        baseURL: http://localhost:10168/v1
        models:
          - id: auto
            name: auto
- id: locale
  name: "@deepseek-ai/dsh-client-locale"
  config:
    preference: zh
"#;

    #[test]
    fn detects_vortex_in_profile_patch() {
        assert!(has_vortex_provider(PATCH_SAMPLE));
    }

    #[test]
    fn detects_vortex_in_legacy_settings_yaml() {
        let legacy = "llm-pi-ai:\n  providers:\n    vortex:\n      apiKeyEnv: VORTEX_API_KEY\n      baseURL: http://127.0.0.1:10168/v1\n";
        assert!(has_vortex_provider(legacy));
        assert!(!has_vortex_provider("llm-pi-ai:\n  providers:\n    zai:\n      baseURL: https://x\n"));
    }

    #[test]
    fn patch_without_vortex_is_not_configured() {
        let no_vortex = PATCH_SAMPLE.replace("vortex:", "zai:");
        assert!(!has_vortex_provider(&no_vortex));
    }

    #[test]
    fn merge_cordis_patch_replaces_existing_vortex_idempotently() {
        let cfg = test_config();
        let once = merge_cordis_patch(PATCH_SAMPLE, &cfg);
        let twice = merge_cordis_patch(&once, &cfg);
        assert_eq!(once, twice, "重复 apply 应幂等");
        assert!(once.contains("- id: ui-theme"));
        assert!(once.contains("- id: locale"));
        assert!(once.contains("baseURL: http://127.0.0.1:10168/v1"));
        assert!(!once.contains("/chat/completions"));
        // 只有一个 vortex 块
        assert_eq!(once.matches("vortex:").count(), 1);
    }

    #[test]
    fn merge_cordis_patch_appends_entry_when_missing() {
        let cfg = test_config();
        let merged = merge_cordis_patch("- id: ui-theme\n  config:\n    preference: system\n", &cfg);
        assert!(merged.contains("- id: llm-pi-ai"));
        assert!(merged.contains("      vortex:"));
        assert!(has_vortex_provider(&merged));
    }

    #[test]
    fn merge_cordis_patch_handles_empty_array() {
        let cfg = test_config();
        let merged = merge_cordis_patch("[]\n", &cfg);
        assert!(!merged.trim_start().starts_with("[]"));
        assert!(has_vortex_provider(&merged));
    }

    #[test]
    fn merge_credentials_replaces_existing_key() {
        let existing = "version: 1\nrefs:\n  VORTEX_API_KEY: old\n  ZAI_API_KEY: z\nrecords:\n  a: b\n";
        let merged = merge_credentials(existing, "new-token").unwrap();
        assert_eq!(merged.matches("VORTEX_API_KEY").count(), 1, "{merged}");
        assert!(merged.contains("  VORTEX_API_KEY: new-token"));
        assert!(merged.contains("  ZAI_API_KEY: z"));
        assert!(merged.contains("records:"));
    }

    #[test]
    fn detect_recognizes_new_profile_layout() {
        let dir = TempDir::new().unwrap();
        let home = dir.path();
        let profile = home.join(".dsh/profiles/desktop");
        std::fs::create_dir_all(&profile).unwrap();
        std::fs::write(profile.join("cordis.yml"), "[]\n").unwrap();
        std::fs::write(profile.join("cordis.patch.yml"), PATCH_SAMPLE).unwrap();

        let adapter = DshAdapter::new();
        let ctx = DetectContext::new(home.to_path_buf(), vec![]);
        let detected = adapter.detect(&ctx).unwrap();
        assert!(detected.config_exists);
        assert_eq!(detected.vortex_status, VortexConfigStatus::Configured);
        assert_eq!(
            detected.config_path.as_deref(),
            Some(profile.join("cordis.patch.yml").as_path())
        );
    }

    #[test]
    fn apply_writes_profile_patch_and_credentials() {
        let dir = TempDir::new().unwrap();
        let home = dir.path();
        let profile = home.join(".dsh/profiles/desktop");
        std::fs::create_dir_all(&profile).unwrap();
        std::fs::write(profile.join("cordis.yml"), "[]\n").unwrap();
        std::fs::write(profile.join("cordis.patch.yml"), "[]\n").unwrap();
        std::fs::write(
            home.join(".dsh/.credentials.yaml"),
            "version: 1\nrefs:\n  VORTEX_API_KEY: old\n",
        )
        .unwrap();

        let backup = home.join("backup");
        let adapter = DshAdapter::new();
        adapter.apply(home, &test_config(), &backup).unwrap();

        let patch = std::fs::read_to_string(profile.join("cordis.patch.yml")).unwrap();
        assert!(has_vortex_provider(&patch), "{patch}");
        let creds = std::fs::read_to_string(home.join(".dsh/.credentials.yaml")).unwrap();
        assert_eq!(creds.matches("VORTEX_API_KEY").count(), 1, "{creds}");
        assert!(creds.contains("VORTEX_API_KEY: test-token"));

        let ctx = DetectContext::new(home.to_path_buf(), vec![]);
        let detected = adapter.detect(&ctx).unwrap();
        assert_eq!(detected.vortex_status, VortexConfigStatus::Configured);
    }
}
