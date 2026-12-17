//! §16 推送本地任务到禅道：把一条非禅道条目（本地或飞书）建成禅道任务，并就地转为禅道同步条目。
//! - 只手动、逐条：弹窗选 项目 → 执行（只列设置中所选项目下未关闭的执行），字段确认后才创建。
//! - 创建失败：本地什么都不变，提示禅道原始错误。
//! - 创建成功：条目 source = zentao、external_type = task、external_id = 新任务 id，项目取所选禅道项目（不在清单则加入）；
//!   之后标题/内容/截止以禅道为准（13.3），完成自动回写（13.4）。标签、本地备注、工作目录、Claude 会话保留。
//! - 本地是进行中 → 随即「开始」；失败只记 ⚠（完成时 finish 会补上实际开始时间）。
//!   本地是已完成 → 排队完成回写（pending_writeback = {}），由前端立即弹出完成工时窗走正常完成流程。
//! - 飞书条目推送后记入 setting `feishu_transferred`，之后同步飞书时跳过该记录；不回写飞书，飞书记录保持原样。

use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use tauri::State;

use crate::commands::Db;
use crate::db::{self, Memo, NOW};
use crate::sync::{self, ZT_NO_PROJECT};
use crate::zentao::{self, ExecutionInfo, TaskDraft, WbError, ZentaoCfg};

/// 已完成的条目推送后、尚未填工时完成禅道任务时的 ⚠（以“回写失败：”开头，回写成功后自动清除）
pub const WB_NO_HOURS: &str = "回写失败：尚未填写本次消耗工时";

#[derive(Debug, Clone, Serialize)]
pub struct PushProject {
    pub id: i64,
    pub name: String,
    /// 未关闭的执行，最近的在前
    pub executions: Vec<ExecutionInfo>,
    /// 取执行失败的原因（如无权访问）；其他项目照常
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct TaskType {
    pub value: &'static str,
    pub label: &'static str,
}

/// zentao_push_options 返回值
#[derive(Debug, Clone, Serialize)]
pub struct PushOptions {
    pub projects: Vec<PushProject>,
    /// 预选：条目项目名与某个所选禅道项目同名时，取该项目最近的未关闭执行
    pub project_id: Option<i64>,
    pub execution_id: Option<i64>,
    /// 指派给（= 设置中的禅道账号）
    pub account: String,
    pub types: Vec<TaskType>,
}

/// zentao_push 的参数（弹窗中确认过的字段）
#[derive(Debug, Clone, Deserialize)]
pub struct PushInput {
    pub project_id: i64,
    pub execution_id: i64,
    pub name: String,
    #[serde(default)]
    pub desc: String,
    pub deadline: String,
    pub pri: i64,
    #[serde(rename = "type")]
    pub r#type: String,
    #[serde(default)]
    pub estimate: Option<f64>,
}

/// 本地优先级 → 禅道 pri：高 2 / 中 3 / 低 4（前端弹窗同样映射，见 utils/push.ts；§17 MCP 推送的默认值）
pub fn pri_of(priority: &str) -> i64 {
    match priority {
        "high" => 2,
        "low" => 4,
        _ => 3,
    }
}

/// 禅道 pri → 本地优先级（1、2 为高）
fn priority_of(pri: i64) -> &'static str {
    match pri {
        ..=2 => "high",
        3 => "medium",
        _ => "low",
    }
}

/// 预选项目与执行：条目项目名（规整后）等于某个所选禅道项目名 → 该项目 + 其最近的未关闭执行（列表已按开始日期倒序）
pub fn preselect(memo_project: Option<&str>, projects: &[PushProject]) -> (Option<i64>, Option<i64>) {
    let Some(name) = memo_project.map(db::zentao_project_name).filter(|n| !n.is_empty()) else { return (None, None) };
    match projects.iter().find(|p| db::zentao_project_name(&p.name) == name) {
        Some(p) => (Some(p.id), p.executions.first().map(|e| e.id)),
        None => (None, None),
    }
}

