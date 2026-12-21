# workMemo（备忘录）系统设计文档

> 版本：v0.6（MVP，Tauri 桌面版 + AI；新增 3.5 项目/人员 + AI 追问、3.6 Agent 对话面板；第 5 步飞书/禅道同步）　　日期：2026-12-15　　状态：主要决策已确认，第 5 步 Q7~Q12、3.5/3.6 的 Q13~Q16 均已定

## 1. 项目概述

| 项目 | 说明 |
| --- | --- |
| 英文名 / 中文名 | workMemo / 备忘录 |
| 形态 | Windows 桌面应用（Tauri 2） |
| 定位 | 记录日常工作事项和需求的轻量备忘工具，可借助 AI 快速录入、整理需求、生成工作总结 |
| 目标用户 | 小型软件团队中的个人；团队日常使用飞书沟通、禅道管理项目 |
| 与现有工具的关系 | 禅道管正式的项目/需求/Bug，飞书管沟通；workMemo 管“还没进禅道、或不值得进禅道”的零散事项和口头需求 |

## 2. 设计假设

1. 只做 Windows 桌面应用（Win11 自带 WebView2），仅个人使用，不做代码签名。
2. 单用户，数据只存本机，无登录、无多端同步；团队共用放到“后续可扩展”。
3. 数据量小（预计万条以内），本地 SQLite 足够。
4. 首版（步骤 1~4）不含飞书/禅道集成；第 5 步做与飞书多维表格、禅道（我的任务/Bug）的双向同步，见第 13 节。
5. 不做附件，内容只支持纯文本。
6. AI 为可选增强：未配置或调用失败时，备忘核心功能照常可用。
7. 关闭窗口 = 最小化到托盘，应用常驻后台；退出走托盘菜单。
8. 截止时间精确到“日”（`YYYY-MM-DD`）。
9. 删除为物理删除（二次确认），不做回收站。
10. 默认模型为 DeepSeek；发给 AI 的内容不做脱敏。
11. 首版不做应用内导出按钮，备份靠手动复制 db 文件。
12. 添加时尽量少填：全局只有标题必填，截止时间可空；列表页顶部一句话回车即入库，其余字段由 AI 事后补全（A1）。

## 3. 核心概念与数据模型

### 3.1 核心概念

- **备忘条目（memo）**：核心实体，分两种类型：
  - **工作事项（task）**：自己要做的事，例如“周五前整理资料清单”。
  - **需求（requirement）**：别人提出的需求，需记录来源，例如“销售张三提：导出报表加一列”。
- **标签（tag）**：自由文本，MVP 以逗号分隔字符串存储，不单独建表。
- **项目（project）/ 人员（person）**（3.5 起）：手动维护的清单，各自一张表，memo 用外键 `project_id` / `person_id` 引用（改名只改清单一处）。可“停用”：停用后不出现在下拉与 AI 候选中，但老条目仍显示其名称。人员可填别名（如“老张”→张三），供 AI 匹配。
- **AI 追问（ai_questions）**（3.5 起）：A1 拿不准的字段留空，把问题挂在条目上，用户点选回答。
- **设置（setting）**：key/value 形式，存 AI 配置等。

### 3.2 状态流转

```
            ┌──────────► 已完成 (done)
            │
待处理 (todo) ──► 进行中 (doing) ──┤
   │                               │
   └───────────────────────────────┴──► 已搁置 (shelved)
```

- 待处理 → 进行中 / 已搁置；进行中 → 已完成 / 已搁置
- 已完成、已搁置 可重新打开为“待处理”（防止误操作）
- MVP 不在 Rust 端强校验流转规则，界面下拉框按上述规则给出可选项即可。

### 3.3 字段定义（memo 表）

| 字段 | 列名 | 类型 | 必填 | 说明 |
| --- | --- | --- | --- | --- |
| 主键 | id | INTEGER | 是 | 自增 |
| 标题 | title | TEXT | 是 | 1~200 字 |
| 内容 | content | TEXT | 否 | 详细描述，按 Markdown 展示 |
| 类型 | type | TEXT | 是 | `task` / `requirement`，未传时默认 `task` |
| 状态 | status | TEXT | 是 | `todo` / `doing` / `done` / `shelved`，默认 `todo` |
| 优先级 | priority | TEXT | 是 | `high` / `medium` / `low`，默认 `medium` |
| 来源-提出人 | ~~source_person~~ → person_id | INTEGER | 否 | 3.5 起改为外键 → `person.id`，空 = 未填；迁移后删除旧列 `source_person`。查询时 LEFT JOIN 返回只读的 `person_name` |
| 项目 | project_id | INTEGER | 否 | 3.5 新增，外键 → `project.id`，默认空；查询时返回只读的 `project_name` |
| AI 待确认问题 | ai_questions | TEXT | 否 | 3.5 新增，JSON 数组（见 5.2 A1），无问题时为 NULL |
| 来源-渠道 | source_channel | TEXT | 否 | 如“飞书”“会议”“禅道”“口头” |
| 截止时间 | due_date | TEXT | 否 | `YYYY-MM-DD` |
| 标签 | tags | TEXT | 否 | 逗号分隔，如 `项目A,客户甲` |
| 创建时间 | created_at | TEXT | 是 | ISO 8601，插入时自动生成 |
| 更新时间 | updated_at | TEXT | 是 | ISO 8601，更新时由 Rust 端写入 |
| 完成时间 | completed_at | TEXT | 否 | ISO 8601；状态改为 `done` 时写入当前时间，从 `done` 改为其他状态时清空 |
| 数据来源 | source | TEXT | 是 | 第 5 步新增。`local`（默认）/ `feishu` / `zentao` |
| 外部类型 | external_type | TEXT | 否 | `task` / `bug`（禅道）/ `record`（飞书） |
| 外部 ID | external_id | TEXT | 否 | 禅道为任务/Bug ID；飞书为 `app_token/table_id/record_id` |
| 外部链接 | external_url | TEXT | 否 | 列表中可点击打开 |
| 同步时间 | synced_at | TEXT | 否 | 最近一次从远端成功拉取的时间 |
| 同步异常 | sync_error | TEXT | 否 | 空 = 正常；`来源已移除` 或回写失败原因，列表显示 ⚠ |
| 待回写 | pending_writeback | TEXT | 否 | 回写失败待重试的动作，如 `{"consumed":2}`；成功后清空 |
| 备注 | local_note | TEXT | 否 | 所有条目都有的备注，按 Markdown 展示；同步条目的备注只存本地，同步不覆盖 |
| Claude 会话 | claude_session_id | TEXT | 否 | §15 新增：关联的 Claude Code 会话 id（一个任务一个，可换），空 = 未关联 |
| 任务目录 | work_dir | TEXT | 否 | §15 新增：所关联会话的 cwd，或“新开会话”时所选目录；AI 预填工时据此跑 `git log` |
| 归档时间 | archived_at | TEXT | 否 | §18 新增：非空 = 已归档（不是新状态）；只有 `done` / `shelved` 能归档，任何途径改回 `todo` / `doing` 时由 db 层清空 |
| 手动顺序 | sort_key | REAL | 否 | §18 新增：组内拖动排序，升序、空值排后；新建（含同步新增）= 当前最小值 − 1 |

project / person 表（3.5 新增）：

| 字段 | 列名 | 类型 | 说明 |
| --- | --- | --- | --- |
| 主键 | id | INTEGER | 自增 |
| 名称 | name | TEXT | 必填，去首尾空格，`UNIQUE`（含已停用的，避免重名） |
| 别名 | aliases | TEXT | 仅 person，逗号分隔，默认空；只用于 AI 匹配和关键字搜索 |
| 启用 | active | INTEGER | 1 = 启用（默认）/ 0 = 停用 |
| 创建时间 | created_at | TEXT | ISO 8601 |

**停用 / 删除规则**（最简）：被任何 memo 引用（引用数 > 0）的条目**只能停用、不能删除**，删除按钮置灰并提示“已被 N 条备忘使用，只能停用”；引用数为 0 才可物理删除。由 Rust 端删除前 `COUNT(*)` 校验，另开 `PRAGMA foreign_keys = ON` 兜底。不做“合并两条”，重名时改名被拒绝（见 Q14）。

数据文件位置：Tauri 的 `app_data_dir()/workmemo.db`（即 `%APPDATA%\<应用标识>\workmemo.db`）。

备注图片（`attach.rs`）：存在同目录的 `attachments/<条目 id>/<uuid>.<扩展名>`，备注正文里写 `![image](att:<文件名>)`，不改表结构。新建条目还没有 id 时先放 `attachments/_tmp/`，新建成功后把备注引用的文件移入 `<id>/`（文件名不变）；`_tmp` 在启动时清空。删除条目（GUI、MCP、助手）连同其附件目录一起删；在弹窗里保存备注时删掉本条目目录下不再引用的图片。

备份：复制 `workmemo.db` **和** `attachments` 目录；只复制数据库会丢失备注里的图片。

### 3.4 建表语句（SQLite）

```sql
CREATE TABLE IF NOT EXISTS memo (
  id             INTEGER PRIMARY KEY AUTOINCREMENT,
  title          TEXT    NOT NULL,
  content        TEXT    NOT NULL DEFAULT '',
  type           TEXT    NOT NULL CHECK (type IN ('task', 'requirement')),
  status         TEXT    NOT NULL DEFAULT 'todo'
                         CHECK (status IN ('todo', 'doing', 'done', 'shelved')),
  priority       TEXT    NOT NULL DEFAULT 'medium'
                         CHECK (priority IN ('high', 'medium', 'low')),
  source_person  TEXT    NOT NULL DEFAULT '',
  source_channel TEXT    NOT NULL DEFAULT '',
  due_date       TEXT,
  tags           TEXT    NOT NULL DEFAULT '',
  created_at     TEXT    NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%S', 'now', 'localtime')),
  updated_at     TEXT    NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%S', 'now', 'localtime')),
  completed_at   TEXT
);
CREATE INDEX IF NOT EXISTS idx_memo_status   ON memo(status);
CREATE INDEX IF NOT EXISTS idx_memo_type     ON memo(type);
CREATE INDEX IF NOT EXISTS idx_memo_due_date ON memo(due_date);

CREATE TABLE IF NOT EXISTS setting (
  key   TEXT PRIMARY KEY,   -- 如 ai_base_url / ai_api_key / ai_model
  value TEXT NOT NULL DEFAULT ''
);

-- 迁移机制：启动时先执行上面的建表语句，再读 PRAGMA user_version，按版本号依次执行未执行过的迁移，
-- 每个迁移在一个事务内完成并写入新版本号。当前代码（步骤 1~3）只建表、未用 user_version（= 0）。

-- 3.5 迁移：user_version 0 → 1（项目/人员清单 + AI 追问）
CREATE TABLE IF NOT EXISTS project (
  id         INTEGER PRIMARY KEY AUTOINCREMENT,
  name       TEXT    NOT NULL UNIQUE,
  active     INTEGER NOT NULL DEFAULT 1,
  created_at TEXT    NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%S', 'now', 'localtime'))
);
CREATE TABLE IF NOT EXISTS person (
  id         INTEGER PRIMARY KEY AUTOINCREMENT,
  name       TEXT    NOT NULL UNIQUE,
  aliases    TEXT    NOT NULL DEFAULT '',
  active     INTEGER NOT NULL DEFAULT 1,
  created_at TEXT    NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%S', 'now', 'localtime'))
);
ALTER TABLE memo ADD COLUMN project_id   INTEGER REFERENCES project(id);
ALTER TABLE memo ADD COLUMN person_id    INTEGER REFERENCES person(id);
ALTER TABLE memo ADD COLUMN ai_questions TEXT;
-- 已有提出人去重导入人员清单并回填外键，然后删除旧列（rusqlite 0.44 bundled 的 SQLite ≥ 3.35，支持 DROP COLUMN）
INSERT OR IGNORE INTO person (name)
  SELECT DISTINCT trim(source_person) FROM memo WHERE trim(source_person) <> '';
UPDATE memo SET person_id = (SELECT id FROM person WHERE name = trim(memo.source_person))
  WHERE trim(source_person) <> '';
ALTER TABLE memo DROP COLUMN source_person;
CREATE INDEX IF NOT EXISTS idx_memo_project ON memo(project_id);
CREATE INDEX IF NOT EXISTS idx_memo_person  ON memo(person_id);
PRAGMA user_version = 1;

-- 第 5 步迁移：user_version 1 → 2（SQLite 不能 ALTER 加 UNIQUE，故用唯一索引）
ALTER TABLE memo ADD COLUMN source TEXT NOT NULL DEFAULT 'local'
  CHECK (source IN ('local', 'feishu', 'zentao'));
ALTER TABLE memo ADD COLUMN external_type     TEXT CHECK (external_type IN ('task', 'bug', 'record'));
ALTER TABLE memo ADD COLUMN external_id       TEXT;
ALTER TABLE memo ADD COLUMN external_url      TEXT;
ALTER TABLE memo ADD COLUMN synced_at         TEXT;
ALTER TABLE memo ADD COLUMN sync_error        TEXT NOT NULL DEFAULT '';
ALTER TABLE memo ADD COLUMN pending_writeback TEXT;
ALTER TABLE memo ADD COLUMN local_note        TEXT NOT NULL DEFAULT '';
ALTER TABLE memo ADD COLUMN project_remote    INTEGER NOT NULL DEFAULT 0;  -- 实现时新增：项目取自远端（弹窗只读，13.3）
CREATE UNIQUE INDEX IF NOT EXISTS uq_memo_external ON memo(source, external_type, external_id);
PRAGMA user_version = 2;

-- §15 迁移：user_version 2 → 3（Claude 会话联动；两列均可空，旧数据不变）
ALTER TABLE memo ADD COLUMN claude_session_id TEXT;
ALTER TABLE memo ADD COLUMN work_dir          TEXT;
PRAGMA user_version = 3;

-- §18 迁移：user_version 3 → 4（归档与拖动排序；两列均可空，旧数据不变）
ALTER TABLE memo ADD COLUMN archived_at TEXT;
ALTER TABLE memo ADD COLUMN sort_key    REAL;
CREATE INDEX IF NOT EXISTS idx_memo_archived ON memo(archived_at);
CREATE INDEX IF NOT EXISTS idx_memo_sort_key ON memo(sort_key);
PRAGMA user_version = 4;
```

## 4. MVP 功能清单

| 编号 | 功能 | 说明 |
| --- | --- | --- |
| F1 | 新建条目 | ① 列表页顶部快速录入：输入一句话回车即保存（标题 = 该句，其余取默认值）；② “+ 新建”弹窗详细填写。仅标题必填 |
| F2 | 查看列表 | 两种视图：时间线（默认，按截止日期分组）/ 看板（按状态分 4 列，拖动卡片改状态）；默认显示全部状态，见 10.1 |
| F3 | 编辑条目 | 弹窗修改任意字段，含切换状态 |
| F4 | 删除条目 | 编辑弹窗内“删除”按钮，二次确认后物理删除 |
| F5 | 筛选 | 左侧导航（全部/今日到期；3.5 起加“待确认”；0.1.3 之后去掉“已完成”，查看已完成用筛选行状态；类型只在筛选行选）+ 筛选行，按类型、状态（默认“全部”）、项目（3.5）、标签、来源、截止日期范围筛选，可组合；导航是预设：点击即把筛选行的类型/状态设为对应值（今日到期 = 截止 ≤ 今天的未完成）；筛选行状态为“已完成”时时间线的已完成组不限近 7 天，筛选行状态改得与导航矛盾时导航回到“全部” |
| F6 | 关键字搜索 | 对标题、内容、提出人姓名（3.5 起含别名）做 `LIKE` 模糊匹配 |
| F7 | 到期标红 | 未完成且截止日期 ≤ 今天整行标红；明天到期标橙 |
| F8 | 到期系统通知 | 启动时及之后每天上午 9 点各检查一次，有逾期/今天到期的未完成条目时用 tauri-plugin-notification 弹 Windows 通知 |
| F9 | 系统托盘 | Tauri 2 `tray-icon` 特性；关闭窗口隐藏到托盘；托盘菜单“显示主窗口”“退出”，左键单击托盘图标也显示主窗口 |
| A0 | AI 设置 | 设置页配置 base_url / api_key / model，“测试连接” |
| P1 | 项目/人员清单（3.5） | 设置抽屉内维护两个清单（新增、改名、停用；人员可填别名）；弹窗中项目、提出人为可搜索下拉，输入清单外名称提示“加入清单？”；筛选行加“项目”，时间线行与看板卡片显示项目小标 |
| A1 | 一句话补全 | 快速录入保存后，后台用 AI 解析原句，补全类型/优先级/截止/标签/来源/项目（项目、提出人只从启用清单中选）、精简标题；完成后提示“已识别，点此修改” |
| A5 | AI 追问（3.5） | A1 拿不准的字段（项目歧义、提出人不在清单或匹配多个、相对日期不明、类型不明）留空并生成问题挂在条目上，显示“❓ 待确认 N”，点选项一键回答或忽略；左侧导航“待确认 N”（为 0 时隐藏） |
| A6 | Agent 对话面板（3.6） | 顶栏按钮或 `Ctrl J` 打开右侧对话面板，自然语言查询/修改备忘；AI 通过工具调用读数据，**所有写操作先出“待确认操作”卡片，点“确认执行”才执行** |
| A2 | 需求整理 | 编辑弹窗内将内容改写为标准需求格式，预览后确认替换 |
| A3 | 工作总结 | 按日/周汇总，生成 Markdown 日报/周报，一键复制 |
| A4 | 自然语言查询 | 问题 → JSON 筛选条件 → 复用列表筛选 |
| S0 | 同步设置（第 5 步） | 设置页配置飞书、禅道连接与自动同步间隔，各有“测试连接” |
| S1 | 拉取同步（第 5 步） | 手动“同步”按钮（无启动/定时同步），拉取结果预览、勾选确认后才写入；拉取飞书多维表格中负责人是我的记录、禅道指派给我且未关闭的任务/Bug |
| S2 | 完成回写（第 5 步） | 同步条目在本地标为已完成时自动回写：禅道任务“完成”（弹窗填消耗工时，默认 0；禅道拒绝时提示补填并重试）、禅道 Bug“解决”（fixed）、飞书状态字段改为“完成值” |
| A7 | 同步条目类型判定（第 5 步，Q12） | 同步新建的条目由 AI 一次批量判定为工作事项或需求；只判定新建的、不覆盖用户改过的；AI 未配置/失败/拿不准时为工作事项，见 13.3 |

不在 MVP 内：登录、导入导出、回收站、操作日志、统计报表、自动更新。

## 5. AI 能力

### 5.1 模型接入

