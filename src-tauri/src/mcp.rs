//! §17 MCP：`workmemo.exe --mcp` 以 stdio 方式把全部业务功能开放给大模型客户端（Claude Code 等），不含应用内 AI。
//! - 手写最小 JSON-RPC 2.0：一行一条消息；stdout 只写 JSON-RPC 响应，日志一律写 stderr。
//! - 协议：旧版握手 `initialize`（2025-11-25，兼容更早的版本，按客户端请求协商）；
//!   2026-07-28 的 `server/discover` 与按请求 `_meta` 声明版本（结果带 resultType，tools/list 带缓存提示）。
//! - 与 GUI 共用同一个数据库文件（WAL + busy_timeout，见 db::open）；GUI 每 2 秒看 data_version 自动刷新。
//! - 工具都是现有 db / sync / push / claude / prefill 函数的薄封装；新建/修改复用 Agent 的 plan / execute
//!   （枚举/日期校验、同步条目远端字段只读、字段“前 → 后”）。不启动终端、不打开 Claude 会话（只在 GUI 中）。
//! - 危险操作两步确认：第一次调用返回预览与 confirm_token，用完全相同的参数加上 token 再调用才执行。
//!   token 一次性、5 分钟有效、只存本进程内存，绑定工具名与参数；预览所依据的数据变了（updated_at 等）即拒绝。

use std::collections::HashMap;
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use rusqlite::Connection;
use serde::Serialize;
use serde_json::{json, Map, Value};

use crate::attach;
use crate::commands::{self, Db};
use crate::db::{self, DictInput, ListQuery, Memo};
use crate::push::{self, PushInput};
use crate::sync::{self, PendingPlan, Remotes};
use crate::{agent, ai, claude, prefill, zentao};

