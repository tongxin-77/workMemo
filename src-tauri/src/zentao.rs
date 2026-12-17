//! 禅道 RESTful API v1（设计文档 13.5，Q7：18.x+）。v1 没有“指派给我”接口：
//! 只遍历设置中所选的项目：项目 → 未关闭的执行 → 任务，以及项目 → Bug（`GET /projects/{id}/bugs`，按 Bug 自身的 project 过滤），
//! 再按 assignedTo == 我的账号过滤。列表形状已于 2026-12-15 对照真实禅道只读核实（见 13.5）；
//! finish 需要 realStarted，未开始的任务取当前时间（2026-12-15 经用户在真实禅道上遇到的报错确认）；
//! v1 返回的日期时间为 UTC ISO（`2026-12-15T10:08:12Z`，2026-12-15 在真实禅道确认），带回前换算为本地 `YYYY-MM-DD HH:MM:SS`；
//! 未核实：finish 是否接受 0 或小数工时、external_url 格式。

use std::collections::{HashMap, HashSet};
use std::sync::{LazyLock, Mutex};

use serde::Serialize;
use serde_json::{json, Value};

use crate::db::ZentaoProject;
use crate::sync::{http_client, Remote};

/// 每页条数；翻页规则见 list()
const LIMIT: usize = 100;
/// 单个列表最多翻的页数（防服务端忽略 page 参数时死循环）
const MAX_PAGES: usize = 200;

/// finish 的默认备注
pub const DEFAULT_COMMENT: &str = "由 workMemo 标记完成";

#[derive(Debug, Clone)]
pub struct ZentaoCfg {
    /// 服务器地址，如 http://zentao.example.com（不含 /api.php）
    pub url: String,
    pub account: String,
    pub password: String,
    /// 要同步的项目；为空时同步不拉取禅道（回写不受影响）
    pub projects: Vec<ZentaoProject>,
}

/// zentao_list_projects 的一项（设置里勾选用）
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ProjectInfo {
    pub id: i64,
    pub name: String,
    /// wait / doing / suspended / closed
    pub status: String,
}

/// §16 推送任务后「开始」的备注
pub const START_COMMENT: &str = "由 workMemo 开始";

/// §16 推送弹窗的执行（只列未关闭的）
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ExecutionInfo {
    pub id: i64,
    pub name: String,
    pub status: String,
    /// YYYY-MM-DD，可空
    pub begin: String,
    pub end: String,
}

/// §16 禅道任务类型（创建任务文档 716.html 的 type 枚举）
pub const TASK_TYPES: [(&str, &str); 9] = [
    ("devel", "开发"),
    ("design", "设计"),
    ("request", "需求"),
    ("test", "测试"),
    ("study", "研究"),
    ("discuss", "讨论"),
    ("ui", "界面"),
    ("affair", "事务"),
    ("misc", "其他"),
];

/// §16 创建任务的字段（已校验）
#[derive(Debug, Clone)]
pub struct TaskDraft {
    pub name: String,
    pub desc: String,
    pub deadline: String,
    pub pri: i64,
    pub r#type: String,
    pub estimate: Option<f64>,
}

/// 纯文本 → 禅道描述 HTML：转义 & < > 并把换行写成 <br />（同步回来时 html_to_text 还原）
fn text_to_html(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace("\r\n", "\n").replace('\n', "<br />")
}

/// §16 创建任务的请求体：assignedTo 按 go-zentao SDK 与用户可用示例发数组 [账号]（官方文档写 string）；
/// estStarted / deadline 文档标为必填：estStarted = 今天，截止早于今天时取截止日；desc 非空才发；estimate 只在填了时发
pub fn create_body(d: &TaskDraft, account: &str, today: &str) -> Value {
    let started = if d.deadline.as_str() < today { d.deadline.as_str() } else { today };
    let mut b = json!({
        "name": d.name,
        "type": d.r#type,
        "assignedTo": [account],
        "pri": d.pri,
        "estStarted": started,
        "deadline": d.deadline,
    });
    if !d.desc.trim().is_empty() {
        b["desc"] = text_to_html(d.desc.trim()).into();
    }
    if let Some(e) = d.estimate {
        b["estimate"] = e.into();
    }
    b
}

