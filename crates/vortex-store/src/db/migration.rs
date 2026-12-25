//! 简单数据库迁移系统。
//!
//! 通过 `_vortex_migrations` 表跟踪已应用的迁移版本。启动时依次检查每个迁移脚本，
//! 若尚未应用则执行 SQL 并记录版本号，保证数据库 schema 始终处于最新状态。

use rusqlite::{Connection, params};
use crate::error::Result;

/// 迁移脚本列表：(版本号, SQL 内容)。
/// SQL 通过 `include_str!` 在编译期嵌入，无需运行时读取文件。
const MIGRATIONS: &[(&str, &str)] = &[
    ("001", include_str!("migrations/001_initial.sql")),
    ("002", include_str!("migrations/002_free_token_sites.sql")),
    ("003", include_str!("migrations/003_free_token_web_only.sql")),
    ("004", include_str!("migrations/004_provider_latency.sql")),
    ("005", include_str!("migrations/005_usage_index.sql")),
    ("006", include_str!("migrations/006_model_aliases.sql")),
    ("007", include_str!("migrations/007_model_alias_source.sql")),
    ("008", include_str!("migrations/008_usage_estimated.sql")),
    ("009", include_str!("migrations/009_rate_limits.sql")),
    ("010", include_str!("migrations/010_model_catalog.sql")),
    ("011", include_str!("migrations/011_routing_profiles.sql")),
    ("012", include_str!("migrations/012_tos_review.sql")),
    ("013", include_str!("migrations/013_saved_tokens.sql")),
    ("014", include_str!("migrations/014_compressed_content.sql")),
    ("015", include_str!("migrations/015_key_permissions.sql")),
    ("016", include_str!("migrations/016_usage_agent.sql")),
    ("017", include_str!("migrations/017_clear_catalog_seed.sql")),
    ("018", include_str!("migrations/018_model_alias_sort_order.sql")),
    ("019", include_str!("migrations/019_qianwen_site_url.sql")),
    ("020", include_str!("migrations/020_provider_enabled.sql")),
    ("021", include_str!("migrations/021_usage_daily.sql")),
];

/// 执行数据库迁移。
///
/// 首先确保 `_vortex_migrations` 跟踪表存在，然后遍历所有迁移脚本：
/// 对于尚未记录的版本，执行其 SQL 并在跟踪表中插入记录。
///
/// # 参数
/// - `conn`：SQLite 数据库连接引用
///
/// # 返回
/// 成功返回 `Ok(())`，失败返回对应的错误
pub fn run_migrations(conn: &Connection) -> Result<()> {
    // 创建迁移跟踪表（若不存在）
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS _vortex_migrations (
            version TEXT PRIMARY KEY,
            name TEXT NOT NULL,
            applied_at TEXT NOT NULL DEFAULT (datetime('now'))
        );"
    )?;

    // 依次检查并应用每个迁移
    for (version, sql) in MIGRATIONS {
        // 查询该版本是否已应用
        let exists: bool = conn.query_row(
            "SELECT COUNT(*) > 0 FROM _vortex_migrations WHERE version = ?1",
            params![version],
            |row| row.get(0),
        )?;

        if !exists {
            // 执行迁移 SQL
            conn.execute_batch(sql)?;
            // 记录已应用的版本
            conn.execute(
                "INSERT INTO _vortex_migrations (version, name) VALUES (?1, ?2)",
                params![version, format!("migration_{}", version)],
            )?;
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 回归防护：migrations 目录下的每个 .sql 文件都必须注册到 MIGRATIONS，
    /// 否则老用户升级后不会执行新增的建表/加列，导致日志与统计查询失败。
    #[test]
    fn all_migration_files_are_registered() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/db/migrations");
        let mut files: Vec<String> = std::fs::read_dir(&dir)
            .expect("读取 migrations 目录失败")
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().to_string())
            .filter(|n| n.ends_with(".sql"))
            .collect();
        files.sort();

        let registered: Vec<&str> = MIGRATIONS.iter().map(|(v, _)| *v).collect();
        for file in &files {
            // 文件名约定：{版本号}_{名称}.sql，如 013_saved_tokens.sql → 版本号 013
            let stem = file.trim_end_matches(".sql");
            let version = stem.split('_').next().unwrap_or(stem);
            assert!(
                registered.contains(&version),
                "迁移文件 {file} 未注册到 MIGRATIONS，老用户升级后将缺少对应 schema"
            );
        }
        assert_eq!(files.len(), registered.len(), "MIGRATIONS 中存在指向不存在文件的注册项");
    }

    /// 迁移幂等性：对同一个内存库重复执行不报错、版本记录不重复。
    #[test]
    fn run_migrations_is_idempotent() {
        let conn = Connection::open_in_memory().unwrap();
        run_migrations(&conn).unwrap();
        run_migrations(&conn).unwrap();
        let count: i64 = conn
            .query_row("SELECT COUNT(*) FROM _vortex_migrations", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count as usize, MIGRATIONS.len());
    }
}