/// 旧版（initialize 握手）支持的版本，第一个为首选
pub const LEGACY_VERSIONS: [&str; 4] = ["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];
/// 新版（按请求 _meta 声明版本，server/discover）
pub const MODERN_VERSION: &str = "2026-07-28";
const META_VERSION: &str = "io.modelcontextprotocol/protocolVersion";
const META_CAPS: &str = "io.modelcontextprotocol/clientCapabilities";
pub const TOKEN_TTL: Duration = Duration::from_secs(300);
/// 与 tauri.conf.json 的 identifier 一致：GUI 的 app_data_dir = %APPDATA%\<identifier>
pub const APP_ID: &str = "com.workmemo.app";
pub const SERVER_NAME: &str = "workmemo";

const INSTRUCTIONS: &str = "workMemo 备忘录：个人工作事项与需求（本机数据库，与 workMemo 窗口共用数据，写入后窗口约 2 秒内自动刷新）。\
要点：1) 需要条目 id 时先用 memo_list / memo_get 查询，不要编造 id；项目、提出人用清单中的名称（dict_list）。\
2) 从飞书/禅道同步来的条目（source 不是 local）标题、内容、截止（及取自远端的项目）以远端为准、不能修改；状态、优先级、标签、备注可改。\
3) 删除、同步写入、推送到禅道、会回写飞书/禅道的完成、回写重试等操作需两步确认：第一次调用只返回预览和 confirm_token，\
须把预览给用户看并得到同意，再用完全相同的参数加上 confirm_token 调用一次才执行；不要自行替用户确认。\
4) 不提供应用内 AI（补全、整理、生成总结等）：写日报/周报请用 summary_data 取数据后自己总结；估工时用 memo_git_commits。\
5) 不能启动终端或打开 Claude 会话，只能关联/取消关联；打开请用户在 workMemo 窗口中操作。";

// ---------------------------------------------------------------- 数据库位置

/// GUI 的数据库：%APPDATA%\com.workmemo.app\workmemo.db（Tauri app_data_dir 在 Windows 上即 Roaming AppData\<identifier>）
pub fn default_db_path() -> Result<PathBuf, String> {
    let base = std::env::var_os("APPDATA").ok_or("找不到 %APPDATA% 目录")?;
    Ok(PathBuf::from(base).join(APP_ID).join("workmemo.db"))
}

// ---------------------------------------------------------------- 服务器状态

struct Token {
    tool: String,
    /// 规范化的参数（不含 confirm_token）
    args: String,
    /// 规范化的预览：第二步重新计算，不同即视为数据已变化
    fingerprint: String,
    expires: Instant,
}

pub struct Server {
    path: Option<PathBuf>,
    db: OnceLock<Db>,
    plans: PendingPlan,
    tokens: Mutex<HashMap<String, Token>>,
}

type ToolResult = Result<Value, String>;

impl Server {
    /// 数据库在第一次调用工具时才打开（initialize / tools/list 不碰数据库）
    pub fn new(path: PathBuf) -> Self {
        Server { path: Some(path), db: OnceLock::new(), plans: PendingPlan::default(), tokens: Mutex::default() }
    }

    pub fn with_conn(conn: Connection) -> Self {
        let s = Server { path: None, db: OnceLock::new(), plans: PendingPlan::default(), tokens: Mutex::default() };
        let _ = s.db.set(Mutex::new(conn));
        s
    }

    fn db(&self) -> Result<&Db, String> {
        if let Some(d) = self.db.get() {
            return Ok(d);
        }
        let path = self.path.as_ref().ok_or("数据库未打开")?;
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| format!("创建数据目录失败：{e}"))?;
        }
        let conn = db::open(path).map_err(|e| format!("打开数据库失败：{e}"))?;
        let _ = self.db.set(Mutex::new(conn));
        self.db.get().ok_or_else(|| "数据库未打开".to_string())
    }

    fn conn(&self) -> Result<MutexGuard<'_, Connection>, String> {
        self.db()?.lock().map_err(|e| e.to_string())
    }

    // ------------------------------------------------------------ JSON-RPC

    /// 处理一行消息；通知（无 id）与客户端的响应不回复
    pub fn handle(&self, line: &str) -> Option<String> {
        let msg: Value = match serde_json::from_str(line) {
            Ok(v) => v,
            Err(e) => return Some(error_resp(Value::Null, -32700, &format!("Parse error: {e}"), None)),
        };
        let Some(obj) = msg.as_object() else { return Some(error_resp(Value::Null, -32600, "Invalid Request", None)) };
        let id = obj.get("id").cloned();
        let Some(method) = obj.get("method").and_then(Value::as_str) else {
            let is_response = obj.contains_key("result") || obj.contains_key("error");
            return id.filter(|_| !is_response).map(|id| error_resp(id, -32600, "Invalid Request", None));
        };
        let id = id?;
        let params = obj.get("params").cloned().unwrap_or_else(|| json!({}));
        // 新版：每个请求在 _meta 中声明版本与客户端能力
        let meta = &params["_meta"];
        let modern = match meta.get(META_VERSION) {
            None => false,
            Some(v) if v.as_str() == Some(MODERN_VERSION) => {
                if !meta.get(META_CAPS).is_some_and(Value::is_object) {
                    return Some(error_resp(id, -32602, &format!("Invalid params: _meta 缺少 {META_CAPS}"), None));
                }
                true
            }
            Some(v) => {
                let data = json!({"supported": supported_versions(), "requested": v});
                return Some(error_resp(id, -32022, "Unsupported protocol version", Some(data)));
            }
        };
        let res = match method {
            "initialize" => Ok(self.initialize(&params)),
            "server/discover" => Ok(json!({
                "supportedVersions": supported_versions(),
                "capabilities": {"tools": {}},
                "_meta": {"io.modelcontextprotocol/serverInfo": server_info()},
                "instructions": INSTRUCTIONS,
                "ttlMs": 3_600_000,
                "cacheScope": "public",
            })),
            "ping" => Ok(json!({})),
            "tools/list" => {
                let mut r = json!({"tools": tools()});
                if modern {
                    r["ttlMs"] = json!(3_600_000);
                    r["cacheScope"] = json!("public");
                }
                Ok(r)
            }
            "tools/call" => self.tools_call(&params),
            _ => Err((-32601, format!("Method not found: {method}"))),
        };
        Some(match res {
            Ok(mut r) => {
                if modern || method == "server/discover" {
                    r["resultType"] = json!("complete");
                }
                json!({"jsonrpc": "2.0", "id": id, "result": r}).to_string()
            }
            Err((code, m)) => error_resp(id, code, &m, None),
        })
    }

    fn initialize(&self, params: &Value) -> Value {
        let requested = params["protocolVersion"].as_str().unwrap_or_default();
        let version = LEGACY_VERSIONS.iter().find(|v| **v == requested).copied().unwrap_or(LEGACY_VERSIONS[0]);
        json!({
            "protocolVersion": version,
            "capabilities": {"tools": {"listChanged": false}},
            "serverInfo": server_info(),
            "instructions": INSTRUCTIONS,
        })
    }

    fn tools_call(&self, params: &Value) -> Result<Value, (i64, String)> {
        let name = params["name"].as_str().ok_or((-32602, "Invalid params: 缺少 name".to_string()))?;
        let all = tools();
        let def = all.iter().find(|t| t["name"] == name).ok_or_else(|| (-32602, format!("Unknown tool: {name}")))?;
        let args = match params.get("arguments") {
            None | Some(Value::Null) => Map::new(),
            Some(Value::Object(m)) => m.clone(),
            Some(_) => return Ok(tool_error("参数 arguments 须为对象")),
        };
        let out = check_args(&def["inputSchema"], &args).and_then(|_| self.call(name, &args));
        Ok(match out {
            Ok(v) => json!({"content": [{"type": "text", "text": v.to_string()}], "structuredContent": v, "isError": false}),
            Err(e) => tool_error(&e),
        })
    }

    // ------------------------------------------------------------ 工具分派

    fn call(&self, name: &str, a: &Map<String, Value>) -> ToolResult {
        match name {
            "memo_list" => self.memo_list(a),
            "memo_get" => self.memo_get(a),
            "memo_create" => self.memo_create(a),
            "memo_update" => self.memo_update(a),
            "memo_set_status" => self.memo_set_status(a),
            "memo_delete" => self.memo_delete(a),
            "memo_list_tags" => Ok(json!({"tags": db::list_tags(&*self.conn()?)?})),
            "question_list" => self.question_list(),
            "question_answer" => self.question_answer(a, true),
            "question_dismiss" => self.question_answer(a, false),
            "dict_list" => {
                let items = db::list_dict(&*self.conn()?, &req_str(a, "kind")?, flag(a, "include_inactive"))?;
                Ok(json!({"items": items}))
            }
            "dict_add" => self.dict_add(a),
            "dict_update" => self.dict_update(a),
            "dict_delete" => self.dict_delete(a),
            "summary_data" => self.summary_data(a),
            "sync_preview" => self.sync_preview(a),
            "sync_apply" => self.sync_apply(a),
            "writeback_list" => self.writeback_list(),
            "writeback_retry" => self.writeback_retry(a),
            "zentao_projects" => self.zentao_projects(),
            "zentao_push_options" => self.zentao_push_options(a),
            "zentao_push" => self.zentao_push(a),
            "work_dir_list" => Ok(json!({"dirs": db::list_work_dirs(&*self.conn()?)?})),
            "work_dir_set" => self.work_dir_set(a),
            "claude_list_sessions" => self.claude_list_sessions(a),
            "claude_link_session" => self.claude_link_session(a),
            "claude_unlink_session" => {
                let m = db::set_claude_link(&*self.conn()?, req_i64(a, "id")?, None, None)?;
                Ok(json!({"memo": row(&m)}))
            }
            "memo_git_commits" => self.memo_git_commits(a),
            "settings_get" => self.settings_get(),
            _ => Err(format!("未知工具：{name}")),
        }
    }

    // ------------------------------------------------------------ 两步确认

    /// 危险操作的闸门：没有 confirm_token → 记下令牌并返回预览（不执行）；有 → 校验后返回 None，由调用方执行。
    /// basis：预览所依据的完整数据（如整条备忘），与预览一起算指纹——updated_at 只精确到秒，同一秒内的修改也要能发现。
    /// 令牌一次性：无论校验成败，用过即作废
    fn gate(&self, tool: &str, a: &Map<String, Value>, preview: Value, basis: Value) -> Result<Option<Value>, String> {
        let bound = canon(&Value::Object(without(a, &["confirm_token"])));
        let fingerprint = format!("{}|{}", canon(&preview), canon(&basis));
        let mut tokens = self.tokens.lock().map_err(|e| e.to_string())?;
        let now = Instant::now();
        tokens.retain(|_, t| t.expires + TOKEN_TTL > now);
        let Some(given) = a.get("confirm_token").and_then(Value::as_str) else {
            let token = claude::new_uuid();
            tokens.insert(token.clone(), Token { tool: tool.into(), args: bound, fingerprint, expires: now + TOKEN_TTL });
            return Ok(Some(json!({
                "confirmation_required": true,
                "executed": false,
                "confirm_token": token,
                "expires_in_seconds": TOKEN_TTL.as_secs(),
                "preview": preview,
                "next_step": format!(
                    "尚未执行。请把 preview 展示给用户并征得同意；同意后用完全相同的参数再调用一次 {tool}，并加上 \"confirm_token\": \"{token}\"。令牌一次性、5 分钟内有效，预览后数据有变化会被拒绝。"
                ),
            })));
        };
        let again = format!("请不带 confirm_token 重新调用 {tool} 获取新的预览");
        let t = tokens.remove(given).ok_or_else(|| format!("confirm_token 无效或已使用过（令牌一次性），未执行。{again}"))?;
        if now >= t.expires {
            return Err(format!("confirm_token 已过期（5 分钟内有效），未执行。{again}"));
        }
        if t.tool != tool {
            return Err(format!("confirm_token 不属于 {tool}（属于 {}），未执行。{again}", t.tool));
        }
        if t.args != bound {
            return Err(format!("参数与预览时不同，未执行。确认时须使用与预览完全相同的参数；{again}"));
        }
        if t.fingerprint != fingerprint {
            return Err(format!("预览后数据已变化（条目被修改或状态改变），未执行。{again}"));
        }
        Ok(None)
    }

    // ------------------------------------------------------------ 备忘

    fn memo_list(&self, a: &Map<String, Value>) -> ToolResult {
        let conn = self.conn()?;
        let mut q = ListQuery {
            r#type: opt_str(a, "type"),
            status: a.get("status").and_then(Value::as_array).map(|v| v.iter().filter_map(|s| s.as_str().map(String::from)).collect()),
            tag: opt_str(a, "tag"),
            source: opt_str(a, "source"),
            keyword: opt_str(a, "keyword"),
            has_questions: a.get("has_questions").and_then(Value::as_bool),
            project_id: a.get("project_id").and_then(Value::as_i64),
            person_id: a.get("person_id").and_then(Value::as_i64),
            page: a.get("page").and_then(Value::as_i64).unwrap_or(1).max(1),
            page_size: a.get("page_size").and_then(Value::as_i64).unwrap_or(50).clamp(1, 200),
            archived: flag(a, "include_archived").then(|| "all".to_string()),
            ..Default::default()
        };
        for (k, slot) in [
            ("due_from", &mut q.due_from),
            ("due_to", &mut q.due_to),
            ("created_from", &mut q.created_from),
            ("created_to", &mut q.created_to),
            ("completed_from", &mut q.completed_from),
            ("completed_to", &mut q.completed_to),
        ] {
            *slot = opt_date(a, k)?;
        }
        if let Some(n) = opt_str(a, "project") {
            q.project_id = Some(dict_id(&conn, "project", &n)?);
        }
        if let Some(n) = opt_str(a, "person") {
            q.person_id = Some(dict_id(&conn, "person", &n)?);
        }
        let r = db::list_memos(&conn, &q)?;
        Ok(json!({"total": r.total, "page": q.page, "page_size": q.page_size, "items": r.list.iter().map(row).collect::<Vec<_>>()}))
    }

    fn memo_get(&self, a: &Map<String, Value>) -> ToolResult {
        let conn = self.conn()?;
        let m = db::get_memo(&conn, req_i64(a, "id")?)?;
        // 备注中的图片以 att:<文件名> 引用；这里给出本机绝对路径，需要时可自行读取
        let attachments = attach::root_of_db(&conn).map(|r| attach::paths(&r, m.id, &m.local_note)).unwrap_or_default();
        let mut read_only = Vec::new();
        if m.is_synced() {
            read_only.extend(["title", "content", "due_date"]);
            if m.project_remote {
                read_only.push("project");
            }
        }
        Ok(json!({"memo": m, "read_only_fields": read_only, "completing_writes_back": m.is_synced(), "attachments": attachments}))
    }

    fn memo_create(&self, a: &Map<String, Value>) -> ToolResult {
        let conn = self.conn()?;
        let (op, item) = agent::plan(&conn, "create_memo", &Value::Object(a.clone()).to_string())?;
        let out = agent::execute(&conn, &[op])?;
        let id = serde_json::from_str::<Value>(&out[0]).ok().and_then(|v| v["id"].as_i64()).ok_or("新建失败")?;
        Ok(json!({"memo": db::get_memo(&conn, id)?, "fields": item.changes}))
    }

    fn memo_update(&self, a: &Map<String, Value>) -> ToolResult {
        let id = req_i64(a, "id")?;
        let hours = a.get("consumed_hours").and_then(Value::as_f64);
        let comment = opt_str(a, "finish_comment");
        let fields = Value::Object(without(a, &["consumed_hours", "finish_comment", "confirm_token"])).to_string();
        let (op, item, cur) = {
            let conn = self.conn()?;
            let cur = db::get_memo(&conn, id)?;
            let (op, item) = agent::plan(&conn, "update_memo", &fields)?;
            (op, item, cur)
        };
        let status = opt_str(a, "status").unwrap_or_else(|| cur.status.clone());
        if !writes_back(&cur, &status) {
            let conn = self.conn()?;
            agent::execute(&conn, &[op])?;
            return Ok(json!({"memo": db::get_memo(&conn, id)?, "changes": item.changes}));
        }
        let preview = json!({
            "action": "修改条目（改为已完成会回写远端）",
            "memo": brief(&cur),
            "changes": item.changes,
            "writeback": writeback_plan(&cur, hours, comment.as_deref())?,
        });
        if let Some(r) = self.gate("memo_update", a, preview, json!(cur))? {
            return Ok(r);
        }
        agent::execute(&*self.conn()?, &[op])?;
        let m = tauri::async_runtime::block_on(commands::after_change(self.db()?, id, hours, comment))?;
        Ok(json!({"memo": m, "changes": item.changes, "writeback": writeback_result(&m)}))
    }

    fn memo_set_status(&self, a: &Map<String, Value>) -> ToolResult {
        let id = req_i64(a, "id")?;
        let status = req_str(a, "status")?;
        let hours = a.get("consumed_hours").and_then(Value::as_f64);
        let comment = opt_str(a, "finish_comment");
        let cur = db::get_memo(&*self.conn()?, id)?;
        let change = json!([{"field": "状态", "before": agent::label("status", &cur.status), "after": agent::label("status", &status)}]);
        if !writes_back(&cur, &status) {
            let m = db::set_memo_status(&*self.conn()?, id, &status)?;
            return Ok(json!({"memo": m, "changes": change}));
        }
        let retry = cur.status == "done";
        let preview = json!({
            "action": if retry { "重试完成回写（条目已是已完成，上次回写失败）" } else { "改为已完成并回写远端" },
            "memo": brief(&cur),
            "changes": change,
            "writeback": writeback_plan(&cur, hours, comment.as_deref())?,
        });
        if let Some(r) = self.gate("memo_set_status", a, preview, json!(cur))? {
            return Ok(r);
        }
        db::set_memo_status(&*self.conn()?, id, &status)?;
        let m = tauri::async_runtime::block_on(commands::after_change(self.db()?, id, hours, comment))?;
        Ok(json!({"memo": m, "changes": change, "writeback": writeback_result(&m)}))
    }

    fn memo_delete(&self, a: &Map<String, Value>) -> ToolResult {
        let id = req_i64(a, "id")?;
        let cur = db::get_memo(&*self.conn()?, id)?;
        let mut effects = vec!["从本机数据库物理删除，不可恢复（没有回收站）".to_string()];
        if cur.is_synced() {
            effects.push("只删本地，不改飞书/禅道；若远端条目仍指派给你，下次同步会作为新增再次出现".into());
        }
        let preview = json!({"action": "删除条目", "memo": brief(&cur), "effects": effects});
        if let Some(r) = self.gate("memo_delete", a, preview, json!(cur))? {
            return Ok(r);
        }
        db::delete_memo(&*self.conn()?, id)?;
        Ok(json!({"deleted": true, "id": id, "title": cur.title}))
    }

    // ------------------------------------------------------------ AI 追问

    fn question_list(&self) -> ToolResult {
        let q = ListQuery { has_questions: Some(true), page: 1, page_size: 0, ..Default::default() };
        let r = db::list_memos(&*self.conn()?, &q)?;
        let items: Vec<Value> = r.list.iter().map(|m| json!({"id": m.id, "title": m.title, "status": m.status, "questions": m.ai_questions})).collect();
        Ok(json!({"total": r.total, "items": items}))
    }

    fn question_answer(&self, a: &Map<String, Value>, answer: bool) -> ToolResult {
        let conn = self.conn()?;
        let (id, field) = (req_i64(a, "id")?, req_str(a, "field")?);
        if !db::get_memo(&conn, id)?.ai_questions.iter().any(|q| q.field == field) {
            return Err(format!("条目 {id} 没有关于 {field} 的待确认问题（可能已回答或忽略）"));
        }
        let value = if answer { Some(req_str(a, "value")?) } else { None };
        if value.as_deref().is_some_and(|v| v.trim().is_empty()) {
            return Err("value 不能为空；要忽略该问题请用 question_dismiss".into());
        }
        let m = db::answer_ai_question(&conn, id, &field, value.as_deref())?;
        Ok(json!({"memo": row(&m), "remaining_questions": m.ai_questions}))
    }

    // ------------------------------------------------------------ 项目 / 人员清单

    fn dict_add(&self, a: &Map<String, Value>) -> ToolResult {
        let kind = req_str(a, "kind")?;
        let aliases = opt_str(a, "aliases");
        if kind == "project" && aliases.is_some() {
            return Err("项目没有别名".into());
        }
        let item = DictInput { id: None, name: req_str(a, "name")?, aliases, active: true };
        Ok(json!({"item": db::save_dict_item(&*self.conn()?, &kind, &item)?}))
    }

    fn dict_update(&self, a: &Map<String, Value>) -> ToolResult {
        let conn = self.conn()?;
        let (kind, id) = (req_str(a, "kind")?, req_i64(a, "id")?);
        let cur = find_dict(&conn, &kind, id)?;
        let aliases = a.get("aliases").and_then(Value::as_str).map(String::from);
        if kind == "project" && aliases.is_some() {
            return Err("项目没有别名".into());
        }
        let item = DictInput {
            id: Some(id),
            name: opt_str(a, "name").unwrap_or(cur.name.clone()),
            aliases,
            active: a.get("active").and_then(Value::as_bool).unwrap_or(cur.active),
        };
        Ok(json!({"before": cur, "item": db::save_dict_item(&conn, &kind, &item)?}))
    }

    fn dict_delete(&self, a: &Map<String, Value>) -> ToolResult {
        let (kind, id) = (req_str(a, "kind")?, req_i64(a, "id")?);
        let cur = find_dict(&*self.conn()?, &kind, id)?;
        if cur.memo_count > 0 {
            return Err(format!("已被 {} 条备忘使用，只能停用（用 dict_update 设 active = false）", cur.memo_count));
        }
        let preview = json!({"action": "删除清单条目（物理删除）", "kind": kind, "item": cur});
        if let Some(r) = self.gate("dict_delete", a, preview, Value::Null)? {
            return Ok(r);
        }
        db::delete_dict_item(&*self.conn()?, &kind, id)?;
        Ok(json!({"deleted": true, "kind": kind, "id": id, "name": cur.name}))
    }

    // ------------------------------------------------------------ 总结数据（由调用方自己总结）

    fn summary_data(&self, a: &Map<String, Value>) -> ToolResult {
        let (from, to) = (opt_date(a, "from")?.ok_or("缺少 from")?, opt_date(a, "to")?.ok_or("缺少 to")?);
        if from > to {
            return Err("from 不能晚于 to".into());
        }
        let (done, doing) = db::summary_items(&*self.conn()?, &from, &to)?;
        let item = |m: &Memo| {
            json!({"id": m.id, "title": m.title, "type": m.r#type, "status": m.status, "project": m.project_name, "person": m.person_name,
                   "due_date": m.due_date, "completed_at": m.completed_at, "tags": m.tags, "source": m.source,
                   "content": clip(&m.content, 500), "local_note": clip(&m.local_note, 300)})
        };
        Ok(json!({
            "from": from, "to": to,
            "rule": "completed = completed_at 落在 [from, to] 内；in_progress = 当前状态为进行中（doing）",
            "completed": done.iter().map(item).collect::<Vec<_>>(),
            "in_progress": doing.iter().map(item).collect::<Vec<_>>(),
        }))
    }

    // ------------------------------------------------------------ 飞书 / 禅道同步与回写

    fn sync_preview(&self, a: &Map<String, Value>) -> ToolResult {
        let source = opt_str(a, "source");
        let (mut remotes, errs) = Remotes::load(&*self.conn()?)?;
        if !remotes.any() && errs.is_empty() {
            return Err("还没有启用飞书或禅道同步，请先在 workMemo 设置中配置".into());
        }
        remotes.ai = None; // 不调用应用内 AI：新增条目类型一律按 task 预览，写入后可用 memo_update 改
        let pv = tauri::async_runtime::block_on(sync::preview_with(self.db()?, &self.plans, &remotes, errs, source.as_deref(), false))?;
        let mut v = serde_json::to_value(&pv).map_err(|e| e.to_string())?;
        v["note"] = json!("只读预览，什么都没写入。确认写入用 sync_apply（preview_id + 选中的 items[].id，需两步确认）；新增条目类型按 task；待回写重试不在这里进行，见 writeback_list / writeback_retry");
        Ok(v)
    }

    fn sync_apply(&self, a: &Map<String, Value>) -> ToolResult {
        let pid = req_str(a, "preview_id")?;
        let ids: Vec<i64> = a.get("selected_ids").and_then(Value::as_array).map(|v| v.iter().filter_map(Value::as_i64).collect()).unwrap_or_default();
        let items = self.plans.items(&pid, &ids)?;
        if items.is_empty() {
            return Err("selected_ids 中没有该预览里的条目（用 sync_preview 返回的 items[].id）".into());
        }
        let preview = json!({
            "action": "把同步预览中选中的变化写入本机数据库（一个事务）",
            "preview_id": pid,
            "items": items,
            "effects": ["新增 create：新建同步条目（新项目加入清单）", "更新 update / 完成 complete：按远端改写标题、内容、截止、状态等", "来源已移除 remove：条目保留、标 ⚠", "预览后本地改过的条目自动跳过"],
        });
        if let Some(r) = self.gate("sync_apply", a, preview, Value::Null)? {
            return Ok(r);
        }
        let r = sync::apply_plan(self.db()?, &self.plans, &pid, &ids)?;
        Ok(serde_json::to_value(&r).map_err(|e| e.to_string())?)
    }

    fn pending(&self) -> Result<Vec<Memo>, String> {
        let conn = self.conn()?;
        sync::pending_ids(&conn, None)?.into_iter().map(|id| db::get_memo(&conn, id)).collect()
    }

    fn writeback_list(&self) -> ToolResult {
        let items: Vec<Value> = self
            .pending()?
            .iter()
            .map(|m| json!({"memo": brief(m), "pending_action": m.pending_writeback, "error": m.sync_error}))
            .collect();
        Ok(json!({"total": items.len(), "items": items, "note": "重试用 writeback_retry（需两步确认）；禅道任务要改工时请用 memo_set_status(status=done, consumed_hours)"}))
    }

    fn writeback_retry(&self, a: &Map<String, Value>) -> ToolResult {
        let mut list = self.pending()?;
        if let Some(ids) = a.get("ids").and_then(Value::as_array) {
            let ids: Vec<i64> = ids.iter().filter_map(Value::as_i64).collect();
            if let Some(bad) = ids.iter().find(|id| !list.iter().any(|m| m.id == **id)) {
                return Err(format!("条目 {bad} 没有待回写的动作（用 writeback_list 查看）"));
            }
            list.retain(|m| ids.contains(&m.id));
        }
        if list.is_empty() {
            return Err("没有待回写的条目".into());
        }
        let mut items = Vec::new();
        for m in &list {
            let action: Value = m.pending_writeback.as_deref().and_then(|p| serde_json::from_str(p).ok()).unwrap_or_default();
            let hours = action["consumed"].as_f64().or(Some(0.0));
            items.push(json!({"memo": brief(m), "writeback": writeback_plan(m, hours, action["comment"].as_str())?, "last_error": m.sync_error}));
        }
        let preview = json!({"action": "重试完成回写（写入飞书/禅道）", "items": items});
        if let Some(r) = self.gate("writeback_retry", a, preview, json!(list))? {
            return Ok(r);
        }
        let remotes = Remotes::load(&*self.conn()?)?.0;
        let db = self.db()?;
        let mut results = Vec::new();
        for m in &list {
            let r = tauri::async_runtime::block_on(sync::flush(db, &remotes, m.id));
            results.push(json!({"id": m.id, "title": m.title, "ok": r.is_ok(), "error": r.err()}));
        }
        Ok(json!({"results": results}))
    }

    fn zentao_projects(&self) -> ToolResult {
        let s = db::get_settings(&*self.conn()?)?;
        Ok(json!({"enabled": s.zentao_enabled, "url": s.zentao_url, "account": s.zentao_account, "selected_projects": s.zentao_projects}))
    }

    fn zentao_push_options(&self, a: &Map<String, Value>) -> ToolResult {
        let cfg = push::config(&*self.conn()?)?;
        let o = tauri::async_runtime::block_on(push::options(self.db()?, &cfg, req_i64(a, "id")?))?;
        serde_json::to_value(&o).map_err(|e| e.to_string())
    }

    fn zentao_push(&self, a: &Map<String, Value>) -> ToolResult {
        let id = req_i64(a, "id")?;
        let (cfg, m) = {
            let conn = self.conn()?;
            (push::config(&conn)?, db::get_memo(&conn, id)?)
        };
        if m.source == "zentao" {
            return Err("已是禅道条目，无需推送".into());
        }
        let input = PushInput {
            project_id: req_i64(a, "project_id")?,
            execution_id: req_i64(a, "execution_id")?,
            name: opt_str(a, "name").unwrap_or(m.title.clone()),
            desc: a.get("desc").and_then(Value::as_str).map(String::from).unwrap_or(m.content.clone()),
            deadline: opt_str(a, "deadline").or(m.due_date.clone()).unwrap_or_default(),
            pri: a.get("pri").and_then(Value::as_i64).unwrap_or_else(|| push::pri_of(&m.priority)),
            r#type: opt_str(a, "type").unwrap_or_else(|| "devel".into()),
            estimate: a.get("estimate").and_then(Value::as_f64),
        };
        let (draft, project) = push::validate(&input, &cfg)?;
        let mut effects = vec![
            format!("在禅道项目「{project}」的执行 #{} 下创建任务，指派给 {}", input.execution_id, cfg.account),
            "本地条目转为禅道条目：之后标题、内容、截止以禅道为准，完成时自动回写禅道；标签、备注、工作目录、Claude 会话保留".to_string(),
        ];
        match m.status.as_str() {
            "doing" => effects.push("本地是进行中：创建后随即在禅道中「开始」该任务".into()),
            "done" => effects.push("本地已完成：创建后还需用 memo_set_status(status=done, consumed_hours) 完成禅道任务（会再次两步确认）".into()),
            _ => {}
        }
        if m.source == "feishu" {
            effects.push("飞书记录保持原样（不回写），之后不再同步到此条目".into());
        }
        let preview = json!({
            "action": "推送到禅道（在禅道中新建任务）",
            "memo": brief(&m),
            "task": {"project": project, "project_id": input.project_id, "execution_id": input.execution_id, "name": draft.name,
                     "desc": clip(&draft.desc, 300), "deadline": draft.deadline, "pri": draft.pri, "type": draft.r#type,
                     "estimate": draft.estimate, "assigned_to": cfg.account},
            "effects": effects,
        });
        if let Some(r) = self.gate("zentao_push", a, preview, json!(m))? {
            return Ok(r);
        }
        let m = tauri::async_runtime::block_on(push::push(self.db()?, &cfg, id, &input))?;
        Ok(json!({"memo": m, "zentao_task_id": m.external_id, "warning": (!m.sync_error.is_empty()).then_some(&m.sync_error)}))
    }

    // ------------------------------------------------------------ 工作目录 / Claude 会话（不启动任何程序）

    fn work_dir_set(&self, a: &Map<String, Value>) -> ToolResult {
        let dir = claude::valid_work_dir(a.get("dir").and_then(Value::as_str))?;
        let m = db::set_work_dir(&*self.conn()?, req_i64(a, "id")?, dir.as_deref())?;
        Ok(json!({"memo": row(&m)}))
    }

    fn claude_list_sessions(&self, a: &Map<String, Value>) -> ToolResult {
        let dir = opt_str(a, "dir");
        let limit = a.get("limit").and_then(Value::as_i64).unwrap_or(30).clamp(1, 200) as usize;
        let all = claude::scan(&claude::root()?, dir.as_deref());
        let conn = self.conn()?;
        let mut items = Vec::new();
        for s in all.iter().take(limit) {
            let at: String = conn
                .query_row("SELECT datetime(?1 / 1000, 'unixepoch', 'localtime')", [s.last_active], |r| r.get(0))
                .map_err(|e| e.to_string())?;
            items.push(json!({"id": s.id, "title": s.title, "cwd": s.cwd, "last_active": at}));
        }
        Ok(json!({"total": all.len(), "items": items}))
    }

    fn claude_link_session(&self, a: &Map<String, Value>) -> ToolResult {
        let (id, sid) = (req_i64(a, "id")?, req_str(a, "session_id")?);
        let sid = sid.trim().to_string();
        if !claude::valid_id(&sid) {
            return Err("会话 id 不合法".into());
        }
        let root = claude::root()?;
        let cwd = claude::scan(&root, None).into_iter().find(|s| s.id == sid).map(|s| s.cwd).ok_or(claude::SESSION_GONE)?;
        let m = db::set_claude_link(&*self.conn()?, id, Some(&sid), Some(&cwd))?;
        Ok(json!({"memo": row(&m), "session_cwd": cwd}))
    }

    // ------------------------------------------------------------ git 提交（工时估算材料，不调 AI）

    fn memo_git_commits(&self, a: &Map<String, Value>) -> ToolResult {
        let (m, _ai, zt, commits) = tauri::async_runtime::block_on(prefill::gather(self.db()?, req_i64(a, "id")?))?;
        let git = match &commits {
            None => json!({"available": false, "reason": "条目没有工作目录，或目录不是 git 仓库 / 没装 git / 仓库未配置 user.email"}),
            Some((list, matched)) => json!({
                "available": true,
                "matched_by": match matched { prefill::Matched::TaskId => "提交说明中带禅道任务号".to_string(), prefill::Matched::Since(s) => format!("{s} 至今的提交") },
                "commits": list,
            }),
        };
        let est = tauri::async_runtime::block_on(prefill::compute(None, (&m.title, &m.content, &m.local_note), &zt, commits));
        Ok(json!({
            "memo": {"id": m.id, "title": m.title, "work_dir": m.work_dir, "source": m.source, "external_type": m.external_type, "external_id": m.external_id, "created_at": m.created_at},
            "git": git,
            "zentao_hours": zt,
            "rule_estimate": {"hours": est.hours, "basis": est.basis, "source": est.source},
            "rule": format!("我的提交按作者时间排序，相邻间隔 > {} 小时分段，每段 = 末 − 首 + {} 小时，求和按 0.5 取整", prefill::GAP_HOURS, prefill::PAD_HOURS),
        }))
    }

    fn settings_get(&self) -> ToolResult {
        let s = db::get_settings(&*self.conn()?)?;
        let mut v = serde_json::to_value(&s).map_err(|e| e.to_string())?;
        v["note"] = json!("只读；API Key、飞书 App Secret、禅道密码只显示掩码。修改设置请在 workMemo 窗口中进行");
        Ok(v)
    }
}