/// token 只存内存，按 服务器|账号 缓存
static TOKENS: LazyLock<Mutex<HashMap<String, String>>> = LazyLock::new(Default::default);

/// 回写失败的两类：禅道明确拒绝（可改工时重试） / 网络等其他错误
#[derive(Debug, PartialEq)]
pub enum WbError {
    Rejected(String),
    Other(String),
}

pub struct Client {
    http: reqwest::Client,
    cfg: ZentaoCfg,
    key: String,
}

/// 字符串或对象（如 {account, realname} / {code, name}）都取出账号/代码
fn code_of(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        Value::Object(o) => ["account", "code", "id"]
            .iter()
            .find_map(|k| o.get(*k).map(code_of).filter(|s| !s.is_empty()))
            .unwrap_or_default(),
        _ => String::new(),
    }
}

fn id_of(v: &Value) -> Option<i64> {
    match v {
        Value::Number(n) => n.as_i64(),
        Value::String(s) => s.trim().parse().ok(),
        Value::Object(o) => o.get("id").and_then(id_of),
        _ => None,
    }
}

/// 禅道日期：2026-12-20 / 2026-12-20 00:00:00 / 0000-00-00 / null
fn date_of(v: &Value) -> Option<String> {
    let s = v.as_str()?.get(..10)?;
    crate::ai::is_date(s).then(|| s.to_string())
}

/// 禅道日期时间 → 本地 `YYYY-MM-DD HH:MM:SS`（与 finishedDate 同格式同时区）：
/// UTC ISO（`2026-12-15T10:08:12Z`，可带小数秒）按 offset（本地相对 UTC 的秒数）换算；已是 `YYYY-MM-DD HH:MM:SS` 的原样返回；
/// 空 / `0000-00-00…` / 无法解析 → None
pub(crate) fn local_datetime(s: &str, offset: i64) -> Option<String> {
    let s = s.trim();
    let n = |a: usize, b: usize| s.get(a..b).filter(|x| x.bytes().all(|c| c.is_ascii_digit())).and_then(|x| x.parse::<i64>().ok());
    let (y, mo, d, h, mi, se) = (n(0, 4)?, n(5, 7)?, n(8, 10)?, n(11, 13)?, n(14, 16)?, n(17, 19)?);
    if y == 0 || !(1..=12).contains(&mo) || !(1..=31).contains(&d) {
        return None;
    }
    match s.as_bytes()[10] {
        b' ' if s.len() == 19 => return Some(s.to_string()),
        b'T' if s.ends_with('Z') => {}
        _ => return None,
    }
    // 公历日期 ↔ 1970-01-01 起的天数（Howard Hinnant 的 days_from_civil / civil_from_days）
    let yy = if mo <= 2 { y - 1 } else { y };
    let (era, yoe) = (yy.div_euclid(400), yy.rem_euclid(400));
    let doy = (153 * ((mo + 9) % 12) + 2) / 5 + d - 1;
    let days = era * 146097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719468;
    let t = days * 86400 + h * 3600 + mi * 60 + se + offset;
    let (z, sec) = (t.div_euclid(86400) + 719468, t.rem_euclid(86400));
    let (era, doe) = (z.div_euclid(146097), z.rem_euclid(146097));
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let (d, mo) = (doy - (153 * mp + 2) / 5 + 1, if mp < 10 { mp + 3 } else { mp - 9 });
    let y = yoe + era * 400 + i64::from(mo <= 2);
    Some(format!("{y:04}-{mo:02}-{d:02} {:02}:{:02}:{:02}", sec / 3600, sec % 3600 / 60, sec % 60))
}

