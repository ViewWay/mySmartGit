# Branchline · Nimble 式界面重构 — 交接文档

> 2026-11-30 / 12-01 会话产出。用户给了三张 Nimble（macOS Git 客户端）截图，要求 Branchline
> 界面照此重做（主窗口 / 项目 / 设置）。用户已拍板「全默认」，**实现已在 worktree
> `.worktrees/nimble-redesign` 分支 `feature/nimble-ui` 完成**（三笔提交 20f2f0f / 1673dd1 /
> 21b6f73：tokens+Overlay、主窗口骨架+行式提交列表、变更页头部+九页设置窗口），
> 通过 tsc / vitest 581 / check:i18n / build。**剩余：项目窗口（另一会话的 ProjectsPage，
> 合并时接入）与 `tauri dev` 目验红绿灯**。详见仓库记忆 mysmartgit-nimble-redesign。

## 1. 交付物

| 文件 | 说明 |
|---|---|
| `原型/branchline-nimble-redesign.html` | 独立设计稿（双击可开，明暗随系统）。顶部「主窗口 / 项目 / 设置」三个页签；右下角设计选项面板仅在 ZCode 会话内可用，仓库副本里这几个开关不生效 |
| `~/.zcode/v2/visualizations/db3a8bdd4879a22d690d9b1b569fae5cf1b997ac7fad9abefda068dafa9a4ec8/branchline-nimble-redesign.html` | 会话内交互稿（同源文件，含宿主设计面板接线） |
| 本文档 | 规格、映射、切分、坑、手动步骤 |

## 2. 从截图量取的规格（Nimble 实测，px）

- **色板（暗色）**：内容区 `#1e1e1e`；侧栏 `#252626`；标题栏 `#262626`；胶囊按钮 `#3a3a3a`（hover `#4e4e4e`）；列表 hover `#262626`；选中行 `#313131`；当前分支行 `#3b3c3c`（项目窗口当前行 `#181818`）；强调蓝 `#005dff`；正文 `#fff`；次级 `#bebebf`；三级 `#a3a3a3`；红绿灯 `#f35b4f / #fdbe00 / #28bf00`；工具执行中胶囊琥珀 `#c98a0a`
- **提交行**：行高 30；泳道线宽 2、车道间距 16、首车道 x≈25；分支标签胶囊高 19、圆角 5、**实底白字**（灰标签用深字）；消息与胶囊间距 4
- **布局**：侧栏 232（分支为平铺列表：本地 `git-branch`、仅远程 `cloud`，当前行灰底加粗 + ✓）；标题栏高 50，红绿灯内嵌左端；右侧三组胶囊：`[拉取计数][⇩]`（=拉取）、`[新建分支][贮藏]`、`[获取][拉取][推送]`；仓库徽标 BIT + 名称/分支在标题栏中左，点击弹最近仓库菜单（尾部「所有项目… ⌘P」分隔线）
- **浮层**：搜索浮层 = 顶部大输入（esc 徽标）+ 分组结果（命令/分支/提交，选中行蓝底）；「显示」浮层 = 显示列开关 + 时间范围分段 + 整理历史/撤回上次提交；提交右键菜单带 hash 标题行，破坏项红色
- **底部状态条**：有未提交更改时，提交列表底部居中浮胶囊「N 个文件有未提交更改｜全部暂存｜全部丢弃｜提交…」（蓝底主按钮）；打开工具页/Diff 时隐藏
- **项目窗口**：左侧 204（最近 / 文件夹 / 已固定），行高 36、点线分隔（hover 行隐藏线）；右上列表/网格分段控 + 搜索；列表行 = 徽标块 + 名称 + 灰底计数胶囊 + 悬停出现固定/打开按钮；网格卡 128min 列
- **设置窗口**：左 200 图标+文字（选中蓝底白字）；右上返回/前进胶囊 + 页标题；内容 = 分组卡片（`#1e1e1e` 圆角 12，行 min-h 46 分线）；集成页 = GitHub/GitLab 手风琴卡
- **Diff 视图**：顶栏返回胶囊 + 等宽路径 + ±统计 + 并排/统一分段控；正文两列行号槽（34px），hunk 头蓝灰底无行号

## 3. 映射到 Branchline（功能不删，入口重排）

