//! 3.6 Agent 对话（设计文档 5.3）：会话只在内存，模型通过工具读写备忘。
//! - 工具都是现有 db 函数的薄封装，枚举/日期复用 A4 白名单校验，AI 不接触 SQL。
//! - 一次模型回复里的读工具立即执行；只要含写工具，就把该回复中所有写调用合成一张确认卡，
//!   用户“确认执行”后才在一个事务里执行。
//! - 请求按 5.1 的约定：不带 response_format / temperature / parallel_tool_calls / max_tokens，
//!   tool_choice 只用 auto，不流式；assistant 消息原样保存并回传（含 reasoning_content）。

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

use rusqlite::Connection;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tauri::{AppHandle, Emitter, State};

use crate::ai::{self, Dict, QueryOut};
use crate::commands::Db;
use crate::db::{self, AiConfig, DictInput, Memo, MemoInput};
use crate::sync::Remotes;

/// 每次 agent_send / agent_confirm 内最多的模型请求数
pub const MAX_STEPS: usize = 8;
/// 单次请求超时（思考模型较慢）
pub const TIMEOUT: Duration = Duration::from_secs(60);
/// 上下文：最多保留最近 10 轮，估算输入 ≤ 约 24k 字符（含工具定义与系统提示）
const MAX_ROUNDS: usize = 10;
const MAX_CHARS: usize = 24_000;
/// 单个工具结果上限
const MAX_RESULT: usize = 8_000;
/// 一张确认卡最多的写操作数
const MAX_ITEMS: usize = 50;
/// get_memo 返回的内容截断长度
const CONTENT_LIMIT: usize = 2_000;

const CANCELLED: &str = "用户已取消";
const STALE: &str = "条目已被修改，请重新发起";
const TOO_MANY_STEPS: &str = "步骤过多已停止，请拆分指令";
const WRITE_TOOLS: [&str; 5] = ["create_memo", "update_memo", "set_memo_status", "delete_memo", "update_dict_item"];

// ---------------------------------------------------------------- 提示词与工具定义

fn system_prompt(today: &str) -> String {
    format!(
        r#"你是 workMemo 备忘录的助手，帮用户查询和整理工作备忘。今天是 {today}，一周从周一开始。
规则：
- 只能通过工具读写备忘；不得编造条目 id，需要 id 时先用 list_memos / get_memo 查询。
- 枚举值：type 为 task（工作事项）/ requirement（需求，别人提出的）；status 为 todo（待处理）/ doing（进行中）/ done（已完成）/ shelved（已搁置）；priority 为 high / medium / low；日期一律 YYYY-MM-DD。
- 写操作（create_memo、update_memo、set_memo_status、delete_memo、update_dict_item）都会先给用户看确认卡，用户点“确认执行”后才生效。要改多条时，在同一次回复里一并发出全部写调用，合成一张确认卡。
- 项目、提出人只用清单内的名称（可用 list_projects / list_people 查看）；清单外的新名称会在确认卡中标“新建”，确认后加入清单。
- 改名、改别名、停用、启用项目或人员用 update_dict_item，同样需要确认。
- 从飞书/禅道同步来的条目（get_memo 中 source 不是 local）标题、内容、截止时间以远端为准，不能修改；状态、优先级、标签可改，改为已完成会自动回写远端。
- 工具结果为“用户已取消”时，不要自行重试该操作；为“错误：…”时，修正参数后重试或向用户说明。
- 回答用简洁中文，可分行，不用 Markdown 表格。"#
    )
}

fn tool(name: &str, desc: &str, props: Value, required: &[&str]) -> Value {
    json!({
        "type": "function",
        "function": {
            "name": name,
            "description": desc,
            "parameters": {"type": "object", "properties": props, "required": required},
        }
    })
}

/// 工具定义（JSON Schema）
fn tools() -> Value {
    let s = |d: &str| json!({"type": "string", "description": d});
    let id = json!({"type": "integer", "description": "条目 id（来自 list_memos / get_memo）"});
    let ty = json!({"type": "string", "enum": ["task", "requirement"], "description": "task 工作事项 / requirement 需求"});
    let st = json!({"type": "string", "enum": ["todo", "doing", "done", "shelved"]});
    let pri = json!({"type": "string", "enum": ["high", "medium", "low"]});
    let memo_fields = |with_status: bool| {
        let mut p = json!({
            "title": s("标题，1~200 字"),
            "content": s("详细内容，支持 Markdown"),
            "type": ty,
            "priority": pri,
            "project": s("项目名称（清单内名称；新名称会新建；空字符串 = 清空）"),
            "person": s("提出人姓名（清单内名称或别名；新名称会新建；空字符串 = 清空）"),
            "channel": s("沟通渠道，如 飞书、会议、口头、禅道、邮件"),
            "due_date": s("截止日期 YYYY-MM-DD；空字符串 = 清空"),
            "tags": s("标签，逗号分隔"),
            "local_note": s("备注，支持 Markdown（同步条目的备注只存本地，同步不覆盖）"),
        });
        if with_status {
            p["status"] = st.clone();
        }
        p
    };
    let mut update_props = memo_fields(true);
    update_props["id"] = id.clone();
    json!([
        tool(
            "list_memos",
            "按条件查询备忘，返回精简行与匹配总数 total。条件均可省略。",
            json!({
                "type": ty,
                "status": {"type": "array", "items": st, "description": "状态列表；“未完成”= [\"todo\",\"doing\"]"},
                "tag": s("标签（整词匹配）"),
                "source": s("渠道或提出人姓名（模糊匹配）"),
                "project": s("项目名称（须为清单内名称）"),
                "person": s("提出人姓名（须为清单内名称或别名）"),
                "created_from": s("创建日期起 YYYY-MM-DD"),
                "created_to": s("创建日期止 YYYY-MM-DD"),
                "due_from": s("截止日期起 YYYY-MM-DD"),
                "due_to": s("截止日期止 YYYY-MM-DD"),
                "keyword": s("标题、内容、提出人中的关键字"),
                "limit": {"type": "integer", "minimum": 1, "maximum": 50, "description": "最多返回条数，默认 50"},
            }),
            &[],
        ),
        tool("get_memo", "按 id 取单条备忘的全部字段（内容超过 2000 字截断）。", json!({"id": id}), &["id"]),
        tool("list_projects", "列出启用的项目清单。", json!({}), &[]),
        tool("list_people", "列出启用的人员清单（含别名）。", json!({}), &[]),
        tool("create_memo", "新建一条备忘（需用户确认）。", memo_fields(false), &["title"]),
        tool("update_memo", "修改一条备忘，只传要改的字段（需用户确认）。", update_props, &["id"]),
        tool("set_memo_status", "只改状态（需用户确认）。", json!({"id": id, "status": st}), &["id", "status"]),
        tool("delete_memo", "删除一条备忘（需用户确认，不可恢复）。", json!({"id": id}), &["id"]),
        tool(
            "update_dict_item",
            "项目/人员清单条目改名、改别名、停用或启用（需用户确认）。重名会被拒绝。",
            json!({
                "kind": {"type": "string", "enum": ["project", "person"]},
                "id": {"type": "integer", "description": "清单条目 id（来自 list_projects / list_people）"},
                "name": s("新名称"),
                "aliases": s("新别名，逗号分隔，仅人员"),
                "active": {"type": "boolean", "description": "false = 停用，true = 启用"},
            }),
            &["kind", "id"],
        ),
    ])
}

// ---------------------------------------------------------------- 会话与返回给前端的视图

/// 确认卡中一个字段的“前 → 后”
#[derive(Debug, Clone, Serialize)]
pub struct Change {
    pub field: String,
    pub before: String,
    pub after: String,
    /// 清单外的新项目/人员，确认后新建
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub is_new: bool,
}

/// 确认卡中的一项。op：create / update / status / delete / dict
#[derive(Debug, Clone, Serialize)]
pub struct CardItem {
    pub op: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub memo_id: Option<i64>,
    pub title: String,
    pub changes: Vec<Change>,
    /// 第 5 步：同步的禅道任务 → 已完成，前端显示“本次消耗工时”输入，随 agent_confirm 的 hours 传回（5.3、13.4）
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub needs_hours: bool,
}

/// 对话中的确认卡；state：pending / done / cancelled / failed
#[derive(Debug, Clone, Serialize)]
pub struct CardView {
    pub action_id: String,
    pub items: Vec<CardItem>,
    pub state: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub error: String,
}

/// 面板中的一条消息；role：user / assistant / card / notice（系统提示，如步数超限、回复失败）
#[derive(Debug, Clone, Serialize)]
pub struct ViewMsg {
    pub role: String,
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub card: Option<CardView>,
}

