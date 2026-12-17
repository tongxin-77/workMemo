//! §15 Feature B：完成禅道任务时 AI 预填“本次消耗工时”与“完成说明”（只预填，用户确认后才提交）。
//! - 任务有目录时：在该目录跑 `git log`，只取我的提交（作者 = 该仓库 `git config user.email`）：
//!   先找提交说明里带任务号（`#<id>` / `task#<id>` / `任务#<id>`）的；没有则取时间窗口（禅道 realStarted，否则条目创建时间）至今。
//! - 规则估算：相邻提交间隔 > 2 小时即分段，每段 = 末 − 首 + 0.5 小时，求和（按 0.5 取整）。
//! - AI 返回 {hours, basis, comment}，白名单校验（0~24、步长 0.5）；AI 未配置/失败时回退：规则估算 → 禅道剩余 → 0。

use std::path::Path;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tauri::State;

use crate::ai;
use crate::claude::run_quiet;
use crate::commands::Db;
use crate::db::{self, AiConfig};
use crate::sync::zentao_config;
use crate::zentao;

/// 相邻提交间隔超过它就算两段工作
pub const GAP_HOURS: f64 = 2.0;
/// 每段工作在首尾提交之外再加的时间（首个提交前的准备）
pub const PAD_HOURS: f64 = 0.5;
/// 最多取的提交数
pub const MAX_COMMITS: usize = 100;
const GIT_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Commit {
    /// Unix 秒
    pub ts: i64,
    /// 本地 YYYY-MM-DD HH:MM
    pub time: String,
    pub subject: String,
    /// 如 “3 files changed, 10 insertions(+), 2 deletions(-)”
    pub stat: String,
}

/// 我的提交从哪来
#[derive(Debug, Clone, PartialEq)]
pub enum Matched {
    /// 提交说明里带任务号
    TaskId,
    /// 时间窗口内（起点）
    Since(String),
}

// ---------------------------------------------------------------- git

fn git(dir: &Path, args: &[&str]) -> Option<String> {
    let mut all: Vec<String> = vec!["-C".into(), dir.to_string_lossy().to_string()];
    all.extend(args.iter().map(|s| s.to_string()));
    let refs: Vec<&str> = all.iter().map(String::as_str).collect();
    run_quiet(Path::new("git"), &refs, GIT_TIMEOUT)
}

const FMT: &str = "--format=%x1e%at%x1f%ad%x1f%s";

/// 解析 `git log --format=%x1e%at%x1f%ad%x1f%s --shortstat` 的输出
pub fn parse_log(out: &str) -> Vec<Commit> {
    out.split('\x1e')
        .filter_map(|rec| {
            let mut lines = rec.lines();
            let head = lines.next()?;
            let mut f = head.split('\x1f');
            let ts = f.next()?.trim().parse().ok()?;
            let time = f.next()?.trim().to_string();
            let subject = f.next().unwrap_or_default().trim().to_string();
            let stat = lines.map(str::trim).find(|l| l.contains("changed")).unwrap_or_default().to_string();
            Some(Commit { ts, time, subject, stat })
        })
        .collect()
}

/// 提交说明是否引用了该任务号（`#12` 不匹配 `#123`）
pub fn mentions_task(subject: &str, id: &str) -> bool {
    let needle = format!("#{id}");
    subject.match_indices(&needle).any(|(i, _)| !subject[i + needle.len()..].starts_with(|c: char| c.is_ascii_digit()))
}

