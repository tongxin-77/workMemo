//! §17 MCP 测试：内存/临时数据库 + mock 禅道，不发任何真实的飞书/禅道/AI 请求

use super::*;
use crate::db::MemoInput;
use crate::mock::{serve as mock_serve, Req, Server as Mock};
use rusqlite::params;
use std::sync::Arc;

fn mem() -> Connection {
    let c = Connection::open_in_memory().unwrap();
    db::init(&c).unwrap();
    c
}

fn srv() -> Server {
    Server::with_conn(mem())
}

fn rpc(s: &Server, method: &str, params: Value) -> Value {
    let line = json!({"jsonrpc": "2.0", "id": 7, "method": method, "params": params}).to_string();
    serde_json::from_str(&s.handle(&line).expect("请求应有响应")).unwrap()
}

/// 调工具：(structuredContent 或错误文本, isError)
fn call(s: &Server, name: &str, args: Value) -> (Value, bool) {
    let r = rpc(s, "tools/call", json!({"name": name, "arguments": args}));
    let res = &r["result"];
    assert!(res.is_object(), "{name}：{r}");
    assert_eq!(res["content"][0]["type"], "text");
    if res["isError"] == true {
        (res["content"][0]["text"].clone(), true)
    } else {
        let text: Value = serde_json::from_str(res["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(text, res["structuredContent"], "文本与结构化内容一致");
        (res["structuredContent"].clone(), false)
    }
}

fn ok(s: &Server, name: &str, args: Value) -> Value {
    let (v, e) = call(s, name, args);
    assert!(!e, "{name} 失败：{v}");
    v
}

fn fail(s: &Server, name: &str, args: Value) -> String {
    let (v, e) = call(s, name, args);
    assert!(e, "{name} 应失败：{v}");
    v.as_str().unwrap().to_string()
}

/// 第一步：必须返回预览与令牌、不执行
fn step1(s: &Server, name: &str, args: &Value) -> Value {
    let p = ok(s, name, args.clone());
    assert_eq!((p["confirmation_required"].clone(), p["executed"].clone()), (json!(true), json!(false)), "{name}：{p}");
    assert!(p["confirm_token"].as_str().is_some_and(|t| t.len() >= 32));
    p
}

fn with_token(args: &Value, p: &Value) -> Value {
    let mut a = args.clone();
    a["confirm_token"] = p["confirm_token"].clone();
    a
}

/// 两步确认走完
fn confirm(s: &Server, name: &str, args: Value) -> Value {
    let p = step1(s, name, &args);
    ok(s, name, with_token(&args, &p))
}

fn set(s: &Server, kv: &[(&str, &str)]) {
    let c = s.conn().unwrap();
    for (k, v) in kv {
        db::set_setting(&c, k, v).unwrap();
    }
}

fn exists(s: &Server, id: i64) -> bool {
    db::get_memo(&s.conn().unwrap(), id).is_ok()
}

fn new_id(v: &Value) -> i64 {
    v["memo"]["id"].as_i64().unwrap()
}

/// 一条同步条目（直接写库）
fn synced(s: &Server, title: &str, source: &str, ty: &str, ext: &str) -> i64 {
    let c = s.conn().unwrap();
    let input: MemoInput = serde_json::from_value(json!({"title": title, "content": "远端内容", "due_date": "2026-12-30"})).unwrap();
    let m = db::create_memo(&c, &input).unwrap();
    c.execute(
        "UPDATE memo SET source = ?1, external_type = ?2, external_id = ?3, source_channel = '禅道' WHERE id = ?4",
        params![source, ty, ext, m.id],
    )
    .unwrap();
    m.id
}

// ---------------------------------------------------------------- 禅道 mock

fn zt_state() -> Arc<Mutex<Value>> {
    Arc::new(Mutex::new(json!({"resolve_fail": false, "created": 0})))
}

fn zt_mock(state: Arc<Mutex<Value>>) -> Mock {
    mock_serve(move |r: &Req| {
        let mut s = state.lock().unwrap();
        let path = r.path.split('?').next().unwrap().trim_start_matches("/api.php/v1").to_string();
        if path == "/tokens" {
            return (201, json!({"token": "tk"}));
        }
        if !r.headers.contains("token: tk") {
            return (401, json!({"error": "Unauthorized"}));
        }
        let id = path.split('/').nth(2).unwrap_or_default().parse::<i64>().unwrap_or(0);
        let list = |key: &str, v: Value| json!({"page": 1, "total": v.as_array().unwrap().len(), "limit": 100, key: v});
        match (r.method.as_str(), path.as_str()) {
            ("GET", "/projects/1/executions") => (200, list("executions", json!([{"id": 11, "name": "迭代1", "status": "doing", "begin": "2026-12-01", "end": "2026-12-31"}]))),
            ("GET", "/executions/11/tasks") => (
                200,
                list("tasks", json!([{"id": 301, "name": "远端任务", "desc": "<p>说明</p>", "status": "wait", "assignedTo": "demo", "deadline": "2026-12-30", "project": 1, "execution": 11}])),
            ),
            ("GET", "/projects/1/bugs") => (200, list("bugs", json!([{"id": 401, "title": "远端 Bug", "steps": "", "status": "active", "assignedTo": "demo", "project": 1}]))),
            ("GET", p) if p.starts_with("/tasks/") => (200, json!({"id": id, "status": "wait", "estimate": 4, "consumed": 1, "left": 3, "realStarted": null, "project": 1})),
            ("GET", p) if p.starts_with("/bugs/") => (200, json!({"id": id, "status": "active", "project": 1})),
            ("POST", p) if p.ends_with("/resolve") => {
                if s["resolve_fail"] == true {
                    (500, json!({"error": "服务器忙"}))
                } else {
                    (200, json!({"status": "resolved"}))
                }
            }
            ("POST", p) if p.ends_with("/finish") => (200, json!({"status": "done"})),
            ("POST", p) if p.ends_with("/start") => (200, json!({"status": "doing"})),
            ("POST", "/executions/11/tasks") => {
                let n = s["created"].as_i64().unwrap() + 1;
                s["created"] = json!(n);
                (200, json!({"id": 500 + n, "status": "wait"}))
            }
            _ => (404, json!({"error": format!("no route {path}")})),
        }
    })
}

const ZT_PASSWORD: &str = "ZT-PASS-secret-987";

fn enable_zentao(s: &Server, base: &str) {
    set(
        s,
        &[
            ("zentao_enabled", "1"),
            ("zentao_url", base),
            ("zentao_account", "demo"),
            ("zentao_password", ZT_PASSWORD),
            ("zentao_projects", r#"[{"id":1,"name":"演示项目"}]"#),
        ],
    );
}

static CLAUDE_DIR: OnceLock<PathBuf> = OnceLock::new();
const SID: &str = "0a1b2c3d-0000-4000-8000-000000000001";

/// 假的 Claude 配置目录（含一个会话，cwd = 临时目录），整个测试进程只设置一次
fn fake_claude() {
    CLAUDE_DIR.get_or_init(|| {
        let root = std::env::temp_dir().join(format!("wm-mcp-claude-{}", claude::new_uuid()));
        let proj = root.join("projects").join("C--w");
        std::fs::create_dir_all(&proj).unwrap();
        let cwd = std::env::temp_dir().to_string_lossy().to_string();
        let line = json!({"type": "user", "cwd": cwd, "sessionId": SID, "message": {"role": "user", "content": "修登录页"}});
        std::fs::write(proj.join(format!("{SID}.jsonl")), line.to_string()).unwrap();
        // SAFETY：测试进程中只有这里写该变量，且经 OnceLock 只写一次；读取它的只有 claude::root（仅本模块测试调用）
        unsafe { std::env::set_var("CLAUDE_CONFIG_DIR", &root) };
        root
    });
}

// ---------------------------------------------------------------- 协议与工具定义

const ALL: [&str; 29] = [
    "memo_list", "memo_get", "memo_create", "memo_update", "memo_set_status", "memo_delete", "memo_list_tags",
    "question_list", "question_answer", "question_dismiss",
    "dict_list", "dict_add", "dict_update", "dict_delete",
    "summary_data",
    "sync_preview", "sync_apply", "writeback_list", "writeback_retry",
    "zentao_projects", "zentao_push_options", "zentao_push",
    "work_dir_list", "work_dir_set", "claude_list_sessions", "claude_link_session", "claude_unlink_session",
    "memo_git_commits", "settings_get",
];

#[test]
fn handshake_and_tool_schemas() {
    // 数据库延迟打开：initialize / tools/list 不碰数据库文件
    let dir = std::env::temp_dir().join(format!("wm-mcp-lazy-{}", claude::new_uuid()));
    let s = Server::new(dir.join("workmemo.db"));
    let r = rpc(&s, "initialize", json!({"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "t", "version": "1"}}));
    assert_eq!(r["result"]["protocolVersion"], "2025-06-18", "支持的旧版本原样协商");
    assert_eq!(r["result"]["serverInfo"]["name"], "workmemo");
    assert!(r["result"]["capabilities"]["tools"].is_object());
    assert!(r["result"]["instructions"].as_str().unwrap().contains("两步确认"));
    assert!(r["result"].get("resultType").is_none(), "旧版结果不带 resultType");
    assert_eq!(rpc(&s, "initialize", json!({"protocolVersion": "1999-01-01"}))["result"]["protocolVersion"], LEGACY_VERSIONS[0]);
    assert_eq!(s.handle(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#), None, "通知不回复");
    assert_eq!(rpc(&s, "ping", json!({}))["result"], json!({}));

    let list = rpc(&s, "tools/list", json!({}));
    let tools = list["result"]["tools"].as_array().unwrap().clone();
    assert!(!dir.exists(), "tools/list 不应创建数据库");
    let mut names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
    names.sort();
    let mut want = ALL.to_vec();
    want.sort();
    assert_eq!(names, want, "工具齐全且不重复");
    let types = ["string", "integer", "number", "boolean", "array", "null"];
    for t in &tools {
        let name = t["name"].as_str().unwrap();
        assert!(name.len() <= 64 && name.chars().all(|c| c.is_ascii_lowercase() || c == '_'), "{name}");
        assert!(t["description"].as_str().is_some_and(|d| d.chars().count() >= 8), "{name} 缺描述");
        let sc = &t["inputSchema"];
        assert_eq!(sc["type"], "object", "{name}");
        assert_eq!(sc["additionalProperties"], false);
        let props = sc["properties"].as_object().unwrap();
        for r in sc["required"].as_array().unwrap() {
            assert!(props.contains_key(r.as_str().unwrap()), "{name} required {r} 不在 properties 中");
        }
        for (k, p) in props {
            let ts: Vec<&str> = match &p["type"] {
                Value::String(x) => vec![x.as_str()],
                Value::Array(a) => a.iter().map(|x| x.as_str().unwrap()).collect(),
                other => panic!("{name}.{k} type 不合法：{other}"),
            };
            assert!(ts.iter().all(|x| types.contains(x)), "{name}.{k}");
            if let Some(e) = p.get("enum") {
                assert!(e.as_array().is_some_and(|e| !e.is_empty() && e.iter().all(Value::is_string)), "{name}.{k} enum");
            }
            if ts.contains(&"array") {
                assert!(p["items"]["type"].is_string(), "{name}.{k} 缺 items");
            }
            assert!(p["description"].is_string() || p.get("enum").is_some(), "{name}.{k} 缺描述");
        }
        let confirm = props.contains_key("confirm_token");
        assert_eq!(t["annotations"]["destructiveHint"], confirm, "{name}");
        assert_eq!(t["description"].as_str().unwrap().contains("两步确认"), confirm, "{name}");
        assert_eq!(t["annotations"]["readOnlyHint"] == true && confirm, false, "{name}");
    }
    let confirmable: Vec<&str> = tools.iter().filter(|t| t["inputSchema"]["properties"].get("confirm_token").is_some()).map(|t| t["name"].as_str().unwrap()).collect();
    assert_eq!(confirmable, ["memo_update", "memo_set_status", "memo_delete", "dict_delete", "sync_apply", "writeback_retry", "zentao_push"]);
    let open: Vec<&str> = tools.iter().filter(|t| t["annotations"]["openWorldHint"] == true).map(|t| t["name"].as_str().unwrap()).collect();
    assert_eq!(open, ["memo_update", "memo_set_status", "sync_preview", "writeback_retry", "zentao_push_options", "zentao_push", "memo_git_commits"]);

    // 新版（2026-07-28）：server/discover 与按请求 _meta 声明版本
    let meta = json!({"_meta": {META_VERSION: MODERN_VERSION, META_CAPS: {}, "io.modelcontextprotocol/clientInfo": {"name": "t", "version": "1"}}});
    let d = rpc(&s, "server/discover", meta.clone());
    assert_eq!(d["result"]["resultType"], "complete");
    assert_eq!(d["result"]["supportedVersions"][0], MODERN_VERSION);
    assert_eq!(d["result"]["_meta"]["io.modelcontextprotocol/serverInfo"]["name"], "workmemo");
    assert!(d["result"]["ttlMs"].is_number() && d["result"]["cacheScope"].is_string());
    let l = rpc(&s, "tools/list", meta.clone());
    assert_eq!((l["result"]["resultType"].clone(), l["result"]["cacheScope"].clone()), (json!("complete"), json!("public")));
    assert_eq!(l["result"]["tools"].as_array().unwrap().len(), tools.len());
    assert_eq!(rpc(&s, "ping", meta)["result"], json!({"resultType": "complete"}));
    let bad = rpc(&s, "tools/list", json!({"_meta": {META_VERSION: "1900-01-01", META_CAPS: {}}}));
    assert_eq!(bad["error"]["code"], -32022);
    assert_eq!(bad["error"]["data"]["requested"], "1900-01-01");
    assert!(bad["error"]["data"]["supported"].as_array().unwrap().contains(&json!(MODERN_VERSION)));
    assert_eq!(rpc(&s, "tools/list", json!({"_meta": {META_VERSION: MODERN_VERSION}}))["error"]["code"], -32602, "缺 clientCapabilities");

    // 错误：未知方法、未知工具、坏 JSON、非对象、客户端的响应
    assert_eq!(rpc(&s, "resources/list", json!({}))["error"]["code"], -32601);
    assert_eq!(rpc(&s, "tools/call", json!({"name": "nope"}))["error"]["code"], -32602);
    let pe: Value = serde_json::from_str(&s.handle("{oops").unwrap()).unwrap();
    assert_eq!((pe["error"]["code"].clone(), pe["id"].clone()), (json!(-32700), Value::Null));
    let ie: Value = serde_json::from_str(&s.handle("[1,2]").unwrap()).unwrap();
    assert_eq!(ie["error"]["code"], -32600);
    assert_eq!(s.handle(r#"{"jsonrpc":"2.0","id":3,"result":{}}"#), None, "客户端的响应不回复");
    assert!(!dir.exists());

    // 参数校验：未知参数、类型、枚举、必填、范围都以 isError 返回，便于模型自行修正
    let s = srv();
    assert!(fail(&s, "memo_get", json!({})).contains("缺少必填参数：id"));
    assert!(fail(&s, "memo_get", json!({"id": "1"})).contains("类型应为 integer"));
    assert!(fail(&s, "memo_list", json!({"status": ["closed"]})).contains("只能是"));
    assert!(fail(&s, "memo_list", json!({"foo": 1})).contains("未知参数：foo"));
    assert!(fail(&s, "memo_list", json!({"page_size": 500})).contains("不能大于"));
    assert!(fail(&s, "memo_list", json!({"due_from": "12-01"})).contains("YYYY-MM-DD"));
    assert!(fail(&s, "sync_apply", json!({"preview_id": "x", "selected_ids": []})).contains("至少"));
}

// ---------------------------------------------------------------- 各工具的正常路径（本机数据）

#[test]
fn memo_question_dict_summary_and_local_tools() {
    let s = srv();
    // 新建：只有标题必填；新项目/人员名称自动加入清单
    let m = ok(&s, "memo_create", json!({"title": "导出报表加一列", "type": "requirement", "project": "演示项目甲", "person": "张三", "tags": "报表,客户甲", "due_date": "2026-12-20"}));
    let id = new_id(&m);
    assert_eq!((m["memo"]["project_name"].clone(), m["memo"]["person_name"].clone()), (json!("演示项目甲"), json!("张三")));
    assert!(fail(&s, "memo_create", json!({"title": "x", "type": "bug"})).contains("只能是"));
    let id2 = new_id(&ok(&s, "memo_create", json!({"title": "周会纪要", "status": "done"})));
    // 本地条目新建时也可带备注（Markdown 原样保存）
    let n = ok(&s, "memo_create", json!({"title": "带备注的事项", "local_note": "- [ ] 问李四"}));
    assert_eq!(n["memo"]["local_note"], "- [ ] 问李四");
    db::delete_memo(&s.conn().unwrap(), new_id(&n)).unwrap();

    // 查询：项目名 / 提出人 / 状态 / 完成日期 / 无项目 / 分页
    let today = db::today(&s.conn().unwrap()).unwrap().0;
    let titles = |v: Value| v["items"].as_array().unwrap().iter().map(|r| r["title"].as_str().unwrap().to_string()).collect::<Vec<_>>();
    assert_eq!(titles(ok(&s, "memo_list", json!({"project": "演示项目甲"}))), ["导出报表加一列"]);
    assert_eq!(titles(ok(&s, "memo_list", json!({"person": "张三", "status": ["todo", "doing"]}))), ["导出报表加一列"]);
    assert_eq!(titles(ok(&s, "memo_list", json!({"completed_from": today, "completed_to": today}))), ["周会纪要"]);
    assert_eq!(titles(ok(&s, "memo_list", json!({"project_id": 0}))), ["周会纪要"]);
    let pg = ok(&s, "memo_list", json!({"page_size": 1, "page": 2}));
    assert_eq!((pg["total"].clone(), pg["items"].as_array().unwrap().len()), (json!(2), 1));
    assert!(fail(&s, "memo_list", json!({"project": "不存在"})).contains("清单中没有"));
    let g = ok(&s, "memo_get", json!({"id": id}));
    assert_eq!((g["memo"]["title"].clone(), g["read_only_fields"].clone()), (json!("导出报表加一列"), json!([])));
    assert!(fail(&s, "memo_get", json!({"id": 999})).contains("不存在"));
    assert_eq!(ok(&s, "memo_list_tags", json!({}))["tags"], json!(["客户甲", "报表"]));

    // 本地条目的修改与改状态直接执行
    let u = ok(&s, "memo_update", json!({"id": id, "title": "导出报表加两列", "priority": "high", "local_note": "问财务"}));
    assert_eq!((u["memo"]["title"].clone(), u["memo"]["local_note"].clone()), (json!("导出报表加两列"), json!("问财务")));
    assert!(u["changes"].as_array().unwrap().iter().any(|c| c["field"] == "备注"));
    assert_eq!(ok(&s, "memo_set_status", json!({"id": id, "status": "doing"}))["memo"]["status"], "doing");

    // AI 追问：列出、回答（新名称加入清单）、忽略
    let q = |f: &str| db::AiQuestion { field: f.into(), question: format!("{f}?"), options: vec!["王小明".into()], allow_new: true, mention: "小王".into() };
    db::set_questions(&s.conn().unwrap(), id2, &[q("person"), q("due_date")]).unwrap();
    let ql = ok(&s, "question_list", json!({}));
    assert_eq!((ql["total"].clone(), ql["items"][0]["questions"].as_array().unwrap().len()), (json!(1), 2));
    assert_eq!(titles(ok(&s, "memo_list", json!({"has_questions": true}))), ["周会纪要"]);
    let a = ok(&s, "question_answer", json!({"id": id2, "field": "person", "value": "王小明"}));
    assert_eq!(a["memo"]["person"], "王小明");
    assert!(fail(&s, "question_answer", json!({"id": id2, "field": "person", "value": "x"})).contains("没有关于 person"));
    assert!(fail(&s, "question_answer", json!({"id": id2, "field": "due_date", "value": "下周"})).contains("不合法"));
    assert_eq!(ok(&s, "question_dismiss", json!({"id": id2, "field": "due_date"}))["remaining_questions"], json!([]));
    assert_eq!(ok(&s, "question_list", json!({}))["total"], 0);

    // 清单：列出、新增、改名/停用、删除（被引用的只能停用）
    let people = ok(&s, "dict_list", json!({"kind": "person"}))["items"].clone();
    assert_eq!(people.as_array().unwrap().len(), 2);
    let li = ok(&s, "dict_add", json!({"kind": "person", "name": "李四", "aliases": "老李、李工"}))["item"].clone();
    assert_eq!(li["aliases"], "老李,李工");
    assert!(fail(&s, "dict_add", json!({"kind": "person", "name": "李四"})).contains("已在清单中"));
    assert!(fail(&s, "dict_add", json!({"kind": "project", "name": "P", "aliases": "x"})).contains("项目没有别名"));
    let lid = li["id"].as_i64().unwrap();
    let up = ok(&s, "dict_update", json!({"kind": "person", "id": lid, "name": "李四四", "active": false}));
    assert_eq!((up["item"]["name"].clone(), up["item"]["active"].clone(), up["before"]["name"].clone()), (json!("李四四"), json!(false), json!("李四")));
    assert!(fail(&s, "dict_update", json!({"kind": "person", "id": lid, "name": "张三"})).contains("不能重名"));
    assert_eq!(ok(&s, "dict_list", json!({"kind": "person", "include_inactive": true}))["items"].as_array().unwrap().len(), 3);
    let zid = people[0]["id"].as_i64().unwrap();
    assert!(fail(&s, "dict_delete", json!({"kind": "person", "id": zid})).contains("只能停用"));
    assert_eq!(confirm(&s, "dict_delete", json!({"kind": "person", "id": lid}))["deleted"], true);
    assert_eq!(ok(&s, "dict_list", json!({"kind": "person", "include_inactive": true}))["items"].as_array().unwrap().len(), 2);

    // 总结数据：今天完成的 + 进行中的
    let sm = ok(&s, "summary_data", json!({"from": today, "to": today}));
    assert_eq!((sm["completed"][0]["title"].clone(), sm["in_progress"][0]["title"].clone()), (json!("周会纪要"), json!("导出报表加两列")));
    assert!(fail(&s, "summary_data", json!({"from": "2026-12-31", "to": "2026-12-01"})).contains("不能晚于"));

    // 工作目录、Claude 会话（只关联，不启动程序）、git 材料、设置、禅道所选项目
    let tmp = std::env::temp_dir().to_string_lossy().to_string();
    assert_eq!(ok(&s, "work_dir_set", json!({"id": id, "dir": tmp}))["memo"]["work_dir"], json!(tmp));
    assert!(fail(&s, "work_dir_set", json!({"id": id, "dir": "Z:\\nope\\x"})).contains("目录不存在"));
    assert_eq!(ok(&s, "work_dir_list", json!({}))["dirs"], json!([tmp]));
    assert_eq!(ok(&s, "work_dir_set", json!({"id": id, "dir": null}))["memo"]["work_dir"], Value::Null);
    fake_claude();
    let cs = ok(&s, "claude_list_sessions", json!({}));
    assert_eq!((cs["total"].clone(), cs["items"][0]["title"].clone()), (json!(1), json!("修登录页")));
    assert_eq!(cs["items"][0]["last_active"].as_str().unwrap().len(), 19, "本地时间 YYYY-MM-DD HH:MM:SS");
    assert_eq!(ok(&s, "claude_list_sessions", json!({"dir": "Z:\\elsewhere"}))["total"], 0);
    assert_eq!(ok(&s, "claude_link_session", json!({"id": id2, "session_id": SID}))["memo"]["claude_session_id"], SID);
    assert_eq!(db::get_memo(&s.conn().unwrap(), id2).unwrap().work_dir, Some(tmp.clone()), "没有目录时用会话目录");
    assert!(fail(&s, "claude_link_session", json!({"id": id2, "session_id": "0a1b2c3d-0000-4000-8000-0000000000ff"})).contains("会话已不存在"));
    assert!(fail(&s, "claude_link_session", json!({"id": id2, "session_id": "--help"})).contains("不合法"));
    assert_eq!(ok(&s, "claude_unlink_session", json!({"id": id2}))["memo"]["claude_session_id"], Value::Null);
    let gc = ok(&s, "memo_git_commits", json!({"id": id}));
    assert_eq!((gc["git"]["available"].clone(), gc["rule_estimate"]["source"].clone()), (json!(false), json!("none")), "没有工作目录");
    let st = ok(&s, "settings_get", json!({}));
    assert_eq!(st["zentao_enabled"], false);
    assert!(st["note"].as_str().unwrap().contains("掩码"));
    assert_eq!(ok(&s, "zentao_projects", json!({}))["selected_projects"], json!([]));
    assert_eq!(ok(&s, "writeback_list", json!({}))["total"], 0);
    assert!(fail(&s, "writeback_retry", json!({})).contains("没有待回写"));
    assert!(fail(&s, "sync_preview", json!({})).contains("还没有启用"));
    assert!(fail(&s, "zentao_push_options", json!({"id": id})).contains("禅道未启用"));

    // 删除：两步确认
    let p = step1(&s, "memo_delete", &json!({"id": id2}));
    assert_eq!(p["preview"]["memo"]["title"], "周会纪要");
    assert!(exists(&s, id2), "第一步不执行");
    assert_eq!(ok(&s, "memo_delete", with_token(&json!({"id": id2}), &p))["deleted"], true);
    assert!(!exists(&s, id2));
}

// ---------------------------------------------------------------- 13.3 远端字段只读；回写才需确认

#[test]
fn remote_field_rules_and_conditional_confirmation() {
    let s = srv();
    let t = synced(&s, "远端任务", "zentao", "task", "301");
    let msg = fail(&s, "memo_update", json!({"id": t, "title": "本地改名"}));
    assert!(msg.contains("不能在本地修改") && msg.contains("标题"), "{msg}");
    assert!(fail(&s, "memo_update", json!({"id": t, "content": "x", "due_date": "2027-01-01"})).contains("内容、截止"));
    {
        let c = s.conn().unwrap();
        let pid = db::ensure_dict_item(&c, "project", "演示项目").unwrap();
        c.execute("UPDATE memo SET project_id = ?1, project_remote = 1 WHERE id = ?2", params![pid, t]).unwrap();
    }
    assert!(fail(&s, "memo_update", json!({"id": t, "project": "别的项目"})).contains("项目"));
    // 本地字段直接改；状态改为进行中不回写，直接执行
    let u = ok(&s, "memo_update", json!({"id": t, "priority": "high", "tags": "后端", "local_note": "先问产品", "status": "doing"}));
    assert!(u.get("confirmation_required").is_none(), "{u}");
    assert_eq!((u["memo"]["priority"].clone(), u["memo"]["status"].clone(), u["memo"]["title"].clone()), (json!("high"), json!("doing"), json!("远端任务")));
    assert_eq!(ok(&s, "memo_get", json!({"id": t}))["read_only_fields"], json!(["title", "content", "due_date", "project"]));
    // 改为已完成会回写：需两步确认；禅道任务须带工时
    assert!(fail(&s, "memo_update", json!({"id": t, "status": "done"})).contains("consumed_hours"));
    assert!(fail(&s, "memo_set_status", json!({"id": t, "status": "done", "consumed_hours": 2000})).contains("不能大于"));
    let p = step1(&s, "memo_set_status", &json!({"id": t, "status": "done", "consumed_hours": 1.5}));
    assert_eq!((p["preview"]["writeback"]["consumed_hours"].clone(), p["preview"]["writeback"]["comment"].clone()), (json!(1.5), json!(zentao::DEFAULT_COMMENT)));
    assert_eq!(db::get_memo(&s.conn().unwrap(), t).unwrap().status, "doing", "第一步不改状态");
    let p = step1(&s, "memo_update", &json!({"id": t, "status": "done", "consumed_hours": 2, "finish_comment": "完成导出"}));
    assert_eq!((p["preview"]["changes"][0]["after"].clone(), p["preview"]["writeback"]["comment"].clone()), (json!("已完成"), json!("完成导出")));
    assert_eq!(db::get_memo(&s.conn().unwrap(), t).unwrap().status, "doing");
    // 本地条目改为已完成：直接执行
    let l = new_id(&ok(&s, "memo_create", json!({"title": "本地事项"})));
    assert_eq!(ok(&s, "memo_set_status", json!({"id": l, "status": "done"}))["memo"]["status"], "done");
}

/// 飞书条目完成：两步确认；飞书未启用时回写失败并记录（不发任何请求）
#[test]
fn feishu_completion_needs_confirmation() {
    let s = srv();
    let f = synced(&s, "飞书记录", "feishu", "record", "app/tbl/rec1");
    let args = json!({"id": f, "status": "done"});
    let p = step1(&s, "memo_set_status", &args);
    assert_eq!(p["preview"]["writeback"]["target"], "飞书");
    let r = ok(&s, "memo_set_status", with_token(&args, &p));
    assert_eq!(r["writeback"]["ok"], false);
    assert!(r["writeback"]["error"].as_str().unwrap().contains("飞书未启用"), "{r}");
    // 已完成但待回写：再次设为 done = 重试，同样需确认
    assert!(step1(&s, "memo_set_status", &args)["preview"]["action"].as_str().unwrap().contains("重试"));
    // 重新打开：本地操作，直接执行并取消待回写
    assert_eq!(ok(&s, "memo_set_status", json!({"id": f, "status": "todo"}))["memo"]["pending_writeback"], Value::Null);
}

// ---------------------------------------------------------------- 两步确认：过期、重用、参数不同、数据变化

#[test]
fn confirm_tokens_are_single_use_bound_and_expire() {
    let s = srv();
    let a = new_id(&ok(&s, "memo_create", json!({"title": "甲"})));
    let b = new_id(&ok(&s, "memo_create", json!({"title": "乙"})));
    let args = json!({"id": a});

    // 参数不同（换成另一个条目）：拒绝，两个都还在；令牌随即作废
    let p = step1(&s, "memo_delete", &args);
    assert!(exists(&s, a));
    assert!(fail(&s, "memo_delete", with_token(&json!({"id": b}), &p)).contains("参数与预览时不同"));
    assert!(exists(&s, a) && exists(&s, b));
    assert!(fail(&s, "memo_delete", with_token(&args, &p)).contains("无效或已使用"), "失败一次后令牌作废");
    assert!(exists(&s, a));

    // 正常执行；同一令牌再用被拒
    let p = step1(&s, "memo_delete", &args);
    ok(&s, "memo_delete", with_token(&args, &p));
    assert!(!exists(&s, a));
    let a = new_id(&ok(&s, "memo_create", json!({"title": "甲2"})));
    let args = json!({"id": a});
    let used = with_token(&args, &p);
    assert!(fail(&s, "memo_delete", used).contains("无效或已使用"));
    assert!(exists(&s, a));

    // 过期
    let p = step1(&s, "memo_delete", &args);
    for t in s.tokens.lock().unwrap().values_mut() {
        t.expires = Instant::now() - Duration::from_secs(1);
    }
    assert!(fail(&s, "memo_delete", with_token(&args, &p)).contains("已过期"));
    assert!(exists(&s, a));

    // 用在别的工具上
    let lid = ok(&s, "dict_add", json!({"kind": "project", "name": "临时"}))["item"]["id"].clone();
    let p = step1(&s, "memo_delete", &args);
    assert!(fail(&s, "dict_delete", with_token(&json!({"kind": "project", "id": lid}), &p)).contains("不属于 dict_delete"));
    assert_eq!(ok(&s, "dict_list", json!({"kind": "project"}))["items"].as_array().unwrap().len(), 1);

    // 预览后数据变化（条目被修改）：拒绝且不执行
    let p = step1(&s, "memo_delete", &args);
    ok(&s, "memo_update", json!({"id": a, "title": "甲（改过）"}));
    assert!(fail(&s, "memo_delete", with_token(&args, &p)).contains("数据已变化"));
    assert!(exists(&s, a));
    // 清单条目：预览后被引用（memo_count 变化）也算数据变化
    let p = step1(&s, "dict_delete", &json!({"kind": "project", "id": lid}));
    ok(&s, "memo_update", json!({"id": b, "project": "临时"}));
    let e = fail(&s, "dict_delete", with_token(&json!({"kind": "project", "id": lid}), &p));
    assert!(e.contains("只能停用") || e.contains("数据已变化"), "{e}");
    // 伪造的令牌
    assert!(fail(&s, "memo_delete", json!({"id": a, "confirm_token": "made-up"})).contains("无效"));
    assert!(exists(&s, a));
}

// ---------------------------------------------------------------- 远端：同步、回写、推送（mock 禅道）

#[test]
fn sync_writeback_and_push_against_mock_zentao() {
    // 同步有进程内“同一时刻只跑一个”锁，与 sync 模块的测试共用一把测试锁串行执行
    let _serial = crate::sync::test_serial();
    let state = zt_state();
    let z = zt_mock(state.clone());
    let s = srv();
    enable_zentao(&s, &z.base);
    assert_eq!(ok(&s, "zentao_projects", json!({}))["selected_projects"], json!([{"id": 1, "name": "演示项目"}]));

    // 预览：只读请求，不写库
    let pv = ok(&s, "sync_preview", json!({"source": "zentao"}));
    let ids: Vec<i64> = pv["items"].as_array().unwrap().iter().map(|i| i["id"].as_i64().unwrap()).collect();
    let args = json!({"preview_id": pv["preview_id"], "selected_ids": ids});
    let p = ok(&s, "sync_apply", args.clone());
    let items = pv["items"].as_array().unwrap();
    assert_eq!(items.len(), 2, "{pv}");
    assert!(items.iter().all(|i| i["kind"] == "create" && i["type"] == "task"));
    assert!(z.reqs().iter().all(|r| r.method == "GET" || r.path.ends_with("/tokens")), "预览只发 GET");
    assert_eq!(p["confirmation_required"], true);
    assert_eq!(p["preview"]["items"].as_array().unwrap().len(), 2);
    assert_eq!(ok(&s, "memo_list", json!({}))["total"], 0, "第一步不写入");
    assert!(fail(&s, "sync_apply", json!({"preview_id": "pv-x", "selected_ids": [1]})).contains("已过期"));
    let r = ok(&s, "sync_apply", with_token(&args, &p));
    assert_eq!(r["created"], 2, "{r}");
    let find = |k: &str| ok(&s, "memo_list", json!({"keyword": k}))["items"][0]["id"].as_i64().unwrap();
    let (bug, task) = (find("远端 Bug"), find("远端任务"));

    // 完成禅道 Bug → 回写失败（500）→ 待回写列表 → 两步确认重试 → 成功
    state.lock().unwrap()["resolve_fail"] = json!(true);
    let done = confirm(&s, "memo_set_status", json!({"id": bug, "status": "done"}));
    assert_eq!(done["writeback"]["ok"], false, "{done}");
    assert_eq!(z.count("POST", "/api.php/v1/bugs/401/resolve"), 1);
    let wl = ok(&s, "writeback_list", json!({}));
    assert_eq!((wl["total"].clone(), wl["items"][0]["memo"]["id"].clone()), (json!(1), json!(bug)));
    assert!(fail(&s, "writeback_retry", json!({"ids": [task]})).contains("没有待回写"));
    state.lock().unwrap()["resolve_fail"] = json!(false);
    let p = step1(&s, "writeback_retry", &json!({}));
    assert!(p["preview"]["items"][0]["writeback"]["action"].as_str().unwrap().contains("Bug #401"));
    assert_eq!(z.count("POST", "/api.php/v1/bugs/401/resolve"), 1, "第一步不请求远端");
    let rr = ok(&s, "writeback_retry", with_token(&json!({}), &p));
    assert_eq!(rr["results"][0]["ok"], true, "{rr}");
    assert_eq!(ok(&s, "writeback_list", json!({}))["total"], 0);

    // 完成禅道任务：预览后数据变了 → 拒绝、不请求禅道；重新预览后执行，带工时与说明
    let args = json!({"id": task, "status": "done", "consumed_hours": 2.5, "finish_comment": "已完成导出"});
    let p = step1(&s, "memo_set_status", &args);
    ok(&s, "memo_update", json!({"id": task, "priority": "low"}));
    assert!(fail(&s, "memo_set_status", with_token(&args, &p)).contains("数据已变化"));
    assert_eq!(z.count("POST", "/api.php/v1/tasks/301/finish"), 0);
    let r = confirm(&s, "memo_set_status", args);
    assert_eq!((r["memo"]["status"].clone(), r["writeback"]["ok"].clone()), (json!("done"), json!(true)), "{r}");
    let fin: Vec<Req> = z.reqs().into_iter().filter(|q| q.path.ends_with("/tasks/301/finish")).collect();
    assert_eq!((fin.len(), fin[0].body["currentConsumed"].clone(), fin[0].body["comment"].clone()), (1, json!(2.5), json!("已完成导出")));

    // 工时估算材料：禅道工时取自 GET /tasks/{id}（不调 AI）
    let gc = ok(&s, "memo_git_commits", json!({"id": task}));
    assert_eq!(gc["zentao_hours"], json!({"estimate": 4.0, "consumed": 1.0, "left": 3.0}));
    assert_eq!(gc["rule_estimate"]["source"], "zentao");

    // 推送本地条目到禅道：选项（GET）→ 预览（不创建）→ 执行
    let l = new_id(&ok(&s, "memo_create", json!({"title": "本地需求", "status": "doing", "due_date": "2026-12-31", "priority": "high"})));
    let o = ok(&s, "zentao_push_options", json!({"id": l}));
    assert_eq!(o["projects"][0]["executions"][0]["id"], 11);
    assert!(fail(&s, "zentao_push", json!({"id": task, "project_id": 1, "execution_id": 11})).contains("已是禅道条目"));
    assert!(fail(&s, "zentao_push", json!({"id": l, "project_id": 9, "execution_id": 11})).contains("已选的禅道项目"));
    let args = json!({"id": l, "project_id": 1, "execution_id": 11});
    let p = step1(&s, "zentao_push", &args);
    let task_pv = &p["preview"]["task"];
    assert_eq!((task_pv["name"].clone(), task_pv["pri"].clone(), task_pv["type"].clone(), task_pv["assigned_to"].clone()), (json!("本地需求"), json!(2), json!("devel"), json!("demo")));
    assert!(p["preview"]["effects"].as_array().unwrap().iter().any(|e| e.as_str().unwrap().contains("「开始」")));
    assert_eq!(z.count("POST", "/api.php/v1/executions/11/tasks"), 0, "第一步不创建");
    let r = ok(&s, "zentao_push", with_token(&args, &p));
    assert_eq!((r["memo"]["source"].clone(), r["zentao_task_id"].clone()), (json!("zentao"), json!("501")));
    assert_eq!(z.count("POST", "/api.php/v1/executions/11/tasks"), 1);
    assert_eq!(z.count("POST", "/api.php/v1/tasks/501/start"), 1);
}

// ---------------------------------------------------------------- 密钥永不出现在输出中

#[test]
fn secrets_never_in_any_output() {
    let _serial = crate::sync::test_serial();
    let z = zt_mock(zt_state());
    let s = srv();
    enable_zentao(&s, &z.base);
    let secrets = ["sk-SECRET-AI-123456789", "FS-SECRET-abcdef123", ZT_PASSWORD];
    set(&s, &[("ai_base_url", "http://127.0.0.1:9"), ("ai_model", "m"), ("ai_api_key", secrets[0]), ("feishu_app_id", "cli_x"), ("feishu_app_secret", secrets[1])]);
    fake_claude();
    let id = new_id(&ok(&s, "memo_create", json!({"title": "甲", "status": "doing", "due_date": "2026-12-31"})));
    let t = synced(&s, "远端任务", "zentao", "task", "301");
    let tmp = std::env::temp_dir().to_string_lossy().to_string();
    let args = |name: &str| -> Value {
        match name {
            "memo_get" | "zentao_push_options" | "memo_git_commits" | "claude_unlink_session" => json!({"id": id}),
            "memo_create" => json!({"title": "乙"}),
            "memo_update" | "memo_set_status" => json!({"id": t, "status": "done", "consumed_hours": 1}),
            "memo_delete" => json!({"id": t}),
            "question_answer" => json!({"id": id, "field": "person", "value": "x"}),
            "question_dismiss" => json!({"id": id, "field": "person"}),
            "dict_list" => json!({"kind": "project"}),
            "dict_add" => json!({"kind": "project", "name": "P"}),
            "dict_update" | "dict_delete" => json!({"kind": "project", "id": 1}),
            "summary_data" => json!({"from": "2026-01-01", "to": "2027-12-31"}),
            "sync_preview" => json!({"source": "zentao"}),
            "sync_apply" => json!({"preview_id": "pv-none", "selected_ids": [1]}),
            "zentao_push" => json!({"id": id, "project_id": 1, "execution_id": 11}),
            "work_dir_set" => json!({"id": id, "dir": tmp}),
            "claude_link_session" => json!({"id": id, "session_id": SID}),
            _ => json!({}),
        }
    };
    let line = |id: i64, method: &str, params: Value| json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}).to_string();
    let mut outputs = vec![
        s.handle(&line(1, "initialize", json!({"protocolVersion": "2025-11-25"}))).unwrap(),
        s.handle(&line(2, "tools/list", json!({}))).unwrap(),
    ];
    let mut order: Vec<String> = tools().iter().map(|t| t["name"].as_str().unwrap().to_string()).collect();
    // 删除放最后，其余工具还要用到这些条目
    order.sort_by_key(|n| n == "memo_delete");
    for name in order {
        let a = args(&name);
        let out = s.handle(&line(3, "tools/call", json!({"name": name, "arguments": a}))).unwrap();
        // 两步确认的也走完第二步
        let v: Value = serde_json::from_str(&out).unwrap();
        if let Some(tk) = v["result"]["structuredContent"]["confirm_token"].as_str() {
            let mut a2 = a.clone();
            a2["confirm_token"] = json!(tk);
            outputs.push(s.handle(&line(4, "tools/call", json!({"name": name, "arguments": a2}))).unwrap());
        }
        outputs.push(out);
    }
    assert!(outputs.len() >= ALL.len() + 2 + 4, "{}", outputs.len());
    for o in &outputs {
        for sec in secrets {
            assert!(!o.contains(sec), "输出含密钥 {sec}：{o}");
            assert!(!o.contains(&sec[3..sec.len() - 4]), "输出含密钥片段：{o}");
        }
    }
    let st = outputs.iter().find(|o| o.contains("ai_api_key")).unwrap();
    assert!(st.contains("sk-****6789") && st.contains("********"), "掩码仍在：{st}");
}

// ---------------------------------------------------------------- stdout 只有 JSON-RPC

#[test]
fn stdout_carries_only_jsonrpc() {
    let s = srv();
    let input = [
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"t","version":"1"}}}"#,
        r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
        "",
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#,
        r#"{"jsonrpc":"2.0","id":"s3","method":"tools/call","params":{"name":"memo_create","arguments":{"title":"多行\n内容 \"引号\""}}}"#,
        r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"memo_list","arguments":{}}}"#,
        "not json",
        r#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":9}}"#,
        r#"{"jsonrpc":"2.0","id":5,"method":"ping"}"#,
    ]
    .join("\r\n");
    let mut out = Vec::new();
    serve(&s, std::io::Cursor::new(input.into_bytes()), &mut out);
    let text = String::from_utf8(out).unwrap();
    assert!(text.ends_with('\n'));
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 6, "5 个请求 + 1 个解析错误，通知与空行无输出：{text}");
    let ids: Vec<Value> = lines
        .iter()
        .map(|l| {
            let v: Value = serde_json::from_str(l).unwrap_or_else(|e| panic!("不是 JSON：{l} {e}"));
            assert_eq!(v["jsonrpc"], "2.0");
            assert!(v.get("result").is_some() ^ v.get("error").is_some());
            v["id"].clone()
        })
        .collect();
    assert_eq!(ids, [json!(1), json!(2), json!("s3"), json!(4), Value::Null, json!(5)]);
    let created: Value = serde_json::from_str(lines[2]).unwrap();
    assert_eq!(created["result"]["structuredContent"]["memo"]["title"], "多行\n内容 \"引号\"");
}

// ---------------------------------------------------------------- 与 GUI 并发：WAL + busy_timeout

#[test]
fn two_connections_with_wal_do_not_fail_busy() {
    let dir = std::env::temp_dir().join(format!("wm-mcp-wal-{}", claude::new_uuid()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("workmemo.db");
    let gui = db::open(&path).unwrap();
    let mode: String = gui.query_row("PRAGMA journal_mode", [], |r| r.get(0)).unwrap();
    assert_eq!(mode, "wal");
    let v0 = db::data_version(&gui).unwrap();
    let mcp = Server::new(path.clone());
    ok(&mcp, "memo_create", json!({"title": "来自 MCP"}));
    assert_ne!(db::data_version(&gui).unwrap(), v0, "GUI 连接能看出 MCP 的写入（据此刷新）");
    let v1 = db::data_version(&gui).unwrap();
    db::create_memo(&gui, &serde_json::from_value(json!({"title": "GUI 自己写"})).unwrap()).unwrap();
    assert_eq!(db::data_version(&gui).unwrap(), v1, "自己的写入不触发刷新");

    // 两个连接各在一个线程里交替读写，任何一次 SQLITE_BUSY 都会让 ok() / unwrap() 失败
    let p2 = path.clone();
    let other = std::thread::spawn(move || {
        let s = Server::new(p2);
        for i in 0..150 {
            let id = new_id(&ok(&s, "memo_create", json!({"title": format!("mcp {i}")})));
            ok(&s, "memo_set_status", json!({"id": id, "status": "doing"}));
            ok(&s, "memo_list", json!({"page_size": 5}));
        }
    });
    for i in 0..150 {
        let m = db::create_memo(&gui, &serde_json::from_value(json!({"title": format!("gui {i}")})).unwrap()).unwrap();
        db::set_memo_status(&gui, m.id, "doing").unwrap();
        db::list_memos(&gui, &ListQuery { page: 1, page_size: 10, ..Default::default() }).unwrap();
    }
    other.join().unwrap();
    let n: i64 = gui.query_row("SELECT COUNT(*) FROM memo", [], |r| r.get(0)).unwrap();
    assert_eq!(n, 302);
    drop(gui);
    drop(mcp);
    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------- 注册到 Claude Code

#[test]
fn registration_helpers() {
    let out = "workmemo:\n  Scope: User config (available in all your projects)\n  Status: ✔ Connected\n  Type: stdio\n  Command: C:\\Users\\me\\AppData\\Local\\workmemo\\workmemo.exe\n  Args: --mcp\n\nTo remove this server, run: claude mcp remove workmemo -s user\n";
    let (scope, health, cmd, args) = parse_get(out);
    assert_eq!(scope, "User config (available in all your projects)");
    assert_eq!(health, "✔ Connected");
    assert_eq!(cmd, "C:\\Users\\me\\AppData\\Local\\workmemo\\workmemo.exe");
    assert_eq!(args, "--mcp");
    assert!(same_path(&cmd, "c:/users/me/appdata/local/workmemo/workmemo.exe"));
    assert!(!same_path("", ""));
    let exe = r"C:\Program Files\work memo\workmemo.exe";
    assert_eq!(add_args(exe), ["mcp", "add", "--scope", "user", "workmemo", "--", exe, "--mcp"], "程序路径是单独一个参数（含空格也不拆）");
    assert_eq!(remove_args(), ["mcp", "remove", "workmemo"]);
    let cfg: Value = serde_json::from_str(&config_json(exe)).unwrap();
    assert_eq!(cfg, json!({"mcpServers": {"workmemo": {"command": exe, "args": ["--mcp"]}}}));
    // 数据库位置与 GUI 一致：%APPDATA%\<tauri.conf.json 的 identifier>\workmemo.db
    let conf: Value = serde_json::from_str(include_str!("../../tauri.conf.json")).unwrap();
    assert_eq!(conf["identifier"], APP_ID);
    let p = default_db_path().unwrap();
    assert_eq!(p, PathBuf::from(std::env::var_os("APPDATA").unwrap()).join(APP_ID).join("workmemo.db"));
}

// ---------------------------------------------------------------- 备注图片附件

#[test]
fn memo_get_lists_attachment_paths_and_delete_removes_folder() {
    let dir = std::env::temp_dir().join(format!("wm-mcp-att-{}", claude::new_uuid()));
    std::fs::create_dir_all(&dir).unwrap();
    let s = Server::new(dir.join("workmemo.db"));
    let id = new_id(&ok(&s, "memo_create", json!({"title": "带图"})));
    let att = dir.join("attachments").join(id.to_string());
    std::fs::create_dir_all(&att).unwrap();
    std::fs::write(att.join("a1.png"), b"\x89PNG\r\n\x1a\n").unwrap();
    let note = "看图 ![image](att:a1.png) ![image](att:gone.png)";
    ok(&s, "memo_update", json!({"id": id, "local_note": note}));
    let g = ok(&s, "memo_get", json!({"id": id}));
    assert_eq!(g["memo"]["local_note"], note, "备注原样返回");
    assert_eq!(g["attachments"], json!([att.join("a1.png").to_string_lossy()]), "只列出存在的文件");
    confirm(&s, "memo_delete", json!({"id": id}));
    assert!(!att.exists(), "删除条目连同附件目录");
    assert!(dir.join("workmemo.db").exists());
}

#[test]
fn memo_list_include_archived() {
    let s = srv();
    let a = new_id(&ok(&s, "memo_create", json!({"title": "已完成并归档", "status": "done"})));
    ok(&s, "memo_create", json!({"title": "进行中", "status": "doing"}));
    db::archive_memo(&s.conn().unwrap(), a, true).unwrap();
    let titles = |v: Value| v["items"].as_array().unwrap().iter().map(|r| r["title"].as_str().unwrap().to_string()).collect::<Vec<_>>();
    assert_eq!(titles(ok(&s, "memo_list", json!({}))), ["进行中"], "默认不返回已归档的");
    assert_eq!(titles(ok(&s, "memo_list", json!({"include_archived": false}))), ["进行中"]);
    let all = ok(&s, "memo_list", json!({"include_archived": true}));
    assert_eq!(titles(all.clone()), ["进行中", "已完成并归档"]);
    assert!(all["items"][1]["archived_at"].is_string());
    // MCP 改回未完成：同时取消归档
    let r = ok(&s, "memo_set_status", json!({"id": a, "status": "todo"}));
    assert_eq!(r["memo"]["status"], "todo");
    assert!(db::get_memo(&s.conn().unwrap(), a).unwrap().archived_at.is_none());
    assert_eq!(titles(ok(&s, "memo_list", json!({}))).len(), 2);
}