- 协议：OpenAI 兼容 `POST {base_url}/chat/completions`，可配置 `base_url`、`api_key`、`model`。
- 预置示例（设置页下拉一键填入 base_url 与默认模型，可再手改）：

| 厂商 | base_url | 默认模型 | 可选更强模型 | json_object |
| --- | --- | --- | --- | --- |
| DeepSeek（默认） | `https://api.deepseek.com` | `deepseek-flash` | `deepseek-v4-pro` | 支持 |
| 通义千问 Qwen | `https://dashscope.aliyuncs.com/compatible-mode/v1` | `qwen3.8-flash` | `qwen4-max` | 文档未写明 |
| Kimi | `https://api.moonshot.cn/v1` | `kimi-k3` | `kimi-k3.1-pro` | 支持 |

> 2026-12-14 已对照官方文档核实（DeepSeek 定价页、阿里云百炼兼容/模型列表页、platform.kimi.com Chat 文档）。注意：
> - DeepSeek 旧名 `deepseek-chat` 官方页已不再列出，不再使用。
> - 百炼推荐迁移到业务空间域名 `https://{WorkspaceId}.cn-beijing.maas.aliyuncs.com/compatible-mode/v1`，旧域名仍可用，预置先用旧域名，免填 WorkspaceId。
> - Kimi K2 系列 2026 年 12 月底下线，`moonshot-v1-*` 已不在文档中，均不预置。
> - 模型名变化快，预置仅为默认值，设置页可手改；“测试连接”失败时提示检查模型名。

**工具调用（function calling，3.6 Agent 依赖）**

> 已于 2026-12-15 对照官方文档核实（来源：api-docs.deepseek.com 的 create-chat-completion、guides/tool_calls、guides/thinking_mode、guides/json_mode、quick_start/pricing；help.aliyun.com/zh/model-studio 的 qwen-function-calling、compatibility-of-openai-with-dashscope、json-mode、models；platform.kimi.com/docs 的 api/chat、guide/use-kimi-api-to-complete-tool-calls、guide/use-json-mode-feature-of-kimi-api、guide/use-thinking-models、models）：

| 项 | DeepSeek `deepseek-flash` | Qwen `qwen3.8-flash` | Kimi `kimi-k3` |
| --- | --- | --- | --- |
| `tools` + 返回 `tool_calls` | 支持（定价页 Tool Calls 两个模型均打勾） | 支持（支持模型列表含 Qwen3.8-Flash 系列） | 支持（Chat 文档 `tools` 不限模型，`function_call` 已弃用） |
| `tool_choice` | `none/auto/required/指定函数`；**思考模式下 `required` 与指定函数返回 400** | 文档摘要称不支持 `required`、思考模式下不能强制（未逐字核实） | `auto/none/required/指定函数`，未见限制 |
| 并行调用 | 返回 `tool_calls` 为数组，但文档未写“并行”，无 `parallel_tool_calls` 参数 | `parallel_tool_calls` 默认 `true` | 文档明确“可一次返回多个 tool_calls”，无开关参数 |
| 与 `response_format: json_object` 同用 | 文档未提及 | 文档未提及 | 文档未提及 |
| 思考/推理注意 | 思考模式下 `reasoning_content` 须在后续请求中完整回传，否则 400 | 兼容页写“tools 暂时无法与 stream=True 同时使用”（与工具调用页的流式示例矛盾，按不可流式处理） | `kimi-k3` 为上一代旗舰、始终思考；工具循环须原样回传含 `reasoning_content` 的 assistant 消息；建议 `max_tokens ≥ 16000`，`temperature` 固定 1.0 |
| 推荐模型 | 未写工具专用推荐 | 生产效果不佳时建议升级更强模型（如 qwen3.6-plus） | 快速开始建议优先用 `kimi-k3.1-pro`（非工具专用推荐） |

据此 Agent 的约定：不带 `response_format`（三家均未说明可与 tools 同用，故避免）；`tool_choice` 只用 `auto`（不发也等价）；不发 `parallel_tool_calls`、`temperature`；按数组处理 `tool_calls`（可能一次多个）；assistant 消息**原样保存并回传**（含 `reasoning_content` 等未知字段）；不流式。未核实：Qwen `tool_choice` 细节（仅摘要）、DeepSeek 是否真会并行返回多个调用、三家 tools 与 json_object 同用的行为；Kimi 模型在 Chat 文档有 `strict` 默认 true 的说法（仅摘要）。开发时用三家各跑一遍 3.6 验收用例。

- 请求由 Rust 端 reqwest 发出，前端只调用 command，不接触 api_key；`get_settings` 返回的 api_key 做掩码（如 `sk-****abcd`）。
- 结构化输出：请求带 `response_format: {"type":"json_object"}`（不支持时靠提示词约束），Rust 端用 serde 反序列化校验，失败即报错，不做猜测修复。
- 安全说明：api_key **明文**存于本地 setting 表，个人单机使用可接受；改存 Windows 凭据管理器见第 6 节。
- 降级：未配置时 AI 入口置灰并提示“去设置”；调用失败/超时（30 秒）时 `ElMessage` 提示错误，核心备忘功能不受影响。

### 5.2 各功能提示词要点与输出 Schema

**A1 一句话补全**（`ai_enrich_memo`）
- 流程：快速录入先 `create_memo` 入库（标题 = 原句，其余默认：工作事项 / 待处理 / 中 / 无截止），再在后台调用 `ai_enrich_memo(id)`：Rust 端取该条标题作原句 → 调 AI → 合并 → 写库 → 返回更新后的条目。前端收到后刷新列表，并提示“已识别，点此修改”，点击打开该条编辑弹窗。
- 提示词要点：你是工作备忘助手；今天是 `{today}`（星期 X），把“下周三”“月底”等相对时间换算为 `YYYY-MM-DD`；`title` 为精简后的短标题；无法判断的字段留空；只输出 JSON。
- 输出：`{ "title": str, "type": "task|requirement", "priority": "high|medium|low", "source_person": str, "source_channel": str, "due_date": "YYYY-MM-DD|null", "tags": [str] }`
- 防覆盖：只填仍为空或默认值的字段（`type = task`、`priority = medium`、来源/截止/标签为空；标题仍等于原句时才替换为精简标题）；`content` 为空时写入原句，保留原话。调用期间用户已改过的字段不动。
- 降级：AI 未配置或失败时条目保持原样，不弹错误框，最多一条轻提示。
- **3.5 起：清单 + 追问（A5）**
  - 提示词附上启用清单：`项目：[项目A, 项目B]`、`人员：[张三(别名 老张), 李四]`（停用的不发）。输出 `source_person` 改名为 `person`，新增 `project` 与 `questions`：
    `{ …同上, "project": "清单中的项目名|\"\"", "person": "清单中的人名|\"\"", "questions": [{ "field": "project|person|due_date|type", "question": str, "options": [str], "allow_new": bool, "mention": str }] }`
  - 何时问而不猜：原句**没提到**的字段留空、不提问；提到了但**无法唯一确定**才提问——项目匹配 0 个或多个；人名/别名匹配多个，或不在清单（`allow_new = true`，`mention` 为原话中的称呼，options 给相近的清单人名，可为空）；相对日期有歧义（如“周三”恰逢今天、“过两天”“月底前后”，options 给 2~3 个 `YYYY-MM-DD`）；分不清是自己的事还是别人的需求（options `["task","requirement"]`）。优先级、标签、渠道、标题从不提问。每个字段最多 1 个问题，总数 ≤ 3，options ≤ 5。
  - Rust 校验：`project`/`person` 必须精确等于启用清单名（人员也认别名，映射到本名），否则当作空；questions 中 field 白名单，项目/人员 options 中不在清单的丢弃（`allow_new` 的 `mention` 除外），日期 options 必须合法，无剩余 options 且不 allow_new 的问题丢弃。
  - 合并：沿用“只填空/默认字段”规则（`project_id`、`person_id` 为空才填）；**某字段已有值（用户改过或 AI 已填）时丢弃该字段的问题**；结果写入 `ai_questions`（空数组存 NULL）。之后用户在编辑弹窗改了某字段并保存，`update_memo` 同时删除该字段的问题。
  - 回答：`answer_ai_question(id, field, value | null)`：value 为 null = 忽略；项目/人员的新名称自动加入清单（同名停用项则重新启用），写入字段并删除该问题，返回更新后条目。

**A2 需求整理**（`ai_refine_requirement`）
- 提示词要点：把原始描述改写为“背景 / 目标 / 需求描述 / 验收标准”四段；不编造原文没有的业务事实，缺失处写“待补充”。
- 输出：`{ "background": str, "goal": str, "description": str, "acceptance": [str] }`，前端拼成纯文本预览，确认后才替换内容。

**A3 工作总结**（`ai_summarize`）
- 输入：Rust 端按日期范围取条目——`completed_at` 落在范围内的视为“已完成”，当前状态为 `doing` 的视为“进行中”；只把标题、类型、内容摘要发给模型。
- 提示词要点：生成中文 Markdown 日报/周报，分“已完成 / 进行中 / 风险与下一步”，条目简洁，不虚构工作。
- 输出：`{ "markdown": str }`

**A4 自然语言查询**（`ai_parse_query`）
- 提示词要点：今天是 `{today}`；把问题转换为筛选条件 JSON，只能使用给定字段和枚举值。
- 输出：`{ "type": str|null, "status": [str]|null, "tag": str|null, "source": str|null, "due_from": "YYYY-MM-DD|null", "due_to": "YYYY-MM-DD|null", "created_from": "YYYY-MM-DD|null", "created_to": "YYYY-MM-DD|null", "keyword": str|null }`（创建日期范围用于“上周张三提的”这类问法）
- **安全约束：AI 不得生成 SQL**。输出只作为 `list_memos` 的参数，由 Rust 端白名单校验枚举值后走参数化查询；筛选栏回显解析结果，用户可手动修改。
- 3.5 起：提示词同样附启用清单，输出新增 `"project": str|null, "person": str|null`（只能取清单名），Rust 端映射为 `project_id` / `person_id`，不在清单则忽略该条件并在筛选栏提示“未识别：xx”。

### 5.3 Agent 对话（A6，3.6，`agent.rs`）

- **循环**：Rust 端持有会话（内存，`State<Mutex<AgentSession>>`，含原样保存的消息与待确认操作），每次 `agent_send` / `agent_confirm` 内最多 **8 次**模型请求；超出则停止并回复“步骤过多已停止，请拆分指令”。单次请求超时 60 秒（思考模型较慢），同一时刻只跑一个请求。
- **请求**：`model`、`messages`、`tools`、`tool_choice: "auto"`，不带 `response_format` / `temperature` / `parallel_tool_calls`，不设 `max_tokens`（见 5.1）。非流式，面板显示“思考中…”指示。
- **系统提示要点**：今天是 `{today}`；只能通过工具读写备忘，不得编造条目 id；改动尽量在一次回复里一并发出（便于合成一张确认卡）；项目/人员只用清单内名称，新名称会在确认卡中标“新建”；改名/停用清单条目用 `update_dict_item`，同样需确认；用户取消的操作不要自行重试；回答用简洁中文。
- **工具**（JSON Schema 参数，均是现有 db 函数的薄封装，枚举/日期复用 A4 白名单校验；AI 不接触 SQL）：

| 工具 | 类型 | 参数 / 返回 |
| --- | --- | --- |
| `list_memos` | 读 | 同 A4 筛选字段 + `project`、`person`（名称）、`limit ≤ 50`；返回精简行 `{id,title,type,status,priority,project,person,due_date}` 与 `total` |
| `get_memo` | 读 | `id` → 完整条目（内容截断 2000 字） |
| `list_projects` / `list_people` | 读 | 启用清单（人员含别名） |
| `create_memo` | 写 | `{title, content?, type?, priority?, project?, person?, channel?, due_date?, tags?}` |
| `update_memo` | 写 | `id` + 要改的字段（部分更新）；同步条目的远端字段（13.3）拒绝修改 |
| `set_memo_status` | 写 | `id, status` |
| `delete_memo` | 写 | `id`，永远需确认，卡片中标红 |
| `update_dict_item` | 写 | `kind`（project/person）、`id`、`name?`、`aliases?`、`active?`：改名 / 改别名 / 停用 / 启用（Q15 已定），同 `save_dict_item` 规则（重名拒绝），需确认 |

- **确认机制**：一次模型回复中的读工具立即执行；只要含写工具，就把该回复中**所有**写调用合成一个待确认操作（`action_id`、`items[]`，最多 50 项），由 Rust 按当前数据算出每条的“字段：前 → 后”（新建列全部字段，删除列标题），记下各条 `updated_at`，循环暂停并返回卡片。`agent_confirm(action_id, true)`：校验 `updated_at` 未变（变了则整卡失败，提示“条目已被修改，请重新发起”），在一个事务中全部执行，再把每个调用的结果作为 `tool` 消息继续循环；`false`：给每个调用回 `tool` 消息“用户已取消”，继续循环得到收尾回复。卡片待确认时又发新消息，视为取消该卡。新建的项目/人员随卡片一起执行。
- **禅道任务完成**（第 5 步）：卡片中含“同步的禅道任务 → 已完成”时，该行带“本次消耗工时 [0] 小时”输入，随 `agent_confirm` 的 `hours` 传入，走 `set_memo_status` 回写（13.4）。
- **上下文预算**：会话只在内存，[清空] 或重启即丢。发送前按“轮”（一条用户消息到最终回复，含其中的 tool 消息，不拆开 tool_call/tool 配对）从最旧处裁剪：最多保留最近 10 轮，且估算输入 ≤ 约 24k 字符（约 16k token，含工具定义与系统提示）；单个工具结果超过 8k 字符截断并注明“已截断，请缩小筛选”。

## 6. 后续可扩展（不在 MVP 内）

| 方向 | 简述 |
| --- | --- |
| 密钥安全存储 | api_key、飞书 app_secret、禅道密码改用 Windows 凭据管理器（keyring crate） |
| 全局快捷键 | 如 `Ctrl+Alt+M` 唤出 AI 快速录入窗口 |
| 团队共用 / 多端同步 | 增加服务端（迁到 MySQL），桌面端本地 + 远端同步，含多用户与登录 |
| 附件 | 支持截图、文档，存本地 app_data 目录 |

飞书/禅道集成已移入开发计划第 5 步，设计见第 13 节。

扩展原则：数据模型只加字段/加表，不改已有字段含义。

## 7. 技术选型及理由

| 层 | 选型 | 理由 |
| --- | --- | --- |
| 桌面框架 | Tauri 2 | 安装包小（约 5–10 MB）、内存占用低；Win11 自带 WebView2 无需额外运行时 |
| 前端 | Vue 3 + Vite + Element Plus | 上手快；表格、表单、弹窗、日期选择开箱即用 |
| 后端 | Rust | Tauri 原生；本机已装 Rust 1.99 与 Node 24，无额外环境成本 |
| 数据库 | SQLite + rusqlite（`bundled` 特性） | 零运维、单文件；bundled 自带 SQLite 源码编译，无需系统库 |
| HTTP | reqwest（json 特性） | 在 Rust 端调用 AI，api_key 不经前端 |
| 托盘 / 通知 | `tray-icon` 特性 / tauri-plugin-notification | Tauri 2 官方能力 |
| 打包 | `tauri build` → NSIS 安装包 | 官方内置，一条命令产出 `.exe` |

进程分工：Rust 端负责窗口、托盘、数据库、通知、AI 请求；前端只做界面，通过 `invoke` 调 command。`capabilities/default.json` 只开放必要权限。

## 8. 目录结构

```
workMemo/
├── src/                         # 前端（Vue 3 + Vite + Element Plus）
│   ├── api/index.js             # 封装 invoke 调用
│   ├── views/
│   │   ├── MemoList.vue         # 列表页（含快速录入、AI 查询）
│   │   └── Settings.vue         # 设置页（AI 配置）
│   ├── components/
│   │   ├── MemoDialog.vue       # 新建/编辑弹窗（含 AI 整理）
│   │   ├── SummaryDialog.vue    # 生成总结弹窗
│   │   ├── AiQuestions.vue      # 3.5：待确认问题气泡（行/卡片/弹窗共用）
│   │   ├── AgentPanel.vue       # 3.6：Agent 对话面板
│   │   └── UpdateDialog.vue     # 第 14 节：更新对话框
│   ├── updater.ts               # 第 14 节：检查更新、下载安装
│   ├── App.vue
│   └── main.js
├── src-tauri/                   # 后端（Rust）
│   ├── src/
│   │   ├── main.rs              # 入口
│   │   ├── lib.rs               # Builder：插件、托盘、窗口事件、注册 command
│   │   ├── db.rs                # rusqlite 连接、建表、数据访问
│   │   ├── commands.rs          # 备忘与设置 command
│   │   ├── ai.rs                # AI command、提示词、reqwest 调用
│   │   ├── agent.rs             # 3.6：Agent 会话、工具定义与执行、确认卡
│   │   └── sync.rs              # 第 5 步：飞书/禅道拉取预览与确认写入、回写（过大再拆 feishu.rs / zentao.rs）
│   ├── capabilities/default.json
│   ├── icons/
│   ├── Cargo.toml
│   └── tauri.conf.json
├── scripts/                     # 第 14 节：tauri.mjs（build 时签名）、latest-json.mjs（生成更新清单）
├── .claude/skills/release/      # 第 14 节：发版步骤
├── CHANGELOG.md                 # 更新说明来源
├── docs/
│   └── design.md                # 本文档
├── index.html
├── vite.config.js
├── package.json
└── README.md
```

## 9. Tauri Command 列表

前端调用方式：`invoke('list_memos', { query })`，均返回 Promise；Rust 端返回 `Result<T, String>`，错误由前端 `ElMessage` 提示。