// ---------------------------------------------------------------- 工具定义（JSON Schema）

fn server_info() -> Value {
    json!({"name": SERVER_NAME, "title": "workMemo 备忘录", "version": env!("CARGO_PKG_VERSION")})
}

fn supported_versions() -> Vec<&'static str> {
    std::iter::once(MODERN_VERSION).chain(LEGACY_VERSIONS).collect()
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    /// 只读本机数据
    Read,
    /// 只读，但会请求飞书/禅道（GET）
    ReadRemote,
    /// 直接执行的本机写入
    Write,
    /// 两步确认；remote = 会写飞书/禅道
    Confirm { remote: bool },
    /// 视参数而定：会回写远端时两步确认，否则直接执行
    MaybeConfirm,
}

const CONFIRM_NOTE: &str = "【两步确认】第一次调用（不带 confirm_token）只返回 preview 与 confirm_token、不执行；把预览给用户看并得到同意后，用完全相同的参数加上 confirm_token 再调用一次才执行。令牌一次性、5 分钟有效，预览后数据变了会被拒绝。";

fn tool(name: &str, title: &str, desc: &str, mut props: Value, required: &[&str], kind: Kind) -> Value {
    let confirm = matches!(kind, Kind::Confirm { .. } | Kind::MaybeConfirm);
    if confirm {
        props["confirm_token"] = json!({"type": "string", "description": "两步确认的第二步才传：第一步返回的 confirm_token"});
    }
    let description = if confirm { format!("{desc}\n{CONFIRM_NOTE}") } else { desc.to_string() };
    json!({
        "name": name,
        "title": title,
        "description": description,
        "inputSchema": {"type": "object", "properties": props, "required": required, "additionalProperties": false},
        "annotations": {
            "title": title,
            "readOnlyHint": matches!(kind, Kind::Read | Kind::ReadRemote),
            "destructiveHint": confirm,
            "idempotentHint": matches!(kind, Kind::Read | Kind::ReadRemote),
            "openWorldHint": matches!(kind, Kind::ReadRemote | Kind::Confirm { remote: true } | Kind::MaybeConfirm),
        },
    })
}