/// 我的提交：None = 不是 git 仓库 / 没有 git / 没配置 user.email；Some((提交, 来源))，提交按时间升序
pub fn my_commits(dir: &Path, task_id: Option<&str>, since: &str) -> Option<(Vec<Commit>, Matched)> {
    if !dir.is_dir() {
        return None;
    }
    let email = git(dir, &["config", "user.email"])?.trim().to_string();
    if email.is_empty() || git(dir, &["rev-parse", "--is-inside-work-tree"])?.trim() != "true" {
        return None;
    }
    let author = format!("--author={email}");
    let max = format!("-n{MAX_COMMITS}");
    let base = ["log", "--no-merges", "-F", "-i", &author, &max, "--date=format-local:%Y-%m-%d %H:%M", FMT, "--shortstat"];
    let sorted = |mut v: Vec<Commit>| {
        v.sort_by_key(|c| c.ts);
        v
    };
    if let Some(id) = task_id.filter(|i| !i.is_empty() && i.chars().all(|c| c.is_ascii_digit())) {
        let grep = format!("--grep=#{id}");
        let mut args = base.to_vec();
        args.push(&grep);
        let hits: Vec<Commit> = parse_log(&git(dir, &args)?).into_iter().filter(|c| mentions_task(&c.subject, id)).collect();
        if !hits.is_empty() {
            return Some((sorted(hits), Matched::TaskId));
        }
    }
    // 不用 git 的 --since：它按提交者时间且遇到乱序（rebase 等）会提前停止遍历；改为取最近的提交后按作者时间（本地）过滤
    let from: String = since.chars().take(16).collect();
    let hits = parse_log(&git(dir, &base)?).into_iter().filter(|c| c.time >= from).collect();
    Some((sorted(hits), Matched::Since(since.to_string())))
}

// ---------------------------------------------------------------- 规则估算

/// 返回 (估算小时（0.5 取整）, 段数)
pub fn cluster_hours(ts: &[i64]) -> (f64, usize) {
    if ts.is_empty() {
        return (0.0, 0);
    }
    let mut v = ts.to_vec();
    v.sort_unstable();
    let gap = (GAP_HOURS * 3600.0) as i64;
    let (mut total, mut sessions, mut first) = (0.0, 0, v[0]);
    for w in v.windows(2) {
        if w[1] - w[0] > gap {
            total += (w[0] - first) as f64 / 3600.0 + PAD_HOURS;
            sessions += 1;
            first = w[1];
        }
    }
    total += (v[v.len() - 1] - first) as f64 / 3600.0 + PAD_HOURS;
    (round_half(total), sessions + 1)
}

pub fn round_half(h: f64) -> f64 {
    (h * 2.0).round() / 2.0
}

// ---------------------------------------------------------------- AI 与回退

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct ZtHours {
    pub estimate: Option<f64>,
    pub consumed: Option<f64>,
    pub left: Option<f64>,
}