| Command | 参数 | 说明 |
| --- | --- | --- |
| `list_memos` | `query: { type?, status?: [], tag?, source?, project_id?, person_id?, has_questions?, due_from?, due_to?, created_from?, created_to?, completed_from?, completed_to?, keyword?, page = 1, page_size = 20 }`（§17 新增完成日期范围，按 `completed_at`） | 查询列表，返回 `{ list, total }`；`page_size = 0` 表示不分页、返回全部匹配条目（时间线/看板使用）；3.5 起每条带只读 `project_name`、`project_active`（停用项目小标变灰用）、`person_name`、`ai_questions`（无问题时为 `[]`），`source` 匹配渠道或提出人姓名，`project_id` / `person_id` 传 `0` 表示“无项目 / 无提出人”，`has_questions = true` 即“待确认”；§18 `archived?: "exclude"（缺省）\| "only" \| "all"`，默认排除已归档；排序为 未完成在前 → `sort_key` 升序（空值排后）→ 截止日期…；每次调用先执行自动归档 |
| `archive_memo` | `id, archived: bool` | §18，归档 / 取消归档（非 done / shelved 归档报错），不改 `updated_at`，返回更新后条目 |
| `archive_finished` | 无 | §18，归档所有未归档的 done / shelved 条目，返回条数 |
| `reorder_memo` | `id, before_id?, after_id?, group_ids: number[]` | §18，拖动排序，见 18.2；不改 `updated_at` |
| `get_memo` | `id` | 查询单条 |
| `create_memo` | `memo`（不含 id、时间字段；3.5 起 `source_person` 换成 `project_id?`、`person_id?`） | 新建，返回完整对象 |
| `update_memo` | `id, memo, consumed_hours?, finish_comment?` | 整体更新，返回更新后对象；3.5 起顺带删除值已改变字段的 AI 问题；第 5 步起同步条目的远端字段保持原值，改为已完成时同样回写（禅道任务带工时） |
| `list_dict` | `kind: "project" \| "person", include_inactive = false` | 3.5，返回 `[{ id, name, aliases, active, memo_count }]`（project 的 aliases 恒为空） |
| `save_dict_item` | `kind, item: { id?, name, aliases?, active }` | 3.5，无 id 新建（同名停用项则重新启用并返回它）、有 id 改名/改别名/停用启用；重名报错 |
| `delete_dict_item` | `kind, id` | 3.5，仅 `memo_count = 0` 可删，否则报错“已被 N 条备忘使用，只能停用” |
| `answer_ai_question` | `id, field, value: string \| null` | 3.5，回答（null = 忽略）一个追问，见 5.2 A1，返回更新后对象 |
| `agent_send` | `text` | 3.6，追加用户消息并跑循环，返回 `AgentView { messages: [{ role: "user" \| "assistant", text }], pending?: { action_id, items: [{ op, memo_id?, title, changes: [{ field, before, after }], needs_hours? }] } }`；未配置 AI 时报错“未配置 AI” |
| `agent_confirm` | `action_id, approve: bool, hours?: { [memo_id]: number }` | 3.6，执行或取消待确认操作并继续循环，返回 `AgentView`；有写入时 Rust 发 `memos-changed` 事件，列表刷新 |
| `agent_reset` | 无 | 3.6，清空会话 |
| `set_memo_status` | `id, status, consumed_hours?, finish_comment?` | 仅改状态；同步条目改为 `done` 时触发回写（禅道任务带 `consumed_hours`；§15 起 `finish_comment` 非空时作为 finish 的 comment），回写失败不回滚本地状态，见 13.4；已完成但回写待重试的条目再次以 `done` 调用 = 用新工时重试（Q10） |
| `delete_memo` | `id` | 删除（连同 `attachments/<id>/`） |
| `attachment_save` | 请求体为图片原始字节，请求头 `x-dir`（条目 id 或 `_tmp`）、`x-ext` | 备注图片：校验扩展名、文件头、≤ 10 MB，存为 `attachments/<目录>/<uuid>.<扩展名>`，返回文件名 |
| `attachment_import` | `dir, path` | 同上，来源为文件选择框选中的本机文件 |
| `attachment_open` | `dir, name` | 用系统默认程序打开该附件（只接受合法目录与文件名） |
| `list_tags` | 无 | 已用标签去重列表 |
| `get_settings` | 无 | 返回 AI 配置（api_key 掩码）；第 5 步起含同步配置（app_secret、禅道密码同样掩码）及所选禅道项目 `zentao_projects: [{ id, name }]` |
| `save_settings` | `settings: { ai_base_url, ai_model, ai_api_key?, ai_api_key_clear?, …第 5 步同步配置（见 13.2）, zentao_projects?: [{ id, name }] }` | 保存；api_key / app_secret / 禅道密码为空表示不修改，`ai_api_key_clear = true` 清除 api_key；`zentao_projects` 缺省不修改，给出时去重保存，并把各项目按禅道名称加入项目清单（同名停用项重新启用）；取消勾选不动清单 |
| `sync_preview` | `source?: "feishu" \| "zentao"`（缺省全部） | 点“同步”：先重试待回写（直接写库），再拉取、与本地对比、新增条目由 AI 判定类型，**不写入拉取结果**；返回 `{ preview_id, items: [{ id, kind: "create" \| "update" \| "complete" \| "remove", source, external_type, external_id, title, memo_id?, changes: [{ field, before, after }], type, project?, project_new, due? }], errors: [], writeback_ok, writeback_failed, at }`，计划存 Rust 内存（新预览替换旧的）；`items` 为空时即记为已同步（`at`）；同一时刻只跑一个同步 |
| `sync_apply` | `preview_id, selected_ids: number[]` | 确认同步：只写入勾选的条目，一个事务；预览后本地改过的条目跳过；返回 `{ created, updated, completed, removed, skipped, writeback_ok, errors: [], at }`；`preview_id` 不是最近一次预览或已确认过 → 报错“同步预览已过期，请重新点“同步””，什么都不写 |
| `feishu_test_connection` | 无（用已保存配置） | 取 token 并对每个表查 1 条记录，返回成功/错误信息 |
| `zentao_test_connection` | 无（用已保存配置） | 取 token 并 `GET /user`，返回账号名或错误信息 |
| `zentao_list_projects` | `include_closed = false`（用已保存配置） | 登录并 `GET /projects` 翻页取全，返回 `[{ id, name, status }]`（`status`：wait / doing / suspended / closed），默认不含已关闭；设置里“从禅道获取项目”用 |
| `ai_test_connection` | 无（用已保存配置） | 发一条最小请求，返回成功/错误信息 |
| `ai_enrich_memo` | `id` | A1，解析该条原句、只补全空/默认字段并写库，返回更新后对象 |
| `ai_refine_requirement` | `content` | A2，返回四段结构 |
| `ai_summarize` | `from, to, kind: "daily" \| "weekly"` | A3，返回 Markdown |
| `is_debug` | 无 | 第 14 节，开发版返回 true，前端据此不检查更新 |
| `ai_parse_query` | `question` | A4，返回筛选条件；3.5 起项目/人员已映射为 `project_id` / `person_id`，不在启用清单的名称放在 `unknown: [str]` 供筛选栏提示 |
| `claude_status` | 无 | §15，只读检测：`{ claude_path, claude_version, tether_path, tether_version, tether_supported, opener }`，`opener` 为实际打开方式 tether / wt / pwsh / powershell / console，未装 Claude 为 null |
| `claude_list_sessions` | `dir?` | §15，本机 Claude 会话 `[{ id, title, cwd, last_active }]`，按最后活动倒序；给 `dir` 时只返回 cwd 为该目录或其子目录的 |
| `claude_link_session` | `id, session_id: string \| null, cwd: string \| null` | §15，关联 / 取消关联，返回更新后条目；`cwd` 为会话目录，只在任务还没有工作目录时填上，取消关联不清目录；不改 `updated_at` |
| `claude_open_session` | `id` | §15，`claude --resume <id>`（启动目录 = 会话自己的 cwd，记录里没有时退回工作目录）；会话文件已不在时报错“会话已不存在（可能已被清理）” |
| `claude_new_session` | `id, dir, prompt` | §15，生成 UUID，先把会话 id 存到任务上（任务没有工作目录时顺带存 `dir`）再启动 `claude --session-id <uuid> -n <标题> [<prompt>]`；启动失败则撤销会话 id。返回更新后条目 |
| `set_work_dir` | `id, dir: string \| null` | §15，单独设置 / 清除工作目录（与会话无关）；`dir` 须是已存在的绝对路径目录，否则报错“目录不存在：…”；不改 `updated_at`。返回更新后条目 |
| `list_work_dirs` | 无 | §15，条目用过的工作目录（去重，最近修改的在前，至多 50 个） |
| `work_dir_info` | `dir` | §15，`{ exists, git }`：`git -C <dir> rev-parse --is-inside-work-tree`（无窗口，3 秒超时），前端按目录缓存 |
| `open_work_dir` | `id` | §15，`explorer.exe <工作目录>` 打开资源管理器 |
| `zentao_push_options` | `id` | §16，推送弹窗的选项：`{ projects: [{ id, name, executions: [{ id, name, status, begin, end }], error }], project_id, execution_id, account, types: [{ value, label }] }`；只列设置中所选项目下未关闭的执行（最近开始的在前），单个项目取执行失败时该项带 `error`、其他照常；`project_id` / `execution_id` 为预选（条目项目名与所选禅道项目同名时取其最近的未关闭执行，否则 null）；禅道条目、禅道未启用或未选项目时报错 |
| `zentao_push` | `id, input: { project_id, execution_id, name, desc, deadline, pri, type, estimate? }` | §16，在禅道建任务并把条目转为禅道任务，返回更新后条目；创建失败时本地不变、报禅道原始错误；进行中的随即「开始」，失败只记 ⚠；已完成的返回时 `pending_writeback = {}`、`sync_error` 为“回写失败：尚未填写本次消耗工时”，由前端接着弹完成工时窗 |
| `mcp_status` | 无 | §17，`claude mcp get workmemo`（无窗口，60 秒超时）：`{ claude_path, registered, scope, health, command, args, exe, matches, debug, config_json, error }`，`matches` = 注册的命令就是当前程序且带 `--mcp` |
| `mcp_register` | 无 | §17，已注册则先 `claude mcp remove workmemo`，再 `claude mcp add --scope user workmemo -- <当前程序> --mcp`（逐个参数，不拼 shell 字符串）；返回新状态，失败报 claude 的输出 |
| `mcp_unregister` | 无 | §17，`claude mcp remove workmemo`，返回新状态 |
| `ai_prefill_finish` | `id` | §15，完成禅道任务弹窗的预填 `{ hours, basis, comment, source: "ai" \| "rule" \| "zentao" \| "none", commits, ai_error }`；从不因 AI / git / 禅道失败而报错，只回退 |

## 10. 页面设计

视觉定稿：`docs/design/06-final.html`（02“雾蓝 Mist”风格，含时间线/看板两种视图及全部弹窗、抽屉的可交互样稿），实现时以其为准；下列线框只描述结构。

外观：跟随系统（默认）/ 浅色 / 深色，导航栏底部按钮循环切换、设置抽屉顶部「外观」分段切换，存 localStorage；深色为“纯黑 OLED（dark-05）”配色（同一套 CSS 变量，`html.dark` 覆盖，含 Element Plus 深色变量），跟随系统时随 Windows 应用主题实时切换。

应用图标：`docs/icons/icon-02.svg`（“双勾 W”），`npx tauri icon docs/icons/icon-02-1024.png` 生成 `src-tauri/icons/`；导航栏品牌标与托盘图标同用此图。

### 10.1 列表页（主窗口）

```
┌ 导航 ──────┬─────────────────────────────────────────────────────────────┐
│ 全部        │ [时间线|看板] [⟳ 同步] [生成总结] [💬 助手] [⚙ 设置] [+ 新建] (─□×)│
│ 今日到期 3  │ [✨ 张三飞书说下周三前导出报表加一列，挺急的        Ctrl K ] │
│ 待确认 2    │ [AI 查询 ○] 类型[全部▼] 状态[全部▼] 项目[全部▼] 标签[全部▼] [搜索…]│
│             ├──────────────────────────────────────────┬──────────────────┤
│             │ 已逾期 ─────────────── (吸顶分组头)       │ 今天 12月14日 周一 │
│             │ ○ 导出报表加一列 [项目A] 需求 张三 ❓2 12-12·逾期2天│ 已逾期 2 今天到期 3│
│             │ 今天 / 明天 / 本周 / 以后 / 无截止 …       │ 进行中 4 已完成 1  │
│             │ 已完成（近 7 天）                          │ 生成总结 [日报|周报]│
│ 已同步 09:42│                                            │ [生成今天的日报]   │
└─────────────┴──────────────────────────────────────────┴──────────────────┘
看板视图：内容区换成 4 列  待处理 │ 进行中 │ 已完成 │ 已搁置 （无右侧汇总栏）
```

- 布局：左侧导航栏（全部 / 今日到期 / 待确认（有追问时），底部显示同步状态）+ 顶栏（视图切换 **时间线 | 看板**，默认时间线）+ 快速录入 + 筛选行 + 内容区。两种视图共用同一份数据与筛选条件。
- 快速录入：`Ctrl K` 随时聚焦输入框。回车即 `create_memo` 入库，清空输入框并刷新列表，无弹窗、无确认；空输入忽略。随后后台 `ai_enrich_memo`，补全期间该条暂列于时间线顶部临时分组“刚刚添加”，完成后归入对应分组并提示“已识别，点此修改”（点击打开编辑弹窗）；AI 未配置/失败时只保留原句为标题，不弹错误框。
- “+ 新建”弹窗保留，用于详细录入。
- 状态筛选默认“全部”（可选未完成 / 待处理 / 进行中 / 已完成 / 已搁置）。
- 时间线：按截止日期分组为 已逾期 / 今天 / 明天 / 本周 / 以后 / 无截止，另有“已完成”组（近 7 天完成的；状态筛选为“已完成”时显示全部）；分组头吸顶。行首圆形勾选框完成或重新打开（`set_memo_status`），点行打开详情抽屉（见 10.1b）。逾期截止日标红、明天到期标橙。右侧汇总栏显示今天的计数（已逾期 / 今天到期 / 进行中 / 今天已完成）及“生成总结”入口。
- 看板：按状态分 4 列；拖动卡片到另一列即改状态（`set_memo_status`），点卡片打开详情抽屉（见 10.1b）。§18 起列内拖动可排序，跨列改状态后放在落点；时间线可组内拖动排序（不能跨组）。
- 右键菜单：时间线行、看板卡片右键（或聚焦后按菜单键 / Shift+F10，或点悬停出现的 [⋯]）在光标处弹出菜单：查看详情、编辑、改为（其余三个状态）、复制 ID、打开 / 新开 Claude 会话（装了 Claude 时）、打开文件夹（有工作目录时）、同步到禅道…（见 §16）、删除…（二次确认）。点外面、Esc、滚动、窗口缩放即关闭；只在行 / 卡片上屏蔽浏览器默认菜单，输入框照常可右键复制粘贴。
- 删除在详情抽屉、右键菜单、编辑弹窗中提供，都需二次确认。
- 第 5 步：顶栏 [⟳ 同步]（拉取中转圈、禁用）是唯一的同步入口（无启动/定时同步）。点击后 `sync_preview`：没有变化 → `ElMessage`“已是最新”，不弹窗；有变化 → 弹出**同步预览**（`SyncPreviewDialog.vue`），确认后提示新增/更新/完成/移除条数（有跳过时附“已跳过 N 条：本地已修改”），刷新列表，左侧导航底部更新“已同步 HH:mm”。待回写的重试在点击时自动进行、不需确认，结果附在提示中，⚠ 随列表刷新。同步条目标题前显示来源小标（飞书 / 禅道，禅道用青色以免与“完成”绿色混淆），点击打开 `external_url`；`sync_error` 非空时显示 ⚠，悬停看原因。
- 第 5 步同步预览弹窗：顶部“飞书、禅道有 N 项变化，已勾选 M 项”；按 **新增 / 更新 / 完成 / 来源已移除** 分组（左侧色条区分，空组不显示），每组标题带全选勾选框（部分勾选显示半选）与“已选 / 总数”；每条有勾选框（默认全选）、来源小标与标题。新增显示类型（AI 判定）、项目（清单中没有的标“新建”）、截止；更新/完成显示字段“前 → 后”；移除说明“条目保留，标 ⚠”。底部显示待回写重试结果与问题，[取消]（什么都不写；未勾选/取消的变化不记为拒绝，下次同步再出现）[确认同步 M 项]（M = 0 时禁用）。
- 第 5 步：禅道任务条目切到“已完成”时先弹小窗“本次消耗工时 [0] 小时”，确认后才调用 `set_memo_status`；取消则不改状态。§15 起该小窗打开时 AI 预填工时与“完成说明”，见 15.3。
- §15：装了 Claude Code 时，时间线行 / 看板卡片显示 [›_ Claude] 小标：已关联会话的常显，点击 `claude_open_session`（会话已不存在则提示并可新开）；未关联的悬停时出现，点击打开“新开 Claude 会话”弹窗。只有工作目录（没关联会话，或没装 Claude）时改为常显的中性色 [📁 目录末段] 小标，点击弹出小菜单：打开文件夹 / 新开 Claude 会话（装了 Claude 时）/ 更改目录（系统目录选择框，即时 `set_work_dir`）。
- §16：时间线行 / 看板卡片悬停出现 [⋯] 小按钮，打开与右键相同的菜单；非禅道条目（本地、飞书）在禅道已启用且选了项目时，菜单里有“同步到禅道…”，打开推送弹窗（见 16.2）。
- 3.5 项目：筛选行加“项目”下拉（启用项目 + “无项目”）；时间线行、看板卡片在标题后显示项目小标（停用项目照常显示名称，颜色变灰）。
- ID 小标：时间线行、看板卡片在项目小标前显示等宽小字 ID——禅道任务显示禅道号 `#5306`，禅道 Bug 显示 `Bug#123`，本地与飞书条目显示本地 id `#12`（提交信息写 `#禅道号` 可被预填工时识别，MCP 对话里用本地 id）。点击复制并提示“已复制 #5306”，不打开编辑弹窗、不触发看板拖动；悬停提示“点击复制…”。搜索框输入 `#123` 或纯数字时，除标题/内容/提出人外，再按本地 id、外部 id 精确匹配（`list_memos` 的 keyword）。
- 3.5 追问：有问题的条目显示“❓ 待确认 N”，点击弹出小气泡（`AiQuestions.vue`）：

```
┌ 待确认 ────────────────────────────┐
│ “小王”是哪位？                       │
│ [王小明] [王小红] [新建…]       [忽略] │
│ “周三”是指？                         │
│ [12-16 周三] [12-23 周三]     [忽略] │
└────────────────────────────────────┘
```
  点选项立即调用 `answer_ai_question`，该问题消失；“新建…”弹输入框（预填 `mention`）后加入清单并填入。快速录入的提示改为“已识别，有 N 个问题待确认”（N = 0 时仍为“已识别，点此修改”），点击打开编辑弹窗，弹窗顶部显示同一组问题。
- 3.5 左侧导航加“待确认 N”（`has_questions` 预设，N 随列表刷新，为 0 时隐藏）。决定加入：成本只是一个计数查询和一个布尔筛选，避免问题散落在时间线里被遗忘。

### 10.1a Agent 对话面板（3.6）

顶栏 [💬 助手] 或 `Ctrl J` 打开/关闭，`Esc` 关闭；右侧停靠、宽约 380 px、无遮罩，左侧列表照常可用，面板开着时主内容区相应变窄。