/// 设置中禅道已启用、配置完整且选了项目
pub(crate) fn config(conn: &Connection) -> Result<ZentaoCfg, String> {
    let cfg = sync::zentao_config(conn, true)?.ok_or("禅道未启用，请先在设置中配置")?;
    if cfg.projects.is_empty() {
        return Err(ZT_NO_PROJECT.into());
    }
    Ok(cfg)
}

/// 校验弹窗字段，返回 (任务草稿, 所选禅道项目名)
pub(crate) fn validate(input: &PushInput, cfg: &ZentaoCfg) -> Result<(TaskDraft, String), String> {
    let project = cfg.projects.iter().find(|p| p.id == input.project_id).ok_or("请选择设置中已选的禅道项目")?;
    if input.execution_id <= 0 {
        return Err("请选择执行".into());
    }
    let name = input.name.trim();
    if name.is_empty() || name.chars().count() > 200 {
        return Err("任务名长度需为 1~200 字".into());
    }
    if !crate::ai::is_date(&input.deadline) {
        return Err("请填写截止日期（禅道创建任务必填）".into());
    }
    if !(1..=4).contains(&input.pri) {
        return Err("优先级不合法".into());
    }
    if !zentao::TASK_TYPES.iter().any(|(v, _)| *v == input.r#type) {
        return Err(format!("未知任务类型：{}", input.r#type));
    }
    let estimate = input.estimate.filter(|e| *e != 0.0);
    if estimate.is_some_and(|e| !e.is_finite() || !(0.0..=1000.0).contains(&e)) {
        return Err("预计工时需为 0~1000 之间的数字".into());
    }
    let draft = TaskDraft { name: name.into(), desc: input.desc.clone(), deadline: input.deadline.clone(), pri: input.pri, r#type: input.r#type.clone(), estimate };
    Ok((draft, db::zentao_project_name(&project.name)))
}

/// 创建成功后的本地转换（一个事务）：条目转为禅道任务；飞书条目记入“已转出”，之后同步飞书时跳过该记录。
/// 已完成的条目排队完成回写（pending_writeback = {}，⚠ 提示补填工时），其余清空回写状态
pub fn convert(conn: &Connection, id: i64, task_id: &str, url: &str, project: &str, d: &TaskDraft) -> Result<Memo, String> {
    let e = |e: rusqlite::Error| e.to_string();
    let m = db::get_memo(conn, id)?;
    let tx = conn.unchecked_transaction().map_err(e)?;
    if m.source == "feishu" {
        if let Some(ext) = m.external_id.as_deref() {
            db::add_feishu_transferred(conn, ext)?;
        }
    }
    let pid = db::project_ref(conn, project)?;
    let done = m.status == "done";
    conn.execute(
        &format!(
            "UPDATE memo SET source = 'zentao', external_type = 'task', external_id = ?1, external_url = ?2,
                    title = ?3, content = ?4, due_date = ?5, priority = ?6, project_id = ?7, project_remote = 1,
                    synced_at = {NOW}, sync_error = ?8, pending_writeback = ?9, updated_at = {NOW}
             WHERE id = ?10"
        ),
        params![
            task_id,
            url,
            d.name,
            d.desc.trim(),
            d.deadline,
            priority_of(d.pri),
            pid,
            if done { WB_NO_HOURS } else { "" },
            done.then_some("{}"),
            id
        ],
    )
    .map_err(e)?;
    tx.commit().map_err(e)?;
    db::get_memo(conn, id)
}

/// 推送弹窗的选项：所选项目各自的未关闭执行（单个项目失败不影响其他项目）与预选
pub async fn options(db: &Db, cfg: &ZentaoCfg, id: i64) -> Result<PushOptions, String> {
    let memo = db::get_memo(&*db.lock().map_err(|e| e.to_string())?, id)?;
    if memo.source == "zentao" {
        return Err("已是禅道条目，无需推送".into());
    }
    let client = zentao::Client::new(cfg)?;
    let mut projects = Vec::new();
    for p in &cfg.projects {
        let (executions, error) = match client.list_executions(p.id).await {
            Ok(list) => (list, None),
            Err(e) => (Vec::new(), Some(e)),
        };
        projects.push(PushProject { id: p.id, name: p.name.clone(), executions, error });
    }
    let (project_id, execution_id) = preselect(memo.project_name.as_deref(), &projects);
    let types = zentao::TASK_TYPES.iter().map(|(value, label)| TaskType { value, label }).collect();
    Ok(PushOptions { projects, project_id, execution_id, account: cfg.account.clone(), types })
}

/// 推送：先在禅道建任务（失败则本地不变，返回禅道原始错误）→ 本地转换 → 进行中的随即「开始」（失败只记 ⚠）
pub async fn push(db: &Db, cfg: &ZentaoCfg, id: i64, input: &PushInput) -> Result<Memo, String> {
    let (memo, today, now) = {
        let conn = db.lock().map_err(|e| e.to_string())?;
        (db::get_memo(&conn, id)?, db::today(&conn)?.0, sync::local_now(&conn)?)
    };
    if memo.source == "zentao" {
        return Err("已是禅道条目，无需推送".into());
    }
    let (draft, project) = validate(input, cfg)?;
    let client = zentao::Client::new(cfg)?;
    let task_id = client.create_task(input.execution_id, &zentao::create_body(&draft, &cfg.account, &today)).await?;
    let url = client.view_url("task", &task_id);
    let m = convert(&*db.lock().map_err(|e| e.to_string())?, id, &task_id, &url, &project, &draft)
        .map_err(|e| format!("禅道任务 #{task_id} 已创建，但本地转换失败：{e}。请勿重复推送，可在下次同步时拉取该任务"))?;
    if m.status != "doing" {
        return Ok(m);
    }
    // 官方文档 left 必填，且为 0 时禅道会直接完成任务：取预计工时，未填时取 1
    let left = draft.estimate.filter(|e| *e > 0.0).unwrap_or(1.0);
    if let Err(e) = client.start_task(&task_id, left, &now).await {
        let msg = match e {
            WbError::Rejected(m) | WbError::Other(m) => m,
        };
        let text: String = format!("回写失败：禅道「开始」失败（{msg}），完成时会补上实际开始时间").chars().take(300).collect();
        let conn = db.lock().map_err(|e| e.to_string())?;
        conn.execute("UPDATE memo SET sync_error = ?1 WHERE id = ?2", params![text, id]).map_err(|e| e.to_string())?;
    }
    db::get_memo(&*db.lock().map_err(|e| e.to_string())?, id)
}

#[tauri::command]
pub async fn zentao_push_options(db: State<'_, Db>, id: i64) -> Result<PushOptions, String> {
    let cfg = config(&*db.lock().map_err(|e| e.to_string())?)?;
    options(&db, &cfg, id).await
}

#[tauri::command]
pub async fn zentao_push(db: State<'_, Db>, id: i64, input: PushInput) -> Result<Memo, String> {
    let cfg = config(&*db.lock().map_err(|e| e.to_string())?)?;
    push(&db, &cfg, id, &input).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{MemoInput, ZentaoProject};
    use crate::mock::{serve, Req, Server};
    use crate::sync::Remotes;
    use serde_json::{json, Value};
    use std::sync::{Arc, Mutex};

    fn run<T>(f: impl std::future::Future<Output = T>) -> T {
        tauri::async_runtime::block_on(f)
    }

    fn new_db() -> Db {
        let c = Connection::open_in_memory().unwrap();
        db::init(&c).unwrap();
        Mutex::new(c)
    }

    /// 禅道 mock：create_fail / start_fail 时对应写接口返回 400；新任务 id 从 501 起
    fn server(state: Arc<Mutex<Value>>) -> Server {
        serve(move |r: &Req| {
            let mut s = state.lock().unwrap();
            let path = r.path.split('?').next().unwrap().trim_start_matches("/api.php/v1").to_string();
            if path == "/tokens" {
                return (201, json!({"token": "tk"}));
            }
            if !r.headers.contains("token: tk") {
                return (401, json!({"error": "Unauthorized"}));
            }
            let seg = |i: usize| path.split('/').nth(i).unwrap_or_default().to_string();
            match (r.method.as_str(), path.as_str()) {
                ("GET", p) if p.starts_with("/projects/") && p.ends_with("/executions") => match s["executions"].get(seg(2)) {
                    Some(list) => (200, json!({"page": 1, "total": list.as_array().unwrap().len(), "limit": 100, "executions": list})),
                    None => (200, Value::Null), // 实测：无权访问时为非 JSON 跳转页
                },
                ("POST", p) if p.starts_with("/executions/") && p.ends_with("/tasks") => {
                    if s["create_fail"] == true {
                        return (400, json!({"error": "『预计开始』不能为空。"}));
                    }
                    let id = 501 + s["created"].as_array().unwrap().len() as i64;
                    s["created"].as_array_mut().unwrap().push(json!({"id": id, "status": "wait", "realStarted": null}));
                    (200, json!({"id": id, "name": r.body["name"], "status": "wait", "execution": seg(2).parse::<i64>().unwrap()}))
                }
                ("POST", p) if p.ends_with("/start") => {
                    if s["start_fail"] == true {
                        (400, json!({"error": "『预计剩余』不能为空。"}))
                    } else {
                        (200, json!({"id": seg(2).parse::<i64>().unwrap(), "status": "doing"}))
                    }
                }
                ("GET", p) if p.starts_with("/tasks/") => (200, json!({"id": seg(2).parse::<i64>().unwrap(), "status": "wait", "realStarted": null})),
                ("POST", p) if p.ends_with("/finish") => (200, json!({"status": "done"})),
                _ => (404, json!({"error": format!("no route {path}")})),
            }
        })
    }

    fn state() -> Arc<Mutex<Value>> {
        Arc::new(Mutex::new(json!({
            "executions": {
                "1": [
                    {"id": 11, "name": "迭代1", "status": "doing", "begin": "2026-10-01", "end": "2026-10-31"},
                    {"id": 13, "name": "迭代3", "status": "wait", "begin": "2026-12-01", "end": "2026-12-31"},
                    {"id": 12, "name": "已关迭代", "status": "closed", "begin": "2026-12-10", "end": "2026-12-20"}
                ],
                "2": [{"id": 21, "name": "乙迭代", "status": "doing", "begin": "2026-11-01", "end": "2026-11-30"}]
            },
            "created": [], "create_fail": false, "start_fail": false
        })))
    }

    fn cfg(base: &str) -> ZentaoCfg {
        let projects = vec![ZentaoProject { id: 1, name: "演示项目甲".into() }, ZentaoProject { id: 2, name: "项目乙".into() }, ZentaoProject { id: 3, name: "无权项目".into() }];
        ZentaoCfg { url: base.into(), account: "demo".into(), password: "pw".into(), projects }
    }

    /// 一条本地条目：带项目、标签、本地备注、工作目录、会话
    fn local(db: &Db, status: &str, project: Option<&str>) -> Memo {
        let c = db.lock().unwrap();
        let pid = project.map(|p| db::ensure_dict_item(&c, "project", p).unwrap());
        let input = MemoInput {
            title: "导出报表加一列".into(),
            content: "销售提的\n要 <金额> 列".into(),
            r#type: "requirement".into(),
            status: status.into(),
            priority: "high".into(),
            project_id: pid,
            person_id: None,
            source_channel: "口头".into(),
            due_date: Some("2026-12-30".into()),
            tags: "客户甲,报表".into(),
            local_note: Some("记得问财务".into()),
        };
        let m = db::create_memo(&c, &input).unwrap();
        c.execute("UPDATE memo SET work_dir = 'C:\\w', claude_session_id = 'sess-1' WHERE id = ?1", [m.id]).unwrap();
        db::get_memo(&c, m.id).unwrap()
    }

    fn input(m: &Memo) -> PushInput {
        PushInput {
            project_id: 1,
            execution_id: 13,
            name: m.title.clone(),
            desc: m.content.clone(),
            deadline: m.due_date.clone().unwrap(),
            pri: pri_of(&m.priority),
            r#type: "devel".into(),
            estimate: None,
        }
    }

    fn posts(srv: &Server, suffix: &str) -> Vec<Req> {
        srv.reqs().into_iter().filter(|q| q.method == "POST" && q.path.ends_with(suffix)).collect()
    }

    #[test]
    fn create_payload_mapping() {
        let d = TaskDraft { name: "任务".into(), desc: "第一行\n<b>&</b>".into(), deadline: "2026-12-30".into(), pri: pri_of("high"), r#type: "devel".into(), estimate: None };
        let b = zentao::create_body(&d, "demo", "2026-12-17");
        assert_eq!(
            b,
            json!({"name": "任务", "type": "devel", "assignedTo": ["demo"], "pri": 2, "estStarted": "2026-12-17", "deadline": "2026-12-30",
                   "desc": "第一行<br />&lt;b&gt;&amp;&lt;/b&gt;"})
        );
        assert_eq!(zentao::html_to_text(b["desc"].as_str().unwrap()), "第一行\n<b>&</b>", "同步回来还原为原文");
        // 预计工时填了才发；空描述不发；截止早于今天时 estStarted 取截止日
        let d2 = TaskDraft { desc: "  ".into(), estimate: Some(2.5), deadline: "2026-12-01".into(), pri: pri_of("low"), ..d.clone() };
        let b = zentao::create_body(&d2, "demo", "2026-12-17");
        assert_eq!((b["estimate"].clone(), b["estStarted"].clone(), b["pri"].clone()), (json!(2.5), json!("2026-12-01"), json!(4)));
        assert!(b.get("desc").is_none());
        assert_eq!((pri_of("high"), pri_of("medium"), pri_of("low")), (2, 3, 4));
        assert_eq!((priority_of(2), priority_of(3), priority_of(4), priority_of(1)), ("high", "medium", "low", "high"));
        // 校验：截止必填、类型白名单、项目须为所选
        let c = cfg("http://z");
        let ok = PushInput { project_id: 1, execution_id: 11, name: " 任务 ".into(), desc: String::new(), deadline: "2026-12-30".into(), pri: 3, r#type: "test".into(), estimate: Some(0.0) };
        let (d, p) = validate(&ok, &c).unwrap();
        assert_eq!((d.name.as_str(), d.estimate, p.as_str()), ("任务", None, "演示项目甲"), "预计工时 0 = 不填");
        assert!(validate(&PushInput { deadline: String::new(), ..ok.clone() }, &c).unwrap_err().contains("截止"));
        assert!(validate(&PushInput { r#type: "bug".into(), ..ok.clone() }, &c).unwrap_err().contains("类型"));
        assert!(validate(&PushInput { project_id: 9, ..ok.clone() }, &c).is_err());
        assert!(validate(&PushInput { estimate: Some(-1.0), ..ok.clone() }, &c).is_err());
    }

    #[test]
    fn options_list_open_executions_and_preselect() {
        let srv = server(state());
        let db = new_db();
        let m = local(&db, "todo", Some(" 演示项目甲 "));
        let o = run(options(&db, &cfg(&srv.base), m.id)).unwrap();
        let ids: Vec<(i64, Vec<i64>, bool)> = o.projects.iter().map(|p| (p.id, p.executions.iter().map(|e| e.id).collect(), p.error.is_some())).collect();
        assert_eq!(ids, [(1, vec![13, 11], false), (2, vec![21], false), (3, vec![], true)], "去掉已关闭的执行，最近开始的在前；单个项目失败不影响其他");
        assert_eq!((o.project_id, o.execution_id), (Some(1), Some(13)), "项目同名 → 预选最近的未关闭执行");
        assert_eq!((o.account.as_str(), o.types[0].value, o.types[0].label), ("demo", "devel", "开发"));
        // 不同名 / 无项目：不预选
        let other = local(&db, "todo", Some("别的项目"));
        assert_eq!(run(options(&db, &cfg(&srv.base), other.id)).map(|o| (o.project_id, o.execution_id)).unwrap(), (None, None));
        let none = local(&db, "todo", None);
        assert_eq!(preselect(none.project_name.as_deref(), &o.projects), (None, None));
        // 匹配的项目没有未关闭执行：只预选项目
        let empty = [PushProject { id: 7, name: "空项目".into(), executions: vec![], error: None }];
        assert_eq!(preselect(Some("空项目"), &empty), (Some(7), None));
    }

    #[test]
    fn push_converts_memo_and_keeps_local_fields() {
        let srv = server(state());
        let db = new_db();
        let m = local(&db, "todo", None);
        let r = run(push(&db, &cfg(&srv.base), m.id, &input(&m))).unwrap();
        let create = posts(&srv, "/executions/13/tasks");
        assert_eq!(create.len(), 1);
        assert_eq!(create[0].body["assignedTo"], json!(["demo"]));
        assert_eq!((create[0].body["pri"].clone(), create[0].body["type"].clone()), (json!(2), json!("devel")));
        assert_eq!(create[0].body["deadline"], "2026-12-30");
        assert!(create[0].body.get("estimate").is_none());
        assert_eq!(
            (r.source.as_str(), r.external_type.as_deref(), r.external_id.as_deref(), r.project_name.as_deref(), r.project_remote),
            ("zentao", Some("task"), Some("501"), Some("演示项目甲"), true),
            "项目不在清单 → 加入清单"
        );
        assert!(r.external_url.as_deref().unwrap().ends_with("/index.php?m=task&f=view&taskID=501"));
        assert_eq!((r.title.as_str(), r.content.as_str(), r.due_date.as_deref(), r.priority.as_str()), ("导出报表加一列", "销售提的\n要 <金额> 列", Some("2026-12-30"), "high"));
        assert_eq!((r.status.as_str(), r.sync_error.as_str(), r.pending_writeback.as_deref()), ("todo", "", None));
        assert!(r.synced_at.is_some());
        // 本地字段保留
        assert_eq!((r.tags.as_str(), r.local_note.as_str(), r.work_dir.as_deref(), r.claude_session_id.as_deref()), ("客户甲,报表", "记得问财务", Some("C:\\w"), Some("sess-1")));
        assert_eq!((r.r#type.as_str(), r.source_channel.as_str()), ("requirement", "口头"));
        assert!(posts(&srv, "/start").is_empty(), "待处理不开始");
        // 转换后远端字段只读（13.3）
        let mut e = MemoInput::from_memo(&r);
        e.title = "本地改名".into();
        assert_eq!(db::update_memo(&db.lock().unwrap(), r.id, &e).unwrap().title, "导出报表加一列");
        // 已是禅道条目：拒绝再推
        assert!(run(push(&db, &cfg(&srv.base), r.id, &input(&r))).unwrap_err().contains("已是禅道条目"));
        assert!(run(options(&db, &cfg(&srv.base), r.id)).is_err());
        assert_eq!(posts(&srv, "/tasks").len(), 1);
    }

    #[test]
    fn create_failure_changes_nothing() {
        let st = state();
        st.lock().unwrap()["create_fail"] = json!(true);
        let srv = server(st);
        let db = new_db();
        let m = local(&db, "doing", None);
        let dump = |db: &Db| db.lock().unwrap().query_row("SELECT json_group_array(json_array(id, title, source, external_id, project_id, updated_at, sync_error)) || (SELECT count(*) FROM project) FROM memo", [], |x| x.get::<_, String>(0)).unwrap();
        let before = dump(&db);
        let err = run(push(&db, &cfg(&srv.base), m.id, &input(&m))).unwrap_err();
        assert!(err.contains("禅道创建任务失败") && err.contains("『预计开始』不能为空。"), "带禅道原始错误：{err}");
        assert_eq!(dump(&db), before, "本地什么都不变");
        assert!(posts(&srv, "/start").is_empty());
    }

    #[test]
    fn doing_starts_task_and_start_failure_marks_warning() {
        let st = state();
        let srv = server(st.clone());
        let db = new_db();
        let m = local(&db, "doing", None);
        let mut inp = input(&m);
        inp.estimate = Some(3.0);
        let r = run(push(&db, &cfg(&srv.base), m.id, &inp)).unwrap();
        let start = posts(&srv, "/tasks/501/start");
        assert_eq!(start.len(), 1);
        let started = start[0].body["realStarted"].as_str().unwrap();
        assert!(started.len() == 19 && !started.contains('T'), "本地 YYYY-MM-DD HH:MM:SS：{started}");
        assert_eq!((start[0].body["left"].clone(), start[0].body["comment"].clone()), (json!(3.0), json!(zentao::START_COMMENT)));
        assert!(start[0].body.get("consumed").is_none());
        assert_eq!((r.status.as_str(), r.sync_error.as_str()), ("doing", ""));
        // 未填预计工时：left 取 1（为 0 禅道会直接完成任务）
        let m2 = local(&db, "doing", None);
        run(push(&db, &cfg(&srv.base), m2.id, &input(&m2))).unwrap();
        assert_eq!(posts(&srv, "/tasks/502/start")[0].body["left"], json!(1.0));
        // 开始失败：仍已转换，⚠ 记原因
        st.lock().unwrap()["start_fail"] = json!(true);
        let m3 = local(&db, "doing", None);
        let r = run(push(&db, &cfg(&srv.base), m3.id, &input(&m3))).unwrap();
        assert_eq!((r.source.as_str(), r.external_id.as_deref(), r.status.as_str()), ("zentao", Some("503"), "doing"));
        assert!(r.sync_error.starts_with("回写失败：禅道「开始」失败") && r.sync_error.contains("预计剩余"), "{}", r.sync_error);
        // 之后本地完成并回写成功 → ⚠ 清除
        {
            let c = db.lock().unwrap();
            db::set_memo_status(&c, r.id, "done").unwrap();
            sync::set_finish(&c, r.id, 1.0, None).unwrap();
        }
        run(sync::flush(&db, &Remotes { zentao: Some(cfg(&srv.base)), ..Default::default() }, r.id)).unwrap();
        let r = db::get_memo(&db.lock().unwrap(), r.id).unwrap();
        assert_eq!((r.sync_error.as_str(), r.pending_writeback), ("", None));
    }

    #[test]
    fn done_memo_queues_finish_flow() {
        let srv = server(state());
        let db = new_db();
        let m = local(&db, "done", None);
        let r = run(push(&db, &cfg(&srv.base), m.id, &input(&m))).unwrap();
        assert!(posts(&srv, "/finish").is_empty() && posts(&srv, "/start").is_empty(), "确认工时前不完成");
        assert_eq!((r.status.as_str(), r.pending_writeback.as_deref(), r.sync_error.as_str()), ("done", Some("{}"), WB_NO_HOURS));
        assert_eq!(r.completed_at, m.completed_at, "完成时间不变");
        // 前端随即弹完成工时窗，确认后 set_memo_status(done, 工时, 说明) 即正常完成流程
        {
            let c = db.lock().unwrap();
            db::set_memo_status(&c, r.id, "done").unwrap();
            sync::set_finish(&c, r.id, 2.5, Some("推送后补完成")).unwrap();
        }
        run(sync::flush(&db, &Remotes { zentao: Some(cfg(&srv.base)), ..Default::default() }, r.id)).unwrap();
        let fin = posts(&srv, "/tasks/501/finish");
        assert_eq!(fin.len(), 1);
        assert_eq!((fin[0].body["currentConsumed"].clone(), fin[0].body["comment"].clone()), (json!(2.5), json!("推送后补完成")));
        assert_eq!(fin[0].body["realStarted"], fin[0].body["finishedDate"], "未开始的任务 realStarted 取当前时间");
        let r = db::get_memo(&db.lock().unwrap(), r.id).unwrap();
        assert_eq!((r.pending_writeback, r.sync_error.as_str()), (None, ""));
    }

    #[test]
    fn config_requires_enabled_zentao_with_projects() {
        let db = new_db();
        let c = db.lock().unwrap();
        assert!(config(&c).unwrap_err().contains("禅道未启用"));
        db::save_settings(&c, &serde_json::from_str(r#"{"zentao_enabled":true,"zentao_url":"http://z","zentao_account":"demo","zentao_password":"pw"}"#).unwrap()).unwrap();
        assert_eq!(config(&c).unwrap_err(), ZT_NO_PROJECT);
        db::save_settings(&c, &serde_json::from_str(r#"{"zentao_projects":[{"id":1,"name":"演示项目甲"}]}"#).unwrap()).unwrap();
        assert_eq!(config(&c).unwrap().projects.len(), 1);
    }
}