pub fn tools() -> Vec<Value> {
    let s = |d: &str| json!({"type": "string", "description": d});
    let date = |d: &str| json!({"type": "string", "pattern": "^\\d{4}-\\d{2}-\\d{2}$", "description": d});
    let int = |d: &str| json!({"type": "integer", "description": d});
    let id = json!({"type": "integer", "minimum": 1, "description": "备忘条目 id（来自 memo_list / memo_get）"});
    let ty = json!({"type": "string", "enum": ["task", "requirement"], "description": "task 工作事项（自己要做的）/ requirement 需求（别人提出的）"});
    let st = json!({"type": "string", "enum": ["todo", "doing", "done", "shelved"], "description": "todo 待处理 / doing 进行中 / done 已完成 / shelved 已搁置"});
    let pri = json!({"type": "string", "enum": ["high", "medium", "low"]});
    let kind = json!({"type": "string", "enum": ["project", "person"], "description": "project 项目 / person 人员"});
    let hours = json!({"type": "number", "minimum": 0, "maximum": 1000, "description": "禅道任务改为已完成时必填：本次消耗工时（小时），可先用 memo_git_commits 估算"});
    let comment = s("禅道任务完成说明（finish 的备注），留空 = “由 workMemo 标记完成”");
    let memo_fields = |with_status: bool| {
        let mut p = json!({
            "title": s("标题，1~200 字"),
            "content": s("详细内容，支持 Markdown"),
            "type": ty,
            "priority": pri,
            "project": s("项目名称（清单内名称；清单外的新名称会自动加入清单；空字符串 = 清空）"),
            "person": s("提出人（清单内姓名或别名；新名称自动加入清单；空字符串 = 清空）"),
            "channel": s("沟通渠道，如 飞书、会议、口头、禅道、邮件"),
            "due_date": s("截止日期 YYYY-MM-DD；空字符串 = 清空"),
            "tags": s("标签，逗号分隔"),
            "local_note": s("备注，支持 Markdown（所有条目可写；同步条目的备注只存本地，同步不覆盖）"),
        });
        if with_status {
            p["status"] = st.clone();
        }
        p
    };
    let mut update = memo_fields(true);
    update["id"] = id.clone();
    update["consumed_hours"] = hours.clone();
    update["finish_comment"] = comment.clone();
    let mut create = memo_fields(true);
    create["status"] = st.clone();
    vec![
        // ---- 备忘
        tool(
            "memo_list",
            "查询备忘",
            "按条件查询备忘条目（条件可组合、均可省略），返回精简行与匹配总数 total；默认按“未完成在前、截止日期升序”排序，分页。",
            json!({
                "type": ty,
                "status": {"type": "array", "items": st, "description": "状态列表；“未完成” = [\"todo\",\"doing\"]"},
                "project": s("项目名称（清单内名称，含已停用）"),
                "project_id": int("项目 id；0 = 无项目"),
                "person": s("提出人姓名或别名"),
                "person_id": int("提出人 id；0 = 无提出人"),
                "has_questions": {"type": "boolean", "description": "true = 只看有 AI 待确认问题的"},
                "include_archived": {"type": "boolean", "description": "true = 包含已归档的条目（默认不返回已归档的）"},
                "tag": s("标签（整词匹配）"),
                "source": s("渠道或提出人姓名（模糊匹配）"),
                "keyword": s("标题、内容、提出人（含别名）关键字"),
                "due_from": date("截止日期起（含）"),
                "due_to": date("截止日期止（含）；“今日到期/逾期”= due_to 今天 + status [todo,doing]"),
                "created_from": date("创建日期起（含）"),
                "created_to": date("创建日期止（含）"),
                "completed_from": date("完成日期起（含）"),
                "completed_to": date("完成日期止（含）"),
                "page": {"type": "integer", "minimum": 1, "description": "页码，默认 1"},
                "page_size": {"type": "integer", "minimum": 1, "maximum": 200, "description": "每页条数，默认 50"},
            }),
            &[],
            Kind::Read,
        ),
        tool("memo_get", "查看备忘", "按 id 取单条备忘的全部字段，并说明哪些字段只读（同步条目）。备注里的图片写作 ![image](att:<文件名>)，attachments 给出这些图片的本机绝对路径（不支持经 MCP 上传图片）。", json!({"id": id}), &["id"], Kind::Read),
        tool(
            "memo_create",
            "新建备忘",
            "新建一条本地备忘，只有 title 必填（类型默认 task、状态 todo、优先级 medium）。",
            create,
            &["title"],
            Kind::Write,
        ),
        tool(
            "memo_update",
            "修改备忘",
            "修改一条备忘，只传要改的字段。同步条目（source 为 feishu / zentao）的标题、内容、截止（项目取自远端时含项目）不能改；把同步条目改为已完成会回写远端，此时需两步确认（禅道任务须带 consumed_hours）；其他修改直接执行。",
            update,
            &["id"],
            Kind::MaybeConfirm,
        ),
        tool(
            "memo_set_status",
            "改状态",
            "只改状态。本地条目直接执行；同步条目改为已完成会回写远端（禅道任务「完成」带工时与说明 / 禅道 Bug「解决」/ 飞书状态改为完成值），需两步确认；已完成但回写失败的条目再次设为 done = 重试回写（可改工时）。本地重新打开不会在远端重新激活。",
            json!({"id": id, "status": st, "consumed_hours": hours, "finish_comment": comment}),
            &["id", "status"],
            Kind::MaybeConfirm,
        ),
        tool("memo_delete", "删除备忘", "物理删除一条备忘（不可恢复）。", json!({"id": id}), &["id"], Kind::Confirm { remote: false }),
        tool("memo_list_tags", "已用标签", "所有条目用过的标签（去重）。", json!({}), &[], Kind::Read),
        // ---- AI 追问
        tool("question_list", "待确认问题", "列出有 AI 待确认问题的条目及其问题（field、question、options、allow_new、mention）。", json!({}), &[], Kind::Read),
        tool(
            "question_answer",
            "回答待确认问题",
            "回答一个待确认问题并写入该字段：project / person 填名称（新名称自动加入清单），due_date 填 YYYY-MM-DD，type 填 task / requirement。",
            json!({"id": id, "field": {"type": "string", "enum": ["project", "person", "due_date", "type"]}, "value": s("答案")}),
            &["id", "field", "value"],
            Kind::Write,
        ),
        tool(
            "question_dismiss",
            "忽略待确认问题",
            "忽略一个待确认问题（字段保持不变，问题消失）。",
            json!({"id": id, "field": {"type": "string", "enum": ["project", "person", "due_date", "type"]}}),
            &["id", "field"],
            Kind::Write,
        ),
        // ---- 清单
        tool(
            "dict_list",
            "项目/人员清单",
            "列出项目或人员清单（人员含别名），每项带引用它的备忘条数 memo_count。",
            json!({"kind": kind, "include_inactive": {"type": "boolean", "description": "是否包含已停用的，默认 false"}}),
            &["kind"],
            Kind::Read,
        ),
        tool(
            "dict_add",
            "加入清单",
            "新增项目或人员；同名的已停用项会被重新启用；同名启用项报错。",
            json!({"kind": kind, "name": s("名称，1~50 字"), "aliases": s("别名，逗号分隔，仅人员")}),
            &["kind", "name"],
            Kind::Write,
        ),
        tool(
            "dict_update",
            "修改清单条目",
            "改名、改别名（仅人员）、停用（active=false）或启用清单条目；重名会被拒绝。改名后所有引用它的条目随之显示新名。",
            json!({"kind": kind, "id": int("清单条目 id（来自 dict_list）"), "name": s("新名称"), "aliases": s("新别名，逗号分隔，仅人员；空字符串 = 清空"), "active": {"type": "boolean", "description": "false = 停用（下拉与筛选中不再出现，老条目仍显示名称），true = 启用"}}),
            &["kind", "id"],
            Kind::Write,
        ),
        tool(
            "dict_delete",
            "删除清单条目",
            "物理删除清单条目；只有没被任何备忘引用（memo_count = 0）的才能删，否则只能停用。",
            json!({"kind": kind, "id": int("清单条目 id")}),
            &["kind", "id"],
            Kind::Confirm { remote: false },
        ),
        // ---- 总结
        tool(
            "summary_data",
            "总结数据",
            "取日报/周报素材（结构化数据，由你自己总结）：completed = 完成时间在 [from, to] 内的条目；in_progress = 当前进行中的条目。",
            json!({"from": date("开始日期"), "to": date("结束日期（含）")}),
            &["from", "to"],
            Kind::Read,
        ),
        // ---- 同步
        tool(
            "sync_preview",
            "同步预览",
            "从飞书多维表格、禅道拉取并与本地对比，返回变化预览（新增 / 更新 / 完成 / 来源已移除）与 preview_id，不写入任何东西；只请求远端（GET / 查询）。新预览替换旧的。",
            json!({"source": {"type": "string", "enum": ["feishu", "zentao"], "description": "只同步某一来源；省略 = 全部已启用的"}}),
            &[],
            Kind::ReadRemote,
        ),
        tool(
            "sync_apply",
            "确认同步",
            "把最近一次 sync_preview 中选中的变化写入本机数据库（一个事务；预览后本地改过的条目自动跳过）。",
            json!({"preview_id": s("sync_preview 返回的 preview_id"), "selected_ids": {"type": "array", "items": {"type": "integer"}, "minItems": 1, "description": "要写入的 items[].id"}}),
            &["preview_id", "selected_ids"],
            Kind::Confirm { remote: false },
        ),
        tool("writeback_list", "待回写列表", "已在本地完成、但回写飞书/禅道失败待重试的条目，带失败原因。", json!({}), &[], Kind::Read),
        tool(
            "writeback_retry",
            "重试回写",
            "重试完成回写（写入飞书/禅道）。",
            json!({"ids": {"type": "array", "items": {"type": "integer"}, "description": "只重试这些条目；省略 = 全部待回写的"}}),
            &[],
            Kind::Confirm { remote: true },
        ),
        // ---- 禅道
        tool("zentao_projects", "禅道所选项目", "设置中选择同步的禅道项目、账号与是否启用（本机数据，不请求禅道）。", json!({}), &[], Kind::Read),
        tool(
            "zentao_push_options",
            "推送选项",
            "推送某条目到禅道前取选项：所选项目各自未关闭的执行（最近的在前）、预选的项目/执行、任务类型列表、指派账号。会请求禅道（只读 GET）。",
            json!({"id": id}),
            &["id"],
            Kind::ReadRemote,
        ),
        tool(
            "zentao_push",
            "推送到禅道",
            "把一条非禅道条目（本地或飞书）在禅道中建成任务，并就地转为禅道同步条目。name/desc/deadline/pri/type 缺省取条目的标题/内容/截止/优先级/开发；截止为禅道必填。",
            json!({
                "id": id,
                "project_id": int("禅道项目 id（zentao_push_options 的 projects[].id）"),
                "execution_id": int("禅道执行 id（projects[].executions[].id）"),
                "name": s("任务名，默认 = 条目标题"),
                "desc": s("任务描述，默认 = 条目内容"),
                "deadline": date("截止日期，默认 = 条目截止（禅道必填）"),
                "pri": {"type": "integer", "minimum": 1, "maximum": 4, "description": "禅道优先级 1~4；默认按条目优先级 高 2 / 中 3 / 低 4"},
                "type": s("任务类型（zentao_push_options 的 types[].value），默认 devel"),
                "estimate": {"type": "number", "minimum": 0, "maximum": 1000, "description": "预计工时（小时），可省略"},
            }),
            &["id", "project_id", "execution_id"],
            Kind::Confirm { remote: true },
        ),
        // ---- 工作目录与 Claude 会话
        tool("work_dir_list", "用过的工作目录", "条目用过的工作目录（去重，最近修改的在前，至多 50 个）。", json!({}), &[], Kind::Read),
        tool(
            "work_dir_set",
            "设置工作目录",
            "设置或清除条目的工作目录（须是已存在的绝对路径目录；null 或空字符串 = 清除）。memo_git_commits 按它查 git 提交。不打开资源管理器。",
            json!({"id": id, "dir": {"type": ["string", "null"], "description": "绝对路径；null / 空 = 清除"}}),
            &["id", "dir"],
            Kind::Write,
        ),
        tool(
            "claude_list_sessions",
            "Claude 会话列表",
            "本机 Claude Code 会话（只含 id、标题、目录、最后活动时间），按最后活动倒序；给 dir 时只列该目录或其子目录下的。只读，不启动任何程序。",
            json!({"dir": s("只列该目录（含子目录）下的会话"), "limit": {"type": "integer", "minimum": 1, "maximum": 200, "description": "最多返回条数，默认 30"}}),
            &[],
            Kind::Read,
        ),
        tool(
            "claude_link_session",
            "关联 Claude 会话",
            "把条目关联到一个已有的 Claude Code 会话（一个条目一个，可换）；条目还没有工作目录时用会话目录填上。只记录关联，不打开终端；打开会话只能在 workMemo 窗口中进行。",
            json!({"id": id, "session_id": s("会话 id（claude_list_sessions 的 items[].id）")}),
            &["id", "session_id"],
            Kind::Write,
        ),
        tool("claude_unlink_session", "取消关联会话", "取消条目与 Claude 会话的关联（工作目录保留）。", json!({"id": id}), &["id"], Kind::Write),
        // ---- 估工时材料与设置
        tool(
            "memo_git_commits",
            "工时估算材料",
            "条目工作目录中“我的” git 提交（优先匹配禅道任务号，否则取开始时间至今）、规则估算工时与禅道工时（禅道任务时只读 GET），供你自己估算本次消耗工时。不调用 AI。",
            json!({"id": id}),
            &["id"],
            Kind::ReadRemote,
        ),
        tool("settings_get", "查看设置", "只读查看设置：AI、飞书、禅道配置与上次同步时间；密钥只显示掩码。", json!({}), &[], Kind::Read),
    ]
}

