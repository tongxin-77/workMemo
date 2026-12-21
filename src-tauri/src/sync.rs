//! 第 5 步：飞书 / 禅道同步（设计文档第 13 节）。只在用户点“同步”时进行，没有启动/定时同步。
//! - 预览（sync_preview）：先重试待回写 → 拉取飞书、禅道（一个来源失败不影响另一个）→ 与本地对比出计划 →
//!   新增条目由 AI 一次批量判定类型（Q12）；拉取结果不写库，计划只存内存。
//! - 确认（sync_apply）：只写入勾选的条目，一个事务；预览后本地改过的条目跳过。
//! - Upsert 键 (source, external_type, external_id)；远端已完成/关闭而本地没有的不新建。
//! - 所有请求走 reqwest，超时 30 秒；token 只存内存；数据库锁不跨 await。

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::Duration;

use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;
use tauri::State;

use crate::commands::Db;
use crate::db::{self, AiConfig, Memo, NOW};
use crate::feishu::{self, FeishuCfg};
use crate::zentao::{self, WbError, ZentaoCfg};

pub const TIMEOUT: Duration = Duration::from_secs(30);
pub const REMOVED: &str = "来源已移除";
/// 禅道已启用但没有选择项目时，同步不拉取禅道，预览给出此提示
pub const ZT_NO_PROJECT: &str = "请先在设置中选择禅道项目";
/// 每次同步最多逐条单查的“不在拉取结果中”的禅道条目数（13.3）
const LOOKUP_CAP: usize = 50;
const WB_FAIL: &str = "回写失败：";
/// 禅道拒绝了回写（多为工时不被接受）；前端据此提示补填工时重试
pub const WB_REJECTED: &str = "回写失败：禅道拒绝";

pub fn http_client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder().timeout(TIMEOUT).build().map_err(|e| e.to_string())
}

/// 远端条目（拉取结果）；mine = 指派给我 / 负责人含我
#[derive(Debug, Clone)]
pub struct Remote {
    pub ext_type: String,
    pub ext_id: String,
    pub title: String,
    pub content: String,
    pub due: Option<String>,
    pub project: Option<String>,
    pub url: String,
    pub done: bool,
    pub mine: bool,
}

// ---------------------------------------------------------------- 配置

/// need_enabled = false 用于“测试连接”（未启用也可测）；启用但不完整时报错
pub fn feishu_config(conn: &Connection, need_enabled: bool) -> Result<Option<FeishuCfg>, String> {
    if need_enabled && !db::get_flag(conn, db::KEY_FS_ENABLED, false)? {
        return Ok(None);
    }
    let cfg = FeishuCfg {
        app_id: db::get_setting(conn, db::KEY_FS_APP_ID)?,
        app_secret: db::get_setting(conn, db::KEY_FS_SECRET)?,
        open_id: db::get_setting(conn, db::KEY_FS_OPEN_ID)?,
        tables: db::feishu_tables(conn)?,
        accounts_base: feishu::ACCOUNTS_BASE.into(),
        open_base: feishu::OPEN_BASE.into(),
    };
    let missing: Vec<&str> = [
        (cfg.app_id.is_empty(), "App ID"),
        (cfg.app_secret.is_empty(), "App Secret"),
        (cfg.open_id.is_empty(), "我的 open_id"),
        (cfg.tables.is_empty(), "表格"),
    ]
    .into_iter()
    .filter_map(|(m, n)| m.then_some(n))
    .collect();
    if !missing.is_empty() {
        return Err(format!("飞书配置不完整：缺少 {}", missing.join("、")));
    }
    Ok(Some(cfg))
}

pub fn zentao_config(conn: &Connection, need_enabled: bool) -> Result<Option<ZentaoCfg>, String> {
    if need_enabled && !db::get_flag(conn, db::KEY_ZT_ENABLED, false)? {
        return Ok(None);
    }
    let cfg = ZentaoCfg {
        url: db::get_setting(conn, db::KEY_ZT_URL)?,
        account: db::get_setting(conn, db::KEY_ZT_ACCOUNT)?,
        password: db::get_setting(conn, db::KEY_ZT_PASSWORD)?,
        projects: db::zentao_projects(conn)?,
    };
    let missing: Vec<&str> = [(cfg.url.is_empty(), "服务器"), (cfg.account.is_empty(), "账号"), (cfg.password.is_empty(), "密码")]
        .into_iter()
        .filter_map(|(m, n)| m.then_some(n))
        .collect();
    if !missing.is_empty() {
        return Err(format!("禅道配置不完整：缺少 {}", missing.join("、")));
    }
    Ok(Some(cfg))
}

/// 已启用的远端与 AI 配置（含明文密钥，只在 Rust 端使用）
#[derive(Debug, Clone, Default)]
pub struct Remotes {
    pub feishu: Option<FeishuCfg>,
    pub zentao: Option<ZentaoCfg>,
    pub ai: Option<AiConfig>,
}

impl Remotes {
    /// 返回 (配置, 配置错误)；启用但不完整的来源记为错误并跳过
    pub fn load(conn: &Connection) -> Result<(Remotes, Vec<String>), String> {
        let mut errors = Vec::new();
        let feishu = feishu_config(conn, true).unwrap_or_else(|e| {
            errors.push(e);
            None
        });
        let zentao = zentao_config(conn, true).unwrap_or_else(|e| {
            errors.push(e);
            None
        });
        Ok((Remotes { feishu, zentao, ai: db::load_ai_config(conn)? }, errors))
    }

    pub fn any(&self) -> bool {
        self.feishu.is_some() || self.zentao.is_some()
    }
}

// ---------------------------------------------------------------- 时间

pub(crate) fn local_now(conn: &Connection) -> Result<String, String> {
    conn.query_row("SELECT strftime('%Y-%m-%d %H:%M:%S', 'now', 'localtime')", [], |r| r.get(0)).map_err(|e| e.to_string())
}

/// 本地时区相对 UTC 的秒数（换算飞书日期时间戳）
pub(crate) fn tz_offset(conn: &Connection) -> Result<i64, String> {
    conn.query_row(
        "SELECT CAST(strftime('%s', 'now', 'localtime') AS INTEGER) - CAST(strftime('%s', 'now') AS INTEGER)",
        [],
        |r| r.get(0),
    )
    .map_err(|e| e.to_string())
}

// ---------------------------------------------------------------- 预览（只读）与确认写库（Upsert）

#[derive(Debug, Default, Clone, PartialEq, Serialize)]
pub struct SyncResult {
    pub created: usize,
    pub updated: usize,
    pub completed: usize,
    pub removed: usize,
    /// 预览后本地已修改而跳过的条数
    pub skipped: usize,
    /// 本次点“同步”时重试成功的待回写条数
    pub writeback_ok: usize,
    pub errors: Vec<String>,
    /// 完成时间（ISO，本地时间）
    pub at: String,
}

/// 预览中的一个字段变化（前 → 后）
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct FieldChange {
    pub field: String,
    pub before: String,
    pub after: String,
}

fn fc(field: &str, before: &str, after: &str) -> FieldChange {
    FieldChange { field: field.into(), before: before.into(), after: after.into() }
}

/// 预览中的一条。kind：create 新增 / update 更新 / complete 完成（远端已完成或关闭）/ remove 来源已移除
#[derive(Debug, Clone, Serialize)]
pub struct PlanItem {
    /// 本次预览内唯一（从 1 起），确认时回传
    pub id: i64,
    pub kind: &'static str,
    pub source: String,
    pub external_type: String,
    pub external_id: String,
    /// 已有条目为本地标题（改名见 changes），新增为远端标题
    pub title: String,
    pub memo_id: Option<i64>,
    /// 更新 / 完成 / 移除：字段变化；新增：空
    pub changes: Vec<FieldChange>,
    /// 新增：AI 建议的类型（task / requirement）、项目、截止
    pub r#type: String,
    pub project: Option<String>,
    /// 项目不在清单中，确认后新建
    pub project_new: bool,
    pub due: Option<String>,
}

/// 计划中的一条：remote = None 表示已不在结果集；stamp 为已有条目预览时的本地指纹
#[derive(Debug, Clone)]
struct Planned {
    item: PlanItem,
    remote: Option<Remote>,
    stamp: String,
}

/// 一次预览的计划，只存内存，确认时按 id 取用
#[derive(Debug)]
pub struct Plan {
    id: String,
    items: Vec<Planned>,
    errors: Vec<String>,
    writeback_ok: usize,
}

/// 待确认的同步计划（同一时刻最多一份，新预览替换旧的）
#[derive(Debug, Default)]
pub struct PendingPlan(Mutex<Option<Plan>>);

impl PendingPlan {
    /// §17 MCP 确认前的预览：最近一次预览中的这些条目（只读）；preview_id 不是最近一次预览 → 报错
    pub fn items(&self, preview_id: &str, selected: &[i64]) -> Result<Vec<PlanItem>, String> {
        let g = self.0.lock().map_err(|e| e.to_string())?;
        let plan = g.as_ref().filter(|p| p.id == preview_id).ok_or(STALE)?;
        Ok(plan.items.iter().filter(|p| selected.contains(&p.item.id)).map(|p| p.item.clone()).collect())
    }
}

pub const STALE: &str = "同步预览已过期，请重新点“同步”";

/// sync_preview 返回值
#[derive(Debug, Serialize)]
pub struct SyncPreview {
    pub preview_id: String,
    pub items: Vec<PlanItem>,
    pub errors: Vec<String>,
    pub writeback_ok: usize,
    pub writeback_failed: usize,
    /// 没有待确认的变化时即记为已同步（ISO）；有变化时为空
    pub at: String,
}

fn channel(source: &str) -> &'static str {
    if source == "feishu" { "飞书" } else { "禅道" }
}

fn clean_title(t: &str) -> String {
    if t.trim().is_empty() { "（无标题）".into() } else { t.trim().chars().take(200).collect() }
}

fn or_none(v: Option<&str>) -> &str {
    v.unwrap_or("无")
}

/// 本地指纹：预览与确认之间用户改过条目（updated_at 或内容、状态）即不同
fn stamp(conn: &Connection, id: i64) -> Result<Option<String>, String> {
    conn.query_row(
        "SELECT json_array(updated_at, status, type, priority, title, content, due_date, project_id, tags, local_note) FROM memo WHERE id = ?1",
        [id],
        |x| x.get(0),
    )
    .optional()
    .map_err(|e| e.to_string())
}

/// 一个来源的（完整）拉取结果与本地对比，只读，结果追加到 out。
/// 远端已完成/不属于我而本地没有的不新建；本地未完成、却不在结果中的条目计划标“来源已移除”。
/// scope：只在这些项目名内判定“来源已移除”（禅道 = 所选项目；取消勾选的项目下的条目不动），None = 不限；
/// unknown：不在结果中、但本次未能核实（单查失败 / 超出上限）的 (external_type, external_id)，不判定“来源已移除”
fn plan_source(
    conn: &Connection,
    source: &str,
    items: &[Remote],
    scope: Option<&HashSet<String>>,
    unknown: &HashSet<(String, String)>,
    out: &mut Vec<Planned>,
) -> Result<(), String> {
    let e = |e: rusqlite::Error| e.to_string();
    let mut seen: HashSet<(String, String)> = HashSet::new();
    for it in items {
        if !seen.insert((it.ext_type.clone(), it.ext_id.clone())) {
            continue;
        }
        let title = clean_title(&it.title);
        let project = it.project.as_deref().map(|n| db::project_lookup(conn, n)).transpose()?;
        let local: Option<i64> = conn
            .query_row(
                "SELECT id FROM memo WHERE source = ?1 AND external_type = ?2 AND external_id = ?3",
                params![source, it.ext_type, it.ext_id],
                |x| x.get(0),
            )
            .optional()
            .map_err(e)?;
        let base = PlanItem {
            id: out.len() as i64 + 1,
            kind: "create",
            source: source.into(),
            external_type: it.ext_type.clone(),
            external_id: it.ext_id.clone(),
            title: title.clone(),
            memo_id: local,
            changes: Vec::new(),
            r#type: "task".into(),
            project: project.as_ref().map(|p| p.0.clone()),
            project_new: project.as_ref().is_some_and(|p| p.1.is_none()),
            due: it.due.clone(),
        };
        let Some(id) = local else {
            if !it.done && it.mine {
                out.push(Planned { item: base, remote: Some(it.clone()), stamp: String::new() });
            }
            continue;
        };
        let m = db::get_memo(conn, id)?;
        let mut ch = Vec::new();
        if m.title != title {
            ch.push(fc("标题", &m.title, &title));
        }
        if m.content != it.content {
            ch.push(fc("内容", &m.content, &it.content));
        }
        if m.due_date != it.due {
            ch.push(fc("截止", or_none(m.due_date.as_deref()), or_none(it.due.as_deref())));
        }
        let old_project = or_none(m.project_name.as_deref());
        match &project {
            Some((name, pid)) if pid.is_none() || *pid != m.project_id => ch.push(fc("项目", old_project, name)),
            None if m.project_remote => ch.push(fc("项目", old_project, &format!("{old_project}（远端已清空，改为本地可改）"))),
            _ => {}
        }
        if m.external_url.as_deref() != Some(it.url.as_str()) {
            ch.push(fc("链接", or_none(m.external_url.as_deref()), &it.url));
        }
        let mut kind = "update";
        if it.done {
            if m.status != "done" {
                kind = "complete";
                ch.push(fc("状态", &crate::agent::label("status", &m.status), "已完成"));
            } else if m.pending_writeback.is_some() || !m.sync_error.is_empty() {
                let flag = if m.sync_error.is_empty() { "待回写" } else { m.sync_error.as_str() };
                ch.push(fc("同步标记", flag, "清除（远端已完成）"));
            }
        } else if !it.mine {
            if m.sync_error != REMOVED {
                kind = "remove";
            }
        } else if m.sync_error == REMOVED {
            ch.push(fc("同步标记", REMOVED, "清除（远端重新指派给我）"));
        }
        if kind == "update" && ch.is_empty() {
            continue;
        }
        let stamp = stamp(conn, id)?.unwrap_or_default();
        out.push(Planned { item: PlanItem { kind, title: m.title, changes: ch, ..base }, remote: Some(it.clone()), stamp });
    }
    // 不在结果集中的未完成条目：来源已移除（已完成的不打扰；不在 scope 内的项目不判定）
    let gone: Vec<(i64, String, String, String, Option<String>)> = {
        let mut st = conn
            .prepare(
                "SELECT m.id, m.external_type, m.external_id, m.title, p.name FROM memo m LEFT JOIN project p ON p.id = m.project_id
                 WHERE m.source = ?1 AND m.status <> 'done' AND m.sync_error <> ?2 ORDER BY m.id",
            )
            .map_err(e)?;
        st.query_map(params![source, REMOVED], |x| Ok((x.get(0)?, x.get(1)?, x.get(2)?, x.get(3)?, x.get(4)?)))
            .map_err(e)?
            .collect::<rusqlite::Result<_>>()
            .map_err(e)?
    };
    for (id, ty, ext, title, project) in gone {
        if seen.contains(&(ty.clone(), ext.clone())) || unknown.contains(&(ty.clone(), ext.clone())) {
            continue;
        }
        if scope.is_some_and(|s| !project.is_some_and(|p| s.contains(&p))) {
            continue;
        }
        let item = PlanItem {
            id: out.len() as i64 + 1,
            kind: "remove",
            source: source.into(),
            external_type: ty,
            external_id: ext,
            title,
            memo_id: Some(id),
            changes: Vec::new(),
            r#type: String::new(),
            project: None,
            project_new: false,
            due: None,
        };
        out.push(Planned { item, remote: None, stamp: stamp(conn, id)?.unwrap_or_default() });
    }
    Ok(())
}