impl ViewMsg {
    fn new(role: &str, text: &str) -> Self {
        ViewMsg { role: role.into(), text: text.into(), card: None }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct PendingView {
    pub action_id: String,
    pub items: Vec<CardItem>,
}

#[derive(Debug, Clone, Serialize)]
pub struct AgentView {
    pub messages: Vec<ViewMsg>,
    pub pending: Option<PendingView>,
}

/// 清单条目引用：已有 id，或确认时新建的名称
#[derive(Debug, Clone, PartialEq)]
enum Ref {
    Id(i64),
    New(String),
}

/// 部分更新；外层 None = 不改，`Some(None)` = 清空
#[derive(Debug, Clone, Default)]
pub(crate) struct Patch {
    title: Option<String>,
    content: Option<String>,
    r#type: Option<String>,
    status: Option<String>,
    priority: Option<String>,
    project: Option<Option<Ref>>,
    person: Option<Option<Ref>>,
    channel: Option<String>,
    due_date: Option<Option<String>>,
    tags: Option<String>,
    /// 备注（所有条目可改；同步条目的只存本地）
    local_note: Option<String>,
}

/// 待确认的写操作；stamp 为出卡时的 updated_at（清单条目无此列，用名称/别名/启用三元组代替）。
/// §17 MCP 复用 plan / execute（校验、远端字段只读、字段“前 → 后”）
#[derive(Debug, Clone)]
pub(crate) enum Op {
    Create(Patch),
    Update { id: i64, stamp: String, patch: Patch },
    Status { id: i64, stamp: String, status: String },
    Delete { id: i64, stamp: String },
    Dict { kind: String, id: i64, stamp: (String, String, bool), name: String, aliases: Option<String>, active: bool },
}

/// 一个工具调用的结果：已有结果，或第 i 个待确认写操作
#[derive(Debug, Clone)]
enum Slot {
    Done(String),
    Write(usize),
}

#[derive(Debug, Clone)]
struct Call {
    id: String,
    name: String,
    args: String,
}

#[derive(Debug, Clone)]
struct Pending {
    action_id: String,
    calls: Vec<(Call, Slot)>,
    ops: Vec<Op>,
    items: Vec<CardItem>,
}

/// 会话内容：原样保存的模型消息（不含 system）、面板显示的消息、待确认操作
#[derive(Debug, Clone, Default)]
struct Work {
    messages: Vec<Value>,
    display: Vec<ViewMsg>,
    pending: Option<Pending>,
    seq: u64,
}

/// `State<Mutex<AgentSession>>`：busy 保证同一时刻只跑一个请求；epoch 在清空时递增，丢弃清空前发出的循环结果
#[derive(Default)]
pub struct AgentSession {
    work: Work,
    busy: bool,
    epoch: u64,
}

pub type Agent = Mutex<AgentSession>;

fn view(w: &Work) -> AgentView {
    AgentView {
        messages: w.display.clone(),
        pending: w.pending.as_ref().map(|p| PendingView { action_id: p.action_id.clone(), items: p.items.clone() }),
    }
}

fn begin(agent: &Agent) -> Result<(Work, u64), String> {
    let mut s = agent.lock().map_err(|e| e.to_string())?;
    if s.busy {
        return Err("助手正在处理上一条消息，请稍候".into());
    }
    s.busy = true;
    Ok((s.work.clone(), s.epoch))
}

fn finish(agent: &Agent, epoch: u64, work: Work) -> AgentView {
    let mut s = agent.lock().unwrap_or_else(|e| e.into_inner());
    s.busy = false;
    if s.epoch == epoch {
        s.work = work;
    }
    view(&s.work)
}

// ---------------------------------------------------------------- 上下文预算

/// 单个工具结果超过 8k 字符时截断
fn truncate(s: String) -> String {
    if s.chars().count() <= MAX_RESULT {
        return s;
    }
    let mut t: String = s.chars().take(MAX_RESULT).collect();
    t.push_str("\n…（已截断，请缩小筛选）");
    t
}

/// 按“轮”（一条用户消息到最终回复，含其中的 tool 消息）从最旧处裁剪：最多 10 轮，估算 ≤ 24k 字符；
/// 只在用户消息处切开，所以 tool_call / tool 配对不会被拆开；当前一轮永远保留
fn trim(messages: &mut Vec<Value>, fixed: usize) {
    let starts: Vec<usize> = (0..messages.len()).filter(|&i| messages[i]["role"] == "user").collect();
    let Some(&last) = starts.last() else { return };
    let size = |from: usize| fixed + messages[from..].iter().map(|m| m.to_string().chars().count()).sum::<usize>();
    let mut k = starts.len().saturating_sub(MAX_ROUNDS);
    while starts[k] != last && size(starts[k]) > MAX_CHARS {
        k += 1;
    }
    messages.drain(..starts[k]);
}

// ---------------------------------------------------------------- 工具：参数与读工具

fn parse_args<T: DeserializeOwned>(s: &str) -> Result<T, String> {
    let s = if s.trim().is_empty() { "{}" } else { s };
    serde_json::from_str(s).map_err(|e| format!("参数不合法：{e}"))
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct ListArgs {
    r#type: Option<String>,
    status: Option<Vec<String>>,
    tag: Option<String>,
    source: Option<String>,
    project: Option<String>,
    person: Option<String>,
    created_from: Option<String>,
    created_to: Option<String>,
    due_from: Option<String>,
    due_to: Option<String>,
    keyword: Option<String>,
    limit: Option<i64>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct IdArgs {
    id: i64,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct MemoArgs {
    id: Option<i64>,
    title: Option<String>,
    content: Option<String>,
    r#type: Option<String>,
    status: Option<String>,
    priority: Option<String>,
    project: Option<String>,
    person: Option<String>,
    channel: Option<String>,
    due_date: Option<String>,
    tags: Option<String>,
    local_note: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct StatusArgs {
    id: i64,
    status: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct DictArgs {
    kind: String,
    id: i64,
    name: Option<String>,
    aliases: Option<String>,
    active: Option<bool>,
}

fn brief(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        return s.to_string();
    }
    let mut t: String = s.chars().take(n).collect();
    t.push('…');
    t
}

fn read_tool(conn: &Connection, name: &str, args: &str) -> Result<Value, String> {
    match name {
        "list_memos" => {
            let a: ListArgs = parse_args(args)?;
            let q = QueryOut {
                r#type: a.r#type,
                status: a.status,
                tag: a.tag,
                source: a.source,
                project: a.project,
                person: a.person,
                created_from: a.created_from,
                created_to: a.created_to,
                due_from: a.due_from,
                due_to: a.due_to,
                keyword: a.keyword,
            };
            let f = ai::validate_query(&q, &Dict::load(conn)?)?;
            // A4 遇到清单外名称时忽略该条件；Agent 若照此执行会把条件放宽（随后可能批量改错），故报错
            if !f.unknown.is_empty() {
                return Err(format!(
                    "不在启用清单中的名称：{}。请先用 list_projects / list_people 确认名称",
                    f.unknown.join("、")
                ));
            }
            let mut q = ai::to_list_query(&f);
            q.page_size = a.limit.unwrap_or(50).clamp(1, 50);
            let r = db::list_memos(conn, &q)?;
            let rows: Vec<Value> = r
                .list
                .iter()
                .map(|m| {
                    json!({"id": m.id, "title": m.title, "type": m.r#type, "status": m.status, "priority": m.priority,
                           "project": m.project_name, "person": m.person_name, "due_date": m.due_date})
                })
                .collect();
            Ok(json!({"total": r.total, "list": rows}))
        }
        "get_memo" => {
            let a: IdArgs = parse_args(args)?;
            let m = db::get_memo(conn, a.id)?;
            let content = if m.content.chars().count() > CONTENT_LIMIT {
                format!("{}…（已截断）", m.content.chars().take(CONTENT_LIMIT).collect::<String>())
            } else {
                m.content.clone()
            };
            Ok(json!({
                "id": m.id, "title": m.title, "type": m.r#type, "status": m.status, "priority": m.priority,
                "project": m.project_name, "person": m.person_name, "channel": m.source_channel,
                "due_date": m.due_date, "tags": m.tags, "content": content,
                "created_at": m.created_at, "updated_at": m.updated_at, "completed_at": m.completed_at,
                // 第 5 步：同步条目的标题/内容/截止只读（13.3）
                "source": m.source, "sync_error": m.sync_error, "local_note": m.local_note,
            }))
        }
        "list_projects" => {
            let _: HashMap<String, Value> = parse_args(args)?;
            let v: Vec<Value> = db::list_dict(conn, "project", false)?
                .iter()
                .map(|d| json!({"id": d.id, "name": d.name, "memo_count": d.memo_count}))
                .collect();
            Ok(json!(v))
        }
        "list_people" => {
            let _: HashMap<String, Value> = parse_args(args)?;
            let v: Vec<Value> = db::list_dict(conn, "person", false)?
                .iter()
                .map(|d| json!({"id": d.id, "name": d.name, "aliases": d.aliases, "memo_count": d.memo_count}))
                .collect();
            Ok(json!(v))
        }
        _ => Err(format!("未知工具：{name}")),
    }
}

// ---------------------------------------------------------------- 写工具：校验 → 待确认操作 + 卡片项

/// 清单名称 → 引用：本名（含停用）精确匹配 → 人员别名唯一匹配（启用项）→ 新建；空 = 清空
fn resolve(conn: &Connection, kind: &str, name: &str) -> Result<Option<Ref>, String> {
    let n = name.trim();
    if n.is_empty() {
        return Ok(None);
    }
    if n.chars().count() > 50 {
        return Err("名称不能超过 50 字".into());
    }
    let all = db::list_dict(conn, kind, true)?;
    if let Some(d) = all.iter().find(|d| d.name == n) {
        return Ok(Some(Ref::Id(d.id)));
    }
    if kind == "person" {
        if let Some(d) = Dict::load(conn)?.person(n) {
            return Ok(Some(Ref::Id(d.id)));
        }
    }
    Ok(Some(Ref::New(n.to_string())))
}

fn patch_of(conn: &Connection, a: &MemoArgs) -> Result<Patch, String> {
    let mut p = Patch::default();
    if let Some(t) = &a.title {
        let t = t.trim();
        if t.is_empty() || t.chars().count() > 200 {
            return Err("标题长度需为 1~200 字".into());
        }
        p.title = Some(t.to_string());
    }
    p.content = a.content.clone();
    p.local_note = a.local_note.clone();
    p.r#type = ai::check_enum("type", ai::text(&a.r#type), &ai::TYPES)?;
    p.status = ai::check_enum("status", ai::text(&a.status), &ai::STATUSES)?;
    p.priority = ai::check_enum("priority", ai::text(&a.priority), &ai::PRIORITIES)?;
    if let Some(n) = &a.project {
        p.project = Some(resolve(conn, "project", n)?);
    }
    if let Some(n) = &a.person {
        p.person = Some(resolve(conn, "person", n)?);
    }
    p.channel = a.channel.as_deref().map(|s| s.trim().to_string());
    if let Some(d) = &a.due_date {
        p.due_date = Some(ai::check_date("due_date", ai::text(&Some(d.clone())))?);
    }
    if let Some(t) = &a.tags {
        let mut out: Vec<&str> = Vec::new();
        for t in t.split([',', '，', '、']).map(str::trim) {
            if !t.is_empty() && !out.contains(&t) {
                out.push(t);
            }
        }
        p.tags = Some(out.join(","));
    }
    Ok(p)
}

const FIELDS: [(&str, &str); 11] = [
    ("title", "标题"),
    ("type", "类型"),
    ("status", "状态"),
    ("priority", "优先级"),
    ("project", "项目"),
    ("person", "提出人"),
    ("channel", "渠道"),
    ("due_date", "截止"),
    ("tags", "标签"),
    ("content", "内容"),
    ("local_note", "备注"),
];

pub(crate) fn label(field: &str, v: &str) -> String {
    let l = match (field, v) {
        ("type", "task") => "工作事项",
        ("type", "requirement") => "需求",
        ("status", "todo") => "待处理",
        ("status", "doing") => "进行中",
        ("status", "done") => "已完成",
        ("status", "shelved") => "已搁置",
        ("priority", "high") => "高",
        ("priority", "medium") => "中",
        ("priority", "low") => "低",
        _ => v,
    };
    l.to_string()
}

fn shown_memo(m: &Memo, f: &str) -> String {
    match f {
        "title" => m.title.clone(),
        "type" => label(f, &m.r#type),
        "status" => label(f, &m.status),
        "priority" => label(f, &m.priority),
        "project" => m.project_name.clone().unwrap_or_default(),
        "person" => m.person_name.clone().unwrap_or_default(),
        "channel" => m.source_channel.clone(),
        "due_date" => m.due_date.clone().unwrap_or_default(),
        "tags" => m.tags.clone(),
        "local_note" => m.local_note.clone(),
        _ => m.content.clone(),
    }
}

fn ref_name(conn: &Connection, kind: &str, r: &Option<Ref>) -> Result<(String, bool), String> {
    Ok(match r {
        None => (String::new(), false),
        Some(Ref::New(n)) => (n.clone(), true),
        Some(Ref::Id(id)) => {
            let name = db::list_dict(conn, kind, true)?.into_iter().find(|d| d.id == *id).map(|d| d.name);
            (name.unwrap_or_else(|| format!("#{id}")), false)
        }
    })
}

/// 补丁中某字段的展示值；None = 补丁不改该字段
fn shown_patch(conn: &Connection, p: &Patch, f: &str) -> Result<Option<(String, bool)>, String> {
    let plain = |v: &Option<String>| v.clone().map(|v| (v, false));
    Ok(match f {
        "title" => plain(&p.title),
        "type" => p.r#type.as_deref().map(|v| (label(f, v), false)),
        "status" => p.status.as_deref().map(|v| (label(f, v), false)),
        "priority" => p.priority.as_deref().map(|v| (label(f, v), false)),
        "project" => p.project.as_ref().map(|r| ref_name(conn, "project", r)).transpose()?,
        "person" => p.person.as_ref().map(|r| ref_name(conn, "person", r)).transpose()?,
        "channel" => plain(&p.channel),
        "due_date" => p.due_date.as_ref().map(|d| (d.clone().unwrap_or_default(), false)),
        "tags" => plain(&p.tags),
        "local_note" => plain(&p.local_note),
        _ => plain(&p.content),
    })
}

/// 字段“前 → 后”：新建（old = None）列出全部非空字段；修改只列出真正变化的字段
fn changes(conn: &Connection, old: Option<&Memo>, p: &Patch) -> Result<Vec<Change>, String> {
    let mut out = Vec::new();
    for (f, name) in FIELDS {
        let Some((after, is_new)) = shown_patch(conn, p, f)? else { continue };
        let before = old.map(|m| shown_memo(m, f)).unwrap_or_default();
        if (old.is_some() && before == after && !is_new) || (old.is_none() && after.is_empty()) {
            continue;
        }
        let (before, after) = if f == "content" { (brief(&before, 60), brief(&after, 60)) } else { (before, after) };
        out.push(Change { field: name.into(), before, after, is_new });
    }
    Ok(out)
}

/// 同步的禅道任务从未完成改为已完成：卡片该行要填本次消耗工时
fn needs_hours(m: &Memo, new_status: Option<&str>) -> bool {
    m.source == "zentao" && m.external_type.as_deref() == Some("task") && m.status != "done" && new_status == Some("done")
}

/// 13.3：同步条目的标题、内容、截止（项目取自远端时含项目）以远端为准，拒绝修改
fn check_remote_fields(m: &Memo, p: &Patch) -> Result<(), String> {
    if !m.is_synced() {
        return Ok(());
    }
    let mut bad = Vec::new();
    if p.title.as_ref().is_some_and(|t| *t != m.title) {
        bad.push("标题");
    }
    if p.content.as_ref().is_some_and(|c| *c != m.content) {
        bad.push("内容");
    }
    if p.due_date.as_ref().is_some_and(|d| *d != m.due_date) {
        bad.push("截止");
    }
    if m.project_remote && p.project.as_ref().is_some_and(|r| *r != m.project_id.map(Ref::Id)) {
        bad.push("项目");
    }
    if bad.is_empty() {
        return Ok(());
    }
    let src = if m.source == "feishu" { "飞书" } else { "禅道" };
    Err(format!(
        "条目 {} 是从{src}同步的，{}以{src}为准、不能在本地修改（下次同步会覆盖）；可以改状态、优先级、标签等本地字段，或请用户去{src}里改",
        m.id,
        bad.join("、")
    ))
}

pub(crate) fn plan(conn: &Connection, name: &str, args: &str) -> Result<(Op, CardItem), String> {
    let item = |op: &str, memo_id: Option<i64>, title: &str, changes: Vec<Change>| CardItem {
        op: op.into(),
        memo_id,
        title: title.into(),
        changes,
        needs_hours: false,
    };
    match name {
        "create_memo" => {
            let a: MemoArgs = parse_args(args)?;
            if a.id.is_some() {
                return Err("create_memo 不接受 id".into());
            }
            let mut p = patch_of(conn, &a)?;
            let title = p.title.clone().ok_or("缺少标题 title")?;
            p.r#type.get_or_insert_with(|| "task".into());
            p.status.get_or_insert_with(|| "todo".into());
            p.priority.get_or_insert_with(|| "medium".into());
            let ch = changes(conn, None, &p)?;
            Ok((Op::Create(p), item("create", None, &title, ch)))
        }
        "update_memo" => {
            let a: MemoArgs = parse_args(args)?;
            let id = a.id.ok_or("缺少 id")?;
            let cur = db::get_memo(conn, id)?;
            let p = patch_of(conn, &a)?;
            check_remote_fields(&cur, &p)?;
            let ch = changes(conn, Some(&cur), &p)?;
            if ch.is_empty() {
                return Err(format!("条目 {id} 与当前值相同，无需修改"));
            }
            let mut it = item("update", Some(id), &cur.title, ch);
            it.needs_hours = needs_hours(&cur, p.status.as_deref());
            Ok((Op::Update { id, stamp: cur.updated_at.clone(), patch: p }, it))
        }
        "set_memo_status" => {
            let a: StatusArgs = parse_args(args)?;
            let status = ai::check_enum("status", ai::text(&Some(a.status)), &ai::STATUSES)?.ok_or("缺少 status")?;
            let cur = db::get_memo(conn, a.id)?;
            if cur.status == status {
                return Err(format!("条目 {} 已是{}", a.id, label("status", &status)));
            }
            let ch = vec![Change {
                field: "状态".into(),
                before: label("status", &cur.status),
                after: label("status", &status),
                is_new: false,
            }];
            let mut it = item("status", Some(a.id), &cur.title, ch);
            it.needs_hours = needs_hours(&cur, Some(&status));
            Ok((Op::Status { id: a.id, stamp: cur.updated_at.clone(), status }, it))
        }
        "delete_memo" => {
            let a: IdArgs = parse_args(args)?;
            let cur = db::get_memo(conn, a.id)?;
            Ok((Op::Delete { id: a.id, stamp: cur.updated_at.clone() }, item("delete", Some(a.id), &cur.title, Vec::new())))
        }
        "update_dict_item" => {
            let a: DictArgs = parse_args(args)?;
            let all = db::list_dict(conn, &a.kind, true)?;
            let what = if a.kind == "project" { "项目" } else { "人员" };
            let cur = all.iter().find(|d| d.id == a.id).ok_or_else(|| format!("{what}清单中没有 id {}", a.id))?;
            let name = a.name.as_deref().map(str::trim).unwrap_or(&cur.name).to_string();
            if name.is_empty() || name.chars().count() > 50 {
                return Err("名称长度需为 1~50 字".into());
            }
            if let Some(o) = all.iter().find(|d| d.id != a.id && d.name == name) {
                return Err(format!("已有同名的『{name}』{}，不能重名", if o.active { "" } else { "（已停用）" }));
            }
            if a.kind == "project" && a.aliases.is_some() {
                return Err("项目没有别名".into());
            }
            let aliases = a.aliases.as_deref().map(|s| db::normalize_aliases(&name, s));
            let active = a.active.unwrap_or(cur.active);
            let on = |b: bool| if b { "启用" } else { "停用" }.to_string();
            let mut ch = Vec::new();
            if name != cur.name {
                ch.push(Change { field: "名称".into(), before: cur.name.clone(), after: name.clone(), is_new: false });
            }
            if let Some(al) = aliases.as_ref().filter(|al| **al != cur.aliases) {
                ch.push(Change { field: "别名".into(), before: cur.aliases.clone(), after: al.clone(), is_new: false });
            }
            if active != cur.active {
                ch.push(Change { field: "状态".into(), before: on(cur.active), after: on(active), is_new: false });
            }
            if ch.is_empty() {
                return Err(format!("{what}『{}』与当前值相同，无需修改", cur.name));
            }
            let op = Op::Dict {
                kind: a.kind.clone(),
                id: a.id,
                stamp: (cur.name.clone(), cur.aliases.clone(), cur.active),
                name,
                aliases,
                active,
            };
            Ok((op, item("dict", None, &format!("{what}「{}」", cur.name), ch)))
        }
        _ => Err(format!("未知工具：{name}")),
    }
}

// ---------------------------------------------------------------- 执行（一个事务）

fn take_ref(conn: &Connection, kind: &str, r: &Option<Ref>) -> Result<Option<i64>, String> {
    match r {
        None => Ok(None),
        Some(Ref::Id(id)) => Ok(Some(*id)),
        Some(Ref::New(n)) => db::ensure_dict_item(conn, kind, n).map(Some),
    }
}

fn apply_patch(conn: &Connection, m: &mut MemoInput, p: &Patch) -> Result<(), String> {
    if let Some(v) = &p.title {
        m.title = v.clone();
    }
    if let Some(v) = &p.content {
        m.content = v.clone();
    }
    if let Some(v) = &p.r#type {
        m.r#type = v.clone();
    }
    if let Some(v) = &p.status {
        m.status = v.clone();
    }
    if let Some(v) = &p.priority {
        m.priority = v.clone();
    }
    if let Some(r) = &p.project {
        m.project_id = take_ref(conn, "project", r)?;
    }
    if let Some(r) = &p.person {
        m.person_id = take_ref(conn, "person", r)?;
    }
    if let Some(v) = &p.channel {
        m.source_channel = v.clone();
    }
    if let Some(v) = &p.due_date {
        m.due_date = v.clone();
    }
    if let Some(v) = &p.tags {
        m.tags = v.clone();
    }
    if let Some(v) = &p.local_note {
        m.local_note = Some(v.clone());
    }
    Ok(())
}

/// 先校验所有条目未被改过，再在一个事务里依次执行；任何一步失败整卡回滚
pub(crate) fn execute(conn: &Connection, ops: &[Op]) -> Result<Vec<String>, String> {
    let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
    for op in ops {
        match op {
            Op::Update { id, stamp, .. } | Op::Status { id, stamp, .. } | Op::Delete { id, stamp } => {
                if db::get_memo(conn, *id).map(|m| m.updated_at) != Ok(stamp.clone()) {
                    return Err(STALE.into());
                }
            }
            Op::Dict { kind, id, stamp, .. } => {
                let cur = db::list_dict(conn, kind, true)?.into_iter().find(|d| d.id == *id);
                if cur.map(|d| (d.name, d.aliases, d.active)).as_ref() != Some(stamp) {
                    return Err(STALE.into());
                }
            }
            Op::Create(_) => {}
        }
    }
    let mut out = Vec::new();
    for op in ops {
        let r = match op {
            Op::Create(p) => {
                let mut m: MemoInput = serde_json::from_value(json!({"title": ""})).map_err(|e| e.to_string())?;
                apply_patch(conn, &mut m, p)?;
                let m = db::create_memo(conn, &m)?;
                json!({"ok": true, "id": m.id, "title": m.title})
            }
            Op::Update { id, patch, .. } => {
                let mut m = MemoInput::from_memo(&db::get_memo(conn, *id)?);
                apply_patch(conn, &mut m, patch)?;
                db::update_memo(conn, *id, &m)?;
                json!({"ok": true, "id": id})
            }
            Op::Status { id, status, .. } => {
                db::set_memo_status(conn, *id, status)?;
                json!({"ok": true, "id": id, "status": status})
            }
            Op::Delete { id, .. } => {
                db::delete_memo(conn, *id)?;
                json!({"ok": true, "id": id, "deleted": true})
            }
            Op::Dict { kind, id, name, aliases, active, .. } => {
                let input = DictInput { id: Some(*id), name: name.clone(), aliases: aliases.clone(), active: *active };
                let d = db::save_dict_item(conn, kind, &input)?;
                json!({"ok": true, "kind": kind, "id": d.id, "name": d.name, "active": d.active})
            }
        };
        out.push(r.to_string());
    }
    tx.commit().map_err(|e| e.to_string())?;
    Ok(out)
}

// ---------------------------------------------------------------- 循环

fn tool_calls(msg: &Value) -> Vec<Call> {
    let Some(arr) = msg["tool_calls"].as_array() else { return Vec::new() };
    arr.iter()
        .map(|c| Call {
            id: c["id"].as_str().unwrap_or_default().to_string(),
            name: c["function"]["name"].as_str().unwrap_or_default().to_string(),
            args: match &c["function"]["arguments"] {
                Value::String(s) => s.clone(),
                Value::Null => String::new(),
                other => other.to_string(),
            },
        })
        .collect()
}

fn tool_msg(c: &Call, content: String) -> Value {
    // name：Kimi 文档的 tool 消息示例带 name，DeepSeek/Qwen 示例不带；带上对三家都无害
    json!({"role": "tool", "tool_call_id": c.id, "name": c.name, "content": content})
}

/// 读工具立即执行；写工具校验后合成待确认操作。校验失败的调用直接得到“错误：…”结果
fn process(db: &Db, calls: Vec<Call>) -> (Vec<(Call, Slot)>, Vec<Op>, Vec<CardItem>) {
    let (mut slots, mut ops, mut items) = (Vec::new(), Vec::new(), Vec::new());
    let conn = match db.lock() {
        Ok(c) => c,
        Err(e) => {
            let slots = calls.into_iter().map(|c| (c, Slot::Done(format!("错误：{e}")))).collect();
            return (slots, ops, items);
        }
    };
    for c in calls {
        let slot = if WRITE_TOOLS.contains(&c.name.as_str()) {
            if ops.len() >= MAX_ITEMS {
                Slot::Done(format!("错误：一张确认卡最多 {MAX_ITEMS} 项，请分批操作"))
            } else {
                match plan(&conn, &c.name, &c.args) {
                    Ok((op, item)) => {
                        ops.push(op);
                        items.push(item);
                        Slot::Write(ops.len() - 1)
                    }
                    Err(e) => Slot::Done(format!("错误：{e}")),
                }
            }
        } else {
            Slot::Done(match read_tool(&conn, &c.name, &c.args) {
                Ok(v) => truncate(v.to_string()),
                Err(e) => format!("错误：{e}"),
            })
        };
        slots.push((c, slot));
    }
    (slots, ops, items)
}

/// 发一次请求，返回首条 assistant 消息（原样，含 reasoning_content 等未知字段）
async fn request(cfg: &AiConfig, body: &Value) -> Result<Value, String> {
    let v = ai::post(cfg, body, TIMEOUT).await?;
    let choice = &v["choices"][0];
    let mut msg = choice["message"].clone();
    if !msg.is_object() {
        return Err("AI 没有返回内容".into());
    }
    if msg.get("role").is_none_or(Value::is_null) {
        msg["role"] = json!("assistant");
    }
    let empty = tool_calls(&msg).is_empty() && msg["content"].as_str().is_none_or(|s| s.trim().is_empty());
    if empty && choice["finish_reason"] == "length" {
        return Err("AI 回复被截断（finish_reason = length），可换用其他模型".into());
    }
    Ok(msg)
}

enum Outcome {
    Done(Vec<String>),
    Cancelled,
    Failed(String),
}

/// 待确认操作结束：每个调用回一条 tool 消息，卡片改为只读状态
fn resolve_pending(w: &mut Work, p: Pending, outcome: Outcome) {
    for (c, slot) in &p.calls {
        let content = match (slot, &outcome) {
            (Slot::Done(s), _) => s.clone(),
            (Slot::Write(i), Outcome::Done(r)) => r[*i].clone(),
            (Slot::Write(_), Outcome::Cancelled) => CANCELLED.to_string(),
            (Slot::Write(_), Outcome::Failed(e)) => format!("错误：执行失败：{e}（整张确认卡均未执行）"),
        };
        w.messages.push(tool_msg(c, content));
    }
    let (state, error) = match outcome {
        Outcome::Done(_) => ("done", String::new()),
        Outcome::Cancelled => ("cancelled", String::new()),
        Outcome::Failed(e) => ("failed", e),
    };
    if let Some(card) = w.display.iter_mut().filter_map(|m| m.card.as_mut()).find(|c| c.action_id == p.action_id) {
        card.state = state.into();
        card.error = error;
    }
}

async fn run(w: &mut Work, db: &Db, cfg: &AiConfig, today: &str) -> Result<(), String> {
    let system = system_prompt(today);
    let tools = tools();
    let fixed = system.chars().count() + tools.to_string().chars().count();
    for _ in 0..MAX_STEPS {
        trim(&mut w.messages, fixed);
        let mut messages = vec![json!({"role": "system", "content": system})];
        messages.extend(w.messages.iter().cloned());
        let body = json!({"model": cfg.model, "messages": messages, "tools": tools, "tool_choice": "auto"});
        let msg = request(cfg, &body).await?;
        let calls = tool_calls(&msg);
        let text = msg["content"].as_str().unwrap_or_default().trim().to_string();
        w.messages.push(msg);
        if calls.is_empty() {
            w.display.push(ViewMsg::new("assistant", if text.is_empty() { "（AI 没有返回内容）" } else { &text }));
            return Ok(());
        }
        if !text.is_empty() {
            w.display.push(ViewMsg::new("assistant", &text));
        }
        let (slots, ops, items) = process(db, calls);
        if ops.is_empty() {
            for (c, slot) in slots {
                if let Slot::Done(s) = slot {
                    w.messages.push(tool_msg(&c, s));
                }
            }
            continue;
        }
        w.seq += 1;
        let action_id = format!("a{}", w.seq);
        let card = CardView { action_id: action_id.clone(), items: items.clone(), state: "pending".into(), error: String::new() };
        w.display.push(ViewMsg { role: "card".into(), text: String::new(), card: Some(card) });
        w.pending = Some(Pending { action_id, calls: slots, ops, items });
        return Ok(());
    }
    w.display.push(ViewMsg::new("notice", TOO_MANY_STEPS));
    Ok(())
}

/// 追加用户消息并跑循环。卡片待确认时又发新消息，视为取消该卡。失败时会话回到发送前
pub async fn send(db: &Db, agent: &Agent, cfg: &AiConfig, today: &str, text: &str) -> Result<AgentView, String> {
    let text = text.trim();
    if text.is_empty() {
        return Err("请输入内容".into());
    }
    let (mut w, epoch) = begin(agent)?;
    let snapshot = w.clone();
    if let Some(p) = w.pending.take() {
        resolve_pending(&mut w, p, Outcome::Cancelled);
    }
    w.messages.push(json!({"role": "user", "content": text}));
    w.display.push(ViewMsg::new("user", text));
    match run(&mut w, db, cfg, today).await {
        Ok(()) => Ok(finish(agent, epoch, w)),
        Err(e) => {
            finish(agent, epoch, snapshot);
            Err(e)
        }
    }
}

/// 执行或取消待确认操作并继续循环；返回 (视图, 是否写入了数据)。
/// 第 5 步：hours 为禅道任务 memo_id → 本次消耗工时；执行后同步条目改为已完成的随即回写（13.4），失败在面板提示
#[allow(clippy::too_many_arguments)]
pub async fn confirm(
    db: &Db,
    agent: &Agent,
    cfg: &AiConfig,
    today: &str,
    action_id: &str,
    approve: bool,
    hours: &HashMap<String, f64>,
    remotes: &Remotes,
) -> Result<(AgentView, bool), String> {
    let (mut w, epoch) = begin(agent)?;
    let Some(p) = w.pending.take_if(|p| p.action_id == action_id) else {
        finish(agent, epoch, w);
        return Err("该确认卡已失效，请重新发起".into());
    };
    let mut changed = false;
    if approve {
        let touched: Vec<i64> = p
            .ops
            .iter()
            .filter_map(|op| match op {
                Op::Update { id, .. } | Op::Status { id, .. } => Some(*id),
                _ => None,
            })
            .collect();
        let res = db.lock().map_err(|e| e.to_string()).and_then(|conn| {
            let r = execute(&conn, &p.ops)?;
            for id in &touched {
                if let Some(h) = hours.get(&id.to_string()) {
                    crate::sync::set_consumed(&conn, *id, *h)?;
                }
            }
            Ok(r)
        });
        match res {
            Ok(r) => {
                changed = true;
                resolve_pending(&mut w, p, Outcome::Done(r));
                for id in touched {
                    if let Err(e) = crate::sync::flush(db, remotes, id).await {
                        w.display.push(ViewMsg::new("notice", &format!("条目 {id} {e}；列表中显示 ⚠，下次同步会重试")));
                    }
                }
            }
            Err(e) => resolve_pending(&mut w, p, Outcome::Failed(e)),
        }
    } else {
        resolve_pending(&mut w, p, Outcome::Cancelled);
    }
    // 写入已提交，收尾回复失败也不回滚，只在面板提示
    if let Err(e) = run(&mut w, db, cfg, today).await {
        w.display.push(ViewMsg::new("notice", &format!("AI 回复失败：{e}")));
    }
    Ok((finish(agent, epoch, w), changed))
}

// ---------------------------------------------------------------- Commands

#[tauri::command]
pub async fn agent_send(db: State<'_, Db>, agent: State<'_, Agent>, text: String) -> Result<AgentView, String> {
    let (cfg, today) = ai::prepare(&db)?;
    send(&db, &agent, &cfg, &today, &text).await
}

#[tauri::command]
pub async fn agent_confirm(
    app: AppHandle,
    db: State<'_, Db>,
    agent: State<'_, Agent>,
    action_id: String,
    approve: bool,
    hours: Option<HashMap<String, f64>>,
) -> Result<AgentView, String> {
    let (cfg, today) = ai::prepare(&db)?;
    let remotes = Remotes::load(&*db.lock().map_err(|e| e.to_string())?)?.0;
    let hours = hours.unwrap_or_default();
    let (view, changed) = confirm(&db, &agent, &cfg, &today, &action_id, approve, &hours, &remotes).await?;
    if changed {
        let _ = app.emit("memos-changed", ());
    }
    Ok(view)
}

/// 清空会话；正在进行的循环结束后其结果被丢弃
pub fn reset(agent: &Agent) -> Result<(), String> {
    let mut s = agent.lock().map_err(|e| e.to_string())?;
    s.work = Work::default();
    s.epoch += 1;
    Ok(())
}

#[tauri::command]
pub fn agent_reset(agent: State<'_, Agent>) -> Result<(), String> {
    reset(&agent)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::thread::JoinHandle;

    // ---- 脚本化的本地 mock 服务器：按顺序回放响应，记录每次请求体；脚本用完即关闭端口 ----

    fn script(responses: Vec<Value>) -> (String, JoinHandle<Vec<Value>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}/v1", listener.local_addr().unwrap());
        let h = std::thread::spawn(move || {
            let mut bodies = Vec::new();
            for r in responses {
                let (mut s, _) = listener.accept().unwrap();
                let mut buf = Vec::new();
                let mut chunk = [0u8; 8192];
                let body_at = loop {
                    let n = s.read(&mut chunk).unwrap();
                    buf.extend_from_slice(&chunk[..n]);
                    let text = String::from_utf8_lossy(&buf).to_string();
                    if let Some(end) = text.find("\r\n\r\n") {
                        let len = text[..end]
                            .lines()
                            .find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse::<usize>().unwrap()))
                            .unwrap_or(0);
                        if buf.len() >= end + 4 + len {
                            break end + 4;
                        }
                    }
                    assert!(n > 0, "连接提前关闭");
                };
                bodies.push(serde_json::from_slice(&buf[body_at..]).unwrap());
                let body = r.to_string();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                s.write_all(resp.as_bytes()).unwrap();
            }
            bodies
        });
        (base, h)
    }

    fn reply(text: &str) -> Value {
        json!({"choices": [{"index": 0, "finish_reason": "stop", "message": {"role": "assistant", "content": text, "reasoning_content": "想一想"}}]})
    }

    /// 一次回复中的多个工具调用；带 reasoning_content，模拟思考模式
    fn calls(list: &[(&str, Value)], think: &str) -> Value {
        let tc: Vec<Value> = list
            .iter()
            .enumerate()
            .map(|(i, (name, args))| {
                json!({"id": format!("call_{think}_{i}"), "type": "function", "function": {"name": name, "arguments": args.to_string()}})
            })
            .collect();
        json!({"choices": [{"index": 0, "finish_reason": "tool_calls",
            "message": {"role": "assistant", "content": "", "reasoning_content": think, "tool_calls": tc}}]})
    }

    fn cfg(base: &str) -> AiConfig {
        AiConfig { base_url: base.into(), model: "deepseek-flash".into(), api_key: "sk-test".into() }
    }

    fn run_<T>(f: impl std::future::Future<Output = T>) -> T {
        tauri::async_runtime::block_on(f)
    }

    const TODAY: &str = "2026-12-15（星期二）";

    /// 张三的 3 条待处理需求 + 1 条别人的；项目A；人员 张三(老张)、李四
    fn setup() -> (Db, Agent, Vec<i64>) {
        let c = Connection::open_in_memory().unwrap();
        db::init(&c).unwrap();
        let pa = db::ensure_dict_item(&c, "project", "项目A").unwrap();
        let zs = db::ensure_dict_item(&c, "person", "张三").unwrap();
        db::save_dict_item(&c, "person", &DictInput { id: Some(zs), name: "张三".into(), aliases: Some("老张".into()), active: true }).unwrap();
        let ls = db::ensure_dict_item(&c, "person", "李四").unwrap();
        let mut ids = Vec::new();
        for (title, who, proj) in [("导出报表加一列", zs, Some(pa)), ("首页加搜索框", zs, None), ("测试数据清理", zs, None), ("统计口径调整", ls, None)] {
            let m: MemoInput = serde_json::from_value(json!({"title": title, "type": "requirement", "person_id": who, "project_id": proj, "due_date": "2026-12-16"})).unwrap();
            ids.push(db::create_memo(&c, &m).unwrap().id);
        }
        (Mutex::new(c), Agent::default(), ids)
    }

    fn status_of(db: &Db, id: i64) -> String {
        db::get_memo(&db.lock().unwrap(), id).unwrap().status
    }

    /// 请求中 role = tool 的消息
    fn tool_msgs(body: &Value) -> Vec<Value> {
        body["messages"].as_array().unwrap().iter().filter(|m| m["role"] == "tool").cloned().collect()
    }

    #[test]
    fn read_only_question_answers_without_card() {
        let (db, agent, _) = setup();
        let (base, h) = script(vec![
            calls(&[("list_memos", json!({"due_from": "2026-12-16", "due_to": "2026-12-16", "status": ["todo", "doing"]}))], "t1"),
            reply("明天要做 4 件事：导出报表加一列……"),
        ]);
        let v = run_(send(&db, &agent, &cfg(&base), TODAY, "明天要做什么")).unwrap();
        let bodies = h.join().unwrap();
        assert!(v.pending.is_none());
        let roles: Vec<&str> = v.messages.iter().map(|m| m.role.as_str()).collect();
        assert_eq!(roles, ["user", "assistant"]);
        assert!(v.messages[1].text.starts_with("明天要做 4 件事"));

        // 请求形状（5.1）：tools + tool_choice auto；不带 response_format / temperature / parallel_tool_calls / max_tokens / stream
        let b0 = &bodies[0];
        assert_eq!(b0["model"], "deepseek-flash");
        assert_eq!(b0["tool_choice"], "auto");
        assert_eq!(b0["tools"].as_array().unwrap().len(), 9);
        for k in ["response_format", "temperature", "parallel_tool_calls", "max_tokens", "stream"] {
            assert!(b0.get(k).is_none(), "不应带 {k}");
        }
        assert_eq!(b0["messages"][0]["role"], "system");
        assert!(b0["messages"][0]["content"].as_str().unwrap().contains("2026-12-15"));
        assert_eq!(b0["messages"][1], json!({"role": "user", "content": "明天要做什么"}));
        // 第二次请求带回 tool 结果
        let t = tool_msgs(&bodies[1]);
        assert_eq!(t.len(), 1);
        assert_eq!(t[0]["tool_call_id"], "call_t1_0");
        let r: Value = serde_json::from_str(t[0]["content"].as_str().unwrap()).unwrap();
        assert_eq!(r["total"], 4);
        assert!(r["list"].as_array().unwrap().iter().any(|m| m["person"] == "张三" && m["project"] == "项目A"));
        assert!(r["list"][0].get("content").is_none(), "精简行");
    }

    #[test]
    fn reasoning_content_is_echoed_verbatim() {
        let (db, agent, _) = setup();
        let (base, h) = script(vec![calls(&[("list_projects", json!({}))], "思考甲"), reply("有 1 个项目")]);
        run_(send(&db, &agent, &cfg(&base), TODAY, "有哪些项目")).unwrap();
        let bodies = h.join().unwrap();
        let first_reply = &calls(&[("list_projects", json!({}))], "思考甲")["choices"][0]["message"];
        let echoed = &bodies[1]["messages"][2];
        assert_eq!(echoed, first_reply, "assistant 消息原样回传（含 reasoning_content、tool_calls）");
        assert_eq!(echoed["reasoning_content"], "思考甲");
        // 下一轮把最终回复（含其 reasoning_content）也带上
        let (base, h) = script(vec![reply("好的")]);
        run_(send(&db, &agent, &cfg(&base), TODAY, "谢谢")).unwrap();
        let b = &h.join().unwrap()[0];
        let msgs = b["messages"].as_array().unwrap();
        assert_eq!(msgs.len(), 1 + 5, "system + user/assistant/tool/assistant + user");
        assert_eq!(msgs[4]["reasoning_content"], "想一想");
    }

    #[test]
    fn batch_status_change_card_then_confirm() {
        let (db, agent, ids) = setup();
        let (base, h) = script(vec![
            calls(&[("list_memos", json!({"person": "老张", "type": "requirement", "status": ["todo"]}))], "a"),
            calls(&[0, 1, 2].map(|i| ("set_memo_status", json!({"id": ids[i], "status": "doing"}))), "b"),
        ]);
        let v = run_(send(&db, &agent, &cfg(&base), TODAY, "把张三的需求都标成进行中")).unwrap();
        let bodies = h.join().unwrap();
        assert_eq!(bodies.len(), 2);
        let r: Value = serde_json::from_str(tool_msgs(&bodies[1])[0]["content"].as_str().unwrap()).unwrap();
        assert_eq!(r["total"], 3, "别名 老张 → 张三");
        let p = v.pending.clone().expect("出卡");
        assert_eq!(p.items.len(), 3);
        for (i, it) in p.items.iter().enumerate() {
            assert_eq!((it.op.as_str(), it.memo_id), ("status", Some(ids[i])));
            assert_eq!(it.changes.len(), 1);
            let c = &it.changes[0];
            assert_eq!((c.field.as_str(), c.before.as_str(), c.after.as_str()), ("状态", "待处理", "进行中"));
        }
        assert_eq!(v.messages.last().unwrap().card.as_ref().unwrap().state, "pending");
        assert_eq!(status_of(&db, ids[0]), "todo", "确认前不写库");

        let (base, h) = script(vec![reply("已把 3 条需求标为进行中。")]);
        let (v, changed) = run_(confirm(&db, &agent, &cfg(&base), TODAY, &p.action_id, true, &HashMap::new(), &Remotes::default())).unwrap();
        let bodies = h.join().unwrap();
        assert!(changed && v.pending.is_none());
        for i in 0..3 {
            assert_eq!(status_of(&db, ids[i]), "doing");
        }
        assert_eq!(status_of(&db, ids[3]), "todo");
        let t = tool_msgs(&bodies[0]);
        assert_eq!(t.len(), 4, "list 的结果 + 3 个写调用的结果");
        assert!(t[1..].iter().all(|m| m["content"].as_str().unwrap().contains("\"ok\":true")));
        assert_eq!(t[3]["tool_call_id"], "call_b_2");
        let card = v.messages.iter().find_map(|m| m.card.as_ref()).unwrap();
        assert_eq!(card.state, "done");
        assert_eq!(v.messages.last().unwrap().text, "已把 3 条需求标为进行中。");
        // 旧卡片不能再确认
        assert!(run_(confirm(&db, &agent, &cfg("http://127.0.0.1:9"), TODAY, &p.action_id, true, &HashMap::new(), &Remotes::default())).is_err());
    }

    #[test]
    fn cancel_replies_cancelled_for_each_call_and_changes_nothing() {
        let (db, agent, ids) = setup();
        let (base, h) = script(vec![calls(
            &[("set_memo_status", json!({"id": ids[0], "status": "doing"})), ("delete_memo", json!({"id": ids[1]})), ("list_projects", json!({}))],
            "x",
        )]);
        let v = run_(send(&db, &agent, &cfg(&base), TODAY, "改一下")).unwrap();
        h.join().unwrap();
        let p = v.pending.unwrap();
        assert_eq!(p.items.len(), 2, "读工具不进卡片");
        let (base, h) = script(vec![reply("好的，已取消。")]);
        let (v, changed) = run_(confirm(&db, &agent, &cfg(&base), TODAY, &p.action_id, false, &HashMap::new(), &Remotes::default())).unwrap();
        let t = tool_msgs(&h.join().unwrap()[0]);
        assert!(!changed);
        assert_eq!(t.len(), 3);
        assert_eq!(t[0]["content"], CANCELLED);
        assert_eq!(t[1]["content"], CANCELLED);
        assert!(t[2]["content"].as_str().unwrap().contains("项目A"), "读工具结果照常");
        assert_eq!(status_of(&db, ids[0]), "todo");
        assert!(db::get_memo(&db.lock().unwrap(), ids[1]).is_ok());
        assert_eq!(v.messages.iter().find_map(|m| m.card.as_ref()).unwrap().state, "cancelled");
    }

    #[test]
    fn new_message_while_card_pending_cancels_it() {
        let (db, agent, ids) = setup();
        let (base, h) = script(vec![calls(&[("delete_memo", json!({"id": ids[0]}))], "x")]);
        run_(send(&db, &agent, &cfg(&base), TODAY, "删掉第一条")).unwrap();
        h.join().unwrap();
        let (base, h) = script(vec![reply("好的，不删了")]);
        let v = run_(send(&db, &agent, &cfg(&base), TODAY, "算了")).unwrap();
        let b = &h.join().unwrap()[0];
        assert_eq!(tool_msgs(b)[0]["content"], CANCELLED);
        assert_eq!(b["messages"].as_array().unwrap().last().unwrap()["content"], "算了");
        assert!(v.pending.is_none());
        assert!(db::get_memo(&db.lock().unwrap(), ids[0]).is_ok());
    }

    #[test]
    fn modified_between_card_and_confirm_fails_whole_card() {
        let (db, agent, ids) = setup();
        let (base, h) = script(vec![calls(
            &[("set_memo_status", json!({"id": ids[0], "status": "doing"})), ("update_memo", json!({"id": ids[1], "priority": "high"}))],
            "x",
        )]);
        let p = run_(send(&db, &agent, &cfg(&base), TODAY, "改两条")).unwrap().pending.unwrap();
        h.join().unwrap();
        // 用户在列表里手改了第二条
        db.lock().unwrap().execute("UPDATE memo SET title = '手改了', updated_at = '2099-01-01T00:00:00' WHERE id = ?1", [ids[1]]).unwrap();
        let (base, h) = script(vec![reply("条目已被修改，需要我重新查询吗？")]);
        let (v, changed) = run_(confirm(&db, &agent, &cfg(&base), TODAY, &p.action_id, true, &HashMap::new(), &Remotes::default())).unwrap();
        let t = tool_msgs(&h.join().unwrap()[0]);
        assert!(!changed);
        assert_eq!(status_of(&db, ids[0]), "todo", "整卡失败，未改的那条也不执行");
        assert_eq!(db::get_memo(&db.lock().unwrap(), ids[1]).unwrap().priority, "medium");
        assert!(t.iter().all(|m| m["content"].as_str().unwrap().contains(STALE)));
        let card = v.messages.iter().find_map(|m| m.card.as_ref()).unwrap();
        assert_eq!((card.state.as_str(), card.error.as_str()), ("failed", STALE));
    }

    #[test]
    fn delete_always_needs_card_and_create_marks_new_names() {
        let (db, agent, ids) = setup();
        let (base, h) = script(vec![calls(
            &[
                ("delete_memo", json!({"id": ids[2]})),
                ("create_memo", json!({"title": "报表导出支持 Excel", "type": "requirement", "project": "项目A", "person": "王五", "due_date": "2026-12-20", "tags": "报表，导出,报表"})),
                ("update_memo", json!({"id": ids[0], "project": "项目B", "due_date": ""})),
            ],
            "x",
        )]);
        let p = run_(send(&db, &agent, &cfg(&base), TODAY, "删掉标题含测试的条目，再给项目A加一条需求")).unwrap().pending.unwrap();
        h.join().unwrap();
        assert!(db::get_memo(&db.lock().unwrap(), ids[2]).is_ok(), "出卡不删");
        let del = &p.items[0];
        assert_eq!((del.op.as_str(), del.title.as_str(), del.changes.len()), ("delete", "测试数据清理", 0));
        let cr = &p.items[1];
        assert_eq!(cr.op, "create");
        let f = |it: &CardItem, name: &str| it.changes.iter().find(|c| c.field == name).cloned();
        assert_eq!(f(cr, "类型").unwrap().after, "需求");
        assert_eq!(f(cr, "状态").unwrap().after, "待处理", "新建列全部字段（含默认值）");
        assert!(!f(cr, "项目").unwrap().is_new);
        let who = f(cr, "提出人").unwrap();
        assert_eq!((who.after.as_str(), who.is_new), ("王五", true));
        assert_eq!(f(cr, "标签").unwrap().after, "报表,导出");
        let up = &p.items[2];
        let proj = f(up, "项目").unwrap();
        assert_eq!((proj.before.as_str(), proj.after.as_str(), proj.is_new), ("项目A", "项目B", true));
        let due = f(up, "截止").unwrap();
        assert_eq!((due.before.as_str(), due.after.as_str()), ("2026-12-16", ""));
        assert_eq!(up.changes.len(), 2, "只列变化的字段");

        let (base, h) = script(vec![reply("完成")]);
        assert!(run_(confirm(&db, &agent, &cfg(&base), TODAY, &p.action_id, true, &HashMap::new(), &Remotes::default())).unwrap().1);
        h.join().unwrap();
        let c = db.lock().unwrap();
        assert!(db::get_memo(&c, ids[2]).is_err());
        let names = |k| db::list_dict(&c, k, true).unwrap().into_iter().map(|d| d.name).collect::<Vec<_>>();
        assert_eq!(names("project"), ["项目A", "项目B"], "新项目随卡片一起建");
        assert!(names("person").contains(&"王五".to_string()));
        let m = db::get_memo(&c, ids[0]).unwrap();
        assert_eq!((m.project_name.as_deref(), m.due_date), (Some("项目B"), None));
        let all = db::list_memos(&c, &serde_json::from_str(r#"{"keyword":"Excel"}"#).unwrap()).unwrap();
        assert_eq!(all.list[0].person_name.as_deref(), Some("王五"));
    }

    #[test]
    fn update_dict_item_rename_and_deactivate_go_through_card() {
        let (db, agent, _) = setup();
        let (pa, ls) = {
            let c = db.lock().unwrap();
            (db::list_dict(&c, "project", true).unwrap()[0].id, db::list_dict(&c, "person", true).unwrap()[1].id)
        };
        let (base, h) = script(vec![calls(
            &[
                ("update_dict_item", json!({"kind": "project", "id": pa, "name": "项目Alpha"})),
                ("update_dict_item", json!({"kind": "person", "id": ls, "active": false, "aliases": "小李、老李"})),
                ("update_dict_item", json!({"kind": "person", "id": ls, "name": "张三"})),
            ],
            "x",
        )]);
        let p = run_(send(&db, &agent, &cfg(&base), TODAY, "把项目A改名为项目Alpha，停用李四")).unwrap().pending.unwrap();
        let first = h.join().unwrap();
        assert_eq!(p.items.len(), 2, "重名的改名直接报错，不进卡片");
        assert_eq!(p.items[0].title, "项目「项目A」");
        let c0 = &p.items[0].changes[0];
        assert_eq!((c0.field.as_str(), c0.before.as_str(), c0.after.as_str()), ("名称", "项目A", "项目Alpha"));
        let ch: Vec<(String, String)> = p.items[1].changes.iter().map(|c| (c.field.clone(), c.after.clone())).collect();
        assert_eq!(ch, [("别名".to_string(), "小李,老李".to_string()), ("状态".to_string(), "停用".to_string())]);
        assert_eq!(db::list_dict(&db.lock().unwrap(), "project", true).unwrap()[0].name, "项目A", "确认前不改");
        assert_eq!(first.len(), 1);

        let (base, h) = script(vec![reply("已改名并停用")]);
        let (_, changed) = run_(confirm(&db, &agent, &cfg(&base), TODAY, &p.action_id, true, &HashMap::new(), &Remotes::default())).unwrap();
        let t = tool_msgs(&h.join().unwrap()[0]);
        assert!(changed);
        assert!(t[2]["content"].as_str().unwrap().starts_with("错误：") && t[2]["content"].as_str().unwrap().contains("不能重名"));
        let c = db.lock().unwrap();
        assert_eq!(db::list_dict(&c, "project", true).unwrap()[0].name, "项目Alpha");
        let li = db::list_dict(&c, "person", true).unwrap().into_iter().find(|d| d.id == ls).unwrap();
        assert_eq!((li.active, li.aliases.as_str()), (false, "小李,老李"));
    }

    #[test]
    fn step_cap_stops_the_loop() {
        let (db, agent, _) = setup();
        let script_ = (0..MAX_STEPS).map(|i| calls(&[("list_memos", json!({"limit": 1}))], &format!("s{i}"))).collect();
        let (base, h) = script(script_);
        // 第 9 次请求会因端口已关而报错；循环应在 8 次后自行停止
        let v = run_(send(&db, &agent, &cfg(&base), TODAY, "一直查")).unwrap();
        assert_eq!(h.join().unwrap().len(), MAX_STEPS);
        let last = v.messages.last().unwrap();
        assert_eq!((last.role.as_str(), last.text.as_str()), ("notice", TOO_MANY_STEPS));
        assert!(v.pending.is_none());
        // 会话仍可继续，且 tool_call/tool 配对完整
        let (base, h) = script(vec![reply("好")]);
        run_(send(&db, &agent, &cfg(&base), TODAY, "停")).unwrap();
        assert_pairs(h.join().unwrap()[0]["messages"].as_array().unwrap());
    }

    #[test]
    fn invalid_tool_args_return_error_messages() {
        let (db, agent, ids) = setup();
        let (base, h) = script(vec![
            calls(
                &[
                    ("set_memo_status", json!({"id": ids[0], "status": "finished"})),
                    ("update_memo", json!({"id": ids[0], "due_date": "2026-02-30"})),
                    ("update_memo", json!({"id": ids[0], "priority": "urgent"})),
                    ("get_memo", json!({"id": 9999})),
                    ("delete_memo", json!({"id": 9999})),
                    ("list_memos", json!({"type": "bug"})),
                    ("list_memos", json!({"person": "王五"})),
                    ("list_memos", json!({"sql": "DROP TABLE memo"})),
                    ("update_dict_item", json!({"kind": "team", "id": 1, "name": "x"})),
                    ("create_memo", json!({"content": "没有标题"})),
                    ("set_memo_status", json!({"id": "abc", "status": "doing"})),
                    ("drop_table", json!({})),
                ],
                "x",
            ),
            reply("参数有误，已停止。"),
        ]);
        let v = run_(send(&db, &agent, &cfg(&base), TODAY, "乱来")).unwrap();
        let t = tool_msgs(&h.join().unwrap()[1]);
        assert!(v.pending.is_none(), "全部写调用无效 → 不出卡");
        assert_eq!(t.len(), 12);
        let texts: Vec<&str> = t.iter().map(|m| m["content"].as_str().unwrap()).collect();
        assert!(texts.iter().all(|s| s.starts_with("错误：")), "{texts:#?}");
        assert!(texts[0].contains("finished"));
        assert!(texts[1].contains("2026-02-30"));
        assert!(texts[3].contains("9999") && texts[4].contains("9999"));
        assert!(texts[6].contains("王五"));
        assert!(texts[7].contains("sql"), "未知字段被拒");
        assert!(texts[8].contains("未知清单"));
        assert!(texts[9].contains("title"));
        assert!(texts[11].contains("未知工具"));
        assert_eq!(db::list_memos(&db.lock().unwrap(), &serde_json::from_str("{}").unwrap()).unwrap().total, 4);

        // arguments 不是合法 JSON
        let bad = json!({"choices": [{"message": {"role": "assistant", "content": null, "tool_calls": [
            {"id": "c1", "type": "function", "function": {"name": "get_memo", "arguments": "{id: 1"}}]}}]});
        let (base, h) = script(vec![bad, reply("好")]);
        run_(send(&db, &agent, &cfg(&base), TODAY, "再试")).unwrap();
        let t = tool_msgs(&h.join().unwrap()[1]);
        assert!(t.last().unwrap()["content"].as_str().unwrap().starts_with("错误：参数不合法"));
    }

    #[test]
    fn http_error_restores_session() {
        let (db, agent, _) = setup();
        let (base, h) = script(vec![reply("你好")]);
        run_(send(&db, &agent, &cfg(&base), TODAY, "在吗")).unwrap();
        h.join().unwrap();
        let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let err = run_(send(&db, &agent, &cfg(&format!("http://127.0.0.1:{port}")), TODAY, "明天要做什么")).unwrap_err();
        assert!(err.contains("无法连接"), "{err}");
        let s = agent.lock().unwrap();
        assert_eq!((s.work.messages.len(), s.work.display.len(), s.busy), (2, 2, false));
    }

    /// 每个带 tool_calls 的 assistant 消息后面紧跟着对应的全部 tool 消息
    fn assert_pairs(msgs: &[Value]) {
        let mut i = 0;
        while i < msgs.len() {
            assert_ne!(msgs[i]["role"], "tool", "tool 消息前缺少 assistant(tool_calls)：{i}");
            if let Some(tc) = msgs[i]["tool_calls"].as_array() {
                for (k, c) in tc.iter().enumerate() {
                    assert_eq!(msgs[i + 1 + k]["role"], "tool");
                    assert_eq!(msgs[i + 1 + k]["tool_call_id"], c["id"]);
                }
                i += tc.len();
            }
            i += 1;
        }
    }

    fn round(i: usize, pad: usize) -> Vec<Value> {
        vec![
            json!({"role": "user", "content": format!("问题{i}")}),
            json!({"role": "assistant", "content": "", "tool_calls": [{"id": format!("c{i}"), "type": "function", "function": {"name": "list_memos", "arguments": "{}"}}]}),
            json!({"role": "tool", "tool_call_id": format!("c{i}"), "content": "x".repeat(pad)}),
            json!({"role": "assistant", "content": format!("回答{i}")}),
        ]
    }

    #[test]
    fn trimming_keeps_rounds_and_pairs() {
        // 12 轮小消息：只留最近 10 轮
        let mut m: Vec<Value> = (0..12).flat_map(|i| round(i, 10)).collect();
        trim(&mut m, 5_000);
        assert_eq!(m.len(), 40);
        assert_eq!(m[0]["content"], "问题2");
        assert_pairs(&m);
        // 超过 24k 字符：从最旧的轮整轮丢弃，不拆开 tool_call/tool
        let mut m: Vec<Value> = (0..6).flat_map(|i| round(i, 6_000)).collect();
        trim(&mut m, 5_000);
        assert_eq!(m[0]["content"], "问题3", "留下 3 轮约 18k + 5k 固定开销");
        assert_eq!(m.len(), 12);
        assert_pairs(&m);
        // 当前一轮再大也保留
        let mut m: Vec<Value> = (0..2).flat_map(|i| round(i, 30_000)).collect();
        trim(&mut m, 5_000);
        assert_eq!((m.len(), m[0]["content"].as_str()), (4, Some("问题1")));
    }

    #[test]
    fn trimming_applies_to_requests() {
        let (db, agent, _) = setup();
        agent.lock().unwrap().work.messages = (0..11).flat_map(|i| round(i, 10)).collect();
        let (base, h) = script(vec![reply("好")]);
        run_(send(&db, &agent, &cfg(&base), TODAY, "新问题")).unwrap();
        let b = &h.join().unwrap()[0];
        let msgs = b["messages"].as_array().unwrap();
        assert_eq!(msgs[1]["content"], "问题2", "11 轮旧消息 + 新的一轮 → 只发最近 10 轮");
        assert_eq!(msgs.iter().filter(|m| m["role"] == "user").count(), 10);
        assert_pairs(&msgs[1..]);
    }

    #[test]
    fn tool_results_are_truncated() {
        assert_eq!(truncate("短".into()), "短");
        let t = truncate("字".repeat(MAX_RESULT + 1));
        assert!(t.ends_with("（已截断，请缩小筛选）"));
        assert_eq!(t.chars().filter(|c| *c == '字').count(), MAX_RESULT);
        // 经由工具：50 行长标题的 list_memos 结果被截断；get_memo 内容截断到 2000 字
        let (db, agent, ids) = setup();
        {
            let c = db.lock().unwrap();
            for i in 0..50 {
                db::create_memo(&c, &serde_json::from_value(json!({"title": format!("{i}{}", "长".repeat(190))})).unwrap()).unwrap();
            }
            c.execute("UPDATE memo SET content = ?1 WHERE id = ?2", rusqlite::params!["内".repeat(3000), ids[0]]).unwrap();
        }
        let (base, h) = script(vec![calls(&[("list_memos", json!({})), ("get_memo", json!({"id": ids[0]}))], "x"), reply("好")]);
        run_(send(&db, &agent, &cfg(&base), TODAY, "全部列出来")).unwrap();
        let t = tool_msgs(&h.join().unwrap()[1]);
        let list = t[0]["content"].as_str().unwrap();
        assert!(list.ends_with("（已截断，请缩小筛选）") && list.chars().count() < MAX_RESULT + 20);
        let one: Value = serde_json::from_str(t[1]["content"].as_str().unwrap()).unwrap();
        assert!(one["content"].as_str().unwrap().ends_with("…（已截断）"));
        assert_eq!(one["content"].as_str().unwrap().chars().filter(|c| *c == '内').count(), CONTENT_LIMIT);
    }

    /// 加一条同步来的禅道任务（项目取自远端）
    fn add_synced_task(db: &Db) -> i64 {
        let c = db.lock().unwrap();
        let pid = db::project_ref(&c, "演示项目甲").unwrap();
        c.execute(
            "INSERT INTO memo (title, content, type, due_date, project_id, source, source_channel, external_type, external_id, project_remote)
             VALUES ('修复接口超时', '远端描述', 'task', '2026-12-20', ?1, 'zentao', '禅道', 'task', '301', 1)",
            [pid],
        )
        .unwrap();
        c.last_insert_rowid()
    }

    #[test]
    fn agent_refuses_to_edit_remote_fields_of_synced_items() {
        let (db, agent, _) = setup();
        let id = add_synced_task(&db);
        let (base, h) = script(vec![
            calls(
                &[
                    ("update_memo", json!({"id": id, "title": "改个标题"})),
                    ("update_memo", json!({"id": id, "due_date": "2026-12-31", "content": "新内容"})),
                    ("update_memo", json!({"id": id, "project": "项目A"})),
                    ("update_memo", json!({"id": id, "priority": "high", "tags": "接口"})),
                ],
                "x",
            ),
        ]);
        let v = run_(send(&db, &agent, &cfg(&base), TODAY, "把禅道那条改一下")).unwrap();
        h.join().unwrap();
        let p = v.pending.expect("本地字段的修改照常出卡");
        assert_eq!(p.items.len(), 1);
        assert_eq!(p.items[0].changes.iter().map(|c| c.field.as_str()).collect::<Vec<_>>(), ["优先级", "标签"]);
        let w = agent.lock().unwrap().work.clone();
        let errs: Vec<String> = w.pending.unwrap().calls.iter().filter_map(|(_, s)| if let Slot::Done(t) = s { Some(t.clone()) } else { None }).collect();
        assert_eq!(errs.len(), 3);
        assert!(errs[0].starts_with("错误：条目") && errs[0].contains("从禅道同步") && errs[0].contains("标题"), "{}", errs[0]);
        assert!(errs[1].contains("内容、截止"), "{}", errs[1]);
        assert!(errs[2].contains("项目"), "{}", errs[2]);
        // get_memo 告诉模型来源
        let r: Value = read_tool(&db.lock().unwrap(), "get_memo", &json!({"id": id}).to_string()).unwrap();
        assert_eq!(r["source"], "zentao");
    }

    #[test]
    fn zentao_completion_card_carries_hours_to_writeback() {
        use crate::mock::serve;
        let (db, agent, ids) = setup();
        let id = add_synced_task(&db);
        let zt = serve(|r| match r.path.as_str() {
            "/api.php/v1/tokens" => (201, json!({"token": "tk"})),
            "/api.php/v1/tasks/301/finish" if r.body["currentConsumed"].as_f64() > Some(0.0) => (200, json!({"id": 301})),
            "/api.php/v1/tasks/301/finish" => (400, json!({"error": "『本次消耗』应当大于『0』。"})),
            _ => (404, json!({})),
        });
        let remotes = Remotes {
            zentao: Some(crate::zentao::ZentaoCfg { url: zt.base.clone(), account: "demo".into(), password: "pw".into(), projects: vec![] }),
            ..Default::default()
        };
        let (base, h) = script(vec![calls(
            &[("set_memo_status", json!({"id": id, "status": "done"})), ("set_memo_status", json!({"id": ids[0], "status": "done"}))],
            "x",
        )]);
        let p = run_(send(&db, &agent, &cfg(&base), TODAY, "接口超时那条做完了，花了 3 小时")).unwrap().pending.unwrap();
        h.join().unwrap();
        assert_eq!(p.items.iter().map(|i| i.needs_hours).collect::<Vec<_>>(), [true, false], "只有禅道任务要填工时");
        let js = serde_json::to_value(&p.items).unwrap();
        assert_eq!(js[0]["needs_hours"], true);
        assert!(js[1].get("needs_hours").is_none());

        let hours: HashMap<String, f64> = [(id.to_string(), 3.0)].into();
        let (base, h) = script(vec![reply("已完成并回写禅道。")]);
        let (v, changed) = run_(confirm(&db, &agent, &cfg(&base), TODAY, &p.action_id, true, &hours, &remotes)).unwrap();
        h.join().unwrap();
        assert!(changed);
        let fin = zt.reqs().into_iter().find(|r| r.path.ends_with("/finish")).unwrap();
        assert_eq!(fin.body["currentConsumed"], 3.0);
        let m = db::get_memo(&db.lock().unwrap(), id).unwrap();
        assert_eq!((m.status.as_str(), m.pending_writeback, m.sync_error.as_str()), ("done", None, ""));
        assert!(v.messages.iter().all(|m| m.role != "notice"));

        // 工时 0 被拒：本地仍已完成，面板提示，条目显示 ⚠
        let id2 = {
            let c = db.lock().unwrap();
            c.execute("UPDATE memo SET external_id = '301', status = 'todo', completed_at = NULL WHERE id = ?1", [id]).unwrap();
            id
        };
        let (base, h) = script(vec![calls(&[("set_memo_status", json!({"id": id2, "status": "done"}))], "y")]);
        let p = run_(send(&db, &agent, &cfg(&base), TODAY, "再完成一次")).unwrap().pending.unwrap();
        h.join().unwrap();
        let (base, h) = script(vec![reply("好的")]);
        let zero: HashMap<String, f64> = [(id2.to_string(), 0.0)].into();
        let (v, _) = run_(confirm(&db, &agent, &cfg(&base), TODAY, &p.action_id, true, &zero, &remotes)).unwrap();
        h.join().unwrap();
        let m = db::get_memo(&db.lock().unwrap(), id2).unwrap();
        assert_eq!(m.status, "done");
        assert!(m.sync_error.starts_with(crate::sync::WB_REJECTED), "{}", m.sync_error);
        assert!(v.messages.iter().any(|m| m.role == "notice" && m.text.contains("禅道拒绝")));
    }

    #[test]
    fn reset_clears_session() {
        let (db, agent, ids) = setup();
        let (base, h) = script(vec![calls(&[("delete_memo", json!({"id": ids[0]}))], "x")]);
        run_(send(&db, &agent, &cfg(&base), TODAY, "删")).unwrap();
        h.join().unwrap();
        reset(&agent).unwrap();
        let s = agent.lock().unwrap();
        assert!(s.work.messages.is_empty() && s.work.pending.is_none() && view(&s.work).messages.is_empty());
    }
}