/// 按 inputSchema 校验参数：不认识的参数、缺少必填、类型与枚举不符都报错（让模型自行修正）
fn check_args(schema: &Value, a: &Map<String, Value>) -> Result<(), String> {
    let props = schema["properties"].as_object().cloned().unwrap_or_default();
    for (k, v) in a {
        let p = props.get(k).ok_or_else(|| format!("未知参数：{k}（可用：{}）", props.keys().cloned().collect::<Vec<_>>().join("、")))?;
        check_value(k, p, v)?;
    }
    for r in schema["required"].as_array().into_iter().flatten().filter_map(Value::as_str) {
        if !a.contains_key(r) {
            return Err(format!("缺少必填参数：{r}"));
        }
    }
    Ok(())
}

fn check_value(k: &str, p: &Value, v: &Value) -> Result<(), String> {
    let types: Vec<&str> = match &p["type"] {
        Value::String(t) => vec![t.as_str()],
        Value::Array(ts) => ts.iter().filter_map(Value::as_str).collect(),
        _ => Vec::new(),
    };
    let ok = types.iter().any(|t| match *t {
        "string" => v.is_string(),
        "integer" => v.is_i64() || v.as_f64().is_some_and(|f| f.fract() == 0.0),
        "number" => v.is_number(),
        "boolean" => v.is_boolean(),
        "array" => v.is_array(),
        "null" => v.is_null(),
        _ => true,
    });
    if !ok {
        return Err(format!("参数 {k} 类型应为 {}", types.join(" 或 ")));
    }
    if let Some(e) = p["enum"].as_array() {
        if !e.contains(v) {
            return Err(format!("参数 {k} 只能是 {}", e.iter().map(Value::to_string).collect::<Vec<_>>().join(" / ")));
        }
    }
    if let (Some(items), Some(arr)) = (p.get("items"), v.as_array()) {
        for x in arr {
            check_value(k, items, x)?;
        }
    }
    if let (Some(min), Some(n)) = (p["minimum"].as_f64(), v.as_f64()) {
        if n < min {
            return Err(format!("参数 {k} 不能小于 {min}"));
        }
    }
    if let (Some(max), Some(n)) = (p["maximum"].as_f64(), v.as_f64()) {
        if n > max {
            return Err(format!("参数 {k} 不能大于 {max}"));
        }
    }
    if let (Some(min), Some(arr)) = (p["minItems"].as_u64(), v.as_array()) {
        if (arr.len() as u64) < min {
            return Err(format!("参数 {k} 至少要 {min} 项"));
        }
    }
    Ok(())
}