```
┌ 助手 ───────────────────── [清空] ✕ ┐
│ 我：把张三的需求都标成进行中          │
│ 助手：找到 3 条张三提的未完成需求。    │
│ ┌ 待确认操作（3 项） ──────────────┐ │
│ │ 改状态 导出报表加一列 待处理→进行中│ │
│ │ 改状态 首页加搜索框 待处理→进行中│ │
│ │ 删除   旧需求xxx（红色）          │ │
│ │              [取消] [确认执行]    │ │
│ └──────────────────────────────────┘ │
│ 助手：思考中…                         │
│ [输入，Enter 发送，Shift+Enter 换行] ▶│
└────────────────────────────────────┘
```

- 消息为纯文本（保留换行）；卡片执行后变为只读“已执行 / 已取消”，并刷新列表。
- 请求进行中禁用发送；AI 未配置时面板只显示“AI 未配置，[去设置]”。
- 会话只存内存，[清空] 调 `agent_reset`。

### 10.1b 详情抽屉

点时间线行 / 看板卡片打开，右侧抽屉（宽 560 px，有遮罩，点遮罩或 Esc 关闭），只读：

- 顶部：来源小标（点击打开远端）、全部 ID（可复制）；标题（带优先级色条、同步异常 ⚠）。
- 状态：四段切换（待处理 / 进行中 / 已完成 / 已搁置），点即 `set_memo_status`（禅道任务改为已完成仍先问工时）。
- 字段：类型、优先级、截止、项目、提出人·渠道（需求）、标签、工作目录、Claude 会话；内容与备注按 Markdown 渲染；底部创建 / 更新 / 完成时间。
- 底栏：[删除]（二次确认）… [打开文件夹] [打开会话 / 新开会话] [同步到禅道…] [编辑]（编辑弹窗叠在抽屉上，保存后抽屉随列表刷新）。
- Markdown：`markdown-it`（`html: false` + `linkify` + `breaks`），原文中的 HTML 一律按文字显示，`javascript:` 等链接不生成；链接点击后用系统浏览器打开，webview 不跳转；支持标题、列表、`- [ ]` 待办、代码、表格、引用。禅道描述在同步时已转成纯文本（13.3），照常按 Markdown 显示。

### 10.2 新建/编辑弹窗

```
┌──────────── 新建备忘 / 编辑备忘 ────────────┐
│ 标题*    [                               ] │
│ 类型     (●) 工作事项  ( ) 需求             │
│ 状态     [待处理 ▼]      优先级 [中 ▼]       │
│ 项目     [项目A      ▼]（可搜索，3.5）       │
│ 提出人   [张三       ▼]  渠道   [飞书 ▼]     │  ← 类型为“需求”时显示
│ 截止时间 [ 2026-12-20 📅 ]                  │
│ 标签     [项目A ×] [客户甲 ×] [+ 回车添加]    │
│ 内容  [编辑|预览] [✨ AI 整理]              │
│          ┌─────────────────────────────────┐ │
│          └─────────────────────────────────┘ │
│ 备注  [编辑|预览]                           │
│          ┌─────────────────────────────────┐ │
│          └─────────────────────────────────┘ │
│ [删除]                       [取消] [保存]  │  ← 删除仅编辑时显示
└────────────────────────────────────────────┘
```

- 编辑已有条目时，标题“编辑备忘”右侧列出全部适用的 ID，每个可点击复制：本地 ID `#12`；禅道条目加“禅道任务 #5306”或“禅道 Bug #123”；飞书条目加“飞书记录 rec…”（`external_id` 末段的 record_id）。
- “删除”二次确认后调用 `delete_memo`，关闭弹窗并刷新列表。
- “AI 整理”弹出预览（新旧对比），点“替换”才写入内容框，仍需“保存”才入库。
- 渠道为可输入下拉，预置：飞书、会议、口头、禅道、邮件。
- 3.5：项目、提出人为可搜索下拉（`el-select filterable allow-create`），选项为启用清单（人员按名称和别名搜索）；当前值是停用项时仍显示其名称（标“已停用”）。输入清单外名称回车，提示“『xx』不在清单中，加入清单？”，确认后 `save_dict_item` 新建并选中，取消则清空输入。
- 内容、备注（`local_note`，所有条目都有）旁有 [编辑|预览] 切换，预览按 Markdown 渲染（同 10.1b）。
- 备注可插入图片（png / jpg / jpeg / gif / webp，单张 ≤ 10 MB）：编辑态粘贴截图、把图片文件拖到备注框，或点 [插入图片] 选文件；光标处先出现“上传中…”占位，存好后替换为 `![image](att:<文件名>)`。后端按扩展名 + 文件头校验，目录只能是条目 id 或 `_tmp`（见 3.3 末尾）。
- 图片显示：`att:` 改写为自定义协议 `wmatt`（Windows 上为 `http://wmatt.localhost/<目录>/<文件名>`），协议只服务 `attachments/<目录>/<合法文件名>`，非法路径 403、不存在 404；Markdown 里的图片地址只放行 `att:` 与 `https:`，其他（http、data:、file: 等）显示为文字。预览与详情抽屉中图片懒加载，点击看大图（Esc / 点击关闭），可“用默认程序打开”。
- 图片只在备注里支持：备注只存本地、不参与同步，图片也不会同步；内容字段会同步到飞书/禅道，不支持插入本地图片。
- 第 5 步：同步条目的标题、内容、截止时间只读（以远端为准，下次同步会覆盖；项目在远端有值时也只读）；状态、优先级、标签、备注（只存本地）可改，见 13.3。
- §16：编辑已有的非禅道条目时（禅道已启用且选了项目），底部 [删除] 右侧加 [同步到禅道…]：关闭本弹窗（未保存的修改不带过去）并打开推送弹窗。
- §15：编辑已有条目时，标签下方加两行，相互独立、都即时生效（不经过“保存”），新建条目保存后才能设置：
  - “工作目录”：目录下拉（其他条目用过的目录 + 最近的 Claude 会话目录，去重）+ [浏览…] + [清除]，下面一行小字“Git 仓库 ✓ / 非 Git 目录，预填工时查不到提交 / 目录不存在”。不依赖 Claude，未装 Claude 也显示。
  - “Claude”：会话下拉（标题 · 目录末段 · 相对时间）+ [打开] + [新开会话]；关联的会话不在工作目录（或其子目录）下时，下面一行小字“会话目录与工作目录不同：<会话目录> [改用会话目录]”。未装 Claude 时显示提示。见 15.2。

### 10.3 生成总结弹窗

- 入口：顶栏 [生成总结]，或时间线右侧汇总栏（选日报/周报后直接生成）。
- 选择“日报 / 周报”+ 日期（周报默认本周一至今天）→ [生成] → Markdown 预览 → [一键复制]。

### 10.4 设置（右侧抽屉）

点顶栏 [⚙ 设置] 从右侧滑出抽屉（非居中弹窗），底部 [取消] [保存]；内容自上而下：

```
┌──────────── 设置 ──────────────────────── ✕ ┐
│ 预置厂商 [DeepSeek ▼]（选择后自动填入下两项）   │
│ Base URL [ https://api.deepseek.com         ] │
│ Model    [ deepseek-flash                   ] │
│ API Key  [ sk-****abcd                      ] │
│ ⚠ API Key 明文保存在本机数据库中              │
│                              [测试连接]        │
└──────────────────────────────────────────────┘
```

3.5 在 AI 配置下方加“项目”“人员”两个分组（折叠面板）。清单改动**即时生效**（直接调 `save_dict_item` / `delete_dict_item`），不走底部 [保存]：

```
┌── 项目 ───────────────────── [显示已停用 □] ┐
│ [新项目名…            ] [添加]               │
│ 项目A        12 条   [改名] [停用]           │
│ 旧项目（已停用） 3 条 [改名] [启用] [删除]灰 │
├── 人员 ──────────────────────────────────────┤
│ 张三  别名[老张, 张工]  8 条 [改名] [停用]    │
└──────────────────────────────────────────────┘
```

第 5 步在其下方加飞书、禅道两个分组（共用底部 [保存]；没有“自动同步”分组，同步只由列表页 [同步] 触发）。禅道项目列表每次打开抽屉后点 [从禅道获取项目] 才加载（有未保存修改时先保存），可搜索、多选，列表带状态；已选但不在列表中的项目仍显示以便取消勾选：

```
┌── 飞书多维表格 ───────────────────[✓ 启用]────┐
│ App ID [cli_xxxxxxxxxxxxxxxx]  App Secret [****abcd] │
│ 我的 open_id [ou_…]                             │
│ 表格列表（可多个）  [+ 添加表格]                  │
│  ┌ 表格 URL 或 app_token+table_id [            ] │
│  │ 负责人字段[负责人] 状态字段[状态] 完成值[已完成] │
│  │ 标题字段[任务名] 内容字段[描述] 截止字段[截止日期] │
│  │ 项目字段[所属项目]（可空）                     │
│  └ [删除]                                        │
│                               [测试飞书连接]     │
├── 禅道 ──────────────────────────────[✓ 启用]────┤
│ 服务器 [http://zentao.example.com] 账号 [demo] 密码 [****] │
│ 项目 [从禅道获取项目] □含已关闭         已选 2 个 │
│      [搜索项目名…                             ] │
│      ┌ ☑ 演示项目甲                     进行中 ┐ │
│      │ ☐ 演示项目乙                 未开始 │ │
│      └ ☑ 演示项目丙                 进行中 ┘ │
│      （未选时：⚠ 请先选择禅道项目，未选择时不拉取） │
│                               [测试禅道连接]     │
│ ⚠ App Secret、禅道密码明文保存在本机数据库中      │
└──────────────────────────────────────────────┘
```

§17 在“Claude 会话”与“关于”之间加“MCP”分组（即时生效，不经过底部保存）：打开抽屉时后台 `mcp_status`（期间显示“检测中…”）；`Claude Code：未注册 / 已注册（✔ Connected）/ 已注册，但指向另一个程序 / 未检测到 Claude Code`，已注册时显示注册的程序，与当前程序不同时另显示当前程序；按钮 [复制配置]（JSON 片段 `{ mcpServers: { workmemo: { command, args: ["--mcp"] } } }`，给其他客户端）、[取消注册]（二次确认）、[注册到 Claude Code] / [改为当前程序]、[重新检测]；开发版提示“注册会指向 target\debug\workmemo.exe，装正式版后请在正式版里重新注册”。

§15 在“关于”上方加只读的“Claude 会话”分组：`Claude Code：已安装 v2.1.348 / 未检测到`、`Tether：v0.8.1（不支持一键打开，需 ≥0.8.2）/ v0.8.2（支持一键打开）/ 未安装`、`打开方式：Tether / Windows Terminal / …`，带 [重新检测]。

## 11. 开发计划

| 步骤 | 内容 | 完成标准（可验证） |
| --- | --- | --- |
| 1. 骨架 + CRUD | `create-tauri-app` 初始化（Vue 模板），rusqlite 建表，实现备忘 command 与列表页、新建/编辑弹窗 | `npm run tauri dev` 启动窗口；新建、编辑、改状态、删除均生效；**退出并重启后数据仍在**；`workmemo.db` 出现在 app_data 目录 |
| 2. 视图筛选 + 托盘 + 通知 | 左侧导航、时间线/看板视图、筛选栏、关键字搜索、到期标红；托盘；到期通知 | 时间线按截止日期正确分组、勾选可完成/重新打开；切到看板后拖动卡片到另一列状态随之改变，重启后仍保留；左侧导航各项与类型/状态（默认全部）/标签/来源/日期筛选及关键字搜索结果正确；逾期标红；关窗后托盘仍在，“显示主窗口”可恢复，“退出”结束进程；有逾期条目时启动弹出 Windows 通知 |
| 3. AI | 依次：设置页与 `ai_test_connection` → A1 → A4 → A2 → A3 | 用 DeepSeek/Qwen/Kimi 任一配置“测试连接”成功；A1 快速录入“张三说下周三前导出报表加一列”回车后立即入库，随后自动补全出正确的类型/提出人/日期并提示“已识别，点此修改”，已手动改过的字段不被覆盖；A4“上周张三提的未完成需求”筛选正确、无 SQL 生成；A2 预览后才替换；A3 生成周报可复制；删除 api_key 后核心功能照常 |
| 3.5 项目/人员 + AI 追问 | 依次：`user_version` 迁移框架与 0→1 迁移 → 清单 command 与设置抽屉 → 弹窗下拉与“加入清单？” → 项目筛选与小标 → A1/A4 带清单 → 追问存储、气泡、`answer_ai_question`、导航“待确认” | 用含提出人的旧库启动：数据完好、`user_version = 1`、旧提出人去重出现在人员清单且条目仍显示原提出人、`source_person` 列已删除；改名后所有条目显示新名；被引用的项目删除被拒、停用后下拉不见但老条目仍显示；弹窗输入新名称可加入清单；项目筛选与小标正确；清单有“张三(老张)”时录入“老张说…”提出人填张三；录入“小王说周三前…”（清单有王小明、王小红）条目立即入库，提示“有 2 个问题待确认”，点选项后字段填入、问题消失，忽略后也消失，导航计数随之变化；AI 调用期间手动填了项目，则不覆盖也不追问项目；A4“项目A 张三提的”筛选正确 |
| 3.6 Agent 对话面板 | 依次：`agent.rs` 工具定义与读工具 → 循环与步数上限 → 写工具确认卡与 `agent_confirm` → 面板 UI 与 `Ctrl J` → 上下文裁剪 | DeepSeek/Qwen/Kimi 各配置一次：“明天要做什么”只读、直接回答且结果与时间线一致；“把张三的需求都标成进行中”出现一张含 N 项“待处理→进行中”的卡片，点“取消”数据不变，重发后点“确认执行”全部生效、列表自动刷新；“给项目A加一条需求：…”卡片列出新建字段；“删除 xx”必出卡片；执行前在列表手改了该条则确认时报“已被修改”；构造需 >8 步的指令时停止并提示；[清空] 后上下文消失；未配置 AI 时面板显示“去设置”；全程无 SQL 由 AI 生成 |
| 4. 打包 | `npm run tauri build` 产出 NSIS 安装包（`bundle.targets` 已改为 `["nsis"]`），编写 README；检查更新与本机发版流程见第 14 节（代码与 `scripts/`、发版 skill 已就绪，**尚未打包、未发版**，待生成签名密钥） | 产出 `.exe` 安装包（约 5–10 MB）；本机安装后能启动并走通步骤 1~3.6；卸载重装后原数据仍在；有私钥时 `npm run tauri build` 额外产出 `.sig`；按第 14 节发布 `v0.1.1` 后 release 含安装包、`.sig`、`latest.json`，装着 0.1.0 的机器启动后弹出更新并能装上 |
| 5. 飞书/禅道同步 | 依次：迁移脚本 → 设置页与两个“测试连接” → 禅道拉取 → 飞书拉取 → 完成回写 → 同步预览与确认；设计见第 13 节 | 旧库升级后原数据完好、`user_version = 2`；两个“测试连接”成功；设置里点“从禅道获取项目”列出未关闭项目（勾“含已关闭”后含已关闭的），可搜索、多选，保存后所选项目出现在项目清单（停用的被重新启用），取消勾选后清单不变；未选项目时点“同步”提示“请先在设置中选择禅道项目”、不拉取禅道；同步的禅道任务/Bug 只来自所选项目且带上该项目（无项目或其他项目的 Bug 不出现）；取消勾选某项目后，其已同步条目不再更新、不进预览、不被标“来源已移除”，本地完成仍回写禅道；点“同步”后所选项目中禅道指派给我且未关闭的任务/Bug、飞书负责人是我的记录各出现一次，再点一次不重复；远端改标题/截止后再同步本地随之更新；远端关闭后本地变已完成；远端改派他人后本地显示 ⚠ 来源已移除；本地完成禅道任务（填 1 小时）、Bug、飞书记录后，远端分别变为已完成/已解决/完成值；断网时完成 → 本地仍已完成且显示 ⚠，恢复网络再同步后回写成功、⚠ 消失；启动应用与放置不动都不会自动同步；点“同步”无变化时提示“已是最新”、不弹窗，有变化时弹出预览（新增/更新/完成/来源已移除分组、默认全选、新增显示 AI 判定的类型与项目“新建”标记），点“取消”本地不变，取消勾选部分条目后确认只写入勾选的、其余下次同步再出现，预览开着时在列表改了某条则确认后该条被跳过并提示“已跳过 1 条：本地已修改”；前端任何接口返回中都看不到 app_secret/密码明文 |
| 16. 推送本地任务到禅道 | 依次：创建/开始接口核实（文档 + SDK + 用户示例，只读 GET 核对执行形状）→ `zentao_push_options` / `zentao_push` 与本地转换 → 飞书“已转出”标记 → 推送弹窗与行/卡片菜单、编辑弹窗入口；设计见第 16 节；数据库结构不变（`user_version` 仍为 3） | 本地条目点“同步到禅道…”：弹窗只列所选项目下未关闭的执行，条目项目与禅道项目同名时预选其最近的执行，标题/内容/截止/优先级已带入、类型为开发、指派给我；确认后禅道中出现该任务（指派给我、优先级与截止正确），本地条目显示“禅道”小标、项目为该禅道项目，标题/内容/截止变只读，标签/本地备注/工作目录/Claude 会话不变；本地进行中的推送后禅道任务为进行中；已完成的推送后立即弹完成工时窗（AI 预填），确认后禅道任务已完成，取消则显示 ⚠ 可点补填；断网或禅道拒绝创建时提示原始错误、本地不变；飞书条目推送后再点“同步”，该飞书记录不进预览、不新建条目，飞书上该记录不变；禅道条目没有“同步到禅道” |
| 17. MCP 服务 | 依次：`db::open`（WAL + busy_timeout）与 GUI 的 data_version 轮询 → `--mcp` stdio 服务与 JSON-RPC → 工具与两步确认 → 设置抽屉注册 → 文档；设计见第 17 节；数据库结构不变（`user_version` 仍为 3） | `workmemo.exe --mcp` 以管道启动后 initialize / tools/list 正常、stdout 只有 JSON-RPC、窗口不必开着；`tools/list` 含 17.2 全部工具且 schema 合法；各工具正常路径可用，同步条目的标题/内容/截止改不了；删除、清单删除、同步写入、推送禅道、会回写的完成、回写重试第一次只返回预览与令牌，带令牌再调才执行，过期 / 重用 / 参数不同 / 预览后数据变了均被拒绝且不执行；任何输出中都没有 API Key、App Secret、禅道密码明文；GUI 开着时用 Claude Code 新建/修改备忘，约 2 秒内列表自动刷新、两边都不报“database is locked”；设置里一键注册后 `claude mcp get workmemo` 显示已连接，取消注册后消失 |
| 15. Claude 会话联动 + AI 预填工时 | 依次：2→3 迁移（先在真实库备份的副本上验证）→ 会话扫描与检测 → 打开命令构造（可单测）→ 弹窗下拉与新开会话 → 行/卡片快捷入口 → 设置检测状态 → 完成弹窗预填（git → 规则估算 → AI → 回退）与完成说明回写；设计见第 15 节 | 旧库启动后 `user_version = 3`、原数据逐字段不变；编辑弹窗的 Claude 下拉默认只列任务目录下的会话、按最后活动排序，切“全部”列出全部，选中后任务目录变为该会话 cwd；[打开] 在 Tether（≥0.8.2）或 Windows Terminal 中 `claude --resume` 打开该会话、工作目录正确；删掉会话文件后点打开提示“会话已不存在（可能已被清理）”并可新开；[新开会话] 可选最近目录或浏览，初始提示可改可清空，启动后任务立即记下会话 id 与目录，在 Claude 中看到以任务标题命名的会话；未装 Claude 时入口隐藏、弹窗显示提示；设置显示 Claude / Tether 版本与是否支持一键打开；完成一个有目录的禅道任务：弹窗先显示“AI 预填中…”，随后填入工时、“依据：…”与完成说明，改过的字段不被覆盖，确认后禅道任务备注为该说明（留空时为“由 workMemo 标记完成”）；断开 AI 或目录不是 git 仓库时弹窗照常可用，依据显示“规则估算/禅道剩余，未经 AI”；任何情况下不确认就不回写 |

