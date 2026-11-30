-- 020: provider_connections 新增 provider_enabled 列（提供方级启用开关）。
--
-- 背景：此前提供方只有「禁用」这一种全局状态（Providers.vue 的 toggleProviderState
-- 直接把名下所有连接 is_active 置 0），没有独立的「启用」开关；Subscriptions.vue
-- 的提供方开关更是没有后端实现（后端从未收到 providerEnabled 字段，刷新后回弹）。
--
-- 新增 provider_enabled 列后：
--   * 提供方级开关（GET/PUT /api/providers/{id}/state）持久化到该列；
--   * 连接级开关与提供方级开关解耦：提供方启用时连接可独立启停；
--   * 网关路由在解析连接前检查提供方开关，禁用时直接返回 403
--     （"provider disabled"），不进入连接级降级链；
--   * 列表接口按 provider_enabled = 1 过滤，禁用提供方不再出现在
--     订阅页/Providers 页的可用列表中。
--
-- 兼容性：DEFAULT 1 保证存量数据全部视为启用。sqlx 按已记录版本跳过已应用
-- 的迁移，正常情况下不会重复执行；若需手动重放，请先确认列不存在。
PRAGMA foreign_keys = OFF;

-- 新增列：提供方级启用开关（1=启用，0=禁用），默认启用
ALTER TABLE provider_connections ADD COLUMN provider_enabled INTEGER NOT NULL DEFAULT 1;

-- 存量数据兜底：确保所有行均为启用
UPDATE provider_connections SET provider_enabled = 1 WHERE provider_enabled IS NULL OR provider_enabled = 0;

PRAGMA foreign_keys = ON;