- 移除 46px 图标活动栏 `.activity-rail`（App.tsx:1580-1592）→ 工具入口二选一：**A 侧栏底部「工具」分组（默认）** / B 保留图标栏。未收进一级的工具（合并队列、整理历史、Stash、远程、标签、结构、LFS、Gitflow、凭据、托管、终端、命令日志）进「更多」浮层
- 侧栏 `BranchTree` 分组树 → 平铺分支列表；结构树/贮藏/标签组降为次级（进「更多」或保留在工具组）
- 顶栏 `.toolbar-actions`（App.tsx:1594-1602）→ 三组胶囊；父/根仓库 chip 保留在标题栏左侧徽标旁
- `CommitList`（App.tsx:389-602）表格式列 → 无表头行式：泳道 SVG + 分支胶囊 + 消息 + 右对齐时间；Hash/提交人改为「显示」浮层开关；时间过滤/列配置收进「显示」浮层
- 提交详情 `CommitDetails` 保留（右侧 340，头部 hash + 复制 + 关闭）；details tabs（差异文件/文件树）保留
- `StagingPage` → 设计稿「变更」工具页（左文件勾选列表 + 右提交说明 + AI 按钮 + ⌘↵）
- `RepositoryManagerPage` → 「项目」窗口；`RepositoryQuickSwitcher` → ⌘P 搜索浮层（命令/分支/提交/项目四组）
- `PreferencesDialog` → 「设置」窗口（外观/行为/快捷键/Git 配置/集成/诊断/更新/反馈/关于；集成=GitHub/GitLab 手风琴）
- **Tauri 标题栏**：`apps/desktop/tauri.conf.json` windows[0] 增 `"titleBarStyle": "Overlay"`、`"hiddenTitle": true`；红绿灯落侧栏（收起时落标题栏），CSS 需避让红绿灯区（约 78px）
- 菜单桥接 `menuBridge` 的 `selectView` 17 值联合与快捷键全部不动，只改渲染层

## 4. 待拍板选项（设计稿右下角面板可实时预览；括号内为默认）

1. 工具入口：**侧栏「工具」分组**（图标活动栏）
2. 工具栏：**仅图标**（图标+文字）
3. 提交行高：**30px**（26–36）
4. 侧栏宽度：**232px**（208–272）
5. 分支标签：**实底**（浅底）

回复「全默认」或逐项给值即可。

## 5. 实施切分（建议提交粒度）

1. `tokens.css` 增 Nimble 色板变量 + `tauri.conf.json` 窗口 overlay
2. 主窗口骨架：侧栏（分支列表 + 工具组）+ 标题栏三组胶囊 + 底部未提交浮条
3. `CommitList` 行式改造 + 泳道 SVG 重画（语义沿用 `commitGraphLayout`，父先子后分配车道）+「显示」浮层
4. 提交详情头部重排 + Diff 顶栏/双行号槽 + 「变更」页
5. 「项目」窗口 + ⌘P 搜索浮层
6. 「设置」窗口（偏好设置迁移 + 集成手风琴）
7. i18n（zh/en 同步新增键，`check:i18n` 0/0 基线）+ 快捷键/菜单回归

## 6. 坑（沿用仓库既有记忆）

- `apps/desktop/src/lib.rs` **绝不能单独跑 rustfmt**（会递归刷全 crate）；GateGuard/Mimosa 钩子拦截时的应对见记忆 `mysmartgit-rustfmt-crib`
- 图标库差异：设计稿沙箱的 lucide **没有 `Github`**（用 `git-pull-request` 代替）；前端 `lucide-react` 有，实现时无此限制
- 双主题：设计稿一份变量用 `light-dark()`；实现走 `tokens.css` 的 `.theme-light` 双份
- 验证基线：`pnpm typecheck` / `pnpm check:i18n` / `cd apps/frontend && npx vitest run` / `pnpm build`
- 设计稿自检方法（可复用）：`~/.npm-global/lib/node_modules/agent-browser` 无头浏览器 + `set media dark|light` + `screenshot`，覆盖 420/640/820/1000/1280 五档宽度与交互态

## 7. 手动步骤（需要用户做）

1. 打开 `原型/branchline-nimble-redesign.html` 审阅；对第 4 节 5 个选项给值（或「全默认」）
2. 在任一会话说「按 原型/branchline-nimble-redesign-交接文档.md 实施」即可动工；按第 5 节分阶段提交，每阶段跑第 6 节验证
3. 红绿灯 overlay 效果需 `pnpm --filter @branchline/desktop exec tauri dev` 目验（浏览器里看不到）
4. 发版仍走既有流程（签名私钥只在 GitHub Actions，本地构建 .sig 必失败属预期）

## 8. 状态速记

- 设计稿文件已含全部修正：窄宽自动收侧栏（<700px）、项目窗口窄宽单列、搜索浮层聚焦环在浮层上、Diff 双行号槽、仓库切换菜单去重、行内操作悬停显现
- 用户已确认：无风险，继续；后续步骤手动；要交接文档；开发可以继续（待选项拍板）