## 12. 待确认问题

已确认：个人使用、无登录、不做代码签名、关窗最小化到托盘、技术栈 Tauri 2、AI 接入方式；原 Q1~Q6 已定（截止到日、物理删除、默认 DeepSeek、不脱敏、首版不含飞书/禅道而在第 5 步做、不做导出按钮），见第 2 节假设 4、8~11。第 5 步已定：飞书取多维表格记录；禅道只取指派给我且未关闭的任务/Bug；只手动同步、拉取结果须预览确认（2026-12-15 改定，见下）；本地完成自动回写（任务“完成”弹窗填工时默认 0，Bug“解决”为 fixed，飞书改状态字段为完成值）。

2026-12-15 用户决定：**不做**独立的“研发需求”模块（同步禅道需求 Story、在工具中维护并生成关联任务）。看板/时间线上的“需求”仍只是任务的类型标识。

第 5 步（2026-12-15 用户已确认）：

- Q7 已定：禅道 ≥ 18.x 且已启用 RESTful API，用 v1 接口。
- Q8 已定：禅道 Bug `resolved` 即算完成（本地置已完成）；禅道任务 `cancel` 视同关闭、不拉取。
- Q9 已定：只遍历未关闭的项目和执行。**2026-12-15 改定**：只遍历设置中所选的项目（不论状态，用户显式选择），其下已关闭的执行仍跳过。
- Q10 已定：完成禅道任务时弹窗填工时，默认 0；禅道拒绝该值时提示补填并重试回写。
- Q11 已定：飞书负责人字段为多人时，“包含我”即算我的（过滤写法未核实，见 13.5）。
- Q12 已定（**改为 AI 判定**）：同步新建条目的类型（工作事项/需求）由 AI 自动判定，规则见 13.3；渠道写“飞书”/“禅道”。
- 2026-12-15 改定：**取消启动同步与定时同步**（含设置项），只在点 [同步] 时进行；拉取结果须人工确认：先预览（不写库），按条勾选后一次写入，取消不写；未勾选的不记为拒绝。完成回写仍自动进行，失败的待回写在点 [同步] 时自动重试、不进预览。数据库结构不变，`sync_on_startup` / `sync_interval_min` 旧设置行忽略。

- 2026-12-15 新增（禅道项目选择）：设置 → 禅道 [从禅道获取项目] 用已保存的服务器/账号/密码取项目列表（默认未关闭，可切换含已关闭），可搜索、多选；只同步所选项目（项目 → 执行 → 任务；Bug 按 Bug 自身的 `project` 过滤，无项目的不同步）；未选项目时禅道不拉取，预览提示“请先在设置中选择禅道项目”；保存设置时所选项目按禅道名称加入项目清单（沿用新增/重新启用规则），取消勾选不移除、不停用；取消勾选项目下已同步的条目保持原样：不再更新、不进预览、不标“来源已移除”，本地完成仍回写。选择存 setting 表 `zentao_projects`（JSON），数据库结构不变。

2026-12-15 新增（检查更新，见第 14 节）：照 Tether 用 `tauri-plugin-updater` + GitHub Releases 的 `latest.json`；启动 3 秒后自动检查（设置可关）+ 设置“关于”手动检查；发布与 Tether 相同：本机构建签名安装包、由 CHANGELOG 生成 `latest.json` 后 `gh release create` 手动上传，不用 CI（2026-12-16 改定，原拟 GitHub Actions）；私钥密码存 Windows 凭据管理器；更新签名用 workMemo 独立密钥，不复用 Tether 的；只做 Windows / NSIS。安装包本身仍不做代码签名（Windows SmartScreen 可能提示）。

2026-12-16 新增（§15 Claude 会话联动与 AI 预填工时，用户已定）：一个任务关联一个 Claude 会话（可换），编辑弹窗与行/卡片快捷入口；下拉默认按任务目录过滤、可切“全部”，选中即关联、任务目录改为会话 cwd；未关联时“新开会话”由用户选目录（最近的 Claude 目录 + 浏览，默认任务目录），初始提示 = 标题 + 内容、确认前可改可清空，会话 id 与目录立即存到任务上；会话文件不在时提示“会话已不存在（可能已被清理）”并可新开；未装 Claude 隐藏入口；设置只读显示 Claude / Tether 检测状态。打开方式：Tether ≥ 0.8.2 用其 `--new` CLI，否则 Windows Terminal → pwsh → powershell → 新控制台。完成禅道任务时 AI 预填工时与完成说明（只预填，确认后才提交），提交匹配先任务号后时间窗口，规则估算的 2 小时 / 0.5 小时暂为代码常量、不进设置。**本地重新打开任务不会在禅道中重新激活**（维持 13.4 只回写“完成”的规则）。

2026-12-17 新增（§16 推送本地任务到禅道，用户已定）：逐条手动推送（编辑弹窗与行/卡片菜单“同步到禅道…”），只对非禅道条目、禅道已配置且选了项目时提供；弹窗选 项目 → 执行（只列所选项目下未关闭的执行，项目同名时自动预选最近的执行），任务名/描述/截止/优先级由条目带入可改，指派给我，类型默认“开发”，预计工时可选；建好后条目**转为禅道同步条目**（之后按 13.3 以禅道为准、完成自动回写），进行中的同时在禅道中「开始」，已完成的接着走完成工时流程；**飞书任务也能推；推后飞书记录不再同步到该条目**（也不会被重新新建），不回写飞书，飞书记录保持原样。数据库结构不变：已转出的飞书记录存 setting `feishu_transferred`。

2026-12-17 新增（§17 MCP，用户已定）：同一个程序 `workmemo.exe --mcp` 作为 stdio MCP 服务（不需要开着窗口）；开放全部业务功能、不含应用内 AI（补全、整理、生成总结、AI 查询、AI 预填工时、Agent；调用方本身就是大模型）；删除、同步写入、推送禅道、会回写飞书/禅道的完成等用两步确认（预览 + 一次性令牌）；在设置里一键注册到 Claude Code。实现时决定：手写最小 JSON-RPC（不引入 rmcp），GUI 每 2 秒查 `PRAGMA data_version` 刷新，MCP 的同步预览不调 AI 判定类型、不自动重试待回写（回写改由 `writeback_retry` 单独确认）。

3.5 / 3.6 待确认（当前按括号内默认处理）：

- Q13 已定：迁移时**不**把标签导入项目清单，标签保持原样。
- Q14 已定：**不做**合并，重复时给其一加别名、停用另一条。
- Q15 已定：Agent **可以**改名 / 停用 / 启用清单条目（工具 `update_dict_item`），与其他写操作一样须在确认卡中确认后执行。
- Q16 已定：预置 Kimi 默认模型**暂不改**，仍为 `kimi-k3`（官方已标为“上一代旗舰”、推荐 `kimi-k3.1-pro`），3.6 实测后再议。

## 13. 飞书 / 禅道同步设计（第 5 步）

### 13.1 流程

- 触发：只有列表页 [同步]；没有启动同步、定时同步。全局锁保证同一时刻只跑一个同步。
- 预览（`sync_preview`）：先重试 `pending_writeback` 非空的条目（直接写库，不需确认）→ 再分别拉取飞书、禅道（一个来源失败不影响另一个，错误汇总返回；失败的来源不计划“来源已移除”）→ 与本地对比出计划：新增 / 更新（字段前 → 后，含“来源已移除”恢复等标记变化）/ 完成（远端已完成或关闭）/ 来源已移除 → 新增条目由 AI 一次批量判定类型（13.3）。拉取结果**不写库**、项目清单也不动；计划连同各已有条目的本地指纹（`updated_at` 及主要字段）存 Rust 内存，以 `preview_id` 标识，新预览替换旧的。没有变化 → 空预览，直接记为已同步。所有请求走 reqwest，超时 30 秒；token 只存内存。
- 确认（`sync_apply(preview_id, selected_ids)`）：只写入勾选的条目，一个事务（新项目此时才加入清单）；本地指纹与预览时不同（预览后用户改过）或新增条目已存在 → 跳过并计入 `skipped`，其余照常写入；`preview_id` 过期/未知报错。取消 = 不调用，什么都不写；未勾选的不记住，下次同步再出现。
- Upsert 以 `(source, external_type, external_id)` 为键；远端已完成/关闭而本地不存在的，不新建。
- 禅道只拉取设置中所选的项目（2026-12-15）：未选任何项目时不拉取禅道（不发请求、不计划“来源已移除”），预览 `errors` 给出“禅道：请先在设置中选择禅道项目”；待回写重试照常。“来源已移除”只在所选项目范围内判定（按条目当前项目名是否为所选项目名），取消勾选的项目下的条目保持原样、不进预览，完成回写不受影响。

### 13.2 配置项（setting 表，均由 `get_settings` / `save_settings` 读写）

`sync_last_at`（最近一次同步完成时间，只读）；飞书：`feishu_enabled`、`feishu_app_id`、`feishu_app_secret`（掩码）、`feishu_open_id`（我在该应用下的 open_id）、`feishu_tables`（JSON 数组，每项 `{ app_token, table_id, assignee_field, status_field, done_value, title_field, content_field, due_field, project_field }`，`project_field` 可空；多表只是循环，成本低故支持）；禅道：`zentao_enabled`、`zentao_url`、`zentao_account`、`zentao_password`（掩码，明文存储同 api_key）、`zentao_projects`（所选项目，JSON 数组 `[{ id, name }]`，name 为保存时禅道上的项目名，同步条目的项目名即取它；禅道改名后重新获取并保存即更新）；§16：`feishu_transferred`（已推送到禅道的飞书记录，JSON 数组，元素为飞书 `external_id`；同步飞书时跳过这些记录，不在设置页显示）。

### 13.3 字段归属与状态映射

| 项目 | 规则 |
| --- | --- |
| 远端为准（只读） | `title`、`content`、`due_date`：禅道任务 `name`/`desc`/`deadline`，Bug `title`/`steps`/`deadline`（HTML 去标签转纯文本）；飞书取映射字段 |
| 项目 | 禅道任务、Bug 都取所选项目的名称（Bug 按自身 `project` 归属，无项目的不同步）；飞书取 `project_field`（文本或单选，未配置则不设）。名称不在清单则自动新增（启用），在清单（含停用）则直接引用。远端有值时以远端为准、弹窗中只读；远端为空时本地可改 |
| 本地可改 | `status`、`priority`、`tags`、`local_note`；同步不覆盖 |
| 远端完成/关闭 | 禅道任务 `done`/`closed`/`cancel`、Bug `resolved`/`closed`、飞书状态 = 完成值 → 本地置 `done`（写 `completed_at`）。本地重新打开后，若远端仍是完成状态，下次同步会再次置完成 |
| 不再属于我 | 远端改派他人或已不在结果集 → 保留条目，`sync_error = '来源已移除'`，状态不动；重新出现则清空 |
| 不在结果集 → 逐条单查（禅道，2026-12-16） | 所选项目范围内、本地未完成、却不在拉取结果中的条目（如任务完成后其执行被关闭，拉取跳过已关闭执行），预览时逐条 `GET /tasks/{id}` / `GET /bugs/{id}`（串行，每次同步最多 50 条，超出的本次不动并在预览提示中说明，下次继续；已标“来源已移除”的也查，排在最后）：远端已完成/关闭/取消（Bug 已解决/关闭）→ 进“完成”组，并按单查结果更新标题等远端字段（单查结果不在所选项目中时保留本地项目）；存在但未完成 → 来源已移除；404 / 已删除 → 来源已移除；网络或其他错误 → 本次不动，预览提示中说明。范围外的条目不单查 |
| 新条目默认值 | `type = task`、`priority = medium`、`source_channel` 为“飞书”/“禅道” |
| 类型（AI 判定，Q12） | 只对预览中的**新增**条目判定：每次预览把全部新增条目（标题 + 内容前 100 字）合成**一次** AI 请求（A7），id 为预览内编号，输出 `{"items":[{"id":1,"type":"task\|requirement"}]}`，Rust 端白名单校验（id 须为本次新增、type 须为枚举，其余丢弃）。判定结果显示在预览中，确认时按它新建；已在本地的条目从不重新判定，用户改过的类型永不覆盖。AI 未配置、调用失败或拿不准 → 工作事项（`task`） |

### 13.4 完成回写

- `set_memo_status(id, 'done', consumed_hours?)` 且 `source != local`：先提交本地状态，再调远端；失败则保留本地已完成，写 `sync_error`（原因）与 `pending_writeback`（如 `{"consumed":1}`），列表显示 ⚠，下次同步先重试，成功后两者清空。只回写“完成”，其他状态变更不回写。
- 禅道任务：`POST /api.php/v1/tasks/{id}/finish`，body `{ currentConsumed: 工时, left: 0, realStarted, finishedDate: "当前时间", comment: "由 workMemo 标记完成" }`。finish 需要 realStarted；未开始的任务取当前时间（2026-12-15 经用户在真实禅道上遇到的报错「实际开始不能为空」确认）：先 `GET /tasks/{id}`：若 `status` 已是 `done` / `closed` / `cancel`（如本地重新打开后再完成；重新打开不回写），不再 finish，视为回写成功（清空 `pending_writeback` 与回写 ⚠）；否则带回已有 realStarted——API 返回的是 UTC ISO（见 13.5），先换算为本地 `YYYY-MM-DD HH:MM:SS`（与 finishedDate 同格式同时区，晚于当前时间则取当前时间），为空 / `0000-00-00…` / 读取失败时取当前时间。原样带回 ISO 会被禅道按字符串比较判为「实际完成不能小于实际开始」（2026-12-15 用户真实遇到）。不发总消耗 `consumed`，以免覆盖已记录工时。
- 禅道 Bug：`POST /api.php/v1/bugs/{id}/resolve`，body `{ resolution: "fixed", resolvedBuild: "trunk", resolvedDate: "当前时间" }`；先 `GET /bugs/{id}`，`status` 已是 `resolved` / `closed` 时不再 resolve，视为回写成功。
- 飞书：`PUT …/records/{record_id}`，body `{ "fields": { 状态字段: 完成值 } }`；同一表的写请求串行，避免官方提示的写冲突（1254291）。

### 13.5 接口清单与授权

> 已于 2026-12-14 对照官方文档核实：禅道 RESTful API v1.0（zentao.net/book/api/1397、665、675、699、710、715、720、970、1181.html）及 go-zentao SDK（zentao skill）；飞书开放平台（open.feishu.cn：tenant_access_token、bitable-v1 record search / update、record-filter-guide、bitable-overview）。

| 平台 | 用途 | 接口 | 要点 |
| --- | --- | --- | --- |
| 禅道 | 取 token | `POST {url}/api.php/v1/tokens` | body `{account, password}` → `{token}`；后续请求头 `Token: <token>` |
| 禅道 | 测试连接 | `GET /api.php/v1/user` | 返回 `profile.account / realname` |
| 禅道 | 项目列表 | `GET /projects?page=&limit=` | 设置里勾选用；`{page, total, limit, projects: [{id, name, status, …}]}` |
| 禅道 | 我的任务 | 所选项目 → `GET /projects/{id}/executions` → `GET /executions/{id}/tasks` | **无“指派给我”接口**，遍历后按 `assignedTo` == 我的账号过滤；跳过 `status = closed` 的执行 |
| 禅道 | 我的 Bug | 所选项目 → `GET /projects/{id}/bugs` | 同上过滤，并按 Bug 的 `project` == 该项目过滤；`status`、`assignedTo` 兼容字符串与对象（如 `{account,…}`、`{code,name}`） |
| 禅道 | 完成任务 / 解决 Bug | `POST /tasks/{id}/finish`、`POST /bugs/{id}/resolve` | finish 必填 `currentConsumed`、`finishedDate`，未开始的任务还须 `realStarted`（2026-12-15 已在真实禅道确认）；resolve 必填 `resolution`（`fixed` = 已解决），`resolvedBuild` 可选（填 `trunk` = 主干） |
| 禅道 | 推送：建任务 / 开始（§16） | `POST /executions/{id}/tasks`、`POST /tasks/{id}/start` | 见 16.3（按文档/SDK/用户示例核实，未实测写入） |
| 飞书 | 取 token | `POST https://accounts.feishu.cn/oauth/v3/token` | `grant_type=client_credentials`、`client_id`、`client_secret` → `access_token`、`expires_in`（≤2 小时，按 `expires_in` 提前刷新；JWT 较长）。旧接口 `POST /open-apis/auth/v3/tenant_access_token/internal`（`app_id`/`app_secret`）官方标为历史版本、不推荐 |
| 飞书 | 查我的记录 | `POST /open-apis/bitable/v1/apps/{app_token}/tables/{table_id}/records/search?page_size=500&page_token=…` | body `{ field_names, filter: { conjunction: "and", conditions: [{ field_name: 负责人字段, operator: "is", value: [open_id] }] } }`；按 `has_more`/`page_token` 翻页；记录含 `record_id`、`fields`、`record_url`（存为 `external_url`）；限 20 次/秒 |
| 飞书 | 回写状态 | `PUT /open-apis/bitable/v1/apps/{app_token}/tables/{table_id}/records/{record_id}` | 增量更新；单选、文本字段值均为字符串（单选值不存在会自动新建选项，故完成值须与选项完全一致） |