/// HTML 转纯文本：块级标签换行，去掉其余标签，解常见实体，压缩空行
pub fn html_to_text(html: &str) -> String {
    let mut out = String::new();
    let mut rest = html;
    while let Some(i) = rest.find('<') {
        out.push_str(&rest[..i]);
        let Some(j) = rest[i..].find('>') else {
            rest = &rest[i..];
            break;
        };
        let raw = &rest[i + 1..i + j];
        let closing = raw.starts_with('/');
        let name: String = raw.trim_start_matches('/').to_ascii_lowercase().chars().take_while(|c| c.is_ascii_alphanumeric()).collect();
        // <br> 与块级元素的结束标签换行
        if name == "br" || (closing && matches!(name.as_str(), "p" | "div" | "li" | "tr" | "h1" | "h2" | "h3" | "h4")) {
            out.push('\n');
        }
        rest = &rest[i + j + 1..];
    }
    out.push_str(rest);
    let out = out
        .replace("&nbsp;", " ")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&amp;", "&");
    let lines: Vec<&str> = out.lines().map(str::trim_end).collect();
    let mut text = String::new();
    let mut blank = 0;
    for l in lines {
        if l.trim().is_empty() {
            blank += 1;
            continue;
        }
        if !text.is_empty() {
            text.push_str(if blank > 0 { "\n\n" } else { "\n" });
        }
        blank = 0;
        text.push_str(l);
    }
    text.trim().to_string()
}

/// 错误响应中的说明文字：{"error": "..."} / {"message": ...}
fn err_text(v: &Value, raw: &str) -> String {
    let s = match (v.get("error"), v.get("message")) {
        (Some(e), _) if !e.is_null() => e.as_str().map(String::from).unwrap_or_else(|| e.to_string()),
        (_, Some(m)) if !m.is_null() => m.as_str().map(String::from).unwrap_or_else(|| m.to_string()),
        _ => raw.to_string(),
    };
    s.chars().take(200).collect()
}

/// 2xx 且不是 {"error": …} / {"result": "fail"} 才算成功
fn failed(v: &Value) -> bool {
    v.get("error").is_some_and(|e| !e.is_null()) || v.get("result").and_then(Value::as_str) == Some("fail")
}

impl Client {
    pub fn new(cfg: &ZentaoCfg) -> Result<Client, String> {
        Ok(Client { http: http_client()?, key: format!("{}|{}", cfg.url, cfg.account), cfg: cfg.clone() })
    }

    fn api(&self, path: &str) -> String {
        format!("{}/api.php/v1{path}", self.cfg.url.trim_end_matches('/'))
    }

    fn net(e: reqwest::Error) -> String {
        if e.is_timeout() { "禅道请求超时（30 秒）".into() } else { format!("无法连接禅道：{e}") }
    }

    /// POST /tokens {account, password} → {token}
    async fn login(&self) -> Result<String, String> {
        let body = json!({"account": self.cfg.account, "password": self.cfg.password});
        let resp = self.http.post(self.api("/tokens")).json(&body).send().await.map_err(Self::net)?;
        let status = resp.status();
        let raw = resp.text().await.map_err(Self::net)?;
        let v: Value = serde_json::from_str(&raw).unwrap_or(Value::Null);
        match v.get("token").and_then(Value::as_str).filter(|t| !t.is_empty()) {
            Some(t) if status.is_success() => {
                TOKENS.lock().unwrap_or_else(|e| e.into_inner()).insert(self.key.clone(), t.to_string());
                Ok(t.to_string())
            }
            _ => Err(format!("禅道登录失败（{status}）：{}，请检查服务器地址、账号和密码", err_text(&v, &raw))),
        }
    }

    async fn token(&self) -> Result<String, String> {
        let cached = TOKENS.lock().unwrap_or_else(|e| e.into_inner()).get(&self.key).cloned();
        match cached {
            Some(t) => Ok(t),
            None => self.login().await,
        }
    }

    /// 带 Token 头的请求；401 时重新登录再试一次。返回 (HTTP 状态, JSON, 原文)
    async fn send(&self, method: reqwest::Method, path: &str, body: Option<&Value>) -> Result<(reqwest::StatusCode, Value, String), String> {
        let mut token = self.token().await?;
        for attempt in 0..2 {
            let mut req = self.http.request(method.clone(), self.api(path)).header("Token", &token);
            if let Some(b) = body {
                req = req.json(b);
            }
            let resp = req.send().await.map_err(Self::net)?;
            let status = resp.status();
            let raw = resp.text().await.map_err(Self::net)?;
            if status == reqwest::StatusCode::UNAUTHORIZED && attempt == 0 {
                TOKENS.lock().unwrap_or_else(|e| e.into_inner()).remove(&self.key);
                token = self.login().await?;
                continue;
            }
            return Ok((status, serde_json::from_str(&raw).unwrap_or(Value::Null), raw));
        }
        unreachable!()
    }