/// 预填结果；source：ai / rule / zentao / none
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Prefill {
    pub hours: f64,
    pub basis: String,
    pub comment: String,
    pub source: String,
    pub commits: usize,
    /// AI 失败原因（未配置时为 None）
    pub ai_error: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct AiOut {
    pub hours: Option<Value>,
    pub basis: Option<String>,
    pub comment: Option<String>,
}

/// 白名单校验：hours 为 0~24 的数（字符串数字也接受），按 0.5 取整；basis ≤ 200 字、comment ≤ 1000 字
pub fn validate_ai(o: &AiOut) -> Result<(f64, String, String), String> {
    let h = match &o.hours {
        Some(Value::Number(n)) => n.as_f64(),
        Some(Value::String(s)) => s.trim().parse().ok(),
        _ => None,
    }
    .filter(|h: &f64| h.is_finite() && (0.0..=24.0).contains(h))
    .ok_or("AI 返回的工时不在 0~24 之间")?;
    let clip = |s: &Option<String>, n: usize| s.as_deref().unwrap_or_default().trim().chars().take(n).collect::<String>();
    let basis = clip(&o.basis, 200);
    if basis.is_empty() {
        return Err("AI 没有给出依据".into());
    }
    Ok((round_half(h), basis, clip(&o.comment, 1000)))
}

/// AI 未配置或失败时：规则估算 → 禅道剩余 → 0
pub fn fallback(rule: Option<(f64, usize)>, n_commits: usize, zt: &ZtHours, ai_error: Option<String>) -> Prefill {
    let (hours, basis, source) = match (rule, zt.left) {
        (Some((h, s)), _) if n_commits > 0 => (h, format!("规则估算：{n_commits} 次提交、{s} 段工作，未经 AI"), "rule"),
        (_, Some(l)) if l > 0.0 => (round_half(l.min(24.0)), format!("禅道剩余 {l} 小时，未经 AI"), "zentao"),
        _ => (0.0, "没有提交记录和禅道剩余工时，未经 AI".to_string(), "none"),
    };
    Prefill { hours, basis, comment: String::new(), source: source.into(), commits: n_commits, ai_error }
}

const PROMPT: &str = r#"你是工时填报助手。用户要在禅道里把一个任务标记为完成，需要填写“本次消耗工时”和“完成说明”。根据给出的材料估算，只输出一个 JSON 对象，格式：
{"hours": 2.5, "basis": "一句话依据", "comment": "完成说明"}
规则：
- hours：本次消耗工时（小时），0~24，步长 0.5。有提交记录时以 rule_estimate（按提交时间分段估算）为主要参考，可结合提交量微调；没有提交记录时参考禅道的 estimate（预计）、consumed（已消耗）、left（剩余）。
- basis：不超过 60 字，说明估算依据，如“5 次提交分 2 段，约 3 小时”。
- comment：给禅道看的完成说明，2~5 行中文，概括做了什么（依据提交说明与任务内容），不编造材料里没有的工作；材料不足时写一句简短说明。
只输出 JSON，不要任何解释。"#;

pub fn ai_input(title: &str, content: &str, note: &str, zt: &ZtHours, rule: Option<(f64, usize)>, commits: &[Commit], matched: Option<&Matched>) -> String {
    let brief = |s: &str, n: usize| s.chars().take(n).collect::<String>();
    json!({
        "task": {"title": title, "content": brief(content, 1000), "local_note": brief(note, 500)},
        "zentao": zt,
        "rule_estimate": rule.map(|(h, s)| json!({"hours": h, "sessions": s})),
        "commits_matched_by": matched.map(|m| match m { Matched::TaskId => "task_id".to_string(), Matched::Since(s) => format!("since {s}") }),
        "commits": commits.iter().map(|c| json!({"time": c.time, "subject": c.subject, "stat": c.stat})).collect::<Vec<_>>(),
    })
    .to_string()
}

/// 有提交 → 规则估算 + 提交列表；没有 → 原流程（禅道工时 + 任务内容）。都交给 AI，失败回退
pub async fn compute(
    cfg: Option<&AiConfig>,
    task: (&str, &str, &str),
    zt: &ZtHours,
    commits: Option<(Vec<Commit>, Matched)>,
) -> Prefill {
    let (commits, matched) = match commits {
        Some((c, m)) if !c.is_empty() => (c, Some(m)),
        _ => (Vec::new(), None),
    };
    let rule = (!commits.is_empty()).then(|| cluster_hours(&commits.iter().map(|c| c.ts).collect::<Vec<_>>()));
    let Some(cfg) = cfg else { return fallback(rule, commits.len(), zt, None) };
    let user = ai_input(task.0, task.1, task.2, zt, rule, &commits, matched.as_ref());
    let res = async { validate_ai(&ai::parse::<AiOut>(&ai::chat(cfg, PROMPT, &user, true, ai::TIMEOUT).await?)?) }.await;
    match res {
        Ok((hours, basis, comment)) => Prefill { hours, basis, comment, source: "ai".into(), commits: commits.len(), ai_error: None },
        Err(e) => fallback(rule, commits.len(), zt, Some(e)),
    }
}

fn num(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

/// 打开完成弹窗时调用：返回预填值（从不因 AI / git / 禅道失败而报错，只回退）
#[tauri::command]
pub async fn ai_prefill_finish(db: State<'_, Db>, id: i64) -> Result<Prefill, String> {
    let (m, cfg, zt, commits) = gather(&db, id).await?;
    Ok(compute(cfg.as_ref(), (&m.title, &m.content, &m.local_note), &zt, commits).await)
}

/// 预填的材料：条目、AI 配置、禅道工时（禅道任务时只读 GET，失败忽略）、我的提交（有工作目录时）。
/// §17 MCP 的 memo_git_commits 也用它（不调 AI）
pub async fn gather(db: &Db, id: i64) -> Result<(db::Memo, Option<AiConfig>, ZtHours, Option<(Vec<Commit>, Matched)>), String> {
    let (m, cfg, zcfg, offset) = {
        let conn = db.lock().map_err(|e| e.to_string())?;
        let offset: i64 = conn
            .query_row("SELECT CAST(strftime('%s','now','localtime') AS INTEGER) - CAST(strftime('%s','now') AS INTEGER)", [], |r| r.get(0))
            .map_err(|e| e.to_string())?;
        (db::get_memo(&conn, id)?, db::load_ai_config(&conn)?, zentao_config(&conn, false).ok().flatten(), offset)
    };
    let ext = m.external_id.clone().filter(|_| m.source == "zentao" && m.external_type.as_deref() == Some("task"));
    let mut zt = ZtHours::default();
    let mut started = None;
    if let (Some(e), Some(c)) = (&ext, &zcfg) {
        if let Ok(t) = zentao::Client::new(c)?.task(e).await {
            zt = ZtHours { estimate: num(&t["estimate"]), consumed: num(&t["consumed"]), left: num(&t["left"]) };
            started = t["realStarted"].as_str().and_then(|s| zentao::local_datetime(s, offset));
        }
    }
    let since = started.unwrap_or_else(|| m.created_at.replace('T', " "));
    let (dir, ext2) = (m.work_dir.clone(), ext.clone());
    let commits = tauri::async_runtime::spawn_blocking(move || memo_commits(dir.as_deref(), ext2.as_deref(), &since)).await.ok().flatten();
    Ok((m, cfg, zt, commits))
}

/// 条目的提交：只看工作目录 `memo.work_dir`（有没有关联 Claude 会话都一样）；没有目录 → None
pub fn memo_commits(work_dir: Option<&str>, task_id: Option<&str>, since: &str) -> Option<(Vec<Commit>, Matched)> {
    my_commits(Path::new(work_dir?), task_id, since)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mock::serve;
    use std::process::Command;

    const H: i64 = 3600;

    #[test]
    fn clustering_math() {
        assert_eq!(cluster_hours(&[]), (0.0, 0));
        assert_eq!(cluster_hours(&[1000]), (0.5, 1), "单个提交 = 0.5");
        // 一段 1.5h + 0.5
        assert_eq!(cluster_hours(&[0, H / 2, 3 * H / 2]), (2.0, 1));
        // 间隔恰好 2h 不分段；超过 2h 分段
        assert_eq!(cluster_hours(&[0, 2 * H]), (2.5, 1));
        assert_eq!(cluster_hours(&[0, 2 * H + 1]), (1.0, 2));
        // 乱序输入；两段：0~1h（1.5）与 5h~5.5h（1.0）
        assert_eq!(cluster_hours(&[5 * H + H / 2, 0, H, 5 * H]), (2.5, 2));
        // 取整到 0.5：20 分钟 + 0.5 = 0.83 → 1.0
        assert_eq!(cluster_hours(&[0, 20 * 60]), (1.0, 1));
        assert_eq!(round_half(0.74), 0.5);
        assert_eq!(round_half(0.76), 1.0);
    }

    #[test]
    fn log_parsing_and_task_id_matching() {
        let out = "\x1e1734300000\x1f2026-12-16 09:00\x1f修复 #123 登录\n\n 2 files changed, 10 insertions(+), 1 deletion(-)\n\x1e1734303600\x1f2026-12-16 10:00\x1f无统计的提交\n\x1ebad\x1fx\x1fy\n";
        let c = parse_log(out);
        assert_eq!(c.len(), 2);
        assert_eq!((c[0].ts, c[0].time.as_str(), c[0].subject.as_str()), (1734300000, "2026-12-16 09:00", "修复 #123 登录"));
        assert_eq!(c[0].stat, "2 files changed, 10 insertions(+), 1 deletion(-)");
        assert_eq!(c[1].stat, "");
        assert!(mentions_task("fix #123", "123"));
        assert!(mentions_task("task#123: x", "123"));
        assert!(mentions_task("任务#123 完成", "123"));
        assert!(mentions_task("#1234 and #123", "123"));
        assert!(!mentions_task("#1234", "123"));
        assert!(!mentions_task("123", "123"));
    }

    #[test]
    fn ai_output_validation() {
        let o = |h: Value, b: &str, c: &str| AiOut { hours: Some(h), basis: Some(b.into()), comment: Some(c.into()) };
        assert_eq!(validate_ai(&o(json!(2.5), " 依据 ", " 说明 ")).unwrap(), (2.5, "依据".into(), "说明".into()));
        assert_eq!(validate_ai(&o(json!(1.3), "b", "")).unwrap().0, 1.5, "按 0.5 取整");
        assert_eq!(validate_ai(&o(json!("3"), "b", "")).unwrap().0, 3.0);
        assert_eq!(validate_ai(&o(json!(0), "b", "")).unwrap().0, 0.0);
        assert_eq!(validate_ai(&o(json!(24), "b", "")).unwrap().0, 24.0);
        for bad in [json!(-0.5), json!(24.5), json!("abc"), json!(null), json!([1])] {
            assert!(validate_ai(&o(bad.clone(), "b", "")).is_err(), "{bad}");
        }
        assert!(validate_ai(&AiOut { hours: None, basis: Some("b".into()), comment: None }).is_err());
        assert!(validate_ai(&o(json!(1), "  ", "")).is_err(), "必须有依据");
        let long = "长".repeat(1500);
        let (_, b, c) = validate_ai(&o(json!(1), &long, &long)).unwrap();
        assert_eq!((b.chars().count(), c.chars().count()), (200, 1000));
    }

    #[test]
    fn fallbacks() {
        let zt = ZtHours { estimate: Some(8.0), consumed: Some(2.0), left: Some(3.0) };
        let f = fallback(Some((2.5, 2)), 4, &zt, Some("超时".into()));
        assert_eq!((f.hours, f.source.as_str(), f.comment.as_str()), (2.5, "rule", ""));
        assert!(f.basis.contains("规则估算") && f.basis.ends_with("未经 AI"), "{}", f.basis);
        let f = fallback(None, 0, &zt, None);
        assert_eq!((f.hours, f.source.as_str()), (3.0, "zentao"));
        assert!(f.basis.contains("禅道剩余") && f.basis.ends_with("未经 AI"));
        let f = fallback(None, 0, &ZtHours { left: Some(0.0), ..zt.clone() }, None);
        assert_eq!((f.hours, f.source.as_str()), (0.0, "none"));
        let f = fallback(None, 0, &ZtHours::default(), None);
        assert_eq!(f.hours, 0.0);
    }

    fn run<T>(f: impl std::future::Future<Output = T>) -> T {
        tauri::async_runtime::block_on(f)
    }

    fn ai_server(reply: Value, status: u16) -> crate::mock::Server {
        serve(move |_| (status, json!({"choices": [{"message": {"content": reply.to_string()}}]})))
    }

    fn commit(ts: i64, s: &str) -> Commit {
        Commit { ts, time: "2026-12-16 09:00".into(), subject: s.into(), stat: "1 file changed".into() }
    }

    #[test]
    fn compute_with_ai_commits_and_fallbacks() {
        let zt = ZtHours { estimate: Some(4.0), consumed: Some(1.0), left: Some(3.0) };
        let task = ("登录页", "改造登录", "注意记住我");
        let commits = vec![commit(0, "a #7"), commit(H, "b #7")];
        // AI 正常：收到规则估算与提交列表
        let srv = ai_server(json!({"hours": 2, "basis": "2 次提交 1 段", "comment": "完成登录页改造"}), 200);
        let cfg = AiConfig { base_url: srv.base.clone(), model: "m".into(), api_key: "k".into() };
        let p = run(compute(Some(&cfg), task, &zt, Some((commits.clone(), Matched::TaskId))));
        assert_eq!((p.hours, p.source.as_str(), p.comment.as_str(), p.commits), (2.0, "ai", "完成登录页改造", 2));
        let body = &srv.reqs()[0].body;
        let user: Value = serde_json::from_str(body["messages"][1]["content"].as_str().unwrap()).unwrap();
        assert_eq!(user["rule_estimate"]["hours"], 1.5);
        assert_eq!(user["commits"].as_array().unwrap().len(), 2);
        assert_eq!(user["commits_matched_by"], "task_id");
        assert_eq!(user["zentao"]["left"], 3.0);
        assert_eq!(body["response_format"]["type"], "json_object");
        // 无提交：原流程，AI 拿到禅道工时与任务内容
        let srv = ai_server(json!({"hours": 3, "basis": "按禅道剩余", "comment": ""}), 200);
        let cfg = AiConfig { base_url: srv.base.clone(), model: "m".into(), api_key: "k".into() };
        let p = run(compute(Some(&cfg), task, &zt, None));
        assert_eq!((p.hours, p.source.as_str()), (3.0, "ai"));
        let user: Value = serde_json::from_str(srv.reqs()[0].body["messages"][1]["content"].as_str().unwrap()).unwrap();
        assert!(user["rule_estimate"].is_null() && user["commits"].as_array().unwrap().is_empty());
        assert_eq!(user["task"]["local_note"], "注意记住我");
        // AI 返回越界 → 规则估算
        let srv = ai_server(json!({"hours": 30, "basis": "x", "comment": "y"}), 200);
        let cfg = AiConfig { base_url: srv.base.clone(), model: "m".into(), api_key: "k".into() };
        let p = run(compute(Some(&cfg), task, &zt, Some((commits.clone(), Matched::TaskId))));
        assert_eq!((p.hours, p.source.as_str(), p.comment.as_str()), (1.5, "rule", ""));
        assert!(p.ai_error.is_some());
        // AI 500 → 无提交时禅道剩余
        let srv = ai_server(json!({}), 500);
        let cfg = AiConfig { base_url: srv.base.clone(), model: "m".into(), api_key: "k".into() };
        let p = run(compute(Some(&cfg), task, &zt, Some((vec![], Matched::Since("x".into())))));
        assert_eq!((p.hours, p.source.as_str()), (3.0, "zentao"));
        // 未配置 AI
        let p = run(compute(None, task, &ZtHours::default(), None));
        assert_eq!((p.hours, p.source.as_str(), p.ai_error), (0.0, "none", None));
    }

    fn has_git() -> bool {
        Command::new("git").arg("--version").output().is_ok_and(|o| o.status.success())
    }

    fn g(dir: &Path, args: &[&str], env: &[(&str, &str)]) {
        let mut c = Command::new("git");
        c.arg("-C").arg(dir).args(args);
        for (k, v) in env {
            c.env(k, v);
        }
        assert!(c.output().unwrap().status.success(), "git {args:?}");
    }

    fn commit_at(dir: &Path, file: &str, msg: &str, when: &str, email: &str) {
        std::fs::write(dir.join(file), format!("{msg}{when}")).unwrap();
        g(dir, &["add", "."], &[]);
        g(dir, &["-c", &format!("user.email={email}"), "-c", "user.name=X", "commit", "-q", "-m", msg],
            &[("GIT_AUTHOR_DATE", when), ("GIT_COMMITTER_DATE", when), ("GIT_AUTHOR_EMAIL", email), ("GIT_COMMITTER_EMAIL", email)]);
    }

    #[test]
    fn git_matching_task_id_then_time_window() {
        if !has_git() {
            eprintln!("跳过：没有 git");
            return;
        }
        let dir = std::env::temp_dir().join(format!("wm-git 测试 {}", crate::claude::new_uuid()));
        std::fs::create_dir_all(&dir).unwrap();
        // 不是仓库 → None
        assert!(my_commits(&dir, Some("7"), "2000-01-01 00:00:00").is_none());
        g(&dir, &["init", "-q"], &[]);
        g(&dir, &["config", "user.email", "me@example.com"], &[]);
        g(&dir, &["config", "user.name", "Me"], &[]);
        commit_at(&dir, "a.txt", "旧提交", "2026-12-01T09:00:00+08:00", "me@example.com");
        commit_at(&dir, "b.txt", "修复登录 #7", "2026-12-10T09:00:00+08:00", "me@example.com");
        commit_at(&dir, "c.txt", "别人的 #7", "2026-12-10T10:00:00+08:00", "other@example.com");
        commit_at(&dir, "d.txt", "task#77 无关", "2026-12-10T11:00:00+08:00", "me@example.com");
        commit_at(&dir, "e.txt", "继续 任务#7", "2026-12-10T10:30:00+08:00", "ME@example.com");
        commit_at(&dir, "f.txt", "窗口内", "2026-12-12T09:00:00+08:00", "me@example.com");

        // 任务号优先：只要我的、#7 精确匹配（不含 #77、不含别人的），按时间升序
        let (c, m) = my_commits(&dir, Some("7"), "2026-12-11 00:00:00").unwrap();
        assert_eq!(m, Matched::TaskId);
        assert_eq!(c.iter().map(|c| c.subject.as_str()).collect::<Vec<_>>(), ["修复登录 #7", "继续 任务#7"]);
        assert!(c[0].stat.contains("1 file changed"), "{}", c[0].stat);
        assert_eq!(cluster_hours(&c.iter().map(|c| c.ts).collect::<Vec<_>>()), (2.0, 1));

        // 没有匹配的任务号 → 时间窗口
        let (c, m) = my_commits(&dir, Some("999"), "2026-12-10 10:45:00").unwrap();
        assert_eq!(m, Matched::Since("2026-12-10 10:45:00".into()));
        assert_eq!(c.iter().map(|c| c.subject.as_str()).collect::<Vec<_>>(), ["task#77 无关", "窗口内"]);
        // 没有任务号（本地条目）
        let (c, _) = my_commits(&dir, None, "2026-12-12 00:00:00").unwrap();
        assert_eq!(c.len(), 1);
        // 没配置 user.email → None
        g(&dir, &["config", "--unset", "user.email"], &[]);
        let no_global = std::env::var("GIT_CONFIG_GLOBAL").is_err();
        if no_global && git(&dir, &["config", "user.email"]).is_some_and(|s| s.trim().is_empty()) {
            assert!(my_commits(&dir, None, "2000-01-01").is_none());
        }
        assert!(my_commits(&dir.join("不存在"), None, "2000-01-01").is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 只关联了工作目录（没有 Claude 会话）的任务：预填照样按该目录取 git 提交
    #[test]
    fn prefill_uses_dir_only_task() {
        if !has_git() {
            eprintln!("跳过：没有 git");
            return;
        }
        let dir = std::env::temp_dir().join(format!("wm-git dironly {}", crate::claude::new_uuid()));
        std::fs::create_dir_all(&dir).unwrap();
        g(&dir, &["init", "-q"], &[]);
        g(&dir, &["config", "user.email", "me@example.com"], &[]);
        commit_at(&dir, "a.txt", "导出权限 #1301", "2026-12-15T09:00:00+08:00", "me@example.com");
        commit_at(&dir, "b.txt", "补测试 #1301", "2026-12-15T10:00:00+08:00", "me@example.com");

        let c = rusqlite::Connection::open_in_memory().unwrap();
        db::init(&c).unwrap();
        let m = db::create_memo(&c, &db::MemoInput {
            title: "订单列表加导出权限".into(), content: String::new(), r#type: "task".into(), status: "doing".into(), priority: "medium".into(),
            project_id: None, person_id: None, source_channel: String::new(), due_date: None, tags: String::new(), local_note: None,
        }).unwrap();
        assert!(memo_commits(m.work_dir.as_deref(), Some("1301"), "2000-01-01 00:00").is_none(), "没有目录 → 无提交");
        let dir_s = crate::claude::valid_work_dir(Some(&dir.to_string_lossy())).unwrap();
        let m = db::set_work_dir(&c, m.id, dir_s.as_deref()).unwrap();
        assert_eq!(m.claude_session_id, None);
        let (commits, matched) = memo_commits(m.work_dir.as_deref(), Some("1301"), "2000-01-01 00:00").unwrap();
        assert_eq!((commits.len(), matched.clone()), (2, Matched::TaskId));
        // 未配置 AI → 规则估算：1 段 1 小时 + 0.5
        let p = run(compute(None, (&m.title, &m.content, &m.local_note), &ZtHours::default(), Some((commits, matched))));
        assert_eq!((p.hours, p.source.as_str(), p.commits), (1.5, "rule", 2));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