飞书授权步骤：① 开发者后台给应用 `cli_xxxxxxxxxxxxxxxx` 开通 `bitable:app`（或 `base:record:retrieve` + `base:record:update`）；② 打开多维表格 →「…」→「…更多」→「添加文档应用」，搜索该应用并授予可编辑权限（应用须已开通至少一项多维表格权限才搜得到）；③ 若表格开启了高级权限，需给应用“可管理”或加入有读写权限的角色，否则报 1254302/1254304。表格 URL 须以 `feishu.cn/base/` 开头，从中解析 `app_token` 与 `table_id`；`feishu.cn/wiki/` 链接须走知识库节点接口取 `obj_token`，首版不支持，请手填 app_token。

> 已于 2026-12-15 对照真实禅道只读核实（只用 `POST /tokens` 登录与 GET；不含任何人名、标题）：
> - 列表分页：`/projects`、`/projects/{id}/executions`、`/executions/{id}/tasks`、`/projects/{id}/bugs`、`/products`、`/products/{id}/bugs` 均返回 `{page, total, limit, <列表键>: [...]}`；`page`、`limit` 参数生效（不传时 `limit = 20`，传 500 也照给），`total` 为总条数，第 2 页首条与第 1 页不同。
> - `GET /projects`：项目项含 `id`（int）、`name`、`status`（字符串：wait / doing / suspended / closed）、`hasProduct`、`parent`、`model` 等；**不含关联产品**。`GET /projects/{id}` 详情（64 个键）同样**没有 `products` 字段**，`GET /projects/{id}/products` 返回 404——取项目关联产品没有可用接口，故 Bug 改为直接按项目取：`GET /projects/{id}/bugs`（go-zentao SDK 的 `ListByProjects`）。
> - Bug 的 `project`：**整数项目 id**（不是对象），无项目时为 `0`（产品 Bug 列表中多数为 0）；`/projects/{id}/bugs` 返回的条目 `project` 全部等于该项目 id；`GET /bugs/{id}` 也是整数 `project`、无 `projectName`。
> - `assignedTo`：`/products/{id}/bugs` 与 `/executions/{id}/tasks` 中为对象 `{id, account, realname, avatar}`，`/projects/{id}/bugs` 中为账号字符串——两种都要兼容（按 `account` 取）。Bug / 任务的 `status` 为字符串；Bug `deadline` 可为 null。
> - 无权访问的项目：`/projects/{id}` 及其子列表返回 200 但内容为非 JSON 的跳转页（`text/html`），客户端按错误处理（该次禅道同步失败、不标“来源已移除”）。
> - 执行项含 `project` 字段；任务项含整数 `project`、`execution`。
> - 日期时间字段（如任务 `realStarted`、`finishedDate`）返回 **UTC ISO-8601**，如 `2026-12-15T10:08:12Z`（2026-12-15 在真实服务器确认）；写接口的时间我们按本地 `YYYY-MM-DD HH:MM:SS` 发送，禅道按字符串比较，故读来的时间带回前须换算为本地同格式（见 13.4）。

**未核实 / 风险**（开发时用真实环境先验证）：
- 禅道 finish 的 `currentConsumed` 官方标为 int，是否接受小数、是否接受 0（可能要求总消耗 > 0）未核实，见 Q10；resolve 不传 `resolvedBuild` 是否被服务端拒绝未核实，故固定传 `trunk`。
- 禅道 `external_url` 采用 `{url}/index.php?m=task&f=view&taskID={id}`（Bug 为 `m=bug&f=view&bugID=`），取决于服务器 URL 模式，未核实。
- 新 token 接口 `accounts.feishu.cn/oauth/v3/token` 若在本企业不可用，改用旧接口（仍在文档中）。
- 飞书人员字段多人时 `is` 是否等于“包含我”未核实（官方要求 `is` 只传一个 ID），见 Q11；`feishu.cn/base/` URL 中 `table_id` 的具体参数位置官方只给了截图，未核实，解析失败时提示手填。
- 飞书 search 返回的文本字段可能是字符串或 `[{type, text}]` 数组、日期字段可能为毫秒时间戳，返回格式未逐一核实，解析时兼容两种形式。
- 自建应用开通权限后是否需发布新版本才生效，本次查阅页面未写明。

## 14. 检查更新与发布流程

照 Tether（`src/updater.ts`、`src-tauri/tauri.conf.json`、`capabilities/updater.json`）实现，界面按本应用风格。

**客户端**

- `tauri-plugin-updater`（`native-tls`、`system-proxy`）+ `tauri-plugin-process`（安装后 `relaunch`）；权限 `updater:default`、`process:allow-restart`。
- `tauri.conf.json` 的 `plugins.updater`：`endpoints` 为 `https://github.com/tongxin-77/workMemo/releases/latest/download/latest.json`（只认正式 release，draft / prerelease 不算），`windows.installMode = "passive"`，`pubkey` 为更新签名公钥（当前是占位符 `REPLACE_WITH_WORKMEMO_UPDATER_PUBKEY`，换成真公钥前无法校验更新包）。
- 启动 3 秒后自动检查一次（设置 → 关于“启动时自动检查更新”可关，存 localStorage `workmemo.update.auto`）：有新版本且不是“跳过此版本”的版本时直接弹出更新对话框；失败 / 离线只写控制台。
- 设置 → 关于：显示当前版本，[检查更新] 显示“正在检查… / 已是最新版本 / 发现新版本 x / 检查失败：…”，发现新版本必弹对话框（不受跳过影响）。开发版（`is_debug`）不检查。
- 对话框：旧版本 → 新版本、发布日期、更新说明（`latest.json` 的 notes，取自 `CHANGELOG.md`）；[下载并安装] 显示下载进度，下载完 Windows 安装程序（passive）启动、应用自动退出，装完重新打开；[稍后] 下次启动再提示；[跳过此版本] 自动检查不再弹该版本。数据库在 app_data 目录，升级不受影响。

**发布**（照 Tether：本机构建、手动上传，不用 CI；完整步骤见 `.claude/skills/release/SKILL.md`）

- `npm run tauri` 经 `scripts/tauri.mjs` 调用 tauri CLI，除 `build` 外参数原样透传（`npm run tauri dev` 不变）。`build` 时若存在私钥 `%USERPROFILE%\.tauri\workmemo.key`，从 Windows 凭据管理器（普通凭据 `workmemo-updater-signing`）读密码，只经环境变量 `TAURI_SIGNING_PRIVATE_KEY` / `TAURI_SIGNING_PRIVATE_KEY_PASSWORD` 传给 tauri 子进程，并以 `--config` 开启 `createUpdaterArtifacts`，额外产出 `.sig`；已设置这两个环境变量时优先使用。找不到私钥时照常构建无签名安装包并警告。

1. 维护 `CHANGELOG.md`：`[未发布]` 条目移到 `## [X.Y.Z] - 日期` 段。
2. 同步改版本号：`package.json`、`src-tauri/tauri.conf.json`、`src-tauri/Cargo.toml`（三处一致，`Cargo.lock` 随构建更新）。
3. `npm run tauri build` → `src-tauri/target/release/bundle/nsis/workmemo_X.Y.Z_x64-setup.exe` 与 `.sig`。
4. `node scripts/latest-json.mjs X.Y.Z <路径>/latest.json`（signature 为 .sig 内容，notes 取 CHANGELOG 中该版本及更早各段，url 指向该 release 的安装包）；`--release-notes` 模式生成只含该版本段的 release 说明。
5. 提交、打标签 `vX.Y.Z` 并推送；`gh release create vX.Y.Z <安装包> <.sig> latest.json --repo tongxin-77/workMemo --notes-file … --latest`（正式 release，不能是 draft / prerelease）。
6. 验证：`curl -sL https://github.com/tongxin-77/workMemo/releases/latest/download/latest.json` 的 `version` 为新版本、`signature` 与本地 `.sig` 一致。

**签名密钥**（一次性；私钥不进仓库、不出现在日志）

1. `npx tauri signer generate -w "$env:USERPROFILE\.tauri\workmemo.key"`，按提示设密码。
2. `cmdkey /generic:workmemo-updater-signing /user:workmemo /pass`：把私钥密码存入 Windows 凭据管理器（交互输入，不进命令历史）。
3. 把输出的公钥（即 `workmemo.key.pub` 的内容）填入 `tauri.conf.json` 的 `plugins.updater.pubkey`，提交。
4. 私钥与密码备份到密码管理器：私钥丢失则已安装的版本再也无法自动更新（只能手动装新版）。不复用 Tether 的密钥：两个应用互相隔离，一方泄露不波及另一方。

## 15. Claude 会话联动与 AI 预填工时

> 2026-12-16 用户已定（见第 12 节）。代码：`src-tauri/src/claude.rs`（会话扫描、检测、打开命令）、`src-tauri/src/prefill.rs`（git 提交、规则估算、AI 预填）；前端 `WorkDirField.vue`、`ClaudeLink.vue`、`ClaudeNewDialog.vue`、`ClaudeChip.vue`、`HoursDialog.vue`、`utils/claude.ts`、`utils/claudeState.ts`。

### 15.1 会话文件（本地调查结论，内部格式）

- 位置：`<CLAUDE_CONFIG_DIR 或 %USERPROFILE%\.claude>\projects\<编码目录>\<session-id>.jsonl`；默认 30 天自动清理（`cleanupPeriodDays`）。
- 解析一律宽松：跳过未知类型和坏行；**cwd 取自记录本身，从不解码目录名**；没有 cwd 的会话无法打开，不列出。
- 只读需要的部分（会话文件合计可达数 GB）：开头 50 行取 `sessionId`、`cwd`、首条用户消息；标题从文件末尾往前按 256 KB 分块找，遇到的第一条 `{"type":"ai-title","aiTitle":…}` 即最后一条（找到即停，最多读 32 MB），其次最后一条 `{"type":"last-prompt","lastPrompt":…}`，再次首条用户消息（截断 60 字）。最后活动时间取文件修改时间。按 (路径, 修改时间, 大小) 缓存解析结果。实测本机 426 个会话：首次扫描约 1.8 秒（debug 构建），缓存后约 0.2 秒。
- custom-title 记录格式未核实，暂不使用。

### 15.2 关联与打开

- 一个任务一个会话（可换）：`memo.claude_session_id` + `memo.work_dir`（3.3）。关联、取消关联、改工作目录都即时写库、不改 `updated_at`（不影响同步与 Agent 确认卡的改动检测）。
- 工作目录与会话相互独立：可以只设目录不关联会话（`set_work_dir`，AI 预填工时照样按它查 git 提交，见 15.3）。规则：关联会话时任务**没有**工作目录 → 用会话 cwd 填上；**已有**且不同 → 保留，编辑弹窗提示“会话目录与工作目录不同”并可一键“改用会话目录”；取消关联**不**清目录；新开会话同样只在没有目录时存目录。
- 下拉：`claude_list_sessions` 取全部，前端按工作目录过滤（cwd 为该目录或其子目录，比较时统一分隔符、忽略大小写），可切“全部”；任务无目录或该目录下没有会话时默认“全部”。新开会话弹窗的目录默认工作目录。
- 打开已关联会话：`claude --resume <id>`，启动目录 = 会话自己的 cwd（Claude 按目录找会话，工作目录可能与之不同；会话记录里没有 cwd 时退回工作目录）；会话文件已不在 → “会话已不存在（可能已被清理）”，可新开。
- 新开会话：workMemo 生成 UUID v4，先存会话 id（及目录，规则同上），再启动 `claude --session-id <uuid> -n "<任务标题>" "<初始提示>"`（提示为空则不传）；启动失败撤销会话 id。
- 检测：Claude 取 `%USERPROFILE%\.local\bin\claude.exe`，否则 PATH；版本取 `claude --version`。Tether 取注册表 `HKCU\Software\Microsoft\Windows\CurrentVersion\Uninstall\tether` 的 `InstallLocation`（去引号）与 `DisplayVersion`，否则 `%LOCALAPPDATA%\tether\tether.exe`（版本未知 = 不支持）。wt / pwsh / powershell 在 PATH 与 `%LOCALAPPDATA%\Microsoft\WindowsApps` 中找。
- 打开方式（`std::process::Command` 逐个 `.arg()` + `.current_dir()`，不拼 `cmd /c` 字符串；构造为纯函数 `build_launch`，单测覆盖各路径）：

| 条件 | 命令 |
| --- | --- |
| Tether 版本 ≥ 0.8.2 | 续：`tether.exe --new --cwd <dir> --name <标题> --resume <id>`（已在 Tether 中打开的会话只切过去，`--name` 被忽略）；新：`tether.exe --new --cwd <dir> --name <标题> -- <claude.exe> --session-id <uuid> -n <标题> [<提示>]`。`--` 之后的参数不能含 `"`（Tether 拆分命令不认转义，否则退出码 2），故把其中的 `"` 成对换成中文引号 “ ”；等 Tether 进程最多 5 秒：非 0 退出则把 stderr 作为错误提示，仍在运行（首个实例）或退出码 0（转发给已运行实例）视为成功 |
| 否则有 wt.exe | `wt.exe -d <dir> <claude.exe> …`；参数中的 `;` 写成 `\;`（wt 的子命令分隔符），`"` 保留原文 |
| 否则 pwsh / powershell | `-NoLogo -NoExit -EncodedCommand <Base64(UTF-16LE)>`，脚本为 `& '<claude.exe>' '<参数>' …`，单引号字面量（`'` 及 ‘ ’ ‚ ‛ 双写），新控制台 |
| 都没有 | 直接在新控制台（CREATE_NEW_CONSOLE）运行 `claude.exe …`，不经 cmd |

### 15.3 完成禅道任务时 AI 预填（`ai_prefill_finish`）

- 时机：完成弹窗（含禅道拒绝后的重试）一打开就调用；期间显示“✨ AI 预填中…”，工时与说明可直接填写，用户改过的字段不被晚到的预填覆盖；**确认前不提交任何东西**。
- 禅道：用已保存的配置 `GET /tasks/{id}` 取 `estimate` / `consumed` / `left` / `realStarted`（失败则忽略）。
- 有工作目录时（只看 `memo.work_dir`，有没有关联会话都一样；`std::process::Command` 跑 `git -C <dir> …`，无窗口，10 秒超时；不是仓库、没装 git、没配 `user.email` 时按“无提交”处理）：只取“我的”提交（`--author=<该仓库 git config user.email>`，`-F -i`，`--no-merges`，最多 100 条），先取说明中引用任务号的（`#<id>` / `task#<id>` / `任务#<id>`，`#12` 不匹配 `#123`）；没有则取时间窗口：禅道 `realStarted`（换算本地时间），否则条目创建时间，至今。窗口按作者时间在 Rust 中过滤，不用 `git --since`（它按提交者时间且遇到乱序会提前停止）。每条取时间、标题、`--shortstat`。
- 规则估算：相邻提交间隔 > `GAP_HOURS`（2 小时）即分段，每段 = 末 − 首 + `PAD_HOURS`（0.5 小时），求和后按 0.5 取整（常量，暂不进设置）。
- AI：输入任务标题 / 内容（前 1000 字）/ 本地备注、禅道工时、规则估算、提交列表；输出 `{hours, basis, comment}`，校验：`hours` 为 0~24 的数（按 0.5 取整，越界报错）、`basis` 非空（≤ 200 字）、`comment` ≤ 1000 字。无提交时即原流程（只有禅道工时与任务内容）。
- 回退（AI 未配置 / 失败 / 校验不过）：有提交 → 规则估算，依据“规则估算：N 次提交、M 段工作，未经 AI”；否则禅道 `left` > 0 → 该值（≤ 24），依据“禅道剩余 X 小时，未经 AI”；否则 0。说明留空。
- 回写：完成说明随 `set_memo_status` / `update_memo` 的 `finish_comment` 写入待回写动作（`{"consumed":2.5,"comment":"…"}`），非空时替换 finish 的固定 `comment`“由 workMemo 标记完成”；重试时同样可改。
- 本地把已完成任务重新打开，**不会**在禅道中重新激活（13.4 只回写“完成”）。

### 15.4 未核实 / 风险

- 会话 JSONL 是 Claude Code 的内部格式，字段可能随版本变化；解析失败只会少显示标题，不影响打开。
- Tether 的 `--new` CLI 已随 0.8.2 发布（2026-12-16）；Tether 路径需装上 0.8.2 后实机验证。
- wt.exe 会把命令行重新拼给子进程，含换行的初始提示在 wt 路径下的表现需实机确认（pwsh / Tether 路径不受影响）。
- AI 估算的工时只作参考，最终以用户确认的值为准。

## 16. 推送本地任务到禅道

> 2026-12-17 用户已定（见第 12 节）。代码：`src-tauri/src/push.rs`（选项、校验、推送、本地转换）、`zentao.rs`（`list_executions` / `create_body` / `create_task` / `start_task`）、`sync.rs`（飞书跳过已转出记录）；前端 `PushDialog.vue`、`MemoMenu.vue`、`utils/push.ts`、`utils/pushState.ts`。数据库结构不变（`user_version` 仍为 3）。

### 16.1 流程

- 入口：编辑弹窗 [同步到禅道…]、时间线行 / 看板卡片的 [⋯] 菜单。只对 `source ≠ zentao` 的条目，且禅道已启用、配置完整（服务器/账号/密码）并选了项目时提供；Rust 端同样拒绝禅道条目。
- 打开弹窗即 `zentao_push_options`：逐个所选项目 `GET /projects/{id}/executions`，去掉 `closed`，按 `begin`、`id` 倒序；某个项目失败（如无权访问返回非 JSON）只在该项目上提示。
- 确认 `zentao_push`：校验 → `POST /executions/{eid}/tasks` → 失败则**本地什么都不变**，弹窗内显示“禅道创建任务失败（状态）：禅道原始错误”；成功 → 一个事务内本地转换（16.4）→ 本地是进行中则 `POST /tasks/{id}/start`。创建成功但本地转换失败（极少）时提示任务号并提醒勿重复推送。
- 本地已完成：转换时 `pending_writeback = {}`、`sync_error = 回写失败：尚未填写本次消耗工时`，前端随即打开完成工时窗（§15 AI 预填），确认后 `set_memo_status(done, 工时, 说明)` 即 13.4 的正常完成回写；取消则保留 ⚠，点 ⚠ 可补填（与“禅道拒绝”同样可点），点 [同步] 时也会按 13.4 重试。
- 「开始」失败：条目仍已转换，`sync_error = 回写失败：禅道「开始」失败（原因），完成时会补上实际开始时间`。**不自动重试**「开始」（偏离：现有回写重试只针对“完成”）；之后本地完成时 finish 自带 `realStarted`（13.4），回写成功即清除该 ⚠。