// ---------------------------------------------------------------- 小工具

fn error_resp(id: Value, code: i64, message: &str, data: Option<Value>) -> String {
    let mut e = json!({"code": code, "message": message});
    if let Some(d) = data {
        e["data"] = d;
    }
    json!({"jsonrpc": "2.0", "id": id, "error": e}).to_string()
}

fn tool_error(msg: &str) -> Value {
    json!({"content": [{"type": "text", "text": format!("错误：{msg}")}], "isError": true})
}

/// 规范化 JSON（对象键排序），用于把令牌绑定到参数与预览
fn canon(v: &Value) -> String {
    match v {
        Value::Object(m) => {
            let mut keys: Vec<&String> = m.keys().collect();
            keys.sort();
            let parts: Vec<String> = keys.iter().map(|k| format!("{}:{}", Value::from(k.as_str()), canon(&m[*k]))).collect();
            format!("{{{}}}", parts.join(","))
        }
        Value::Array(a) => format!("[{}]", a.iter().map(canon).collect::<Vec<_>>().join(",")),
        other => other.to_string(),
    }
}

fn without(a: &Map<String, Value>, keys: &[&str]) -> Map<String, Value> {
    a.iter().filter(|(k, _)| !keys.contains(&k.as_str())).map(|(k, v)| (k.clone(), v.clone())).collect()
}