    async fn get(&self, path: &str) -> Result<Value, String> {
        let (status, v, raw) = self.send(reqwest::Method::GET, path, None).await?;
        if !status.is_success() || failed(&v) {
            return Err(format!("禅道 GET {path} 返回 {status}：{}", err_text(&v, &raw)));
        }
        // 实测：无权访问的项目返回 200 + 非 JSON 的跳转页
        if !v.is_object() && !v.is_array() {
            let path = path.split('?').next().unwrap_or(path);
            return Err(format!("禅道 GET {path} 返回的不是 JSON（可能无权访问该项目）"));
        }
        Ok(v)
    }

    /// GET /user → (账号, 姓名)
    pub async fn me(&self) -> Result<(String, String), String> {
        let v = self.get("/user").await?;
        let p = v.get("profile").unwrap_or(&v);
        let account = code_of(&p["account"]);
        if account.is_empty() {
            return Err("禅道 /user 没有返回账号".into());
        }
        Ok((account, p["realname"].as_str().unwrap_or_default().to_string()))
    }

    /// 翻页取全：?page=N&limit=100，响应形如 {page, total, limit, <key>: [...]}（已实测：项目/执行/任务/Bug 列表均如此，limit 生效、缺省 20）。
    /// 有 total 时取满为止；无 total 时某页不足 limit 即止；服务端忽略 page（两页首条相同）时停止
    async fn list(&self, path: &str, key: &str) -> Result<Vec<Value>, String> {
        let mut out: Vec<Value> = Vec::new();
        let mut prev_first: Option<Value> = None;
        for page in 1..=MAX_PAGES {
            let v = self.get(&format!("{path}?page={page}&limit={LIMIT}")).await?;
            let arr = match v.get(key).or(if v.is_array() { Some(&v) } else { None }) {
                Some(Value::Array(a)) => a.clone(),
                Some(Value::Object(o)) => o.values().cloned().collect(), // 个别版本以 id 为键返回对象
                _ => Vec::new(),
            };
            let first = arr.first().map(|x| x["id"].clone());
            if arr.is_empty() || (page > 1 && first == prev_first) {
                break;
            }
            prev_first = first;
            let n = arr.len();
            out.extend(arr);
            match v.get("total").and_then(Value::as_u64) {
                Some(total) if out.len() as u64 >= total => break,
                None if n < LIMIT => break,
                _ => {}
            }
        }
        Ok(out)
    }

    pub(crate) fn view_url(&self, kind: &str, id: &str) -> String {
        let base = self.cfg.url.trim_end_matches('/');
        format!("{base}/index.php?m={kind}&f=view&{kind}ID={id}")
    }

    /// GET /projects 翻页取全 → [{id, name, status}]；include_closed = false 时去掉已关闭的
    pub async fn list_projects(&self, include_closed: bool) -> Result<Vec<ProjectInfo>, String> {
        Ok(self
            .list("/projects", "projects")
            .await?
            .iter()
            .filter_map(|p| {
                let name = p["name"].as_str().unwrap_or_default().trim().to_string();
                Some(ProjectInfo { id: id_of(&p["id"])?, name, status: code_of(&p["status"]) })
            })
            .filter(|p| include_closed || p.status != "closed")
            .collect())
    }