### 16.2 弹窗

顶部一行去向：`[本地|飞书] → [禅道] 项目 / 执行`（随选择变化）。字段：项目、执行（名称、起止、非进行中时标状态）、任务名*（← 标题）、类型（禅道 9 种，默认开发）、优先级（高/中/低 → pri 2/3/4）、截止*（← 截止时间；禅道必填，条目无截止时须选）、预计工时（可不填）、指派给（只读，= 设置中的禅道账号）、描述（← 内容）。底部说明推送后的变化（进行中会「开始」、已完成会接着填工时、飞书记录保持原样）。[取消] [在禅道中创建]。

### 16.3 接口（按文档/SDK/用户示例核实，未实测写入）

来源：禅道官方 RESTful API v1 文档 zentao.net/book/api/716.html（创建任务）、967.html（开始任务），v2 文档 post-tasks-2207.html（对照 `desc`）；go-zentao SDK `zentao/tasks.go`（`TaskCreateMeta`、`StartByID`）；用户可用示例 `example/tasks`（`-create`）、`example/novabatch*`、`task175` / `task248`（Create → StartByID → FinishByID）。2026-12-17 只读核对真实禅道 `GET /projects/{id}/executions`：`{page,total,limit,executions}`，执行项含 `id`(int)、`name`、`status`(str)、`begin` / `end`（`YYYY-MM-DD`）、`project`、`type`、`parent`、`openedDate`（UTC ISO）等。

| 项 | 文档 | SDK / 用户示例 | 采用 |
| --- | --- | --- | --- |
| 创建 `POST /executions/{id}/tasks` 必填 | `name`、`type`、`assignedTo`、`estStarted`、`deadline` | 示例均发这 5 项 + `pri`、`estimate` | 都发；`estStarted` = 今天（截止早于今天时取截止日） |
| `assignedTo` | string（例 `"admin"`） | `[]string{账号}`（SDK 类型与用户全部可用示例） | **数组 `[账号]`**（按用户可用示例） |
| `desc` | v1 文档请求体未列（只在响应中）；v2 列为可选 string | SDK 无 | 非空时发：纯文本转义 `& < >`、换行写 `<br />`（同步回来 `html_to_text` 还原）；**v1 是否接受未核实**，不接受时禅道任务描述为空 |
| `pri` / `estimate` | 可选 int / float | 示例 `pri: 3`，`estimate` 小数 | pri 2/3/4；estimate 只在填了时发 |
| 返回 | 新任务对象，`status = wait` | `TaskCreateMsg.id` | 取 `id`；2xx 但无 id 视为失败并提示到禅道核对 |
| 开始 `POST /tasks/{id}/start` | `left` 必填；`realStarted`、`consumed`、`assignedTo`、`comment` 可选；例 `realStarted: "2022-12-02 11:04:59"` | SDK / 示例只发 `comment`，且示例不检查 HTTP 状态（成功与否不能证明） | 发 `{realStarted: 本地 YYYY-MM-DD HH:MM:SS（同 13.4 的格式）, left, comment: "由 workMemo 开始"}`；`left` = 预计工时，未填为 1（禅道中剩余为 0 会直接完成任务）；不发总消耗 `consumed` |

### 16.4 本地转换

`source = zentao`、`external_type = task`、`external_id` = 新任务 id、`external_url` = `{url}/index.php?m=task&f=view&taskID={id}`（同 13.5 的未核实格式）、`project_id` = 所选禅道项目（按名称引用，不在清单则加入）且 `project_remote = 1`、标题/内容/截止/优先级 = 弹窗中确认的值、`synced_at` = 现在、`updated_at` = 现在（进行中的同步预览因指纹变化而跳过该条）。保留：状态、类型、标签、本地备注、渠道、提出人、工作目录、Claude 会话、AI 追问。之后按 13.3 以禅道为准（弹窗只读），完成按 13.4 自动回写；下次同步按 `(zentao, task, id)` 匹配到它（新任务在所选项目、指派给我）。

飞书条目：同一事务中把原 `external_id` 加入 `feishu_transferred`；同步飞书时先从拉取结果中去掉这些记录，故既不更新这条（已是禅道）条目，也不会重新新建，也不会标“来源已移除”。**不回写飞书，飞书记录保持原样**（状态不变、负责人不变）。如需重新同步该飞书记录，目前只能手动从 `feishu_transferred` 中删除（无界面）。

### 16.5 未核实 / 风险

- 以上写接口均未在真实禅道上实测（按用户规定只做了只读 GET）；首次真实推送请按回复中的清单核对。
- v1 创建是否接受 `desc`、是否同时接受字符串与数组形式的 `assignedTo`（文档写 string，按示例发数组）。
- 「开始」只按文档字段发送；`left` 默认 1 小时是为避免禅道把剩余 0 的任务直接完成，与用户实际剩余可能不符（禅道中可改）。
- “最近的执行”按开始日期倒序，可能预选到尚未开始（`wait`）的下一迭代；弹窗中可改。

## 17. MCP：让大模型调用 workMemo

> 2026-12-17 用户已定（见第 12 节）。代码：`src-tauri/src/mcp.rs`（协议、工具、两步确认、注册命令）、`mcp/tests.rs`；`db.rs`（`open`、`data_version`）、`lib.rs`（data_version 轮询）、`main.rs`（`--mcp` 分支）；前端 `Settings.vue` 的“MCP”分组。数据库结构不变（`user_version` 仍为 3）。

### 17.1 运行方式与协议

- `workmemo.exe --mcp`：`main` 在建 Tauri 应用之前判断参数，直接进入 stdio 服务（无窗口、无托盘、不检查更新，也不需要 GUI 开着）。一行一条 JSON-RPC 2.0 消息；**stdout 只写 JSON-RPC 响应**，日志写 stderr。正式版是 `windows_subsystem = "windows"`：客户端以管道启动时句柄照常继承（已用 GUI 子系统的小程序 + 管道实测），在控制台手动运行则看不到输出（不做 AttachConsole）。
- 手写最小实现，未引入 `rmcp`：工具 schema 与 Agent 一样手写 JSON，测试直接在进程内调 `handle`，也不增加依赖。
- 协议版本（2026-12-17 对照 modelcontextprotocol.io 规范 2026-07-28 / 2025-11-25）：旧握手 `initialize` 按客户端请求协商 2025-11-25 / 2025-06-18 / 2025-03-26 / 2024-11-05（其他取 2025-11-25）；新版 2026-07-28：`server/discover` 返回 `supportedVersions`，请求在 `_meta` 中带 `io.modelcontextprotocol/protocolVersion` 与 `clientCapabilities`（缺后者 → -32602，未知版本 → -32022 并列出支持的版本），结果带 `resultType: "complete"`，`tools/list` 另带 `ttlMs` / `cacheScope`。另支持 `ping`；通知不回复；未知方法 -32601，未知工具 -32602；参数校验失败、业务错误以 `isError: true` 的工具结果返回，便于模型自行修正。
- 数据库：与 GUI 相同的文件 `%APPDATA%\com.workmemo.app\workmemo.db`（Tauri 的 app_data_dir，identifier 取自 `tauri.conf.json`，单测核对），第一次调用工具时才打开，迁移同 GUI（`db::open` → `db::init`）。

### 17.2 工具

全部是现有函数的薄封装（新建/修改复用 Agent 的 `plan` / `execute`：枚举日期校验、项目/人员按名称解析、13.3 远端字段只读、字段“前 → 后”）。不含应用内 AI：`sync_preview` 不调 AI 判定类型（新增一律 task），总结与估工时由调用方自己完成。确认列：✓ = 两步确认，条件 = 会回写远端时才确认。

| 工具 | 确认 | 说明 |
| --- | --- | --- |
| `memo_list` | | 第 9 节 `list_memos` 的全部条件（类型、状态、标签、来源、项目/提出人名称或 id、待确认、关键字、截止/创建/完成日期范围）+ 分页（默认 50，≤ 200），返回精简行；§18 默认不返回已归档的，`include_archived = true` 时包含 |
| `memo_get` | | 全部字段 + `read_only_fields`（同步条目的标题/内容/截止，项目取自远端时含项目）+ `attachments`（备注引用的图片的本机绝对路径，备注原文中的 `att:` 引用不变；不支持经 MCP 上传图片） |
| `memo_create` | | 新建本地条目（只有 title 必填；新项目/人员名称加入清单） |
| `memo_update` | 条件 | 部分更新（含备注）；同步条目远端字段拒绝修改；同步条目改为已完成 → 确认后回写，禅道任务须带 `consumed_hours`，可带 `finish_comment` |
| `memo_set_status` | 条件 | 改状态；同步条目改为已完成、或已完成待回写时再次设为 done（重试） → 确认后回写（13.4） |
| `memo_delete` | ✓ | 物理删除；同步条目只删本地（远端仍指派给我时下次同步会再新增） |
| `memo_list_tags` / `work_dir_list` | | 已用标签 / 用过的工作目录 |
| `question_list` / `question_answer` / `question_dismiss` | | A5 待确认问题：列出、回答（新名称加入清单）、忽略 |
| `dict_list` / `dict_add` / `dict_update` | | 清单：列出（含引用数）、新增（同名停用项重新启用）、改名/改别名/停用/启用（重名拒绝） |
| `dict_delete` | ✓ | 仅引用数为 0 的可删，否则提示只能停用 |
| `summary_data` | | 日报/周报素材：`completed_at` 在 [from, to] 内的与当前进行中的条目（结构化，内容截 500 字） |
| `sync_preview` | | 拉取飞书/禅道并对比，返回预览与 `preview_id`，不写库；**不重试待回写** |
| `sync_apply` | ✓ | 写入预览中选中的条目（`sync_apply` 原逻辑：一个事务、本地改过的跳过） |
| `writeback_list` | | 待回写条目与失败原因 |
| `writeback_retry` | ✓ | 重试回写（可指定 ids） |
| `zentao_projects` | | 设置中所选的禅道项目与账号（本机数据） |
| `zentao_push_options` | | §16 推送选项（只读 GET 禅道） |
| `zentao_push` | ✓ | §16 推送：name/desc/deadline/pri/type 缺省取条目值，预览含将创建的任务与本地变化 |
| `work_dir_set` | | 设置/清除工作目录（须存在的绝对路径；不打开资源管理器） |
| `claude_list_sessions` | | 本机 Claude 会话（id、标题、cwd、最后活动），可按目录过滤 |
| `claude_link_session` / `claude_unlink_session` | | 关联 / 取消关联会话。**MCP 不启动任何终端或会话**，打开只能在 GUI 中进行（工具描述中写明） |
| `memo_git_commits` | | 工时估算材料：工作目录中“我的”提交、规则估算（15.3，不调 AI）、禅道工时（只读 GET） |
| `settings_get` | | 只读设置，密钥为既有掩码 |

### 17.3 两步确认

- 统一设计：同一个工具调两次。第一次（不带 `confirm_token`）只计算并返回 `{ confirmation_required, executed: false, confirm_token, expires_in_seconds: 300, preview, next_step }`，什么都不执行；`preview` 写明将发生什么（条目摘要、字段“前 → 后”、将写入飞书/禅道的内容如“任务 #301「完成」，本次消耗 2.5 小时，备注 …”）。工具描述与服务器 instructions 要求模型先把预览给用户看、得到同意后再用**完全相同的参数**加上令牌调用一次。
- 令牌：随机 UUID，只存本 MCP 进程内存，5 分钟有效，一次性（无论第二步校验成败，用过即作废），绑定工具名 + 规范化参数（对象键排序、去掉 `confirm_token`）+ 指纹。第二步重新计算预览，指纹 = 预览 + 所依据的完整数据（整条备忘 / 清单项 / 待回写列表）；`updated_at` 只精确到秒，故用完整数据比较，同一秒内的修改也能发现。不符即拒绝：无效/已用、已过期、属于别的工具、参数不同、预览后数据已变化，均提示“不带 confirm_token 重新调用获取新的预览”，且不执行。
- 适用：删除备忘、删除清单项、同步写入、推送到禅道、会回写的完成（含重试）、回写重试。其余本机写入（新建、普通修改、清单增改、回答问题、工作目录、会话关联）直接执行。

### 17.4 与 GUI 并发、刷新

- 两个进程各一个连接：`db::open` 设 `busy_timeout = 5 秒`（写写排队）并切到 WAL（读写互不阻塞；切换需独占，被占用时保持原模式继续、只写日志）。GUI 启动时同样走 `db::open`。
- GUI 刷新：后台线程每 2 秒查一次 `PRAGMA data_version`（只在**其他连接**提交后变化，GUI 自己的写入不触发），变了就发既有的 `memos-changed` 事件，列表、计数与清单随之刷新。比监视文件简单（WAL 下主文件不一定马上变化）。
- 内存状态各自独立：同步预览、Agent 会话只在各自进程中；GUI 的同步预览确认时若条目已被 MCP 改过，按 13.1 的指纹规则跳过。

### 17.5 注册与安全

- 设置 → MCP（10.4）：`mcp_status` 调 `claude mcp get workmemo`（会顺带做健康检查，即启动一次 `--mcp`），`mcp_register` 调 `claude mcp add --scope user workmemo -- <当前程序> --mcp`（参数已对照本机 `claude mcp add --help` 核实；已注册则先 `claude mcp remove workmemo`），`mcp_unregister` 调 `claude mcp remove workmemo`。claude.exe 按 15.2 的检测方式查找；`std::process::Command` 逐个参数、无窗口。开发版注册的是 `target\debug\workmemo.exe`，界面提示改用正式版重新注册。
- 安全：任何工具都不返回密钥（`settings_get` 只给既有掩码，单测扫描全部工具输出确认没有 API Key / App Secret / 禅道密码）；AI 不接触 SQL，参数一律按 schema 校验后走现有函数的参数化查询；远端写入只发生在两步确认之后；不启动终端、不打开资源管理器。
- 未核实 / 风险：Claude Code 尚未实际验证 2026-07-28 新版协议路径（当前客户端走 initialize）；`claude mcp get` 的输出格式（`Command:` / `Args:` 行）按本机 2.1.351 的输出解析，日后版本变化时状态可能显示不全（注册本身不受影响）；同一时刻 GUI 与 MCP 各自的“同一时刻只跑一个同步”锁互不知晓，同时同步时靠指纹跳过保证不写错。

## 18. 已完成归档与拖动排序

> 2026-12-21。代码：`db.rs`（迁移 3 → 4、`archive_memo` / `archive_finished` / `auto_archive` / `reorder_memo`、`list_memos` 的 `archived` 与 ORDER BY）、`commands.rs`、`mcp.rs`（`memo_list.include_archived`）、`sync.rs`（新增条目的 `sort_key`）；前端 `TimelineView.vue` / `BoardView.vue`（`vue-draggable-plus`）、`MemoList.vue`、`MemoCtxMenu.vue`、`MemoDetail.vue`、`Settings.vue`、`utils/due.ts`、`utils/scope.ts`。

### 18.1 归档

- `archived_at` 非空即已归档，不新增状态。done / shelved 可归档、可取消归档；改回 todo / doing（GUI、助手、MCP 都走 `set_memo_status` / `update_memo`）时同一条 UPDATE 清空 `archived_at`。同步只会把条目置为 done，不碰 `archived_at`，不会重新激活。
- 入口：右键菜单、详情抽屉的 [归档] / [取消归档]；底栏 [归档已完成（N）]（N = 未归档的 done + shelved，二次确认后批量归档）。
- 自动归档：设置“完成 N 天后自动归档”（setting `auto_archive_days`，0 = 关闭，默认关闭），完成日期 ≤ 今天 − N 天的 done 条目归档（已搁置的不自动归档）；在每次 `list_memos` 时执行（含启动后的首次加载），不设定时器。
- 可见性：全部 / 今日到期 / 待确认、筛选、看板、时间线、MCP `memo_list`（`include_archived = true` 时包含）默认排除已归档；左侧导航「归档」只列已归档的，可搜索、可与筛选行组合，按归档月份分组（看板视图下也显示该列表），不能拖动排序。日报 / 周报与 `summary_data` 照常统计已归档的。

### 18.2 拖动排序

- 排序：组内先按 `sort_key` 升序（空值排后），都为空的按原规则（时间线：截止日期、优先级；已完成组：完成时间倒序）。分组逻辑不变。
- `reorder_memo(id, before_id?, after_id?, group_ids)`：before / after 为落点上下相邻条目。两者都有 `sort_key` → 取中间值；只有一侧（组首 / 组尾）→ 相邻值 ∓ 1；相邻条目没有 `sort_key`，或间隔 < 1e-6 → 按 `group_ids`（拖动后该组的显示顺序）依次编号 1..n。只写涉及的行，不改 `updated_at`（不影响同步的改动检测）。
- 有关键字搜索或 AI 查询条件、或在「归档」视图时不能排序，底栏显示原因；看板此时仍可拖到另一列改状态（不写落点）。看板跨列：先走原改状态流程（禅道工时、回写确认），成功后再写落点；取消则卡片回到原列。


## 19. 会议记录（进行中）

> 2026-12-21，第 3 步：数据表、录音落盘、录音播放协议。第 4 步：实时转写与说话人粗标（`transcribe.rs`，见 19.4）。第 5 步：会后离线说话人分离校正（`diarize.rs`，见 19.5）。第 6 步：会议页面（见 19.6）。第 7 步：AI 纪要与待办转任务（见 19.7）。代码：`db.rs`（迁移 4 → 5）、`meeting.rs`（数据访问、崩溃恢复、wmrec、命令）、`recorder.rs`（录音）、`lib.rs`、`api/index.ts`。音频只在本机处理。

### 19.1 数据表（迁移 4 → 5）

- `meeting`：`title`、`project_id`（引用 project，删项目时置空）、`speaker_count`（参会人数，可空；MIGRATION_5 未发布，直接加在里面）、`started_at` / `ended_at`、`duration_ms`、`audio_file`（`<id>.wav`）、`status`（recording / processing / done / failed）、`summary`、`todos_json`、`created_at`。时间格式同其他表（本地时间 `YYYY-MM-DDTHH:MM:SS`）。
- `meeting_speaker`：`meeting_id`、`idx`、`label`、`person_id`（引用 person，删人员时置空），UNIQUE(meeting_id, idx)。
- `meeting_segment`：`meeting_id`、`start_ms`、`end_ms`、`text`、`speaker_idx`，索引 (meeting_id, start_ms)。
- 说话人和片段都对 meeting 设置 ON DELETE CASCADE（库已开启 `foreign_keys`）。删除会议时一并删除 `meetings/<id>.wav`。