fn opt_str(a: &Map<String, Value>, k: &str) -> Option<String> {
    a.get(k).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(String::from)
}

fn req_str(a: &Map<String, Value>, k: &str) -> Result<String, String> {
    a.get(k).and_then(Value::as_str).map(String::from).ok_or_else(|| format!("缺少参数 {k}"))
}

fn req_i64(a: &Map<String, Value>, k: &str) -> Result<i64, String> {
    a.get(k).and_then(|v| v.as_i64().or_else(|| v.as_f64().filter(|f| f.fract() == 0.0).map(|f| f as i64))).ok_or_else(|| format!("缺少参数 {k}"))
}

fn flag(a: &Map<String, Value>, k: &str) -> bool {
    a.get(k).and_then(Value::as_bool).unwrap_or(false)
}

fn opt_date(a: &Map<String, Value>, k: &str) -> Result<Option<String>, String> {
    match opt_str(a, k) {
        Some(d) if !ai::is_date(&d) => Err(format!("参数 {k} 须为 YYYY-MM-DD 日期：{d}")),
        d => Ok(d),
    }
}

fn clip(s: &str, n: usize) -> String {
    if s.chars().count() <= n { s.to_string() } else { format!("{}…", s.chars().take(n).collect::<String>()) }
}

/// 名称 → 清单 id：本名精确匹配（含已停用）；人员再认启用项的唯一别名
fn dict_id(conn: &Connection, kind: &str, name: &str) -> Result<i64, String> {
    let n = name.trim();
    if let Some(d) = db::list_dict(conn, kind, true)?.into_iter().find(|d| d.name == n) {
        return Ok(d.id);
    }
    if kind == "person" {
        if let Some(d) = ai::Dict::load(conn)?.person(n) {
            return Ok(d.id);
        }
    }
    Err(format!("{}清单中没有『{n}』，可用 dict_list 查看", if kind == "project" { "项目" } else { "人员" }))
}

fn find_dict(conn: &Connection, kind: &str, id: i64) -> Result<db::DictItem, String> {
    db::list_dict(conn, kind, true)?.into_iter().find(|d| d.id == id).ok_or_else(|| format!("清单中没有 id {id}"))
}