    /// 拉取所选项目中指派给我的任务/Bug；`known` 为本地已有的 (external_type, external_id)，它们即使已改派他人/已完成也返回，
    /// 以便本地标“来源已移除”或已完成（禅道完成/关闭后 assignedTo 通常会变）。
    /// 所选项目不论状态都遍历（用户显式选择），其下已关闭的执行跳过；Bug 只取 project 为该项目的（无项目的 Bug 不同步）
    pub async fn pull(&self, known: &HashSet<(String, String)>) -> Result<Vec<Remote>, String> {
        let me = self.cfg.account.trim().to_string();
        let mut out = Vec::new();
        let keep = |ty: &str, id: &str, mine: bool| mine || known.contains(&(ty.to_string(), id.to_string()));
        for p in &self.cfg.projects {
            let pid = p.id;
            let pname = Some(p.name.clone()).filter(|n| !n.trim().is_empty());
            for e in self.list(&format!("/projects/{pid}/executions"), "executions").await? {
                let Some(eid) = id_of(&e["id"]) else { continue };
                if code_of(&e["status"]) == "closed" {
                    continue;
                }
                for t in self.list(&format!("/executions/{eid}/tasks"), "tasks").await? {
                    let Some(id) = id_of(&t["id"]).map(|i| i.to_string()) else { continue };
                    let mine = code_of(&t["assignedTo"]) == me;
                    if !keep("task", &id, mine) {
                        continue;
                    }
                    out.push(self.task_remote(&t, id, pname.clone(), mine));
                }
            }
            for b in self.list(&format!("/projects/{pid}/bugs"), "bugs").await? {
                // 实测该接口只返回 project 为本项目的 Bug；仍按 Bug 自身的 project 过滤（无项目 / 其他项目的不同步）
                if id_of(&b["project"]) != Some(pid) {
                    continue;
                }
                let Some(id) = id_of(&b["id"]).map(|i| i.to_string()) else { continue };
                let mine = code_of(&b["assignedTo"]) == me;
                if !keep("bug", &id, mine) {
                    continue;
                }
                out.push(self.bug_remote(&b, id, pname.clone(), mine));
            }
        }
        Ok(out)
    }

    fn task_remote(&self, t: &Value, id: String, project: Option<String>, mine: bool) -> Remote {
        Remote {
            ext_type: "task".into(),
            title: t["name"].as_str().unwrap_or_default().trim().to_string(),
            content: html_to_text(t["desc"].as_str().unwrap_or_default()),
            due: date_of(&t["deadline"]),
            project,
            url: self.view_url("task", &id),
            done: matches!(code_of(&t["status"]).as_str(), "done" | "closed" | "cancel"),
            mine,
            ext_id: id,
        }
    }

    fn bug_remote(&self, b: &Value, id: String, project: Option<String>, mine: bool) -> Remote {
        Remote {
            ext_type: "bug".into(),
            title: b["title"].as_str().unwrap_or_default().trim().to_string(),
            content: html_to_text(b["steps"].as_str().unwrap_or_default()),
            due: date_of(&b["deadline"]),
            project,
            url: self.view_url("bug", &id),
            done: matches!(code_of(&b["status"]).as_str(), "resolved" | "closed"),
            mine,
            ext_id: id,
        }
    }

    /// 13.3：本地有、却不在拉取结果中的条目逐条单查（`GET /tasks/{id}`、`GET /bugs/{id}`）。
    /// Ok(None) = 404 或已删除；其他失败为 Err（调用方本次不动该条目）。项目按所选项目的 id 取名，不在所选项目中为 None
    pub async fn lookup(&self, ty: &str, id: &str) -> Result<Option<Remote>, String> {
        let path = format!("/{ty}s/{id}");
        let (status, v, raw) = self.send(reqwest::Method::GET, &path, None).await?;
        if status == reqwest::StatusCode::NOT_FOUND || (status.is_success() && (v["deleted"] == json!(true) || code_of(&v["deleted"]) == "1")) {
            return Ok(None);
        }
        if !status.is_success() || failed(&v) || !v.is_object() {
            return Err(format!("禅道 GET {path} 返回 {status}：{}", err_text(&v, &raw)));
        }
        let pid = id_of(&v["project"]);
        let project = self.cfg.projects.iter().find(|p| Some(p.id) == pid).map(|p| p.name.clone()).filter(|n| !n.trim().is_empty());
        let mine = code_of(&v["assignedTo"]) == self.cfg.account.trim();
        let id = id.to_string();
        Ok(Some(if ty == "bug" { self.bug_remote(&v, id, project, mine) } else { self.task_remote(&v, id, project, mine) }))
    }