### 19.2 录音流程

- `meeting_start(title, project_id?, speaker_count?)`：插入 status = recording 的会议，然后用 cpal 打开默认输入设备（WASAPI）。打不开时删除该记录，并返回中文错误（找不到设备、系统禁止访问、被独占等）。同一时间只允许一个录音。
- cpal 回调只把样本转成 f32 发进通道。录音线程依次做这些事：混成单声道，线性插值重采样到 16kHz，用 hound 追加写入 `<app_data_dir>/meetings/<id>.wav`（16k、mono、16-bit PCM），约每 100ms 推送一次 `meeting://level {meetingId, rms}`，最后把 16k 样本交给可选的下游钩子（第 4 步在这里接 VAD 和 ASR）。
- 麦克风静音检测：如果开头 3 秒的样本全是 0（多半是 Windows 隐私设置禁止桌面应用使用麦克风），推送一次 `meeting://silent {meetingId}`，由前端提示用户打开 `ms-settings:privacy-microphone`。
- `meeting_stop(id)`：finalize wav，等转写线程把 VAD 里剩余的音频识别完，再写入 `ended_at`、`duration_ms`，status 设为 processing 并在后台做离线校正（19.5）。录音线程出错时 status 设为 failed（条件 UPDATE，只改仍为 recording 的，避免两个 stop 并发时把已写入的 processing 和时长覆盖）。`meeting_start` / `meeting_stop` 是 async 命令，阻塞部分放在 `spawn_blocking`。
- 麦克风中途断开或写盘出错：cpal 报流错误（忽略 DeviceChanged / RealtimeDenied / Xrun）或写 wav 出错时录音循环推送 `Event::Lost` 并退出，finalize 照常执行（时长按实际写入的样本数；finalize 也失败时按文件实际大小 `repair_wav` 修复 wav 头），meeting.rs 另起线程按正常停止流程保存已录内容（同 `meeting_stop`），然后推送 `meeting://state {meetingId, status:'stopped', reason}`。
- 崩溃恢复：hound 只在 finalize 时写入长度字段。应用启动时，把仍为 recording 的会议按文件实际大小改写 RIFF 和 data 块长度（`repair_wav`），再按实际时长设为 done，`ended_at` 取 `started_at` 加上时长；没有可用录音的设为 failed。

### 19.3 wmrec 协议

- 用 `<audio src="http://wmrec.localhost/<id>.wav">` 播放（`api.meetingAudioUrl`）。只服务 `meetings/<正整数>.wav`，其他路径一律返回 403，文件不存在返回 404。
- 异步协议，在单独线程里读文件。支持 `Range`（`bytes=a-b`、`bytes=a-`、`bytes=-n`；没有 Range 头按 `bytes=0-` 处理），返回 206 和 `Content-Range`、`Accept-Ranges: bytes`、`Content-Type: audio/wav`，越界返回 416。单次响应最多 2 MB，不把整个文件读进内存。CSP 为 null，不需要放行。

### 19.4 实时转写与说话人粗标（第 4 步）

- `meeting_start` 先检查 4 个模型都已就绪，否则返回「请先在设置中下载会议转写模型」，不录音。随后在转写工作线程里加载模型，加载失败就删除会议记录并返回错误；成功后才打开麦克风。录音和转写一起成功，或者一起失败。
- 管线：录音线程把 16k 单声道样本经下游钩子发进通道（只复制，不阻塞），转写工作线程依次处理。sherpa-onnx 的封装类型都标了 Send + Sync，引擎对象仍然只在工作线程里创建和使用。钩子对象 Drop 时关闭通道并 join 工作线程，所以录音线程结束（wav 已 finalize）后会等转写冲刷完，`Recorder::stop` 返回时转写也已结束。核心 `Transcriber` 只吃 PCM，结果经回调传出，可以离线测试。
- VAD（Silero）：threshold 0.5、min_silence 0.3s、min_speech 0.25s、window 512、max_speech 15s（单句超过就强制切开）。min_silence 用 0.5s 时，样例里不同人之间的短停顿切不开。
- 识别：每句用 `OfflineRecognizer` + SenseVoice（language auto、use_itn 开），文字为空的丢弃。模型用 `sherpa-onnx-sense-voice-zh-en-ja-ko-yue-int8-2024-07-17`（163 MB）。没有用 2025-09-09 的包，因为它由粤语微调模型转换而来，不输出标点，ITN 也不生效（「九点」不会转成「9点」）。2024-07-17 的包有标点和 ITN，英文大小写和准确度更好，2 线程时 RTF 相同。
- 说话人：时长 ≥ 1s 的句子（以及第一句）用 CAM++ 提取声纹，单位化后交给 `SpeakerEmbeddingManager.search`；相似度 ≥ `SPEAKER_THRESHOLD`（0.6）就归入该说话人，并用累计平均更新其声纹（remove 再 add）；否则新建「说话人N」，同时写入 `meeting_speaker`。不足 1s 的句子沿用上一个说话人。在官方样例 `0-four-speakers-zh.wav` 上，阈值 0.5 分出 3 人，0.55–0.7 都稳定分出 4 人。
- 推理线程数 `NUM_THREADS = 2`。56.9s 样例的 RTF：1 线程约 0.07–0.10，2 线程约 0.05–0.07，4 线程约 0.04–0.05。2 线程处理 1 小时会议约 3–4 分钟（实时处理绰绰有余），再加线程收益很小，还会和录音、界面抢 CPU。
- 每句写入 `meeting_segment`（`start_ms` / `end_ms` 相对录音开始），然后推送 `meeting://segment {meetingId, id, startMs, endMs, text, speakerIdx, speakerLabel}`。新建说话人时先推送 `meeting://speaker {meetingId, idx, label}`。前端封装：`onMeetingSegment`、`onMeetingSpeaker`、`onMeetingState`。
- 测试：`WM_SHERPA_MODELS_ROOT`（models.rs 目录结构的模型根目录）和 `WM_SPEAKER_WAV`（多人样例）没有设置时跳过；`WM_SPEAKER_THRESHOLDS=0.5,0.6` 可以一次比较多个阈值。

### 19.5 会后离线说话人分离与校正（第 5 步）

- `meeting_stop` 在录音和转写冲刷完后把 status 设为 processing，推送 `meeting://state {meetingId, status:'processing', progress:0}`，再起后台线程：读整段 wav，跑 `OfflineSpeakerDiarization`（pyannote segmentation 3.0 `model.onnx` + CAM++，num_threads 2，min_duration_on 0.3s / off 0.5s、window_shift_ratio 0.1，均为官方默认）。进度来自 `process_with_callback`（每算完一块声纹回调一次，分段和聚类阶段没有进度），最快 500ms 推送一次。成功后 status = done，推送 `meeting://corrected {meetingId}`；分离没有分出任何说话段时保留实时标签，也设为 done；其他失败 status = failed，实时标签、录音、文字都不动（仍可生成纪要，19.7）。最后推送 `meeting://state` done / failed（失败原因在 reason）。没有片段的会议不跑分离，直接 done。
- 聚类：有 `speaker_count` 用 num_clusters，否则用阈值 `CLUSTER_THRESHOLD = 0.5`（官方默认）。四人样例上阈值 0.3 分出 6 人，0.4–0.6 稳定 4 人，0.7–0.9 为 3 人，0.5 正好居中。
- 校正（`diarize::plan` 纯算法 + `meeting::apply_correction` 单事务写库）：每句取时间重叠最长的簇（同簇多段累加），不重叠取最近的簇；簇按句子里首次出现的顺序重编号 0..n，没有句子的簇丢弃。人员继承：每个新簇按重叠时长给句子原来的说话人投票，得票最多的旧说话人已关联 person_id 且票数过半时，继承 person_id，用户改过名（label 不等于默认的「说话人N」）的连名字一起继承；同一个旧说话人只被票数最高的新簇继承。然后删掉重建该会议的 meeting_speaker，改写 meeting_segment.speaker_idx。没有分离结果时返回错误，不改动。
- `meeting_rediarize(id, speaker_count?)`：手动重新校正，speaker_count 覆盖已存的人数（不传为自动判断）。只在 done / failed 时可用（用条件 UPDATE 抢占为 processing，避免重复运行），录音中或校正中报错。校正中不允许删除会议。
- 崩溃恢复：启动时把 status = processing 的会议直接设为 done，保留实时标签。校正是单个事务，中途退出数据仍一致；不自动重跑，是为了避免启动就占满 CPU，以及校正本身导致的崩溃反复出现。需要时用 `meeting_rediarize` 手动重来。
- 性能（release、2 线程）：56.9s 样例离线分离耗时约 5–7s，RTF 约 0.09–0.13，1 小时会议约 6–8 分钟。整段音频一次读入内存（每小时约 230 MB f32）。
- 测试：`diarize.rs` 单测覆盖重叠最长、无重叠取最近、重编号、同簇累加、继承投票、不过半不继承、同一旧说话人只继承一次、无结果报错；`meeting.rs` 覆盖事务写库与失败不改动、没有说话段时保留实时标签设为 done、出错设为 failed；端到端 `e2e_rediarize_four_speakers`（同 19.4 的环境变量，`WM_DIAR_THRESHOLDS` 可比较阈值）：实时转写样例 → 关联人员并改名 → 模拟把最后一人误并入张三 → 校正后分回 4 人、张三只被一人继承。前端封装：`meetingRediarize`、`onMeetingCorrected`，`MeetingStateEvent` 增加 processing / done / failed 与 progress。

### 19.6 会议页面（第 6 步）

- 入口：左侧导航「会议」（`scope.ts` 的 `meeting`，排在「归档」之后）。选中时主区域换成 `MeetingView.vue`，顶栏保留（视图切换处显示「会议记录」），快速录入、筛选、时间线 / 看板、底栏不显示。录音中导航上显示「录音」小标。
- `MeetingView.vue`：录音中显示 `MeetingRecorder`，否则显示 `MeetingDetail`（选中某场）或 `MeetingList`。转写模型没有就绪时，在列表上方嵌入引导：「去下载」直接调用 `modelDownload` 并显示进度，「手动导入」选目录调用 `modelImport`；未就绪时「新建会议」不可用。设置里的「会议转写模型」区块同时打开（`SHOW_MEETING_MODELS = true`）。
- 列表：按开始时间倒序，显示标题、项目、日期、时长、状态（录音中 / 校正中 N% / 完成 / 失败），可重命名、删除（确认后删，录音中和校正中不能删）。新建：标题默认「会议 YYYY-MM-DD HH:mm」，项目可选（DictSelect），参会人数可选（1–100）。
- 录音中：实时字幕按句追加，句前为说话人标签（颜色由 `utils/meeting.ts` 的 `speakerHue` 按 idx 取色相，经 CSS 变量 `--h` 区分深浅主题），在底部附近时自动滚到底；音量条（rms 按 -60..0 dB 映射）、时长、停止。收到 `meeting://silent` 时提示并可打开 `ms-settings:privacy-microphone`（capabilities 只为这一个地址放行 `opener:allow-open-url`）。收到 `stopped` 时弹出原因并进入详情。
- 切页面不断录音：录音状态和事件监听放在模块级 store `utils/meetingState.ts`（`rec`、`meetingNav`、`meetingLive`），监听只注册一次、不随组件卸载取消，回到「会议」时直接显示 store 里的字幕。store 丢失（界面重新加载）而库里仍有 recording 的会议时，列表加载时用 `meetingGet` 接上已转写的句子；正在开始录音（`meeting_start` 未返回，此时库里已有 recording 记录，失败会被删除）时不接，接之前用 `meeting_recording_id()`（后端实际在录的会议 id）确认，判断为纯函数 `canAdopt`。
- 详情：标题、时间、时长、状态，校正中显示进度条；`meeting://corrected` 或校正结束后自动重新 `meetingGet`（进度事件只更新进度，不查库）。`<audio>` 用 `meetingAudioUrl`；逐句列表点击跳到该句开始播放，播放时按 `currentIndex`（二分找开始 ≤ t < 结束的句子，句间空隙不高亮）高亮当前句。说话人：改名、关联人员（`meeting_speaker_set`），句子上关联了人员显示人员名；校正中不可编辑。「重新校正」可填人数，调用 `meetingRediarize`。右侧「纪要和待办」见 19.7。
- 新命令 `meeting_speaker_set(meeting_id, idx, label?, person_id?)`：改 `meeting_speaker` 一行，整场生效（片段按 speaker_idx 引用）；label 为空恢复默认「说话人N」，person_id 为 null 取消关联；说话人不存在、人员不存在时报错且不改动。前端封装 `meetingSpeakerSet`。
- 测试：`tests/meeting.test.ts`（说话人颜色、当前播放句、时间格式、状态文字、说话人名、音量条）、`tests/nav.test.ts`（会议导航），`meeting.rs` 单测 `set_speaker_renames_and_links_person`。

### 19.7 AI 纪要与待办（第 7 步）

- 只把转写文字发给设置里的 AI 接口（用户已确认），音频不出本机。status = done 或 failed（校正失败，实时标签还在）的会议可以生成，录音中、校正中拒绝；没有句子时报错；未配置 AI 时报与其他 AI 功能相同的「AI 未配置…」。
- `meeting_summarize(id)`：逐句整理成「[m:ss] [说话人] 文字」（关联了人员用人员名，否则用 label，无说话人为「未识别」）。提示词 `ai::prompts::meeting_minutes(会议日期含星期, 清单)`：summary 为「议题 / 结论 / 分歧与待定」三节的 Markdown；todos 每项 `{title, content, owner, project, due_date, quote, time}`，owner / project 只能从启用清单选、选不到留空，相对日期按会议日期换算。time 是原话所在行的时间（让模型抄时间比算毫秒可靠；模型常原样返回「[1:05]」，`parse_time` 先去掉首尾方括号和空白），后端换算并对齐到最近的句子开始，存为 `start_ms`。
- 校验（`clean_todos`）：无标题的丢弃；owner / project 不在清单里置空（别名换本名）；due_date 不是合法 YYYY-MM-DD 置空；字段缺失容错。结果写入 `summary` 和 `todos_json`（每项 `index`（生成时的下标）、`memo_id: null`）。重新生成时纪要直接覆盖；待办由 `merge_todos` 合并：旧列表中 memo_id 非空的项原样保留在前，新待办中标题与保留项规范化后（去首尾空白与标点、忽略大小写）相同的丢弃，其余追加，整体重新编 `index`（前端按新列表的 index 调用转任务，所以仍然对得上）。
- 长会议：逐句文字超过 `MINUTES_CHUNK_CHARS`（12000 字符，按字符数近似 token）时按时间顺序切段（不拆句），每段单独总结，再用 `prompts::MEETING_MERGE` 合并各段纪要；各段待办直接拼接后统一编号。ai.rs 没有上下文长度设置，所以用常量。请求超时 180 秒（其他 AI 功能 30 秒）。
- `meeting_todo_to_memo(meeting_id, index, overrides?)`：建 type = task、status = todo、渠道「会议」的条目；提出人 / 项目按清单名称映射为 person_id / project_id，due_date 照填；内容为待办说明 +「来自会议《标题》 m:ss」+ 引用原话。overrides `{title, person_id, project_id, due_date}` 整组覆盖。建条目和回写 memo_id 在同一事务；已有 memo_id 且条目还在时直接返回该条目（条目被删了则重新创建）。批量由前端逐项调用。
- 前端（`MeetingDetail.vue` 右侧）：「生成纪要」/「重新生成」（覆盖前确认，提示已转为任务的待办会保留），生成中 loading；纪要用 `MdView` 渲染；待办显示标题、负责人、项目、截止和原话，点原话从 start_ms 播放；「编辑」可改标题、负责人（DictSelect）、项目、截止日期后「转为任务」，已转换显示「已转为任务 #id」；「全部转为任务」。转换后 `meetingLive.memos` 自增，`MemoList` 据此刷新列表与计数。封装：`meetingSummarize`、`meetingTodoToMemo`；纯函数 `parseTodos`、`todoDraft`。
- 测试：`meeting.rs` 覆盖显示名与时间格式、分段、AI 输出校验、mock AI 的完整总结（单段与多段合并）、重新生成保留已转换待办并去重、状态拒绝、转任务的字段映射 / 来源文本 / memo_id 回写 / 幂等 / overrides；`tests/meeting.test.ts` 覆盖 `parseTodos`、`todoDraft`、`canAdopt`。

### 19.8 构建依赖：sherpa-onnx 预编译库

- `sherpa-onnx` 2.0.4 默认 static feature，`sherpa-onnx-sys` 的 build.rs 在构建时下载预编译静态库：`sherpa-onnx-v2.0.4-win-x64-static-MT-Release-lib.tar.bz2`（约 130 MB），地址 `https://github.com/k2-fsa/sherpa-onnx/releases/download/v2.0.4/<文件名>`。解压缓存在 `src-tauri/target/sherpa-onnx-prebuilt/`（压缩包与解压目录都在这里），已存在 `lib` 目录时不再下载；首次构建或 `cargo clean` / 删除 target 后会重新下载。升级 sherpa-onnx 版本时文件名中的版本号随之变化。
- 直连 GitHub 很慢时两种办法（build.rs 已核实）：
  - 走代理：下载用 ureq 并开启 `try_proxy_from_env`，读取 `ALL_PROXY` / `HTTPS_PROXY` / `HTTP_PROXY`（大小写均可）。
  - 预先下载：设置 `SHERPA_ONNX_ARCHIVE_DIR` 为压缩包所在目录，build.rs 从中复制同名文件（文件名必须与上面一致，找不到时报错，不回退到下载）。另有 `SHERPA_ONNX_LIB_DIR` 可直接指定已解压的 `lib` 目录，跳过下载与解压。

```powershell
# 方式一：构建时走本机代理（端口按自己的代理改）
$env:HTTPS_PROXY = "http://127.0.0.1:7897"
npm run tauri build

# 方式二：先下载压缩包，再交给构建脚本
$name = "sherpa-onnx-v2.0.4-win-x64-static-MT-Release-lib.tar.bz2"
New-Item -ItemType Directory -Force "$env:USERPROFILE\sherpa-onnx-archive" | Out-Null
curl.exe -L -x http://127.0.0.1:7897 -o "$env:USERPROFILE\sherpa-onnx-archive\$name" "https://github.com/k2-fsa/sherpa-onnx/releases/download/v2.0.4/$name"
$env:SHERPA_ONNX_ARCHIVE_DIR = "$env:USERPROFILE\sherpa-onnx-archive"
npm run tauri build
```