/// 13.3：所选项目范围内、本地未完成、却不在拉取结果中的禅道条目（如所在执行已关闭），逐条单查真实状态（串行，最多 LOOKUP_CAP 条），
/// 查到的追加到 items 交给 plan_source：已完成/关闭 → 完成；未完成 → 来源已移除（mine 置 false）；404/已删除 → 不追加，即来源已移除。
/// 已标“来源已移除”的也查（排在最后），以便旧版本误标的条目在远端完成后得以置完成。
/// 返回本次未能核实的条目（单查失败 / 超出上限），它们本次保持不动；失败与超限写入 errors
async fn lookup_missing(
    db: &Db,
    client: &zentao::Client,
    items: &mut Vec<Remote>,
    scope: &HashSet<String>,
    errors: &mut Vec<String>,
) -> Result<HashSet<(String, String)>, String> {
    let seen: HashSet<(String, String)> = items.iter().map(|r| (r.ext_type.clone(), r.ext_id.clone())).collect();
    let missing: Vec<(String, String, String)> = {
        let conn = db.lock().map_err(|e| e.to_string())?;
        let mut st = conn
            .prepare(
                "SELECT m.external_type, m.external_id, p.name FROM memo m JOIN project p ON p.id = m.project_id
                 WHERE m.source = 'zentao' AND m.status <> 'done' ORDER BY m.sync_error = ?1, m.id",
            )
            .map_err(|e| e.to_string())?;
        let rows = st.query_map([REMOVED], |x| Ok((x.get(0)?, x.get(1)?, x.get(2)?))).map_err(|e| e.to_string())?;
        rows.filter_map(Result::ok)
            .filter(|(ty, ext, p): &(String, String, String)| scope.contains(p) && !seen.contains(&(ty.clone(), ext.clone())))
            .collect()
    };
    let mut unknown = HashSet::new();
    if missing.len() > LOOKUP_CAP {
        errors.push(format!("禅道：{} 条本地条目不在拉取结果中，本次只核对前 {LOOKUP_CAP} 条，其余保持不变，下次同步继续", missing.len()));
    }
    let (mut failed, mut first_err) = (0, String::new());
    for (i, (ty, ext, project)) in missing.into_iter().enumerate() {
        if i >= LOOKUP_CAP {
            unknown.insert((ty, ext));
            continue;
        }
        match client.lookup(&ty, &ext).await {
            Ok(Some(mut r)) => {
                r.mine &= r.done; // 未完成却不在所选项目的列表中 → 来源已移除（原规则）
                r.project = r.project.or(Some(project));
                items.push(r);
            }
            Ok(None) => {}
            Err(e) => {
                failed += 1;
                if first_err.is_empty() {
                    first_err = e;
                }
                unknown.insert((ty, ext));
            }
        }
    }
    if failed > 0 {
        errors.push(format!("禅道：{failed} 条不在拉取结果中的条目核对失败，本次保持不变（{first_err}）"));
    }
    Ok(unknown)
}

/// 写入一条已确认的计划（在调用方的事务中）；返回 false = 预览后本地已修改（或已被建出），跳过
fn apply_item(conn: &Connection, p: &Planned, r: &mut SyncResult) -> Result<bool, String> {
    let e = |e: rusqlite::Error| e.to_string();
    let source = p.item.source.as_str();
    let Some(id) = p.item.memo_id else {
        let it = p.remote.as_ref().ok_or("新增条目缺少远端数据")?;
        let exists: bool = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM memo WHERE source = ?1 AND external_type = ?2 AND external_id = ?3)",
                params![source, it.ext_type, it.ext_id],
                |x| x.get(0),
            )
            .map_err(e)?;
        if exists {
            return Ok(false);
        }
        let project = it.project.as_deref().map(|n| db::project_ref(conn, n)).transpose()?;
        conn.execute(
            &format!(
                "INSERT INTO memo (title, content, type, status, priority, project_id, source_channel, due_date, tags,
                                   source, external_type, external_id, external_url, synced_at, project_remote, sort_key)
                 VALUES (?1, ?2, ?3, 'todo', 'medium', ?4, ?5, ?6, '', ?7, ?8, ?9, ?10, {NOW}, ?11, {})",
                db::TOP_SORT_KEY
            ),
            params![
                clean_title(&it.title),
                it.content,
                p.item.r#type,
                project,
                channel(source),
                it.due,
                source,
                it.ext_type,
                it.ext_id,
                it.url,
                project.is_some()
            ],
        )
        .map_err(e)?;
        r.created += 1;
        return Ok(true);
    };
    if stamp(conn, id)?.as_deref() != Some(p.stamp.as_str()) {
        return Ok(false);
    }
    match &p.remote {
        None => {
            conn.execute("UPDATE memo SET sync_error = ?1 WHERE id = ?2", params![REMOVED, id]).map_err(e)?;
        }
        Some(it) => {
            let (old_title, old_content, old_due, old_project, err): (String, String, Option<String>, Option<i64>, String) = conn
                .query_row("SELECT title, content, due_date, project_id, sync_error FROM memo WHERE id = ?1", [id], |x| {
                    Ok((x.get(0)?, x.get(1)?, x.get(2)?, x.get(3)?, x.get(4)?))
                })
                .map_err(e)?;
            let title = clean_title(&it.title);
            let project = it.project.as_deref().map(|n| db::project_ref(conn, n)).transpose()?;
            let changed = old_title != title || old_content != it.content || old_due != it.due || (project.is_some() && project != old_project);
            conn.execute(
                &format!(
                    "UPDATE memo SET title = ?1, content = ?2, due_date = ?3, project_id = COALESCE(?4, project_id), project_remote = ?5,
                            external_url = ?6, synced_at = {NOW}, updated_at = CASE WHEN ?7 THEN {NOW} ELSE updated_at END
                     WHERE id = ?8"
                ),
                params![title, it.content, it.due, project, project.is_some(), it.url, changed, id],
            )
            .map_err(e)?;
            if it.done {
                // 远端已完成/关闭 → 本地置完成；待回写与异常都已无意义
                conn.execute(
                    &format!(
                        "UPDATE memo SET status = 'done', completed_at = CASE WHEN status = 'done' THEN completed_at ELSE {NOW} END,
                                updated_at = CASE WHEN status = 'done' THEN updated_at ELSE {NOW} END,
                                pending_writeback = NULL, sync_error = '' WHERE id = ?1"
                    ),
                    [id],
                )
                .map_err(e)?;
            } else if !it.mine {
                if err != REMOVED {
                    conn.execute("UPDATE memo SET sync_error = ?1 WHERE id = ?2", params![REMOVED, id]).map_err(e)?;
                }
            } else if err == REMOVED {
                conn.execute("UPDATE memo SET sync_error = '' WHERE id = ?1", [id]).map_err(e)?;
            }
        }
    }
    match p.item.kind {
        "complete" => r.completed += 1,
        "remove" => r.removed += 1,
        _ => r.updated += 1,
    }
    Ok(true)
}

pub fn check_hours(hours: f64) -> Result<(), String> {
    if !hours.is_finite() || !(0.0..=1000.0).contains(&hours) {
        return Err("工时需为 0~1000 之间的数字".into());
    }
    Ok(())
}

/// 禅道任务“本次消耗工时”写入待回写动作（仅在已排队时）
pub fn set_consumed(conn: &Connection, id: i64, hours: f64) -> Result<(), String> {
    set_finish(conn, id, hours, None)
}

/// §15：同上，另带“完成说明”（非空时作为 finish 的 comment，替换固定的“由 workMemo 标记完成”）
pub fn set_finish(conn: &Connection, id: i64, hours: f64, comment: Option<&str>) -> Result<(), String> {
    check_hours(hours)?;
    let mut action = serde_json::json!({"consumed": hours});
    if let Some(c) = comment.map(str::trim).filter(|c| !c.is_empty()) {
        action["comment"] = c.chars().take(2000).collect::<String>().into();
    }
    conn.execute(
        "UPDATE memo SET pending_writeback = ?1 WHERE id = ?2 AND pending_writeback IS NOT NULL AND source = 'zentao' AND external_type = 'task'",
        params![action.to_string(), id],
    )
    .map(|_| ())
    .map_err(|e| e.to_string())
}

// ---------------------------------------------------------------- 完成回写（13.4）

/// 对一条待回写的条目调用远端；成功清空 pending_writeback 与回写错误，失败写 sync_error（保留本地已完成，下次同步重试）。
/// 返回 Err(原因) 表示回写失败（已记录在条目上）
pub async fn flush(db: &Db, remotes: &Remotes, id: i64) -> Result<(), String> {
    let (m, now, offset): (Memo, String, i64) = {
        let conn = db.lock().map_err(|e| e.to_string())?;
        (db::get_memo(&conn, id)?, local_now(&conn)?, tz_offset(&conn)?)
    };
    let Some(pending) = m.pending_writeback.as_deref().filter(|_| m.status == "done" && m.is_synced()) else { return Ok(()) };
    let action = serde_json::from_str::<serde_json::Value>(pending).unwrap_or_default();
    let hours = action["consumed"].as_f64().unwrap_or(0.0);
    let comment = action["comment"].as_str().unwrap_or_default();
    let ext = m.external_id.clone().unwrap_or_default();
    let res: Result<(), String> = match (m.source.as_str(), m.external_type.as_deref()) {
        ("zentao", Some(ty)) => match &remotes.zentao {
            None => Err(format!("{WB_FAIL}禅道未启用或配置不完整")),
            Some(cfg) => {
                let c = zentao::Client::new(cfg)?;
                let r = if ty == "bug" { c.resolve_bug(&ext, &now).await } else { c.finish_task(&ext, hours, comment, &now, offset).await };
                r.map_err(|e| match e {
                    WbError::Rejected(m) => format!("{WB_REJECTED}（{m}）"),
                    WbError::Other(m) => format!("{WB_FAIL}{m}"),
                })
            }
        },
        ("feishu", _) => match &remotes.feishu {
            None => Err(format!("{WB_FAIL}飞书未启用或配置不完整")),
            Some(cfg) => feishu::Client::new(cfg)?.mark_done(&ext).await.map_err(|e| format!("{WB_FAIL}{e}")),
        },
        _ => Ok(()),
    };
    let conn = db.lock().map_err(|e| e.to_string())?;
    // 只在仍待回写时落结果（期间用户可能已重新打开）
    let q = match &res {
        Ok(()) => conn.execute(
            "UPDATE memo SET pending_writeback = NULL,
                    sync_error = CASE WHEN substr(sync_error, 1, 5) = '回写失败：' THEN '' ELSE sync_error END
             WHERE id = ?1 AND pending_writeback IS NOT NULL",
            [id],
        ),
        Err(msg) => conn.execute(
            "UPDATE memo SET sync_error = ?1 WHERE id = ?2 AND pending_writeback IS NOT NULL",
            params![msg.chars().take(300).collect::<String>(), id],
        ),
    };
    q.map_err(|e| e.to_string())?;
    res
}

/// 待回写的条目 id（已完成的同步条目）；only：只取某一来源，None = 全部
pub fn pending_ids(conn: &Connection, only: Option<&str>) -> Result<Vec<i64>, String> {
    let mut st = conn
        .prepare("SELECT id, source FROM memo WHERE pending_writeback IS NOT NULL AND status = 'done' AND source <> 'local' ORDER BY id")
        .map_err(|e| e.to_string())?;
    let rows = st.query_map([], |x| Ok((x.get::<_, i64>(0)?, x.get::<_, String>(1)?))).map_err(|e| e.to_string())?;
    Ok(rows.filter_map(Result::ok).filter(|(_, s)| only.is_none_or(|o| o == s)).map(|(id, _)| id).collect())
}

/// 依次回写多条（同一表的写请求串行，避免飞书写冲突 1254291）；返回失败条数
pub async fn flush_all(db: &Db, remotes: &Remotes, ids: &[i64]) -> usize {
    let mut failed = 0;
    for id in ids {
        if flush(db, remotes, *id).await.is_err() {
            failed += 1;
        }
    }
    failed
}

// ---------------------------------------------------------------- 一次同步：预览 → 确认

/// 同一时刻只跑一个同步
static BUSY: AtomicBool = AtomicBool::new(false);
struct Busy;
impl Busy {
    fn acquire() -> Result<Busy, String> {
        BUSY.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire).map(|_| Busy).map_err(|_| "正在同步，请稍候".into())
    }
}
impl Drop for Busy {
    fn drop(&mut self) {
        BUSY.store(false, Ordering::Release);
    }
}

/// 测试用：BUSY 是进程级全局锁，凡是会走到 preview / apply_plan 的测试（含 mcp 模块的）都先拿这把锁串行执行，
/// 否则并行测试互相撞上“正在同步，请稍候”
#[cfg(test)]
pub(crate) fn test_serial() -> std::sync::MutexGuard<'static, ()> {
    static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());
    SERIAL.lock().unwrap_or_else(|e| e.into_inner())
}