    /// 写操作：2xx 且非错误体为成功；收到响应但被拒 → Rejected，其他 → Other
    async fn write(&self, path: &str, body: Value) -> Result<(), WbError> {
        let (status, v, raw) = self.send(reqwest::Method::POST, path, Some(&body)).await.map_err(WbError::Other)?;
        if status.is_success() && !failed(&v) {
            return Ok(());
        }
        let msg = format!("{status}，{}", err_text(&v, &raw));
        if status == reqwest::StatusCode::UNAUTHORIZED || status == reqwest::StatusCode::FORBIDDEN || status.is_server_error() {
            Err(WbError::Other(format!("禅道返回 {msg}")))
        } else {
            Err(WbError::Rejected(msg))
        }
    }

    /// POST /tasks/{id}/finish {currentConsumed, left: 0, realStarted, finishedDate, comment}。
    /// 先 GET /tasks/{id}：禅道中已是 done / closed / cancel（如本地重新打开后再完成）→ 不再 finish，视为回写成功（禅道中已是完成状态，无需回写）。
    /// 禅道要求 realStarted 非空（未开始的任务否则 400「实际开始不能为空」）：带回已有的 realStarted，换算为本地时间
    /// （API 返回 UTC ISO，原样带回时禅道按字符串比较报「实际完成不能小于实际开始」），且不晚于 now；
    /// 未开始（空 / null / 0000-00-00…）或读取失败时取当前时间。offset 为本地相对 UTC 的秒数。不发 consumed（总消耗，会覆盖已记录工时）
    /// comment 为空时用“由 workMemo 标记完成”（§15：完成说明非空时替换）
    pub async fn finish_task(&self, id: &str, hours: f64, comment: &str, now: &str, offset: i64) -> Result<(), WbError> {
        let task = self.get(&format!("/tasks/{id}")).await.ok();
        if task.as_ref().is_some_and(|t| matches!(code_of(&t["status"]).as_str(), "done" | "closed" | "cancel")) {
            return Ok(());
        }
        let started = task.and_then(|t| local_datetime(t["realStarted"].as_str()?, offset));
        let started = started.filter(|s| s.as_str() <= now).unwrap_or_else(|| now.to_string());
        let body = json!({"currentConsumed": hours, "left": 0, "realStarted": started, "finishedDate": now, "comment": if comment.trim().is_empty() { DEFAULT_COMMENT } else { comment.trim() }});
        self.write(&format!("/tasks/{id}/finish"), body).await
    }

    /// §15：GET /tasks/{id}（AI 预填工时用：estimate / consumed / left / realStarted）
    pub async fn task(&self, id: &str) -> Result<Value, String> {
        self.get(&format!("/tasks/{id}")).await
    }

    /// §16：GET /projects/{pid}/executions 翻页取全，去掉已关闭的，按开始日期、id 倒序（最近的在前）。
    /// 字段已于 2026-12-17 对照真实禅道只读核实：id(int)、name、status(str)、begin / end（YYYY-MM-DD）、project、type 等
    pub async fn list_executions(&self, pid: i64) -> Result<Vec<ExecutionInfo>, String> {
        let mut out: Vec<ExecutionInfo> = self
            .list(&format!("/projects/{pid}/executions"), "executions")
            .await?
            .iter()
            .filter_map(|e| {
                Some(ExecutionInfo {
                    id: id_of(&e["id"])?,
                    name: e["name"].as_str().unwrap_or_default().trim().to_string(),
                    status: code_of(&e["status"]),
                    begin: date_of(&e["begin"]).unwrap_or_default(),
                    end: date_of(&e["end"]).unwrap_or_default(),
                })
            })
            .filter(|e| e.status != "closed")
            .collect();
        out.sort_by(|a, b| b.begin.cmp(&a.begin).then(b.id.cmp(&a.id)));
        Ok(out)
    }

    /// §16：POST /executions/{eid}/tasks，返回新任务 id。2xx 但没有 id 也算失败（提示到禅道核对，避免重复创建）
    pub async fn create_task(&self, eid: i64, body: &Value) -> Result<String, String> {
        let path = format!("/executions/{eid}/tasks");
        let (status, v, raw) = self.send(reqwest::Method::POST, &path, Some(body)).await?;
        if !status.is_success() || failed(&v) {
            return Err(format!("禅道创建任务失败（{status}）：{}", err_text(&v, &raw)));
        }
        id_of(&v["id"])
            .map(|i| i.to_string())
            .ok_or_else(|| "禅道返回成功但没有任务 id，请到禅道中核对是否已创建，避免重复推送".into())
    }