/// 列表中的一行（不含内容全文）
fn row(m: &Memo) -> Value {
    json!({
        "id": m.id, "title": m.title, "type": m.r#type, "status": m.status, "priority": m.priority,
        "project": m.project_name, "person": m.person_name, "channel": m.source_channel, "due_date": m.due_date, "tags": m.tags,
        "source": m.source, "external_type": m.external_type, "external_id": m.external_id, "sync_error": m.sync_error,
        "pending_writeback": m.pending_writeback.is_some(), "questions": m.ai_questions.len(),
        "work_dir": m.work_dir, "claude_session_id": m.claude_session_id,
        "created_at": m.created_at, "updated_at": m.updated_at, "completed_at": m.completed_at, "archived_at": m.archived_at,
    })
}

/// 预览中的条目摘要；含 updated_at 与回写状态，第二步据此判断数据是否变化
fn brief(m: &Memo) -> Value {
    json!({
        "id": m.id, "title": m.title, "type": m.r#type, "status": m.status, "source": m.source,
        "external_type": m.external_type, "external_id": m.external_id, "updated_at": m.updated_at,
        "pending_writeback": m.pending_writeback, "sync_error": m.sync_error,
    })
}

/// 改为（或再次设为）已完成会回写远端：同步条目，且从未完成变为完成，或已完成但回写待重试
fn writes_back(m: &Memo, status: &str) -> bool {
    m.is_synced() && status == "done" && (m.status != "done" || m.pending_writeback.is_some())
}

/// 将写入远端的内容（13.4）；禅道任务必须给出本次消耗工时
fn writeback_plan(m: &Memo, hours: Option<f64>, comment: Option<&str>) -> Result<Value, String> {
    let ext = m.external_id.as_deref().unwrap_or_default();
    Ok(match (m.source.as_str(), m.external_type.as_deref()) {
        ("zentao", Some("task")) => {
            let h = hours.ok_or("这是禅道任务，完成时须提供 consumed_hours（本次消耗工时，0~1000 小时；可先用 memo_git_commits 估算）")?;
            sync::check_hours(h)?;
            let c = comment.map(str::trim).filter(|c| !c.is_empty()).unwrap_or(zentao::DEFAULT_COMMENT);
            json!({"target": "禅道", "action": format!("任务 #{ext} 「完成」"), "consumed_hours": h, "comment": c})
        }
        ("zentao", _) => json!({"target": "禅道", "action": format!("Bug #{ext} 「解决」（解决方案：已解决 fixed）")}),
        _ => json!({"target": "飞书", "action": "多维表格记录的状态字段改为设置中的“完成值”"}),
    })
}

fn writeback_result(m: &Memo) -> Value {
    if m.pending_writeback.is_none() {
        json!({"ok": true})
    } else {
        json!({"ok": false, "error": m.sync_error, "note": "本地已完成；回写失败已记录（列表显示 ⚠），可用 writeback_retry 或 memo_set_status 重试"})
    }
}

// ---------------------------------------------------------------- stdio

/// 逐行读请求、逐行写响应；输出端只写 JSON-RPC
pub fn serve(srv: &Server, input: impl BufRead, mut out: impl Write) {
    for line in input.lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        if let Some(resp) = srv.handle(&line) {
            if writeln!(out, "{resp}").and_then(|_| out.flush()).is_err() {
                break;
            }
        }
    }
}

/// `workmemo.exe --mcp` 的入口；返回进程退出码
pub fn serve_stdio() -> i32 {
    let path = match default_db_path() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("workmemo MCP：{e}");
            return 1;
        }
    };
    eprintln!("workmemo MCP {} 已启动（stdio），数据库：{}", env!("CARGO_PKG_VERSION"), path.display());
    serve(&Server::new(path), std::io::stdin().lock(), std::io::stdout().lock());
    0
}

// ---------------------------------------------------------------- 设置抽屉：注册到 Claude Code

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct McpStatus {
    /// 未检测到 Claude Code 时为 None
    pub claude_path: Option<String>,
    pub registered: bool,
    /// `claude mcp get` 的 Scope / Status / Command / Args 行
    pub scope: String,
    pub health: String,
    pub command: String,
    pub args: String,
    /// 当前程序路径（注册时使用）
    pub exe: String,
    /// 已注册的命令就是当前程序 + --mcp
    pub matches: bool,
    pub debug: bool,
    /// 给其他客户端的配置片段
    pub config_json: String,
    /// 检测失败的原因（如超时）
    pub error: String,
}

pub fn add_args(exe: &str) -> Vec<String> {
    ["mcp", "add", "--scope", "user", SERVER_NAME, "--", exe, "--mcp"].iter().map(|s| s.to_string()).collect()
}

pub fn remove_args() -> Vec<String> {
    ["mcp", "remove", SERVER_NAME].iter().map(|s| s.to_string()).collect()
}

pub fn config_json(exe: &str) -> String {
    serde_json::to_string_pretty(&json!({"mcpServers": {SERVER_NAME: {"command": exe, "args": ["--mcp"]}}})).unwrap_or_default()
}

/// 解析 `claude mcp get <name>` 的输出：(scope, status, command, args)
pub fn parse_get(out: &str) -> (String, String, String, String) {
    let field = |name: &str| {
        out.lines().find_map(|l| l.trim().strip_prefix(name).and_then(|r| r.strip_prefix(':')).map(|v| v.trim().to_string())).unwrap_or_default()
    };
    (field("Scope"), field("Status"), field("Command"), field("Args"))
}

fn same_path(a: &str, b: &str) -> bool {
    !a.is_empty() && claude::norm_dir(a).eq_ignore_ascii_case(&claude::norm_dir(b))
}

const CLAUDE_TIMEOUT: Duration = Duration::from_secs(60);

fn run_claude(claude: &Path, args: &[String]) -> Result<(bool, String, String), String> {
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    claude::run_output(claude, &refs, CLAUDE_TIMEOUT).ok_or_else(|| "claude 命令超时或无法启动".to_string())
}

fn status_blocking() -> McpStatus {
    let exe = std::env::current_exe().map(|p| p.to_string_lossy().to_string()).unwrap_or_default();
    let mut s = McpStatus { exe: exe.clone(), debug: cfg!(debug_assertions), config_json: config_json(&exe), ..Default::default() };
    let Some(claude) = claude::detect(&claude::real_probe()).claude else { return s };
    s.claude_path = Some(claude.to_string_lossy().to_string());
    match run_claude(&claude, &["mcp".into(), "get".into(), SERVER_NAME.into()]) {
        Ok((ok, out, _)) => {
            s.registered = ok;
            if ok {
                (s.scope, s.health, s.command, s.args) = parse_get(&out);
                s.matches = same_path(&s.command, &exe) && s.args.split_whitespace().any(|a| a == "--mcp");
            }
        }
        Err(e) => s.error = e,
    }
    s
}

fn change_blocking(register: bool) -> Result<McpStatus, String> {
    let claude = claude::detect(&claude::real_probe()).claude.ok_or("未检测到 Claude Code")?;
    let exe = std::env::current_exe().map_err(|e| e.to_string())?.to_string_lossy().to_string();
    let fail = |out: String, err: String| {
        let msg = if err.trim().is_empty() { out } else { err };
        msg.trim().chars().take(300).collect::<String>()
    };
    let (registered, _, _) = run_claude(&claude, &["mcp".into(), "get".into(), SERVER_NAME.into()])?;
    if registered {
        let (ok, out, err) = run_claude(&claude, &remove_args())?;
        if !ok {
            return Err(format!("取消注册失败：{}", fail(out, err)));
        }
    }
    if register {
        let (ok, out, err) = run_claude(&claude, &add_args(&exe))?;
        if !ok {
            return Err(format!("注册失败：{}", fail(out, err)));
        }
    }
    Ok(status_blocking())
}

#[tauri::command]
pub async fn mcp_status() -> Result<McpStatus, String> {
    tauri::async_runtime::spawn_blocking(status_blocking).await.map_err(|e| e.to_string())
}

/// 注册（已注册则先移除再注册，以便更新路径）：claude mcp add --scope user workmemo -- <当前程序> --mcp
#[tauri::command]
pub async fn mcp_register() -> Result<McpStatus, String> {
    tauri::async_runtime::spawn_blocking(|| change_blocking(true)).await.map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn mcp_unregister() -> Result<McpStatus, String> {
    tauri::async_runtime::spawn_blocking(|| change_blocking(false)).await.map_err(|e| e.to_string())?
}

#[cfg(test)]
mod tests;