static PREVIEW_SEQ: AtomicU64 = AtomicU64::new(0);

/// 点“同步”：先重试待回写（直接写库，结果在返回值中）→ 拉取飞书、禅道 → 与本地对比 → 新增条目由 AI 一次批量判定类型（Q12）。
/// 拉取结果不写库，计划存入 store 等待确认；only：只同步某一来源（"feishu" / "zentao"），None = 全部
pub async fn preview(db: &Db, store: &PendingPlan, remotes: &Remotes, config_errors: Vec<String>, only: Option<&str>) -> Result<SyncPreview, String> {
    preview_with(db, store, remotes, config_errors, only, true).await
}

/// 同上；retry = false 时不重试待回写（§17 MCP：回写是远端写入，须单独两步确认）
pub async fn preview_with(
    db: &Db,
    store: &PendingPlan,
    remotes: &Remotes,
    config_errors: Vec<String>,
    only: Option<&str>,
    retry: bool,
) -> Result<SyncPreview, String> {
    let _busy = Busy::acquire()?;
    let mut errors = config_errors;
    let wants = |s: &str| only.is_none_or(|o| o == s);
    let lock = || db.lock().map_err(|e| e.to_string());

    // 1. 先重试待回写
    let pending: Vec<i64> = if retry { pending_ids(&*lock()?, only)? } else { Vec::new() };
    let failed = flush_all(db, remotes, &pending).await;
    if failed > 0 {
        errors.push(format!("{failed} 条回写仍失败，悬停 ⚠ 查看原因，下次同步再试"));
    }

    // 2. 拉取并对比：飞书 → 禅道；一个来源失败不影响另一个，失败的来源不计划“来源已移除”
    let offset = tz_offset(&*lock()?)?;
    let mut plan: Vec<Planned> = Vec::new();
    if let Some(cfg) = remotes.feishu.as_ref().filter(|_| wants("feishu")) {
        match feishu::Client::new(cfg)?.pull(offset).await {
            Ok(mut items) => {
                let conn = lock()?;
                // §16：已推送到禅道的飞书记录不再同步（不更新那条已转为禅道的条目，也不重新新建）
                let gone = db::feishu_transferred(&conn)?;
                items.retain(|r| !gone.contains(&r.ext_id));
                plan_source(&conn, "feishu", &items, None, &HashSet::new(), &mut plan)?
            }
            Err(e) => errors.push(format!("飞书：{e}")),
        }
    }
    if let Some(cfg) = remotes.zentao.as_ref().filter(|_| wants("zentao")) {
        if cfg.projects.is_empty() {
            errors.push(format!("禅道：{ZT_NO_PROJECT}"));
        }
    }
    if let Some(cfg) = remotes.zentao.as_ref().filter(|c| wants("zentao") && !c.projects.is_empty()) {
        let scope: HashSet<String> = cfg.projects.iter().map(|p| db::zentao_project_name(&p.name)).collect();
        let known: HashSet<(String, String)> = {
            let conn = lock()?;
            let mut st = conn.prepare("SELECT external_type, external_id FROM memo WHERE source = 'zentao'").map_err(|e| e.to_string())?;
            st.query_map([], |x| Ok((x.get(0)?, x.get(1)?))).map_err(|e| e.to_string())?.filter_map(Result::ok).collect()
        };
        let client = zentao::Client::new(cfg)?;
        match client.pull(&known).await {
            Ok(mut items) => {
                let unknown = lookup_missing(db, &client, &mut items, &scope, &mut errors).await?;
                plan_source(&*lock()?, "zentao", &items, Some(&scope), &unknown, &mut plan)?
            }
            Err(e) => errors.push(format!("禅道：{e}")),
        }
    }

    // 3. 新增条目的类型由 AI 一次批量判定（Q12）；未配置/失败 → 保持工作事项
    let creates: Vec<(i64, String, String, String)> = plan
        .iter()
        .filter(|p| p.item.kind == "create")
        .map(|p| {
            let content = p.remote.as_ref().map(|r| r.content.clone()).unwrap_or_default();
            (p.item.id, channel(&p.item.source).to_string(), p.item.title.clone(), content)
        })
        .collect();
    if let (Some(ai), false) = (&remotes.ai, creates.is_empty()) {
        match crate::ai::classify_types(ai, &creates).await {
            Ok(map) => {
                for p in plan.iter_mut().filter(|p| p.item.kind == "create") {
                    if map.get(&p.item.id).map(String::as_str) == Some("requirement") {
                        p.item.r#type = "requirement".into();
                    }
                }
            }
            Err(e) => eprintln!("AI 判定同步条目类型失败，按工作事项处理：{e}"),
        }
    }

    // 4. 没有变化即算同步完成；计划存内存等待确认
    let at = if plan.is_empty() {
        let conn = lock()?;
        let at: String = conn.query_row(&format!("SELECT {NOW}"), [], |x| x.get(0)).map_err(|e| e.to_string())?;
        db::set_setting(&conn, db::KEY_SYNC_LAST_AT, &at)?;
        at
    } else {
        String::new()
    };
    let id = format!("pv{}", PREVIEW_SEQ.fetch_add(1, Ordering::Relaxed) + 1);
    let view = SyncPreview {
        preview_id: id.clone(),
        items: plan.iter().map(|p| p.item.clone()).collect(),
        errors: errors.clone(),
        writeback_ok: pending.len() - failed,
        writeback_failed: failed,
        at,
    };
    let writeback_ok = view.writeback_ok;
    *store.0.lock().map_err(|e| e.to_string())? = Some(Plan { id, items: plan, errors, writeback_ok });
    Ok(view)
}

/// 确认同步：只写入勾选的条目，一个事务；预览后本地改过的条目跳过（计入 skipped）。
/// preview_id 不是最近一次预览（或已确认过）→ 报错，什么都不写
pub fn apply_plan(db: &Db, store: &PendingPlan, preview_id: &str, selected: &[i64]) -> Result<SyncResult, String> {
    let _busy = Busy::acquire()?;
    let plan = {
        let mut g = store.0.lock().map_err(|e| e.to_string())?;
        match g.take() {
            Some(p) if p.id == preview_id => p,
            other => {
                *g = other;
                return Err(STALE.into());
            }
        }
    };
    let mut r = SyncResult { errors: plan.errors, writeback_ok: plan.writeback_ok, ..Default::default() };
    let conn = db.lock().map_err(|e| e.to_string())?;
    let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
    for p in plan.items.iter().filter(|p| selected.contains(&p.item.id)) {
        if !apply_item(&conn, p, &mut r)? {
            r.skipped += 1;
        }
    }
    r.at = conn.query_row(&format!("SELECT {NOW}"), [], |x| x.get(0)).map_err(|e| e.to_string())?;
    db::set_setting(&conn, db::KEY_SYNC_LAST_AT, &r.at)?;
    tx.commit().map_err(|e| e.to_string())?;
    Ok(r)
}

// ---------------------------------------------------------------- Commands

#[tauri::command]
pub async fn sync_preview(db: State<'_, Db>, store: State<'_, PendingPlan>, source: Option<String>) -> Result<SyncPreview, String> {
    if let Some(s) = source.as_deref().filter(|s| !["feishu", "zentao"].contains(s)) {
        return Err(format!("未知来源：{s}"));
    }
    let (remotes, errs) = Remotes::load(&*db.lock().map_err(|e| e.to_string())?)?;
    if !remotes.any() && errs.is_empty() {
        return Err("还没有启用飞书或禅道同步，请先在“设置”中配置".into());
    }
    preview(&db, &store, &remotes, errs, source.as_deref()).await
}

#[tauri::command]
pub fn sync_apply(db: State<'_, Db>, store: State<'_, PendingPlan>, preview_id: String, selected_ids: Vec<i64>) -> Result<SyncResult, String> {
    apply_plan(&db, &store, &preview_id, &selected_ids)
}

#[tauri::command]
pub async fn feishu_test_connection(db: State<'_, Db>) -> Result<String, String> {
    let cfg = feishu_config(&*db.lock().map_err(|e| e.to_string())?, false)?.ok_or("飞书未配置")?;
    feishu::Client::new(&cfg)?.test().await
}

#[tauri::command]
pub async fn zentao_test_connection(db: State<'_, Db>) -> Result<String, String> {
    let cfg = zentao_config(&*db.lock().map_err(|e| e.to_string())?, false)?.ok_or("禅道未配置")?;
    let (account, name) = zentao::Client::new(&cfg)?.me().await?;
    Ok(if name.is_empty() { format!("已连接：{account}") } else { format!("已连接：{account}（{name}）") })
}