    /// §16：POST /tasks/{id}/start {realStarted, left, comment}。官方文档 left 必填（967.html）；
    /// left 为 0 时禅道会直接把任务置为完成，故调用方保证 > 0。不发总消耗 consumed
    pub async fn start_task(&self, id: &str, left: f64, now: &str) -> Result<(), WbError> {
        let body = json!({"realStarted": now, "left": left, "comment": START_COMMENT});
        self.write(&format!("/tasks/{id}/start"), body).await
    }

    /// POST /bugs/{id}/resolve {resolution: fixed, resolvedBuild: trunk, resolvedDate}；
    /// 先 GET /bugs/{id}，禅道中已是 resolved / closed → 不再 resolve，视为回写成功（读取失败时照常 resolve）
    pub async fn resolve_bug(&self, id: &str, now: &str) -> Result<(), WbError> {
        if self.get(&format!("/bugs/{id}")).await.is_ok_and(|b| matches!(code_of(&b["status"]).as_str(), "resolved" | "closed")) {
            return Ok(());
        }
        let body = json!({"resolution": "fixed", "resolvedBuild": "trunk", "resolvedDate": now});
        self.write(&format!("/bugs/{id}/resolve"), body).await
    }
}

/// 测试用：放一个（可能已失效的）缓存 token
#[cfg(test)]
pub fn set_cached_token(cfg: &ZentaoCfg, token: &str) {
    TOKENS.lock().unwrap().insert(format!("{}|{}", cfg.url, cfg.account), token.into());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn html_and_fields() {
        assert_eq!(html_to_text("<p>步骤 1&nbsp;打开</p><p><br/></p><p>2. 点击 &lt;登录&gt;</p>"), "步骤 1 打开\n\n2. 点击 <登录>");
        assert_eq!(html_to_text("纯文本"), "纯文本");
        assert_eq!(code_of(&json!({"account": "demo", "realname": "赵六"})), "demo");
        assert_eq!(code_of(&json!({"code": "resolved", "name": "已解决"})), "resolved");
        assert_eq!(code_of(&json!("demo")), "demo");
        assert_eq!(date_of(&json!("0000-00-00")), None);
        assert_eq!(date_of(&json!("2026-12-20 00:00:00")).as_deref(), Some("2026-12-20"));
        assert_eq!(date_of(&Value::Null), None);
    }

    #[test]
    fn local_datetime_normalizes_zentao_times() {
        const CST: i64 = 8 * 3600;
        assert_eq!(local_datetime("2026-12-15T10:08:12Z", CST).as_deref(), Some("2026-12-15 18:08:12"));
        assert_eq!(local_datetime("2026-12-15T10:08:12.000Z", CST).as_deref(), Some("2026-12-15 18:08:12"));
        assert_eq!(local_datetime("2026-12-31T20:00:00Z", CST).as_deref(), Some("2027-01-01 04:00:00"), "跨年");
        assert_eq!(local_datetime("2028-02-28T23:30:00Z", CST).as_deref(), Some("2028-02-29 07:30:00"), "闰日");
        assert_eq!(local_datetime("2026-03-01T02:00:00Z", -5 * 3600).as_deref(), Some("2026-02-28 21:00:00"), "负时区跨月");
        assert_eq!(local_datetime("2026-12-15T10:08:12Z", 0).as_deref(), Some("2026-12-15 10:08:12"));
        assert_eq!(local_datetime("2026-12-10 09:00:00", CST).as_deref(), Some("2026-12-10 09:00:00"), "已是本地格式");
        for bad in ["", "0000-00-00 00:00:00", "0000-00-00T00:00:00Z", "2026-12-15", "2026-12-15T10:08:12+08:00", "abc"] {
            assert_eq!(local_datetime(bad, CST), None, "{bad}");
        }
    }
}
