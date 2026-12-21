# 页面审计：原版仪表盘 vs omniroute-rust

参考：`diegosouzapw/OmniRoute` v3.8.x（导航源头
`src/shared/constants/sidebarVisibility/sections.ts`，约 93 个条目、10 个
section）。内嵌 SPA（`src/server/dashboard_assets/`）**并不**镜像该导航：
它是精简的网关侧边栏，共 **24 个条目**（23 个可见——Radar 已注册但标记
未实现而隐藏；Docs/Issues/Changelog 为外链），对应 **38 个已注册页面**。
没有占位页：未移植的原版模块没有页面，路由直接 not-found。
English: [../PAGES.md](../PAGES.md)。

旧版审计曾声称 76 个页面（34 个真实数据页 + 42 个诚实占位页）与原版
侧边栏 1:1 对齐；那描述的是已放弃的 IA，不是实际发布的仪表盘，
2026-12-21 已按实际注册的 `PAGES.*` / `registerPage` 清单更正。

## 已注册页面（38）

`home` · `endpoints` · `apikeys`（API Manager）· `providers` ·
`proxies` · `combos` / `combostudio` · `compression` ·
`quota` / `limits` / `quotashare` · `freetiers`（Free Tier Catalog）·
`usage` · `combohealth` / `utilization` / `cachehealth` /
`compressionstats` / `providerstats`（Usage 下的分析分区）·
`logs` / `logexport` · `audit` · `routingtrace`（Radar，隐藏）·
`health` / `runtime` / `resilience` · `playground` / `translator` ·
`batch` / `batchfiles` · `settings` / `sidebarsettings` / `appearance` ·
`security` · `storage` / `backup`（备份与恢复）· `embeddedservices` ·
`clicode`（Endpoints 的标签页）· `notfound`。

旧的原版风格路径在有对应页时别名到规范页（如
`/dashboard/context/caveman` → Compression、
`/dashboard/costs/quota-share` → Quota、`/dashboard/translator` →
Playground）；别名表为 `app.js` 的 `PATH_ALIAS`。

## 无 Rust 页面的原版模块

以下模块未移植且**没有页面**（不是占位页）：agent 舰队 / cloud agents /
conductor / orchestration、gamification / 排行榜 / tokens、MCP/A2A/插件/
技能运行时及其审计页、webhooks 编辑与投递、成本核算 / 定价 / 预算页、
media-provider 流水线、memory、chaos 模式、search/evals 分析、免费
provider 排名、discovery 扫描、API-endpoints OpenAPI 控制台、system
proxy（mitm）及其日志、console/timeline 日志、conversations，以及额外
设置标签（AI、modality bridge、routing、advanced、access tokens、
feature flags、cache）。只读 MCP 本身以 API 形式存在（`POST /mcp`，
6 个工具），无仪表盘页面；webhook 投递完全不存在。

语言包只提供 `en` 与 `zh-CN` 两套，见 README_zh。