/// 用已保存的服务器/账号/密码登录并取项目列表（设置里“从禅道获取项目”）
#[tauri::command]
pub async fn zentao_list_projects(db: State<'_, Db>, include_closed: Option<bool>) -> Result<Vec<zentao::ProjectInfo>, String> {
    let cfg = zentao_config(&*db.lock().map_err(|e| e.to_string())?, false)?.ok_or("禅道未配置")?;
    zentao::Client::new(&cfg)?.list_projects(include_closed.unwrap_or(false)).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::FeishuTable;
    use crate::mock::{dead_url, serve, Req, Server};
    use serde_json::{json, Value};
    use std::sync::{Arc, Mutex as StdMutex};

    /// 同步有全局“同一时刻只跑一个”锁，这些测试串行执行
    fn serial() -> std::sync::MutexGuard<'static, ()> {
        test_serial()
    }

    fn run<T>(f: impl std::future::Future<Output = T>) -> T {
        tauri::async_runtime::block_on(f)
    }

    fn new_db() -> Db {
        let c = Connection::open_in_memory().unwrap();
        db::init(&c).unwrap();
        std::sync::Mutex::new(c)
    }

    /// 预览 → 全部勾选确认（= 原先一次同步的效果）
    async fn run_sync(db: &Db, remotes: &Remotes, errs: Vec<String>, only: Option<&str>) -> Result<SyncResult, String> {
        let store = PendingPlan::default();
        let pv = preview(db, &store, remotes, errs, only).await?;
        let ids: Vec<i64> = pv.items.iter().map(|i| i.id).collect();
        apply_plan(db, &store, &pv.preview_id, &ids)
    }

    fn memos(db: &Db) -> Vec<Memo> {
        db::list_memos(&db.lock().unwrap(), &serde_json::from_str(r#"{"page_size":0}"#).unwrap()).unwrap().list
    }

    fn find(db: &Db, ty: &str, id: &str) -> Option<Memo> {
        memos(db).into_iter().find(|m| m.external_type.as_deref() == Some(ty) && m.external_id.as_deref() == Some(id))
    }

    fn by_ext(db: &Db, ty: &str, id: &str) -> Memo {
        find(db, ty, id).unwrap_or_else(|| panic!("没有 {ty} {id}"))
    }

    fn page_of(path: &str) -> usize {
        path.split(['?', '&']).find_map(|kv| kv.strip_prefix("page=")).and_then(|p| p.parse().ok()).unwrap_or(1)
    }

    // ---------------------------------------------------------------- 禅道 mock

    /// 可变的禅道数据；finish 工时 ≤ 0 时拒绝（模拟 Q10）；down = 写接口返回 500
    fn zentao_server(state: Arc<StdMutex<Value>>) -> Server {
        serve(move |r: &Req| {
            let s = state.lock().unwrap();
            let path = r.path.split('?').next().unwrap().trim_start_matches("/api.php/v1").to_string();
            if path == "/tokens" {
                return if r.body == json!({"account": "demo", "password": "pw"}) {
                    (201, json!({"token": "tk1"}))
                } else {
                    (400, json!({"error": "登录失败"}))
                };
            }
            if !r.headers.contains("token: tk1") {
                return (401, json!({"error": "Unauthorized"}));
            }
            let list = |key: &str, all: &Value, per: usize| {
                let arr = all.as_array().cloned().unwrap_or_default();
                let p = page_of(&r.path);
                let page: Vec<Value> = arr.iter().skip((p - 1) * per).take(per).cloned().collect();
                (200, json!({"page": p, "total": arr.len(), "limit": per, key: page}))
            };
            let seg = |p: &str| p.split('/').nth(2).unwrap().to_string();
            match (r.method.as_str(), path.as_str()) {
                ("GET", "/user") => (200, json!({"profile": {"account": "demo", "realname": "赵六"}})),
                ("GET", "/projects") => list("projects", &s["projects"], 100),
                // 与实测一致：只返回 project 为该项目的 Bug；leak = true 时模拟服务端混入其他项目/无项目的 Bug
                ("GET", p) if p.starts_with("/projects/") && p.ends_with("/bugs") => {
                    let pid = seg(p);
                    let all: Vec<Value> = s["bugs"].as_array().unwrap().iter().filter(|b| s["leak"] == true || b["project"].to_string() == pid).cloned().collect();
                    list("bugs", &json!(all), 100)
                }
                ("GET", p) if p.starts_with("/projects/") => list("executions", &s["executions"][seg(p)], 100),
                // 任务每页只给 2 条（服务端页大小），靠 total 翻页
                ("GET", p) if p.starts_with("/executions/") => list("tasks", &s["tasks"][seg(p)], 2),
                ("POST", p) if s["down"] == true && (p.ends_with("/finish") || p.ends_with("/resolve")) => {
                    (500, json!({"error": "服务器内部错误"}))
                }
                // get500 = ["101", …]：单查这些任务时返回 500
                ("GET", p) if p.starts_with("/tasks/") && s["get500"].as_array().is_some_and(|a| a.contains(&json!(seg(p)))) => {
                    (500, json!({"error": "服务器内部错误"}))
                }
                ("GET", p) if p.starts_with("/tasks/") => match task_of(&s, &seg(p)) {
                    Some(t) => (200, t),
                    None => (404, json!({"error": "任务不存在"})),
                },
                ("GET", p) if p.starts_with("/bugs/") => match s["bugs"].as_array().unwrap().iter().find(|b| b["id"].to_string() == seg(p)) {
                    Some(b) => (200, b.clone()),
                    None => (404, json!({"error": "Bug 不存在"})),
                },
                ("POST", p) if p.ends_with("/finish") => {
                    // 与真实禅道一致：未开始的任务（realStarted 为空 / 0000-00-00…）finish 必须带非空 realStarted
                    let started = |v: &Value| v.as_str().is_some_and(|x| !x.is_empty() && !x.starts_with("0000"));
                    let never = task_of(&s, &seg(p)).is_some_and(|t| !started(&t["realStarted"]));
                    let (fin, st) = (r.body["finishedDate"].as_str().unwrap_or(""), r.body["realStarted"].as_str().unwrap_or(""));
                    if never && !started(&r.body["realStarted"]) {
                        (400, json!({"error": ["实际开始不能为空"]}))
                    } else if fin < st {
                        // 与真实禅道一致：按字符串比较（"2026-12-15 18:12:00" < "2026-12-15T10:08:12Z"）
                        (400, json!({"error": ["实际完成不能小于实际开始"]}))
                    } else if r.body["currentConsumed"].as_f64().unwrap_or(0.0) <= 0.0 {
                        (400, json!({"error": "『本次消耗』应当大于『0』。"}))
                    } else {
                        (200, json!({"id": 1, "status": "done"}))
                    }
                }
                ("POST", p) if p.ends_with("/resolve") => (200, json!({"id": 1, "status": "resolved"})),
                _ => (404, json!({"error": format!("no route {path}")})),
            }
        })
    }

    fn task_of(s: &Value, id: &str) -> Option<Value> {
        s["tasks"].as_object()?.values().flat_map(|a| a.as_array().cloned().unwrap_or_default()).find(|t| t["id"].to_string() == id)
    }

    fn zentao_data() -> Value {
        json!({
            "projects": [
                {"id": 1, "name": "演示项目甲", "status": "doing"},
                {"id": 2, "name": "旧项目", "status": "closed"},
                {"id": 4, "name": "未选项目", "status": "doing"}
            ],
            "executions": {
                "1": [{"id": 11, "name": "迭代1", "status": "doing"}, {"id": 12, "name": "已关迭代", "status": "closed"}],
                "2": [{"id": 21, "name": "不该访问", "status": "doing"}],
                "4": [{"id": 41, "name": "未选项目的迭代", "status": "doing"}]
            },
            "tasks": {
                "11": [
                    {"id": 101, "name": "任务A", "assignedTo": "demo", "status": "doing", "deadline": "2026-12-20", "desc": "<p>做&nbsp;A</p>", "realStarted": "2026-12-10T01:00:00Z"},
                    {"id": 102, "name": "别人的", "assignedTo": "lisi", "status": "wait", "deadline": null, "desc": ""},
                    {"id": 103, "name": "已取消的", "assignedTo": {"account": "demo", "realname": "赵六"}, "status": "cancel", "deadline": "", "desc": ""},
                    {"id": 104, "name": "任务D", "assignedTo": {"account": "demo"}, "status": "wait", "deadline": "0000-00-00", "desc": "", "realStarted": "0000-00-00 00:00:00"}
                ],
                "12": [{"id": 120, "name": "已关执行里的", "assignedTo": "demo", "status": "wait"}],
                "21": [{"id": 210, "name": "已关项目里的", "assignedTo": "demo", "status": "wait"}],
                "41": [{"id": 410, "name": "未选项目里的", "assignedTo": "demo", "status": "wait"}]
            },
            // 实测 Bug 的 project 为整数项目 id（0 = 无项目），assignedTo 为账号字符串（产品 Bug 列表中为对象，两种都兼容）
            "bugs": [
                {"id": 201, "title": "登录报错", "status": {"code": "active", "name": "激活"}, "assignedTo": {"account": "demo"}, "project": 1, "steps": "<p>步骤</p><p>结果</p>", "deadline": null},
                {"id": 202, "title": "已解决的", "status": "resolved", "assignedTo": "demo", "project": 1, "steps": ""},
                {"id": 203, "title": "别人的 Bug", "status": "active", "assignedTo": "lisi", "project": 1, "steps": ""},
                {"id": 204, "title": "无项目 Bug", "status": "active", "assignedTo": "demo", "project": 0, "steps": ""},
                {"id": 205, "title": "其他项目 Bug", "status": "active", "assignedTo": "demo", "project": 4, "steps": ""},
                {"id": 206, "title": "第二个 Bug", "status": "active", "assignedTo": "demo", "project": 1, "steps": ""}
            ],
            "leak": false,
            "down": false
        })
    }

    fn zt_cfg(base: &str, projects: &[(i64, &str)]) -> ZentaoCfg {
        let projects = projects.iter().map(|(id, name)| db::ZentaoProject { id: *id, name: name.to_string() }).collect();
        ZentaoCfg { url: base.into(), account: "demo".into(), password: "pw".into(), projects }
    }

    /// 选中项目 1「演示项目甲」与 3「新项目X」（3 起初在禅道上还没有内容，见 four_groups）
    fn zt_remotes(base: &str) -> Remotes {
        Remotes { zentao: Some(zt_cfg(base, &[(1, "演示项目甲"), (3, "新项目X")])), ..Default::default() }
    }

    #[test]
    fn zentao_pull_traverses_filters_and_upserts() {
        let _s = serial();
        let state = Arc::new(StdMutex::new(zentao_data()));
        let srv = zentao_server(state.clone());
        let db = new_db();
        let remotes = zt_remotes(&srv.base);

        let r = run(run_sync(&db, &remotes, vec![], None)).unwrap();
        assert!(r.errors.is_empty(), "{:?}", r.errors);
        assert_eq!((r.created, r.updated, r.completed, r.removed), (4, 0, 0, 0));
        // 登录一次，之后都带 Token 头
        let reqs = srv.reqs();
        assert_eq!((reqs[0].method.as_str(), reqs[0].path.as_str()), ("POST", "/api.php/v1/tokens"));
        assert_eq!(srv.count("POST", "/api.php/v1/tokens"), 1);
        assert!(reqs[1..].iter().all(|q| q.headers.contains("token: tk1")));
        // 只遍历所选项目（不取项目/产品列表）；跳过已关闭的执行；任务按 total 翻到第 2 页
        assert_eq!(srv.count("GET", "/api.php/v1/projects/2/"), 0, "未选项目不遍历");
        assert_eq!(srv.count("GET", "/api.php/v1/projects/4/"), 0, "未选项目不遍历");
        assert_eq!(srv.count("GET", "/api.php/v1/projects?"), 0);
        assert_eq!(srv.count("GET", "/api.php/v1/products"), 0, "Bug 按项目取，不遍历产品");
        assert!(reqs.iter().any(|q| q.path == "/api.php/v1/projects/1/bugs?page=1&limit=100"));
        assert_eq!(srv.count("GET", "/api.php/v1/executions/12/"), 0, "已关闭执行不遍历");
        assert!(reqs.iter().any(|q| q.path == "/api.php/v1/executions/11/tasks?page=2&limit=100"));
        assert_eq!(srv.count("GET", "/api.php/v1/executions/11/tasks"), 2);

        let a = by_ext(&db, "task", "101");
        assert_eq!((a.title.as_str(), a.content.as_str(), a.due_date.as_deref()), ("任务A", "做 A", Some("2026-12-20")));
        assert_eq!(
            (a.source.as_str(), a.r#type.as_str(), a.status.as_str(), a.priority.as_str(), a.source_channel.as_str()),
            ("zentao", "task", "todo", "medium", "禅道")
        );
        assert_eq!((a.project_name.as_deref(), a.project_remote), (Some("演示项目甲"), true));
        assert!(a.external_url.as_deref().unwrap().ends_with("/index.php?m=task&f=view&taskID=101"));
        assert!(a.synced_at.is_some());
        assert!(by_ext(&db, "task", "104").due_date.is_none(), "0000-00-00 视为无截止");
        assert!(find(&db, "task", "102").is_none(), "assignedTo 不是我");
        assert!(find(&db, "task", "103").is_none(), "已取消的任务不拉取");
        assert!(find(&db, "task", "120").is_none() && find(&db, "task", "210").is_none() && find(&db, "task", "410").is_none());
        let bug = by_ext(&db, "bug", "201");
        assert_eq!((bug.content.as_str(), bug.project_name.as_deref()), ("步骤\n结果", Some("演示项目甲")));
        assert_eq!(by_ext(&db, "bug", "206").project_name.as_deref(), Some("演示项目甲"));
        assert!(find(&db, "bug", "204").is_none(), "无项目的 Bug 不同步");
        assert!(find(&db, "bug", "205").is_none(), "其他项目的 Bug 不同步");
        assert!(find(&db, "bug", "202").is_none(), "已解决且本地没有 → 不新建");
        assert!(find(&db, "bug", "203").is_none());
        let projects: Vec<String> = db::list_dict(&db.lock().unwrap(), "project", true).unwrap().into_iter().map(|p| p.name).collect();
        assert_eq!(projects, ["演示项目甲"], "项目自动加入清单");

        // 再同步一次：不重复、无变化
        let r = run(run_sync(&db, &remotes, vec![], None)).unwrap();
        assert_eq!((r.created, r.updated, r.completed, r.removed), (0, 0, 0, 0));
        assert_eq!(memos(&db).len(), 4);
        assert_eq!(srv.count("POST", "/api.php/v1/tokens"), 1, "token 只存内存并复用");

        // 本地改的优先级/标签不被覆盖；远端改标题与截止 → 本地更新；远端关闭（assignedTo 变为 closed）→ 本地完成；改派他人 → 来源已移除
        db.lock().unwrap().execute("UPDATE memo SET priority = 'high', tags = '本地' WHERE external_id = '101'", []).unwrap();
        {
            let mut s = state.lock().unwrap();
            s["tasks"]["11"][0]["name"] = json!("任务A（改名）");
            s["tasks"]["11"][0]["deadline"] = json!("2026-12-25");
            s["tasks"]["11"][3]["status"] = json!("closed");
            s["tasks"]["11"][3]["assignedTo"] = json!("closed");
            s["bugs"][0]["assignedTo"] = json!({"account": "lisi"});
        }
        let r = run(run_sync(&db, &remotes, vec![], None)).unwrap();
        assert_eq!((r.created, r.updated, r.completed, r.removed), (0, 1, 1, 1), "{r:?}");
        let a = by_ext(&db, "task", "101");
        assert_eq!(
            (a.title.as_str(), a.due_date.as_deref(), a.priority.as_str(), a.tags.as_str()),
            ("任务A（改名）", Some("2026-12-25"), "high", "本地")
        );
        let d = by_ext(&db, "task", "104");
        assert_eq!((d.status.as_str(), d.sync_error.as_str(), d.pending_writeback.as_deref()), ("done", "", None));
        assert!(d.completed_at.is_some());
        let b = by_ext(&db, "bug", "201");
        assert_eq!((b.sync_error.as_str(), b.status.as_str()), (REMOVED, "todo"), "状态不动");
        // 重新指派回我 → ⚠ 清除；从结果集消失（如被删除）→ 来源已移除，条目保留
        {
            let mut s = state.lock().unwrap();
            s["bugs"][0]["assignedTo"] = json!("demo");
            s["bugs"].as_array_mut().unwrap().remove(5);
        }
        let r = run(run_sync(&db, &remotes, vec![], None)).unwrap();
        assert_eq!(r.removed, 1);
        assert_eq!(by_ext(&db, "bug", "201").sync_error, "");
        assert_eq!(by_ext(&db, "bug", "206").sync_error, REMOVED);
        assert_eq!(memos(&db).len(), 4);
        // 禅道连不上：报错，但不标“来源已移除”
        let r = run(run_sync(&db, &zt_remotes(&dead_url()), vec![], None)).unwrap();
        assert!(r.errors[0].starts_with("禅道：") && r.errors[0].contains("无法连接"), "{:?}", r.errors);
        assert_eq!(r.removed, 0);
        assert_eq!(by_ext(&db, "task", "101").sync_error, "");
    }

    #[test]
    fn sync_keeps_sort_key_and_archived_at() {
        let _s = serial();
        let state = Arc::new(StdMutex::new(zentao_data()));
        let srv = zentao_server(state.clone());
        let db = new_db();
        let remotes = zt_remotes(&srv.base);
        let local = db::create_memo(&db.lock().unwrap(), &serde_json::from_str(r#"{"title":"本地"}"#).unwrap()).unwrap();
        run(run_sync(&db, &remotes, vec![], None)).unwrap();
        // 新进来的远端条目排在顶部（比已有最小值更小）
        let a = by_ext(&db, "task", "101");
        assert!(a.sort_key.unwrap() < local.sort_key.unwrap(), "{:?} {:?}", a.sort_key, local.sort_key);
        // 104 已完成并归档、101 手动排过序；远端改名 / 关闭后再同步，sort_key 与 archived_at 都不变，状态不被重新激活
        let d = by_ext(&db, "task", "104");
        {
            let c = db.lock().unwrap();
            db::set_memo_status(&c, d.id, "done").unwrap();
            c.execute("UPDATE memo SET pending_writeback = NULL WHERE id = ?1", [d.id]).unwrap();
            db::archive_memo(&c, d.id, true).unwrap();
            c.execute("UPDATE memo SET sort_key = 42.5 WHERE id = ?1", [a.id]).unwrap();
        }
        let archived = db::get_memo(&db.lock().unwrap(), d.id).unwrap().archived_at;
        {
            let mut s = state.lock().unwrap();
            s["tasks"]["11"][0]["name"] = json!("任务A（改名）");
            s["tasks"]["11"][3]["name"] = json!("任务D（改名）");
            s["tasks"]["11"][3]["status"] = json!("closed");
        }
        let r = run(run_sync(&db, &remotes, vec![], None)).unwrap();
        assert!(r.errors.is_empty(), "{:?}", r.errors);
        let c = db.lock().unwrap();
        let a2 = db::get_memo(&c, a.id).unwrap();
        assert_eq!((a2.title.as_str(), a2.sort_key), ("任务A（改名）", Some(42.5)));
        let d2 = db::get_memo(&c, d.id).unwrap();
        assert_eq!((d2.title.as_str(), d2.status.as_str()), ("任务D（改名）", "done"));
        assert!(d2.archived_at.is_some() && d2.archived_at == archived, "归档时间不变");
        assert_eq!(d2.sort_key, d.sort_key);
    }

    #[test]
    fn zentao_bugs_filtered_by_own_project() {
        let _s = serial();
        let state = Arc::new(StdMutex::new(zentao_data()));
        state.lock().unwrap()["leak"] = json!(true); // 服务端混入无项目 / 其他项目的 Bug
        let srv = zentao_server(state.clone());
        let db = new_db();
        let remotes = Remotes { zentao: Some(zt_cfg(&srv.base, &[(1, "演示项目甲")])), ..Default::default() };
        let r = run(run_sync(&db, &remotes, vec![], None)).unwrap();
        assert!(r.errors.is_empty(), "{:?}", r.errors);
        let mut bugs: Vec<String> = memos(&db).into_iter().filter(|m| m.external_type.as_deref() == Some("bug")).filter_map(|m| m.external_id).collect();
        bugs.sort();
        assert_eq!(bugs, ["201", "206"], "只要所选项目的 Bug：204（无项目）、205（其他项目）不同步");
        assert_eq!(srv.count("GET", "/api.php/v1/projects/1/bugs"), 1);
        assert_eq!(srv.count("GET", "/api.php/v1/projects/4/"), 0, "未选项目不遍历");
        assert!(find(&db, "task", "410").is_none());
    }

    #[test]
    fn zentao_empty_selection_pulls_nothing_with_hint() {
        let _s = serial();
        let state = Arc::new(StdMutex::new(zentao_data()));
        let srv = zentao_server(state.clone());
        let db = new_db();
        run(run_sync(&db, &zt_remotes(&srv.base), vec![], None)).unwrap();
        let before = memos(&db).len();
        let n = srv.reqs().len();
        let empty = Remotes { zentao: Some(zt_cfg(&srv.base, &[])), ..Default::default() };
        let pv = run(preview(&db, &PendingPlan::default(), &empty, vec![], None)).unwrap();
        assert_eq!(pv.errors, [format!("禅道：{ZT_NO_PROJECT}")]);
        assert!(pv.items.is_empty(), "什么都不拉取，也不标来源已移除");
        assert_eq!(srv.reqs().len(), n, "不发任何请求");
        assert_eq!(memos(&db).len(), before);
        assert!(memos(&db).iter().all(|m| m.sync_error.is_empty()));
        // 只同步飞书时不提示禅道
        let pv = run(preview(&db, &PendingPlan::default(), &empty, vec![], Some("feishu"))).unwrap();
        assert!(pv.errors.is_empty(), "{:?}", pv.errors);
    }

    #[test]
    fn zentao_unchecked_project_left_untouched_but_writes_back() {
        let _s = serial();
        let state = Arc::new(StdMutex::new(zentao_data()));
        let srv = zentao_server(state.clone());
        let db = new_db();
        let both = Remotes { zentao: Some(zt_cfg(&srv.base, &[(1, "演示项目甲"), (4, "未选项目")])), ..Default::default() };
        run(run_sync(&db, &both, vec![], None)).unwrap();
        let t410 = by_ext(&db, "task", "410");
        assert_eq!(t410.project_name.as_deref(), Some("未选项目"));
        assert_eq!(by_ext(&db, "bug", "205").project_name.as_deref(), Some("未选项目"));
        // 取消勾选项目 4；之后远端改名、改派他人，本地都不动
        {
            let mut s = state.lock().unwrap();
            s["tasks"]["41"][0]["name"] = json!("远端改名");
            s["bugs"][4]["assignedTo"] = json!("lisi");
        }
        let only1 = Remotes { zentao: Some(zt_cfg(&srv.base, &[(1, "演示项目甲")])), ..Default::default() };
        let pv = run(preview(&db, &PendingPlan::default(), &only1, vec![], None)).unwrap();
        assert!(pv.errors.is_empty(), "{:?}", pv.errors);
        assert!(pv.items.iter().all(|i| !["410", "205"].contains(&i.external_id.as_str())), "不进预览：{:?}", kinds(&pv));
        assert!(pv.items.is_empty(), "{:?}", kinds(&pv));
        let r = run(run_sync(&db, &only1, vec![], None)).unwrap();
        assert_eq!((r.created, r.updated, r.completed, r.removed), (0, 0, 0, 0));
        let m = by_ext(&db, "task", "410");
        assert_eq!((m.title.as_str(), m.sync_error.as_str(), m.status.as_str()), ("未选项目里的", "", "todo"), "不更新、不标来源已移除");
        assert_eq!(by_ext(&db, "bug", "205").sync_error, "");
        // 本地完成仍回写禅道
        let b205 = by_ext(&db, "bug", "205").id;
        {
            let c = db.lock().unwrap();
            db::set_memo_status(&c, t410.id, "done").unwrap();
            set_consumed(&c, t410.id, 1.0).unwrap();
            db::set_memo_status(&c, b205, "done").unwrap();
        }
        run(flush(&db, &only1, t410.id)).unwrap();
        run(flush(&db, &only1, b205)).unwrap();
        assert_eq!(srv.count("POST", "/api.php/v1/tasks/410/finish"), 1);
        assert_eq!(srv.count("POST", "/api.php/v1/bugs/205/resolve"), 1);
        let m = by_ext(&db, "task", "410");
        assert_eq!((m.status.as_str(), m.pending_writeback, m.sync_error.as_str()), ("done", None, ""));
    }

    /// 首次同步后（本地有 101、104、201、206），把任务移进已关闭的执行 12（拉取会跳过）
    fn move_to_closed_execution(s: &mut Value, idx: usize) -> &mut Value {
        let t = s["tasks"]["11"].as_array_mut().unwrap().remove(idx);
        let arr = s["tasks"]["12"].as_array_mut().unwrap();
        arr.push(t);
        arr.last_mut().unwrap()
    }

    #[test]
    fn zentao_missing_items_looked_up_individually() {
        let _s = serial();
        let state = Arc::new(StdMutex::new(zentao_data()));
        let srv = zentao_server(state.clone());
        let db = new_db();
        let remotes = zt_remotes(&srv.base);
        run(run_sync(&db, &remotes, vec![], None)).unwrap();
        {
            let mut s = state.lock().unwrap();
            // 104 改派他人（未完成）后所在执行关闭；101 完成（顺带改名）后所在执行关闭
            let t = move_to_closed_execution(&mut s, 3);
            t["assignedTo"] = json!("lisi");
            t["status"] = json!("doing");
            let t = move_to_closed_execution(&mut s, 0);
            t["status"] = json!("done");
            t["assignedTo"] = json!("closed");
            t["name"] = json!("任务A（已完成）");
            // 206 已解决且不再出现在项目 Bug 列表中；201 被删除（单查 404）
            s["bugs"][5]["status"] = json!("resolved");
            s["bugs"][5]["project"] = json!(0);
            s["bugs"].as_array_mut().unwrap().remove(0);
        }
        let before = dump(&db);
        let store = PendingPlan::default();
        let pv = run(preview(&db, &store, &remotes, vec![], None)).unwrap();
        assert!(pv.errors.is_empty(), "{:?}", pv.errors);
        assert_eq!(kinds(&pv), ["101:complete", "104:remove", "201:remove", "206:complete"]);
        assert_eq!(dump(&db), before, "预览不写库");
        for p in ["/api.php/v1/tasks/101", "/api.php/v1/tasks/104", "/api.php/v1/bugs/201", "/api.php/v1/bugs/206"] {
            assert_eq!(srv.count("GET", p), 1, "{p}");
        }
        let ids: Vec<i64> = pv.items.iter().map(|i| i.id).collect();
        let r = apply_plan(&db, &store, &pv.preview_id, &ids).unwrap();
        assert_eq!((r.completed, r.removed), (2, 2), "{r:?}");
        let a = by_ext(&db, "task", "101");
        assert_eq!((a.status.as_str(), a.title.as_str(), a.sync_error.as_str()), ("done", "任务A（已完成）", ""));
        assert!(a.completed_at.is_some());
        assert_eq!(by_ext(&db, "bug", "206").status, "done");
        assert_eq!(by_ext(&db, "bug", "206").project_name.as_deref(), Some("演示项目甲"), "单查无项目时保留本地项目");
        for (ty, id) in [("task", "104"), ("bug", "201")] {
            let m = by_ext(&db, ty, id);
            assert_eq!((m.status.as_str(), m.sync_error.as_str()), ("todo", REMOVED), "{ty} {id}");
        }
    }

    #[test]
    fn zentao_stale_removed_mark_rechecked_and_completed() {
        let _s = serial();
        let state = Arc::new(StdMutex::new(zentao_data()));
        let srv = zentao_server(state.clone());
        let db = new_db();
        let remotes = zt_remotes(&srv.base);
        run(run_sync(&db, &remotes, vec![], None)).unwrap();
        // 旧版本已把 101 误标为来源已移除
        db.lock().unwrap().execute("UPDATE memo SET sync_error = ?1 WHERE external_id = '101'", [REMOVED]).unwrap();
        move_to_closed_execution(&mut state.lock().unwrap(), 0)["status"] = json!("done");
        let r = run(run_sync(&db, &remotes, vec![], None)).unwrap();
        assert_eq!(r.completed, 1, "{r:?}");
        let a = by_ext(&db, "task", "101");
        assert_eq!((a.status.as_str(), a.sync_error.as_str()), ("done", ""));
    }

    #[test]
    fn zentao_lookup_error_leaves_item_untouched() {
        let _s = serial();
        let state = Arc::new(StdMutex::new(zentao_data()));
        let srv = zentao_server(state.clone());
        let db = new_db();
        let remotes = zt_remotes(&srv.base);
        run(run_sync(&db, &remotes, vec![], None)).unwrap();
        {
            let mut s = state.lock().unwrap();
            move_to_closed_execution(&mut s, 0)["status"] = json!("done");
            s["get500"] = json!(["101"]);
        }
        let pv = run(preview(&db, &PendingPlan::default(), &remotes, vec![], None)).unwrap();
        assert!(pv.items.is_empty(), "{:?}", kinds(&pv));
        assert!(pv.errors.len() == 1 && pv.errors[0].contains("核对") && pv.errors[0].contains("500"), "{:?}", pv.errors);
        let r = run(run_sync(&db, &remotes, vec![], None)).unwrap();
        assert_eq!((r.completed, r.removed), (0, 0));
        let a = by_ext(&db, "task", "101");
        assert_eq!((a.status.as_str(), a.sync_error.as_str()), ("todo", ""));
        assert_eq!(srv.count("GET", "/api.php/v1/tasks/101"), 2);
    }

    #[test]
    fn zentao_out_of_scope_items_not_looked_up() {
        let _s = serial();
        let state = Arc::new(StdMutex::new(zentao_data()));
        let srv = zentao_server(state.clone());
        let db = new_db();
        let both = Remotes { zentao: Some(zt_cfg(&srv.base, &[(1, "演示项目甲"), (4, "未选项目")])), ..Default::default() };
        run(run_sync(&db, &both, vec![], None)).unwrap();
        state.lock().unwrap()["tasks"]["41"][0]["status"] = json!("done");
        let only1 = Remotes { zentao: Some(zt_cfg(&srv.base, &[(1, "演示项目甲")])), ..Default::default() };
        let pv = run(preview(&db, &PendingPlan::default(), &only1, vec![], None)).unwrap();
        assert!(pv.items.is_empty(), "{:?}", kinds(&pv));
        assert_eq!(srv.count("GET", "/api.php/v1/tasks/"), 0, "范围外与列表中的条目都不单查");
        assert_eq!(srv.count("GET", "/api.php/v1/bugs/"), 0);
        assert_eq!(by_ext(&db, "task", "410").status, "todo");
    }

    #[test]
    fn zentao_lookup_cap() {
        let _s = serial();
        let state = Arc::new(StdMutex::new(zentao_data()));
        let srv = zentao_server(state.clone());
        let db = new_db();
        let remotes = zt_remotes(&srv.base);
        run(run_sync(&db, &remotes, vec![], None)).unwrap();
        {
            let c = db.lock().unwrap();
            let pid = db::project_ref(&c, "演示项目甲").unwrap();
            for i in 0..(LOOKUP_CAP + 1) {
                c.execute(
                    "INSERT INTO memo (title, type, status, priority, project_id, source, external_type, external_id) VALUES ('x', 'task', 'todo', 'medium', ?1, 'zentao', 'task', ?2)",
                    params![pid, (9001 + i).to_string()],
                )
                .unwrap();
            }
        }
        let pv = run(preview(&db, &PendingPlan::default(), &remotes, vec![], None)).unwrap();
        assert_eq!(srv.count("GET", "/api.php/v1/tasks/90"), LOOKUP_CAP);
        assert_eq!(pv.items.len(), LOOKUP_CAP, "单查 404 → 来源已移除；超出上限的不动");
        assert!(pv.items.iter().all(|i| i.kind == "remove"));
        let last = (9001 + LOOKUP_CAP).to_string();
        assert!(pv.items.iter().all(|i| i.external_id != last));
        assert!(pv.errors.len() == 1 && pv.errors[0].contains(&LOOKUP_CAP.to_string()), "{:?}", pv.errors);
    }

    #[test]
    fn zentao_list_projects_shape() {
        let _s = serial();
        let srv = zentao_server(Arc::new(StdMutex::new(zentao_data())));
        let c = zentao::Client::new(&zt_cfg(&srv.base, &[])).unwrap();
        let open = run(c.list_projects(false)).unwrap();
        assert_eq!(
            serde_json::to_value(&open).unwrap(),
            json!([{"id": 1, "name": "演示项目甲", "status": "doing"}, {"id": 4, "name": "未选项目", "status": "doing"}])
        );
        let all = run(c.list_projects(true)).unwrap();
        let ids: Vec<(i64, &str)> = all.iter().map(|p| (p.id, p.status.as_str())).collect();
        assert_eq!(ids, [(1, "doing"), (2, "closed"), (4, "doing")], "含已关闭");
        assert!(srv.reqs().iter().any(|q| q.path == "/api.php/v1/projects?page=1&limit=100"));
    }

    #[test]
    fn zentao_token_refresh_and_test_connection() {
        let _s = serial();
        let srv = zentao_server(Arc::new(StdMutex::new(zentao_data())));
        let cfg = zt_cfg(&srv.base, &[]);
        let c = zentao::Client::new(&cfg).unwrap();
        assert_eq!(run(c.me()).unwrap(), ("demo".into(), "赵六".into()));
        // 缓存的 token 失效 → 401 → 重新登录一次再试
        zentao::set_cached_token(&cfg, "stale");
        assert_eq!(run(c.me()).unwrap().0, "demo");
        assert_eq!(srv.count("POST", "/api.php/v1/tokens"), 2);
        let bad = ZentaoCfg { account: "tx2".into(), password: "wrong".into(), ..zt_cfg(&srv.base, &[]) };
        let err = run(zentao::Client::new(&bad).unwrap().me()).unwrap_err();
        assert!(err.contains("禅道登录失败"), "{err}");
    }

    #[test]
    fn zentao_finish_sends_real_started() {
        let _s = serial();
        let srv = zentao_server(Arc::new(StdMutex::new(zentao_data())));
        let db = new_db();
        let remotes = zt_remotes(&srv.base);
        run(run_sync(&db, &remotes, vec![], None)).unwrap();
        let done = |ty: &str, id: &str, h: f64| {
            let m = by_ext(&db, ty, id).id;
            let c = db.lock().unwrap();
            db::set_memo_status(&c, m, "done").unwrap();
            set_consumed(&c, m, h).unwrap();
            m
        };
        // 未开始的任务（realStarted = 0000-00-00…）：补 realStarted = 当前时间，不发总消耗 consumed
        let t104 = done("task", "104", 1.0);
        run(flush(&db, &remotes, t104)).unwrap();
        let fin = srv.reqs().into_iter().find(|q| q.path == "/api.php/v1/tasks/104/finish").unwrap();
        assert_eq!(fin.body["realStarted"], fin.body["finishedDate"]);
        assert_eq!(fin.body["realStarted"].as_str().unwrap().len(), 19, "YYYY-MM-DD HH:MM:SS");
        assert_eq!((fin.body["currentConsumed"].clone(), fin.body["left"].clone()), (json!(1.0), json!(0)));
        assert!(fin.body.get("consumed").is_none());
        // 已开始的任务：带回已有的 realStarted（禅道返回 UTC ISO，换算为本地 YYYY-MM-DD HH:MM:SS），不覆盖
        let t101 = done("task", "101", 2.0);
        run(flush(&db, &remotes, t101)).unwrap();
        let fin = srv.reqs().into_iter().find(|q| q.path == "/api.php/v1/tasks/101/finish").unwrap();
        let local: String =
            db.lock().unwrap().query_row("SELECT strftime('%Y-%m-%d %H:%M:%S', '2026-12-10 01:00:00', 'localtime')", [], |r| r.get(0)).unwrap();
        assert_eq!(fin.body["realStarted"], json!(local));
    }

    /// 复现 #5306：realStarted 为当天的 UTC ISO（含 T/Z），原样带回时禅道按字符串比较报「实际完成不能小于实际开始」
    #[test]
    fn zentao_finish_normalizes_iso_real_started_same_day() {
        let _s = serial();
        let state = Arc::new(StdMutex::new(zentao_data()));
        let srv = zentao_server(state.clone());
        let db = new_db();
        let remotes = zt_remotes(&srv.base);
        run(run_sync(&db, &remotes, vec![], None)).unwrap();
        // 本地当天 00:00:00Z：未换算时 "YYYY-MM-DD hh:mm:ss" < "YYYY-MM-DDT00:00:00Z" 恒成立
        let today: String = db.lock().unwrap().query_row("SELECT date('now', 'localtime')", [], |r| r.get(0)).unwrap();
        state.lock().unwrap()["tasks"]["11"][0]["realStarted"] = json!(format!("{today}T00:00:00Z"));
        let t101 = by_ext(&db, "task", "101").id;
        {
            let c = db.lock().unwrap();
            db::set_memo_status(&c, t101, "done").unwrap();
            set_consumed(&c, t101, 1.0).unwrap();
        }
        run(flush(&db, &remotes, t101)).unwrap();
        let fin = srv.reqs().into_iter().find(|q| q.path == "/api.php/v1/tasks/101/finish").unwrap();
        let (st, fd) = (fin.body["realStarted"].as_str().unwrap(), fin.body["finishedDate"].as_str().unwrap());
        assert!(st.len() == 19 && !st.contains('T') && st <= fd, "{st} / {fd}");
        assert_eq!(by_ext(&db, "task", "101").sync_error, "");
    }

    /// 复现 #5306：禅道中已完成（本地重新打开后再完成）→ 不再 finish / resolve，视为回写成功并清掉 ⚠
    #[test]
    fn zentao_writeback_skipped_when_already_done_remotely() {
        let _s = serial();
        let state = Arc::new(StdMutex::new(zentao_data()));
        let srv = zentao_server(state.clone());
        let db = new_db();
        let remotes = zt_remotes(&srv.base);
        run(run_sync(&db, &remotes, vec![], None)).unwrap();
        {
            let mut s = state.lock().unwrap();
            let t = &mut s["tasks"]["11"][0];
            t["status"] = json!("done");
            t["realStarted"] = json!("2026-12-15T10:08:12Z");
            t["finishedDate"] = json!("2026-12-15T10:08:12Z");
            s["bugs"][0]["status"] = json!({"code": "resolved", "name": "已解决"});
            s["bugs"][5]["status"] = json!("closed");
        }
        let ids: Vec<i64> = [("task", "101"), ("bug", "201"), ("bug", "206")].iter().map(|(t, i)| by_ext(&db, t, i).id).collect();
        for id in &ids {
            let c = db.lock().unwrap();
            db::set_memo_status(&c, *id, "done").unwrap();
            c.execute("UPDATE memo SET sync_error = '回写失败：禅道拒绝（400，实际完成不能小于实际开始）' WHERE id = ?1", [id]).unwrap();
        }
        for id in &ids {
            run(flush(&db, &remotes, *id)).unwrap();
            let m = db::get_memo(&db.lock().unwrap(), *id).unwrap();
            assert_eq!((m.status.as_str(), m.pending_writeback, m.sync_error.as_str()), ("done", None, ""), "⚠ 已清除");
        }
        assert_eq!(srv.count("POST", "/api.php/v1/tasks/101/finish"), 0);
        assert_eq!(srv.count("POST", "/api.php/v1/bugs/201/resolve"), 0);
        assert_eq!(srv.count("POST", "/api.php/v1/bugs/206/resolve"), 0);
    }

    #[test]
    fn zentao_finish_sends_custom_comment() {
        let _s = serial();
        let state = Arc::new(StdMutex::new(zentao_data()));
        let srv = zentao_server(state.clone());
        let db = new_db();
        let remotes = zt_remotes(&srv.base);
        run(run_sync(&db, &remotes, vec![], None)).unwrap();
        let task = by_ext(&db, "task", "101").id;
        {
            let c = db.lock().unwrap();
            db::set_memo_status(&c, task, "done").unwrap();
            set_finish(&c, task, 1.5, Some("  完成登录页改造：\n- 修复 \"记住我\"  ")).unwrap();
            let m = db::get_memo(&c, task).unwrap();
            assert_eq!(m.pending_writeback.as_deref(), Some(r#"{"comment":"完成登录页改造：\n- 修复 \"记住我\"","consumed":1.5}"#));
        }
        run(flush(&db, &remotes, task)).unwrap();
        let fin = srv.reqs().into_iter().find(|q| q.path == "/api.php/v1/tasks/101/finish").unwrap();
        assert_eq!(fin.body["currentConsumed"], 1.5);
        assert_eq!(fin.body["comment"], "完成登录页改造：\n- 修复 \"记住我\"");
        // 空说明 = 固定备注
        let c = db.lock().unwrap();
        let t2 = by_ext_conn(&c, "task", "104");
        db::set_memo_status(&c, t2, "done").unwrap();
        set_finish(&c, t2, 1.0, Some("   ")).unwrap();
        assert_eq!(db::get_memo(&c, t2).unwrap().pending_writeback.as_deref(), Some(r#"{"consumed":1.0}"#));
    }

    fn by_ext_conn(c: &Connection, ty: &str, id: &str) -> i64 {
        c.query_row("SELECT id FROM memo WHERE external_type = ?1 AND external_id = ?2", params![ty, id], |r| r.get(0)).unwrap()
    }

    #[test]
    fn zentao_writeback_task_hours_rejection_bug_and_retry() {
        let _s = serial();
        let state = Arc::new(StdMutex::new(zentao_data()));
        let srv = zentao_server(state.clone());
        let db = new_db();
        let remotes = zt_remotes(&srv.base);
        run(run_sync(&db, &remotes, vec![], None)).unwrap();
        let task = by_ext(&db, "task", "101").id;
        let bug = by_ext(&db, "bug", "201").id;

        // 任务：填 2.5 小时完成 → finish 带 currentConsumed
        {
            let c = db.lock().unwrap();
            db::set_memo_status(&c, task, "done").unwrap();
            set_consumed(&c, task, 2.5).unwrap();
        }
        run(flush(&db, &remotes, task)).unwrap();
        let fin = srv.reqs().into_iter().find(|q| q.path == "/api.php/v1/tasks/101/finish").unwrap();
        assert_eq!(fin.body["currentConsumed"], 2.5);
        assert_eq!(fin.body["comment"], "由 workMemo 标记完成");
        assert_eq!(fin.body["finishedDate"].as_str().unwrap().len(), 19, "YYYY-MM-DD HH:MM:SS");
        let m = by_ext(&db, "task", "101");
        assert_eq!((m.status.as_str(), m.pending_writeback.as_deref(), m.sync_error.as_str()), ("done", None, ""));

        // 任务：工时 0 被禅道拒绝 → 本地仍已完成、⚠ 提示补填；补填 1 小时重试成功
        let task2 = by_ext(&db, "task", "104").id;
        {
            let c = db.lock().unwrap();
            db::set_memo_status(&c, task2, "done").unwrap();
            set_consumed(&c, task2, 0.0).unwrap();
        }
        let err = run(flush(&db, &remotes, task2)).unwrap_err();
        assert!(err.starts_with(WB_REJECTED) && err.contains("本次消耗"), "{err}");
        let m = by_ext(&db, "task", "104");
        assert_eq!((m.status.as_str(), m.pending_writeback.as_deref()), ("done", Some(r#"{"consumed":0.0}"#)));
        assert!(m.sync_error.starts_with(WB_REJECTED));
        set_consumed(&db.lock().unwrap(), task2, 1.0).unwrap();
        run(flush(&db, &remotes, task2)).unwrap();
        let m = by_ext(&db, "task", "104");
        assert_eq!((m.pending_writeback, m.sync_error.as_str()), (None, ""));
        let last = srv.reqs().into_iter().filter(|q| q.path == "/api.php/v1/tasks/104/finish").last().unwrap();
        assert_eq!(last.body["currentConsumed"], 1.0);
        assert!(set_consumed(&db.lock().unwrap(), task2, -1.0).is_err());

        // Bug：服务端故障 → ⚠ + 待回写；断网同样保留；恢复后下次同步先重试并成功（resolve 为 fixed / trunk）
        state.lock().unwrap()["down"] = json!(true);
        db::set_memo_status(&db.lock().unwrap(), bug, "done").unwrap();
        let err = run(flush(&db, &remotes, bug)).unwrap_err();
        assert!(err.contains("500"), "{err}");
        let m = by_ext(&db, "bug", "201");
        assert_eq!((m.status.as_str(), m.pending_writeback.as_deref()), ("done", Some("{}")));
        assert!(m.sync_error.starts_with("回写失败：") && !m.sync_error.starts_with(WB_REJECTED));
        assert!(run(flush(&db, &zt_remotes(&dead_url()), bug)).unwrap_err().contains("无法连接禅道"));
        assert_eq!(by_ext(&db, "bug", "201").status, "done");
        state.lock().unwrap()["down"] = json!(false);
        let pv = run(preview(&db, &PendingPlan::default(), &remotes, vec![], None)).unwrap();
        assert!(pv.errors.is_empty(), "{:?}", pv.errors);
        assert_eq!((pv.writeback_ok, pv.writeback_failed), (1, 0), "点同步时先重试待回写并报告（不经确认）");
        assert!(pv.items.is_empty());
        let res = srv.reqs().into_iter().filter(|q| q.path == "/api.php/v1/bugs/201/resolve").last().unwrap();
        assert_eq!((res.body["resolution"].as_str(), res.body["resolvedBuild"].as_str()), (Some("fixed"), Some("trunk")));
        let m = by_ext(&db, "bug", "201");
        assert_eq!((m.status.as_str(), m.pending_writeback, m.sync_error.as_str()), ("done", None, ""), "重试成功，⚠ 消失");

        // 仍失败时同步结果带提示；未配置禅道时只记 ⚠，不影响本地
        state.lock().unwrap()["down"] = json!(true);
        let b2 = by_ext(&db, "bug", "206").id;
        db::set_memo_status(&db.lock().unwrap(), b2, "done").unwrap();
        let r = run(run_sync(&db, &remotes, vec![], None)).unwrap();
        assert!(r.errors.iter().any(|e| e.contains("1 条回写仍失败")), "{:?}", r.errors);
        assert_eq!(r.writeback_ok, 0);
        assert!(run(flush(&db, &Remotes::default(), b2)).unwrap_err().contains("禅道未启用"));
        // 本地重新打开 → 取消待回写
        let m = db::set_memo_status(&db.lock().unwrap(), b2, "todo").unwrap();
        assert_eq!((m.pending_writeback, m.sync_error.as_str()), (None, ""));
    }

    // ---------------------------------------------------------------- 飞书 mock

    const APP: &str = "BascnApp1";
    const TBL: &str = "tblTask1";
    const DUE_MS: i64 = 1_797_264_000_000; // 2026-12-14T16:00:00Z

    fn feishu_table() -> FeishuTable {
        FeishuTable {
            url: format!("https://x.feishu.cn/base/{APP}?table={TBL}"),
            app_token: APP.into(),
            table_id: TBL.into(),
            assignee_field: "负责人".into(),
            status_field: "状态".into(),
            done_value: "已完成".into(),
            title_field: "任务名".into(),
            content_field: "描述".into(),
            due_field: "截止日期".into(),
            project_field: "所属项目".into(),
        }
    }

    fn fs_remotes(base: &str) -> Remotes {
        Remotes {
            feishu: Some(FeishuCfg {
                app_id: "cli_test".into(),
                app_secret: "sec".into(),
                open_id: "ou_me".into(),
                tables: vec![feishu_table()],
                accounts_base: base.into(),
                open_base: base.into(),
            }),
            ..Default::default()
        }
    }

    fn record(id: &str, who: Value, title: Value, status: &str, project: Option<&str>) -> Value {
        let mut f = json!({"负责人": who, "任务名": title, "描述": [{"type": "text", "text": "销售提的"}], "截止日期": DUE_MS, "状态": status});
        if let Some(p) = project {
            f["所属项目"] = json!(p);
        }
        json!({"record_id": id, "fields": f, "record_url": format!("https://x.feishu.cn/record/{id}")})
    }

    /// 两页记录；legacy = 新 token 接口不可用；put_fail = 回写报错
    fn feishu_server(state: Arc<StdMutex<Value>>) -> Server {
        serve(move |r: &Req| {
            let s = state.lock().unwrap();
            let path = r.path.split('?').next().unwrap().to_string();
            let search = format!("/open-apis/bitable/v1/apps/{APP}/tables/{TBL}/records/search");
            let record = format!("/open-apis/bitable/v1/apps/{APP}/tables/{TBL}/records/");
            match (r.method.as_str(), path.as_str()) {
                ("POST", "/oauth/v3/token") if s["legacy"] == true => (400, json!({"error": "unsupported_grant_type"})),
                ("POST", "/oauth/v3/token") => (200, json!({"access_token": "t-new", "token_type": "Bearer", "expires_in": 7200})),
                ("POST", "/open-apis/auth/v3/tenant_access_token/internal") => {
                    (200, json!({"code": 0, "msg": "ok", "tenant_access_token": "t-old", "expire": 7200}))
                }
                _ if !(r.headers.contains("authorization: bearer t-new") || r.headers.contains("authorization: bearer t-old")) => {
                    (401, json!({"code": 99991663, "msg": "invalid token"}))
                }
                ("POST", p) if p == search => {
                    let second = r.path.contains("page_token=p%202");
                    let size = if r.path.contains("page_size=1&") || r.path.ends_with("page_size=1") { 1 } else { 500 };
                    let items: Vec<Value> = s[if second { "page2" } else { "page1" }].as_array().unwrap().iter().take(size).cloned().collect();
                    let more = !second && size > 1;
                    (200, json!({"code": 0, "msg": "success", "data": {"items": items, "has_more": more, "page_token": if more { "p 2" } else { "" }, "total": 4}}))
                }
                ("PUT", p) if p.starts_with(&record) => {
                    if s["put_fail"] == true {
                        (200, json!({"code": 1254291, "msg": "Write conflict"}))
                    } else {
                        (200, json!({"code": 0, "msg": "success", "data": {"record": {}}}))
                    }
                }
                _ => (404, json!({"code": 404, "msg": format!("no route {path}")})),
            }
        })
    }

    fn feishu_data() -> Value {
        json!({
            "page1": [
                record("rec1", json!([{"id": "ou_me", "name": "赵六"}, {"id": "ou_x", "name": "王小明"}]), json!([{"type": "text", "text": "导出报表加一列"}]), "进行中", Some("客户甲升级")),
                record("rec2", json!([{"id": "ou_me"}]), json!("已完成的记录"), "已完成", None),
            ],
            "page2": [
                record("rec3", json!([{"id": "ou_other"}]), json!("别人的"), "进行中", None),
                record("rec4", json!([{"id": "ou_me"}]), json!("无项目记录"), "待开始", None),
            ],
            "legacy": false, "put_fail": false
        })
    }

    fn rid(r: &str) -> String {
        format!("{APP}/{TBL}/{r}")
    }

    #[test]
    fn feishu_pull_filters_maps_fields_and_writes_back() {
        let _s = serial();
        let state = Arc::new(StdMutex::new(feishu_data()));
        let srv = feishu_server(state.clone());
        let db = new_db();
        let remotes = fs_remotes(&srv.base);
        let r = run(run_sync(&db, &remotes, vec![], None)).unwrap();
        assert!(r.errors.is_empty(), "{:?}", r.errors);
        assert_eq!((r.created, r.updated, r.completed, r.removed), (2, 0, 0, 0));

        let reqs = srv.reqs();
        assert_eq!((reqs[0].method.as_str(), reqs[0].path.as_str()), ("POST", "/oauth/v3/token"));
        assert_eq!(reqs[0].body, json!({"grant_type": "client_credentials", "client_id": "cli_test", "client_secret": "sec"}));
        let searches: Vec<&Req> = reqs.iter().filter(|q| q.path.contains("/records/search")).collect();
        assert_eq!(searches.len(), 2, "按 has_more / page_token 翻页");
        assert!(searches[0].path.ends_with("?page_size=500"));
        assert!(searches[1].path.ends_with("&page_token=p%202"), "{}", searches[1].path);
        assert!(searches[0].headers.contains("authorization: bearer t-new"));
        let b = &searches[0].body;
        assert_eq!(b["filter"], json!({"conjunction": "and", "conditions": [{"field_name": "负责人", "operator": "contains", "value": ["ou_me"]}]}));
        assert_eq!(b["field_names"], json!(["负责人", "状态", "任务名", "描述", "截止日期", "所属项目"]));

        let m = by_ext(&db, "record", &rid("rec1"));
        let due: String = db.lock().unwrap().query_row("SELECT date(?1 / 1000, 'unixepoch', 'localtime')", [DUE_MS], |x| x.get(0)).unwrap();
        assert_eq!((m.title.as_str(), m.content.as_str(), m.due_date.as_deref()), ("导出报表加一列", "销售提的", Some(due.as_str())));
        assert_eq!((m.source.as_str(), m.source_channel.as_str()), ("feishu", "飞书"));
        assert_eq!(m.external_url.as_deref(), Some("https://x.feishu.cn/record/rec1"));
        assert_eq!((m.project_name.as_deref(), m.project_remote), (Some("客户甲升级"), true), "多人负责人“包含我”；项目字段映射");
        let m4 = by_ext(&db, "record", &rid("rec4"));
        assert_eq!((m4.project_id, m4.project_remote), (None, false), "远端无项目：本地可改");
        assert!(find(&db, "record", &rid("rec2")).is_none(), "已是完成值且本地没有 → 不新建");
        assert!(find(&db, "record", &rid("rec3")).is_none(), "负责人不含我");

        // 幂等；远端改为完成值 → 本地完成；从结果中消失 → 来源已移除；重新出现 → 清除
        assert_eq!(run(run_sync(&db, &remotes, vec![], None)).unwrap().created, 0);
        assert_eq!(memos(&db).len(), 2);
        {
            let mut s = state.lock().unwrap();
            s["page1"][0]["fields"]["状态"] = json!("已完成");
            s["page2"].as_array_mut().unwrap().remove(1);
        }
        let r = run(run_sync(&db, &remotes, vec![], None)).unwrap();
        assert_eq!((r.completed, r.removed), (1, 1));
        assert_eq!(by_ext(&db, "record", &rid("rec1")).status, "done");
        assert_eq!(by_ext(&db, "record", &rid("rec4")).sync_error, REMOVED);
        state.lock().unwrap()["page2"] = json!([record("rec4", json!([{"id": "ou_me"}]), json!("无项目记录"), "待开始", None)]);
        run(run_sync(&db, &remotes, vec![], None)).unwrap();
        let rec4 = by_ext(&db, "record", &rid("rec4"));
        assert_eq!(rec4.sync_error, "");

        // 回写：失败 → ⚠ + 待回写；下次同步重试成功，PUT 状态字段 = 完成值
        state.lock().unwrap()["put_fail"] = json!(true);
        db::set_memo_status(&db.lock().unwrap(), rec4.id, "done").unwrap();
        let err = run(flush(&db, &remotes, rec4.id)).unwrap_err();
        assert!(err.contains("1254291"), "{err}");
        assert!(by_ext(&db, "record", &rid("rec4")).sync_error.starts_with("回写失败："));
        state.lock().unwrap()["put_fail"] = json!(false);
        let r = run(run_sync(&db, &remotes, vec![], None)).unwrap();
        assert!(r.errors.is_empty(), "{:?}", r.errors);
        let put = srv.reqs().into_iter().filter(|q| q.method == "PUT").last().unwrap();
        assert_eq!(put.path, format!("/open-apis/bitable/v1/apps/{APP}/tables/{TBL}/records/rec4"));
        assert_eq!(put.body, json!({"fields": {"状态": "已完成"}}));
        let m = by_ext(&db, "record", &rid("rec4"));
        assert_eq!((m.status.as_str(), m.pending_writeback, m.sync_error.as_str()), ("done", None, ""));
    }

    /// §16：飞书条目推送到禅道后，该飞书记录不再更新这条条目，也不会被重新新建
    #[test]
    fn feishu_record_pushed_to_zentao_is_no_longer_synced() {
        let _s = serial();
        let state = Arc::new(StdMutex::new(feishu_data()));
        let srv = feishu_server(state.clone());
        let db = new_db();
        let remotes = fs_remotes(&srv.base);
        run(run_sync(&db, &remotes, vec![], None)).unwrap();
        let m = by_ext(&db, "record", &rid("rec1"));
        let d = zentao::TaskDraft { name: m.title.clone(), desc: m.content.clone(), deadline: "2026-12-30".into(), pri: 3, r#type: "devel".into(), estimate: None };
        let c = crate::push::convert(&db.lock().unwrap(), m.id, "777", "http://z/index.php?m=task&f=view&taskID=777", "演示项目甲", &d).unwrap();
        assert_eq!((c.source.as_str(), c.external_type.as_deref(), c.external_id.as_deref()), ("zentao", Some("task"), Some("777")));
        assert_eq!(db::feishu_transferred(&db.lock().unwrap()).unwrap(), HashSet::from([rid("rec1")]));
        // 飞书上改名、改为完成值：预览中既没有对它的更新/完成，也没有新建
        {
            let mut s = state.lock().unwrap();
            s["page1"][0]["fields"]["任务名"] = json!("飞书改名");
            s["page2"] = json!([record("rec4", json!([{"id": "ou_me"}]), json!("无项目记录（改）"), "待开始", None)]);
        }
        let store = PendingPlan::default();
        let pv = run(preview(&db, &store, &remotes, vec![], None)).unwrap();
        assert_eq!(kinds(&pv), [format!("{}:update", rid("rec4"))], "rec1 不进预览");
        state.lock().unwrap()["page1"][0]["fields"]["状态"] = json!("已完成");
        let pv = run(preview(&db, &store, &remotes, vec![], None)).unwrap();
        let ids: Vec<i64> = pv.items.iter().map(|i| i.id).collect();
        apply_plan(&db, &store, &pv.preview_id, &ids).unwrap();
        assert!(find(&db, "record", &rid("rec1")).is_none(), "不重新新建");
        let after = db::get_memo(&db.lock().unwrap(), m.id).unwrap();
        assert_eq!((after.source.as_str(), after.title.as_str(), after.status.as_str()), ("zentao", "导出报表加一列", "todo"), "不被飞书更新/完成");
        assert_eq!(memos(&db).len(), 2);
        assert_eq!(srv.count("PUT", "/open-apis/"), 0, "推送不回写飞书");
    }

    #[test]
    fn feishu_legacy_token_fallback_and_test_connection() {
        let _s = serial();
        let state = Arc::new(StdMutex::new(feishu_data()));
        state.lock().unwrap()["legacy"] = json!(true);
        let srv = feishu_server(state);
        let cfg = fs_remotes(&srv.base).feishu.unwrap();
        let msg = run(feishu::Client::new(&cfg).unwrap().test()).unwrap();
        assert_eq!(msg, "已连接：可读取 1 张表，找到 4 条负责人是我的记录");
        let reqs = srv.reqs();
        assert_eq!(reqs[0].path, "/oauth/v3/token");
        assert_eq!(reqs[1].path, "/open-apis/auth/v3/tenant_access_token/internal");
        assert_eq!(reqs[1].body, json!({"app_id": "cli_test", "app_secret": "sec"}));
        assert!(reqs[2].path.contains("page_size=1") && reqs[2].headers.contains("bearer t-old"));
        // 两个 token 接口都连不上：报错
        let dead = FeishuCfg { accounts_base: dead_url(), open_base: dead_url(), app_id: "cli_dead".into(), ..cfg };
        assert!(run(feishu::Client::new(&dead).unwrap().test()).unwrap_err().contains("无法连接飞书"));
    }

    // ---------------------------------------------------------------- AI 判定类型（Q12）

    fn ai_server(reply: Value, status: u16) -> Server {
        serve(move |_r: &Req| {
            if status != 200 {
                return (status, json!({"error": {"message": "boom"}}));
            }
            (200, json!({"choices": [{"index": 0, "message": {"role": "assistant", "content": reply.to_string()}}]}))
        })
    }

    fn ai_cfg(base: &str) -> AiConfig {
        AiConfig { base_url: base.into(), model: "deepseek-flash".into(), api_key: "sk-test".into() }
    }

    #[test]
    fn ai_classifies_only_new_items_in_one_batch() {
        let _s = serial();
        let zt = zentao_server(Arc::new(StdMutex::new(zentao_data())));
        // 新库中同步建出的 id 依次为 1..4（任务 101、104，Bug 201、206）
        let reply = json!({"items": [
            {"id": 1, "type": "requirement"}, {"id": 2, "type": "bug"}, {"id": 999, "type": "requirement"}, {"id": 3, "type": "task"}
        ]});
        let ai = ai_server(reply, 200);
        let db = new_db();
        let mut remotes = zt_remotes(&zt.base);
        remotes.ai = Some(ai_cfg(&ai.base));
        run(run_sync(&db, &remotes, vec![], None)).unwrap();
        assert_eq!(by_ext(&db, "task", "101").id, 1);
        let calls = ai.reqs();
        assert_eq!(calls.len(), 1, "一次同步只发一次 AI 请求");
        let user: Value = serde_json::from_str(calls[0].body["messages"][1]["content"].as_str().unwrap()).unwrap();
        assert_eq!(user.as_array().unwrap().len(), 4, "本次新建的全部条目");
        assert_eq!(user[0], json!({"id": 1, "source": "禅道", "title": "任务A", "content": "做 A"}));
        assert_eq!(calls[0].body["response_format"]["type"], "json_object");
        assert_eq!(by_ext(&db, "task", "101").r#type, "requirement");
        assert_eq!(by_ext(&db, "task", "104").r#type, "task", "非法值 → 工作事项");
        assert_eq!(by_ext(&db, "bug", "206").r#type, "task", "未返回 → 工作事项");

        // 用户把类型改回工作事项；之后的同步不再判定（没有新建就不请求 AI），也不覆盖
        let a = by_ext(&db, "task", "101");
        let mut e = db::MemoInput::from_memo(&a);
        e.r#type = "task".into();
        db::update_memo(&db.lock().unwrap(), a.id, &e).unwrap();
        run(run_sync(&db, &remotes, vec![], None)).unwrap();
        assert_eq!(ai.reqs().len(), 1);
        assert_eq!(by_ext(&db, "task", "101").r#type, "task");
    }

    #[test]
    fn ai_classifies_at_preview_and_applies_on_confirm() {
        let _s = serial();
        let zt = zentao_server(Arc::new(StdMutex::new(zentao_data())));
        let ai = ai_server(json!({"items": [{"id": 2, "type": "requirement"}]}), 200);
        let db = new_db();
        let mut remotes = zt_remotes(&zt.base);
        remotes.ai = Some(ai_cfg(&ai.base));
        let store = PendingPlan::default();
        let pv = run(preview(&db, &store, &remotes, vec![], None)).unwrap();
        assert_eq!(ai.reqs().len(), 1, "预览时判定");
        let types: Vec<(&str, &str)> = pv.items.iter().map(|i| (i.external_id.as_str(), i.r#type.as_str())).collect();
        assert_eq!(types, [("101", "task"), ("104", "requirement"), ("201", "task"), ("206", "task")]);
        assert!(memos(&db).is_empty(), "预览不写库");
        apply_plan(&db, &store, &pv.preview_id, &[2, 3]).unwrap();
        assert_eq!(ai.reqs().len(), 1, "确认时不再请求 AI");
        assert_eq!(by_ext(&db, "task", "104").r#type, "requirement", "确认后按预览中的类型新建");
        assert_eq!(by_ext(&db, "bug", "201").r#type, "task");
        assert_eq!(memos(&db).len(), 2);
    }

    #[test]
    fn ai_failure_or_no_config_falls_back_to_task() {
        let _s = serial();
        let zt = zentao_server(Arc::new(StdMutex::new(zentao_data())));
        let mut remotes = zt_remotes(&zt.base);
        // AI 返回 500
        let ai = ai_server(Value::Null, 500);
        let db = new_db();
        remotes.ai = Some(ai_cfg(&ai.base));
        let r = run(run_sync(&db, &remotes, vec![], None)).unwrap();
        assert_eq!(ai.reqs().len(), 1);
        assert!(r.errors.is_empty(), "AI 失败不算同步失败：{:?}", r.errors);
        assert!(memos(&db).iter().all(|m| m.r#type == "task"));
        // AI 回复不是约定的 JSON
        let ai = serve(|_r: &Req| (200, json!({"choices": [{"message": {"role": "assistant", "content": "这些都是需求"}}]})));
        let db = new_db();
        remotes.ai = Some(ai_cfg(&ai.base));
        run(run_sync(&db, &remotes, vec![], None)).unwrap();
        assert!(memos(&db).iter().all(|m| m.r#type == "task"));
        // 未配置 AI：不请求，全部工作事项
        let db = new_db();
        remotes.ai = None;
        run(run_sync(&db, &remotes, vec![], None)).unwrap();
        assert_eq!(memos(&db).len(), 4);
        assert!(memos(&db).iter().all(|m| m.r#type == "task"));
    }

    // ---------------------------------------------------------------- 其他

    #[test]
    fn one_sync_at_a_time_and_source_filter() {
        let _s = serial();
        let db = new_db();
        let busy = Busy::acquire().unwrap();
        assert_eq!(run(run_sync(&db, &Remotes::default(), vec![], None)).unwrap_err(), "正在同步，请稍候");
        drop(busy);
        let zt = zentao_server(Arc::new(StdMutex::new(zentao_data())));
        let r = run(run_sync(&db, &zt_remotes(&zt.base), vec!["飞书配置不完整：缺少 App Secret".into()], Some("feishu"))).unwrap();
        assert_eq!((r.created, r.errors.len()), (0, 1), "只同步飞书时不碰禅道");
        assert!(zt.reqs().is_empty());
        assert!(!r.at.is_empty());
        assert_eq!(db::get_settings(&db.lock().unwrap()).unwrap().sync_last_at, r.at);
    }

    // ---------------------------------------------------------------- 预览 / 确认

    /// 一次完整同步后，远端改出 4 组变化：101 改名（更新）、104 关闭（完成）、201 改派他人（移除）、新项目里的新任务 105（新增）
    fn four_groups(state: &Arc<StdMutex<Value>>) {
        let mut s = state.lock().unwrap();
        s["tasks"]["11"][0]["name"] = json!("任务A（改名）");
        s["tasks"]["11"][3]["status"] = json!("closed");
        s["tasks"]["11"][3]["assignedTo"] = json!("closed");
        s["bugs"][0]["assignedTo"] = json!({"account": "lisi"});
        s["projects"].as_array_mut().unwrap().push(json!({"id": 3, "name": "新项目X", "status": "doing"}));
        s["executions"]["3"] = json!([{"id": 31, "name": "迭代X", "status": "doing"}]);
        s["tasks"]["31"] = json!([{"id": 105, "name": "新任务E", "assignedTo": "demo", "status": "wait", "deadline": "2026-12-30", "desc": ""}]);
    }

    /// 条目与项目清单的全部内容，用于断言“什么都没写”
    fn dump(db: &Db) -> String {
        let c = db.lock().unwrap();
        [
            "SELECT json_group_array(json_array(id, title, content, type, status, priority, due_date, project_id, sync_error,
                    pending_writeback, updated_at, synced_at, external_url, project_remote, completed_at)) FROM memo",
            "SELECT json_group_array(json_array(id, name, active)) FROM project",
        ]
        .iter()
        .map(|q| c.query_row(q, [], |x| x.get::<_, String>(0)).unwrap())
        .collect()
    }

    fn kinds(pv: &SyncPreview) -> Vec<String> {
        let mut k: Vec<String> = pv.items.iter().map(|i| format!("{}:{}", i.external_id, i.kind)).collect();
        k.sort();
        k
    }

    fn pick(pv: &SyncPreview, ext: &str) -> i64 {
        pv.items.iter().find(|i| i.external_id == ext).unwrap().id
    }

    fn synced_zentao() -> (Arc<StdMutex<Value>>, Server, Db, Remotes) {
        let state = Arc::new(StdMutex::new(zentao_data()));
        let srv = zentao_server(state.clone());
        let db = new_db();
        let remotes = zt_remotes(&srv.base);
        run(run_sync(&db, &remotes, vec![], None)).unwrap();
        four_groups(&state);
        (state, srv, db, remotes)
    }

    #[test]
    fn preview_writes_nothing_and_cancel_keeps_db() {
        let _s = serial();
        let (_state, _srv, db, remotes) = synced_zentao();
        let last_at = db::get_settings(&db.lock().unwrap()).unwrap().sync_last_at;
        let before = dump(&db);
        let store = PendingPlan::default();
        let pv = run(preview(&db, &store, &remotes, vec![], None)).unwrap();
        assert_eq!(dump(&db), before, "预览不写条目、不建项目");
        assert_eq!(db::get_settings(&db.lock().unwrap()).unwrap().sync_last_at, last_at, "有待确认的变化时不算同步完成");
        assert!(pv.at.is_empty());
        assert_eq!(kinds(&pv), ["101:update", "104:complete", "105:create", "201:remove"]);
        let item = |ext: &str| pv.items.iter().find(|i| i.external_id == ext).unwrap();
        let upd = item("101");
        assert_eq!((upd.source.as_str(), upd.title.as_str()), ("zentao", "任务A"));
        assert_eq!(upd.changes, [fc("标题", "任务A", "任务A（改名）")]);
        assert!(item("104").changes.contains(&fc("状态", "待处理", "已完成")));
        let new = item("105");
        assert_eq!((new.memo_id, new.r#type.as_str(), new.project.as_deref(), new.project_new), (None, "task", Some("新项目X"), true));
        assert_eq!((new.title.as_str(), new.due.as_deref()), ("新任务E", Some("2026-12-30")));
        assert!(item("201").memo_id.is_some());

        // 取消 = 不调用确认：什么都不变，下次预览仍是这些变化
        drop(store);
        assert_eq!(dump(&db), before);
        let pv = run(preview(&db, &PendingPlan::default(), &remotes, vec![], None)).unwrap();
        assert_eq!(kinds(&pv), ["101:update", "104:complete", "105:create", "201:remove"]);
    }

    #[test]
    fn partial_selection_applies_only_checked_and_rest_reappears() {
        let _s = serial();
        let (_state, _srv, db, remotes) = synced_zentao();
        let store = PendingPlan::default();
        let pv = run(preview(&db, &store, &remotes, vec![], None)).unwrap();
        let r = apply_plan(&db, &store, &pv.preview_id, &[pick(&pv, "101"), pick(&pv, "105")]).unwrap();
        assert_eq!((r.created, r.updated, r.completed, r.removed, r.skipped), (1, 1, 0, 0, 0));
        assert_eq!(by_ext(&db, "task", "101").title, "任务A（改名）");
        let e = by_ext(&db, "task", "105");
        assert_eq!((e.project_name.as_deref(), e.due_date.as_deref(), e.r#type.as_str()), (Some("新项目X"), Some("2026-12-30"), "task"));
        assert_eq!(by_ext(&db, "task", "104").status, "todo", "未勾选：不完成");
        assert_eq!(by_ext(&db, "bug", "201").sync_error, "", "未勾选：不标移除");
        assert_eq!(db::get_settings(&db.lock().unwrap()).unwrap().sync_last_at, r.at);

        // 未勾选的不记为拒绝，下次同步再出现
        let pv = run(preview(&db, &store, &remotes, vec![], None)).unwrap();
        assert_eq!(kinds(&pv), ["104:complete", "201:remove"]);
        let ids: Vec<i64> = pv.items.iter().map(|i| i.id).collect();
        let r = apply_plan(&db, &store, &pv.preview_id, &ids).unwrap();
        assert_eq!((r.created, r.updated, r.completed, r.removed), (0, 0, 1, 1));
        assert_eq!(by_ext(&db, "task", "104").status, "done");
        assert_eq!(by_ext(&db, "bug", "201").sync_error, REMOVED);

        // 没有变化：空预览，直接记为已同步
        let pv = run(preview(&db, &store, &remotes, vec![], None)).unwrap();
        assert!(pv.items.is_empty() && pv.errors.is_empty());
        assert!(!pv.at.is_empty());
        assert_eq!(db::get_settings(&db.lock().unwrap()).unwrap().sync_last_at, pv.at);
    }

    #[test]
    fn local_edit_between_preview_and_apply_is_skipped() {
        let _s = serial();
        let (_state, _srv, db, remotes) = synced_zentao();
        let store = PendingPlan::default();
        let pv = run(preview(&db, &store, &remotes, vec![], None)).unwrap();
        // 预览弹窗开着时，用户在列表里改了 101 的优先级
        let a = by_ext(&db, "task", "101");
        let mut inp = db::MemoInput::from_memo(&a);
        inp.priority = "high".into();
        db::update_memo(&db.lock().unwrap(), a.id, &inp).unwrap();
        let ids: Vec<i64> = pv.items.iter().map(|i| i.id).collect();
        let r = apply_plan(&db, &store, &pv.preview_id, &ids).unwrap();
        assert_eq!((r.created, r.updated, r.completed, r.removed, r.skipped), (1, 0, 1, 1, 1), "{r:?}");
        let a = by_ext(&db, "task", "101");
        assert_eq!((a.title.as_str(), a.priority.as_str()), ("任务A", "high"), "跳过：本地修改保留，远端改名未写入");
        let pv = run(preview(&db, &store, &remotes, vec![], None)).unwrap();
        assert_eq!(kinds(&pv), ["101:update"], "下次同步再出现");
    }

    #[test]
    fn stale_or_unknown_preview_id_is_rejected() {
        let _s = serial();
        let (_state, _srv, db, remotes) = synced_zentao();
        let store = PendingPlan::default();
        assert_eq!(apply_plan(&db, &store, "pv0", &[1]).unwrap_err(), STALE, "没有预览");
        let old = run(preview(&db, &store, &remotes, vec![], None)).unwrap();
        let new = run(preview(&db, &store, &remotes, vec![], None)).unwrap();
        let before = dump(&db);
        assert_eq!(apply_plan(&db, &store, &old.preview_id, &[1, 2, 3, 4]).unwrap_err(), STALE, "被新预览替换");
        assert_eq!(dump(&db), before, "拒绝时什么都不写");
        let r = apply_plan(&db, &store, &new.preview_id, &[pick(&new, "101")]).unwrap();
        assert_eq!(r.updated, 1);
        assert_eq!(apply_plan(&db, &store, &new.preview_id, &[pick(&new, "105")]).unwrap_err(), STALE, "确认过一次即失效");
        assert!(find(&db, "task", "105").is_none());
    }

    #[test]
    fn no_scheduler_or_auto_sync_settings_remain() {
        let lib = include_str!("lib.rs");
        assert!(!lib.contains("sync::start") && !lib.contains("Scheduler"), "启动同步与定时同步已移除");
        assert!(lib.contains("sync::sync_preview") && lib.contains("sync::sync_apply") && !lib.contains("sync_now"));
        let db = new_db();
        let json = serde_json::to_value(db::get_settings(&db.lock().unwrap()).unwrap()).unwrap();
        assert!(json.get("sync_on_startup").is_none() && json.get("sync_interval_min").is_none(), "{json}");
    }

    #[test]
    fn config_loading_reports_incomplete() {
        let db = new_db();
        let c = db.lock().unwrap();
        let (r, errs) = Remotes::load(&c).unwrap();
        assert!(!r.any() && errs.is_empty(), "未启用 = 不同步也不报错");
        db::save_settings(&c, &serde_json::from_str(r#"{"zentao_enabled":true,"zentao_url":"http://z","zentao_account":"demo","feishu_enabled":true}"#).unwrap())
            .unwrap();
        let (r, errs) = Remotes::load(&c).unwrap();
        assert!(!r.any());
        assert_eq!(errs, ["飞书配置不完整：缺少 App ID、App Secret、我的 open_id、表格", "禅道配置不完整：缺少 密码"]);
        db::save_settings(&c, &serde_json::from_str(r#"{"zentao_password":"pw"}"#).unwrap()).unwrap();
        assert_eq!(Remotes::load(&c).unwrap().0.zentao.unwrap().password, "pw");
    }
}
