//! 会议记录：本地录音（recorder.rs）、会议数据（meeting / meeting_speaker / meeting_segment 表）、
//! 录音播放协议 wmrec（http://wmrec.localhost/<id>.wav，支持 Range）。实时转写与说话人粗标见 transcribe.rs，
//! 会后离线说话人分离与校正见 diarize.rs。
//! 录音文件：<app_data_dir>/meetings/<id>.wav，只在本机。

use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use rusqlite::{params, Connection, OptionalExtension, Row};
use serde::{Deserialize, Serialize};
use tauri::http::{Response, StatusCode};
use tauri::{AppHandle, Emitter, Manager, State};

use crate::ai::{self, prompts, Dict};
use crate::commands::Db;
use crate::db::{self, AiConfig, Memo, MemoInput, NOW};
use crate::recorder::{self, Recorder};
use crate::{diarize, models, transcribe};

#[derive(Debug, Serialize)]
pub struct Meeting {
    pub id: i64,
    pub title: String,
    pub project_id: Option<i64>,
    pub started_at: String,
    pub ended_at: Option<String>,
    pub duration_ms: i64,
    pub audio_file: String,
    /// recording | processing | done | failed
    pub status: String,
    pub summary: Option<String>,
    pub todos_json: Option<String>,
    /// 参会人数（用户填写，离线分离按此聚类），未填为 None
    pub speaker_count: Option<i64>,
    pub created_at: String,
}

#[derive(Debug, Serialize)]
pub struct Speaker {
    pub id: i64,
    pub idx: i64,
    pub label: String,
    pub person_id: Option<i64>,
}

#[derive(Debug, Serialize)]
pub struct Segment {
    pub id: i64,
    pub start_ms: i64,
    pub end_ms: i64,
    pub text: String,
    pub speaker_idx: Option<i64>,
}

#[derive(Debug, Serialize)]
pub struct MeetingDetail {
    pub meeting: Meeting,
    pub speakers: Vec<Speaker>,
    pub segments: Vec<Segment>,
}

const COLUMNS: &str = "id, title, project_id, started_at, ended_at, duration_ms, audio_file, status, summary, todos_json, created_at, speaker_count";

fn row_to_meeting(r: &Row) -> rusqlite::Result<Meeting> {
    Ok(Meeting {
        id: r.get(0)?,
        title: r.get(1)?,
        project_id: r.get(2)?,
        started_at: r.get(3)?,
        ended_at: r.get(4)?,
        duration_ms: r.get(5)?,
        audio_file: r.get(6)?,
        status: r.get(7)?,
        summary: r.get(8)?,
        todos_json: r.get(9)?,
        created_at: r.get(10)?,
        speaker_count: r.get(11)?,
    })
}

/// 16k / 16-bit 单声道：样本数 → 毫秒
fn samples_to_ms(n: u64) -> i64 {
    (n * 1000 / recorder::RATE as u64) as i64
}

pub fn get(conn: &Connection, id: i64) -> Result<Meeting, String> {
    conn.query_row(&format!("SELECT {COLUMNS} FROM meeting WHERE id = ?1"), [id], row_to_meeting)
        .optional()
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("会议 {id} 不存在"))
}

pub fn list(conn: &Connection) -> Result<Vec<Meeting>, String> {
    let mut st = conn.prepare(&format!("SELECT {COLUMNS} FROM meeting ORDER BY started_at DESC, id DESC")).map_err(|e| e.to_string())?;
    let rows = st.query_map([], row_to_meeting).map_err(|e| e.to_string())?;
    rows.collect::<Result<_, _>>().map_err(|e| e.to_string())
}

/// 新建一条录音中的会议，录音文件名为 <id>.wav
pub fn create(conn: &Connection, title: &str, project_id: Option<i64>, speaker_count: Option<i64>) -> Result<Meeting, String> {
    let title = match title.trim() {
        "" => "未命名会议",
        t => t,
    };
    check_count(speaker_count)?;
    conn.execute("INSERT INTO meeting (title, project_id, speaker_count) VALUES (?1, ?2, ?3)", params![title, project_id, speaker_count])
        .map_err(|e| if e.to_string().contains("FOREIGN KEY") { "项目不存在".to_string() } else { e.to_string() })?;
    let id = conn.last_insert_rowid();
    conn.execute("UPDATE meeting SET audio_file = ?2 WHERE id = ?1", params![id, format!("{id}.wav")]).map_err(|e| e.to_string())?;
    get(conn, id)
}

fn check_count(n: Option<i64>) -> Result<(), String> {
    match n {
        Some(n) if !(1..=100).contains(&n) => Err("参会人数需在 1–100 之间".into()),
        _ => Ok(()),
    }
}

/// 录音结束：写结束时间、时长与状态
pub fn finish(conn: &Connection, id: i64, duration_ms: i64, status: &str) -> Result<Meeting, String> {
    conn.execute(
        &format!("UPDATE meeting SET ended_at = {NOW}, duration_ms = ?2, status = ?3 WHERE id = ?1"),
        params![id, duration_ms, status],
    )
    .map_err(|e| e.to_string())?;
    get(conn, id)
}

pub fn detail(conn: &Connection, id: i64) -> Result<MeetingDetail, String> {
    let meeting = get(conn, id)?;
    let mut st = conn.prepare("SELECT id, idx, label, person_id FROM meeting_speaker WHERE meeting_id = ?1 ORDER BY idx").map_err(|e| e.to_string())?;
    let speakers = st
        .query_map([id], |r| Ok(Speaker { id: r.get(0)?, idx: r.get(1)?, label: r.get(2)?, person_id: r.get(3)? }))
        .map_err(|e| e.to_string())?
        .collect::<Result<_, _>>()
        .map_err(|e| e.to_string())?;
    let mut st = conn
        .prepare("SELECT id, start_ms, end_ms, text, speaker_idx FROM meeting_segment WHERE meeting_id = ?1 ORDER BY start_ms, id")
        .map_err(|e| e.to_string())?;
    let segments = st
        .query_map([id], |r| Ok(Segment { id: r.get(0)?, start_ms: r.get(1)?, end_ms: r.get(2)?, text: r.get(3)?, speaker_idx: r.get(4)? }))
        .map_err(|e| e.to_string())?
        .collect::<Result<_, _>>()
        .map_err(|e| e.to_string())?;
    Ok(MeetingDetail { meeting, speakers, segments })
}

/// 实时粗标的说话人名称，idx 从 0 起
pub fn speaker_label(idx: i64) -> String {
    format!("说话人{}", idx + 1)
}

pub fn add_speaker(conn: &Connection, meeting_id: i64, idx: i64, label: &str) -> Result<(), String> {
    conn.execute("INSERT INTO meeting_speaker (meeting_id, idx, label) VALUES (?1, ?2, ?3)", params![meeting_id, idx, label])
        .map(|_| ())
        .map_err(|e| e.to_string())
}

/// 写入一句转写，返回片段 id
pub fn add_segment(conn: &Connection, meeting_id: i64, u: &transcribe::Utterance) -> Result<i64, String> {
    conn.execute(
        "INSERT INTO meeting_segment (meeting_id, start_ms, end_ms, text, speaker_idx) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![meeting_id, u.start_ms, u.end_ms, u.text, u.speaker_idx],
    )
    .map_err(|e| e.to_string())?;
    Ok(conn.last_insert_rowid())
}

pub fn rename(conn: &Connection, id: i64, title: &str) -> Result<Meeting, String> {
    let title = title.trim();
    if title.is_empty() {
        return Err("会议标题不能为空".into());
    }
    if conn.execute("UPDATE meeting SET title = ?2 WHERE id = ?1", params![id, title]).map_err(|e| e.to_string())? == 0 {
        return Err(format!("会议 {id} 不存在"));
    }
    get(conn, id)
}

/// 改说话人名称并关联人员，整场会议生效（片段按 speaker_idx 引用说话人）。
/// label 为空时恢复默认的「说话人N」，person_id 为 None 时取消关联
pub fn set_speaker(conn: &Connection, meeting_id: i64, idx: i64, label: Option<&str>, person_id: Option<i64>) -> Result<Speaker, String> {
    let label = label.map(str::trim).filter(|l| !l.is_empty()).map(String::from).unwrap_or_else(|| speaker_label(idx));
    let n = conn
        .execute("UPDATE meeting_speaker SET label = ?3, person_id = ?4 WHERE meeting_id = ?1 AND idx = ?2", params![meeting_id, idx, label, person_id])
        .map_err(|e| if e.to_string().contains("FOREIGN KEY") { "人员不存在".to_string() } else { e.to_string() })?;
    if n == 0 {
        return Err("说话人不存在".into());
    }
    conn.query_row("SELECT id, idx, label, person_id FROM meeting_speaker WHERE meeting_id = ?1 AND idx = ?2", params![meeting_id, idx], |r| {
        Ok(Speaker { id: r.get(0)?, idx: r.get(1)?, label: r.get(2)?, person_id: r.get(3)? })
    })
    .map_err(|e| e.to_string())
}

/// 删除会议（说话人、片段由外键级联删除）及其录音文件
pub fn delete(conn: &Connection, dir: &Path, id: i64) -> Result<(), String> {
    let m = get(conn, id)?;
    conn.execute("DELETE FROM meeting WHERE id = ?1", [id]).map_err(|e| e.to_string())?;
    if let Some(p) = wav_path(dir, &m.audio_file) {
        let _ = std::fs::remove_file(p);
    }
    Ok(())
}

// ---------------------------------------------------------------- 离线校正

/// 读整段录音（16k / 16-bit 单声道）为 f32
pub fn read_wav(path: &Path) -> Result<Vec<f32>, String> {
    let r = hound::WavReader::open(path).map_err(|e| format!("读取录音失败：{e}"))?;
    r.into_samples::<i16>().map(|s| s.map(|v| v as f32 / 32768.0)).collect::<Result<_, _>>().map_err(|e| format!("读取录音失败：{e}"))
}

/// 用离线分离结果校正会议的说话人（算法见 diarize::plan）：在一个事务里重建 meeting_speaker、改写 meeting_segment.speaker_idx。
/// 出错时什么都不改；没有片段、或分离没有分出任何说话段（保留实时标签）时也不改，返回 0。返回校正后的说话人数
pub fn apply_correction(conn: &Connection, id: i64, turns: &[diarize::Turn]) -> Result<usize, String> {
    let e = |e: rusqlite::Error| e.to_string();
    let tx = conn.unchecked_transaction().map_err(e)?;
    let segs: Vec<diarize::OldSegment> = tx
        .prepare("SELECT id, start_ms, end_ms, speaker_idx FROM meeting_segment WHERE meeting_id = ?1 ORDER BY start_ms, id")
        .map_err(e)?
        .query_map([id], |r| Ok(diarize::OldSegment { id: r.get(0)?, start_ms: r.get(1)?, end_ms: r.get(2)?, speaker_idx: r.get(3)? }))
        .map_err(e)?
        .collect::<Result<_, _>>()
        .map_err(e)?;
    if segs.is_empty() || turns.is_empty() {
        return Ok(0);
    }
    let old: Vec<diarize::OldSpeaker> = tx
        .prepare("SELECT idx, label, person_id FROM meeting_speaker WHERE meeting_id = ?1")
        .map_err(e)?
        .query_map([id], |r| Ok(diarize::OldSpeaker { idx: r.get(0)?, label: r.get(1)?, person_id: r.get(2)? }))
        .map_err(e)?
        .collect::<Result<_, _>>()
        .map_err(e)?;
    let plan = diarize::plan(&segs, &old, turns, speaker_label)?;
    tx.execute("DELETE FROM meeting_speaker WHERE meeting_id = ?1", [id]).map_err(e)?;
    for sp in &plan.speakers {
        tx.execute("INSERT INTO meeting_speaker (meeting_id, idx, label, person_id) VALUES (?1, ?2, ?3, ?4)", params![id, sp.idx, sp.label, sp.person_id])
            .map_err(e)?;
    }
    for (sid, idx) in &plan.segments {
        tx.execute("UPDATE meeting_segment SET speaker_idx = ?2 WHERE id = ?1", params![sid, idx]).map_err(e)?;
    }
    tx.commit().map_err(e)?;
    Ok(plan.speakers.len())
}

// ---------------------------------------------------------------- AI 纪要与待办（第 7 步）

/// 转写超过这么多字符就按时间分段，先分别总结再合并（中文约 1 字 1 token，给提示词和输出留足余量）
pub const MINUTES_CHUNK_CHARS: usize = 12_000;
/// 纪要请求的超时：输入长、输出也长，比其他 AI 功能的 30 秒宽
const MINUTES_TIMEOUT: Duration = Duration::from_secs(180);

/// 一项会议待办（存在 meeting.todos_json）；index 为生成时的下标，转为任务后写入 memo_id
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Todo {
    pub index: usize,
    pub title: String,
    #[serde(default)]
    pub content: String,
    pub owner: Option<String>,
    pub project: Option<String>,
    pub due_date: Option<String>,
    pub quote: Option<String>,
    pub start_ms: Option<i64>,
    pub memo_id: Option<i64>,
}

/// AI 输出（模型原样，校验见 clean_todos）
#[derive(Debug, Default, Deserialize)]
pub struct MinutesOut {
    pub summary: Option<String>,
    pub todos: Option<Vec<TodoOut>>,
}

#[derive(Debug, Default, Deserialize)]
pub struct TodoOut {
    pub title: Option<String>,
    pub content: Option<String>,
    pub owner: Option<String>,
    pub project: Option<String>,
    pub due_date: Option<String>,
    pub quote: Option<String>,
    /// 原话所在行的时间（m:ss / h:mm:ss），换算为 start_ms
    pub time: Option<String>,
}

/// 转为任务前在前端改过的字段（整组传入，覆盖待办里的值）
#[derive(Debug, Default, Deserialize)]
pub struct TodoOverrides {
    pub title: String,
    pub person_id: Option<i64>,
    pub project_id: Option<i64>,
    pub due_date: Option<String>,
}

/// 毫秒 →「m:ss」或「h:mm:ss」（与前端 fmtMs 一致）
pub fn fmt_ms(ms: i64) -> String {
    let t = ms.max(0) / 1000;
    let (h, m, s) = (t / 3600, t % 3600 / 60, t % 60);
    if h > 0 { format!("{h}:{m:02}:{s:02}") } else { format!("{m}:{s:02}") }
}

/// 「m:ss」/「h:mm:ss」→ 毫秒（容忍转写里的「[m:ss]」写法：先去掉首尾方括号与空白）；格式不对返回 None
pub fn parse_time(s: &str) -> Option<i64> {
    let parts: Vec<&str> = s.trim_matches(|c: char| c == '[' || c == ']' || c.is_whitespace()).split(':').collect();
    if !(2..=3).contains(&parts.len()) || parts.iter().any(|p| p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit())) {
        return None;
    }
    let n: Vec<i64> = parts.iter().map(|p| p.parse().unwrap_or(0)).collect();
    if n[n.len() - 1] >= 60 || (n.len() == 3 && n[1] >= 60) {
        return None;
    }
    Some(n.iter().fold(0, |acc, v| acc * 60 + v) * 1000)
}

/// 说话人显示名：关联了人员用人员名，否则用 label；没有说话人为「未识别」
pub fn display_name(speakers: &[Speaker], people: &[db::DictItem], idx: Option<i64>) -> String {
    let Some(sp) = idx.and_then(|i| speakers.iter().find(|s| s.idx == i)) else { return "未识别".into() };
    sp.person_id.and_then(|pid| people.iter().find(|p| p.id == pid)).map_or_else(|| sp.label.clone(), |p| p.name.clone())
}

/// 发给 AI 的逐句文字：「[m:ss] [说话人] 文字」，按时间顺序
pub fn transcript_lines(d: &MeetingDetail, people: &[db::DictItem]) -> Vec<String> {
    d.segments.iter().map(|s| format!("[{}] [{}] {}", fmt_ms(s.start_ms), display_name(&d.speakers, people, s.speaker_idx), s.text.trim())).collect()
}

/// 按字符数把逐句文字切成若干段（不拆句，单句超长时独占一段）
pub fn chunk_lines(lines: &[String], max_chars: usize) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut cur_len = 0;
    for l in lines {
        let n = l.chars().count() + 1;
        if cur_len > 0 && cur_len + n > max_chars {
            out.push(std::mem::take(&mut cur));
            cur_len = 0;
        }
        if cur_len > 0 {
            cur.push('\n');
        }
        cur.push_str(l);
        cur_len += n;
    }
    if cur_len > 0 {
        out.push(cur);
    }
    out
}

/// 原话时间 → 最接近的句子开始时间（时间只精确到秒）；没有句子时按原值
fn snap_ms(ms: i64, starts: &[i64]) -> i64 {
    starts.iter().copied().min_by_key(|s| (s / 1000 * 1000 - ms).abs()).unwrap_or(ms)
}

/// 校验 AI 给的待办：没有标题的丢弃；owner / project 不在清单里置空（别名换成本名）；日期不合法置空；按顺序编 index
pub fn clean_todos(raw: Vec<TodoOut>, dict: &Dict, starts: &[i64]) -> Vec<Todo> {
    raw.into_iter()
        .filter_map(|t| {
            let title: String = ai::text(&t.title)?.chars().take(200).collect();
            Some(Todo {
                index: 0,
                title,
                content: ai::text(&t.content).unwrap_or_default(),
                owner: ai::text(&t.owner).and_then(|n| dict.person(&n)).map(|p| p.name.clone()),
                project: ai::text(&t.project).and_then(|n| dict.project(&n)).map(|p| p.name.clone()),
                due_date: ai::text(&t.due_date).filter(|d| ai::is_date(d)),
                quote: ai::text(&t.quote),
                start_ms: t.time.as_deref().and_then(parse_time).map(|ms| snap_ms(ms, starts)),
                memo_id: None,
            })
        })
        .enumerate()
        .map(|(i, t)| Todo { index: i, ..t })
        .collect()
}

/// 标题规范化：去掉首尾空白与标点、忽略大小写
fn norm_title(s: &str) -> String {
    s.trim_matches(|c: char| !c.is_alphanumeric()).to_lowercase()
}

/// 重新生成时合并待办：旧列表中已转为任务的原样保留在前，与其同名的新待办丢弃，其余追加；整体重新编 index
pub fn merge_todos(old: Vec<Todo>, new: Vec<Todo>) -> Vec<Todo> {
    let kept: Vec<Todo> = old.into_iter().filter(|t| t.memo_id.is_some()).collect();
    let titles: Vec<String> = kept.iter().map(|t| norm_title(&t.title)).collect();
    kept.into_iter()
        .chain(new.into_iter().filter(|t| !titles.contains(&norm_title(&t.title))))
        .enumerate()
        .map(|(i, t)| Todo { index: i, ..t })
        .collect()
}

/// 会议日期（含星期），用于换算「下周五」等相对日期
fn meeting_date(conn: &Connection, started_at: &str) -> Result<String, String> {
    let date: String = started_at.chars().take(10).collect();
    let w: Option<i64> = conn.query_row("SELECT CAST(strftime('%w', ?1) AS INTEGER)", [&date], |r| r.get(0)).map_err(|e| e.to_string())?;
    Ok(match w {
        Some(w) => format!("{date}（星期{}）", ["日", "一", "二", "三", "四", "五", "六"][w as usize % 7]),
        None => date,
    })
}

/// 生成纪要与待办并写库（覆盖纪要；待办见 merge_todos）；锁不跨 await。done 的会议可以总结，
/// failed（校正失败）的会议实时标签还在，有转写文字也可以总结
pub async fn summarize(db: &Db, cfg: &AiConfig, id: i64) -> Result<Meeting, String> {
    let (date, lines, dict, starts) = {
        let conn = db.lock().map_err(|e| e.to_string())?;
        let d = detail(&conn, id)?;
        match d.meeting.status.as_str() {
            "recording" => return Err("会议正在录音，结束后才能生成纪要".into()),
            "processing" => return Err("会议正在校正说话人，完成后才能生成纪要".into()),
            _ => {} // done / failed
        }
        if d.segments.is_empty() {
            return Err("这场会议没有转写出文字，无法生成纪要".into());
        }
        let lines = transcript_lines(&d, &db::list_dict(&conn, "person", true)?);
        let starts: Vec<i64> = d.segments.iter().map(|s| s.start_ms).collect();
        (meeting_date(&conn, &d.meeting.started_at)?, lines, Dict::load(&conn)?, starts)
    };
    let system = prompts::meeting_minutes(&date, &dict.prompt());
    let chunks = chunk_lines(&lines, MINUTES_CHUNK_CHARS);
    let n = chunks.len();
    let mut summaries = Vec::new();
    let mut raw_todos = Vec::new();
    for (i, c) in chunks.iter().enumerate() {
        let user = if n > 1 { format!("（以下为会议第 {}/{n} 段，按时间顺序）\n{c}", i + 1) } else { c.clone() };
        let out: MinutesOut = ai::parse(&ai::chat(cfg, &system, &user, true, MINUTES_TIMEOUT).await?)?;
        summaries.push(ai::text(&out.summary).unwrap_or_default());
        raw_todos.extend(out.todos.unwrap_or_default());
    }
    let summary = if n > 1 {
        let user = summaries.iter().enumerate().map(|(i, s)| format!("# 第 {} 段\n{s}", i + 1)).collect::<Vec<_>>().join("\n\n");
        let out: MinutesOut = ai::parse(&ai::chat(cfg, prompts::MEETING_MERGE, &user, true, MINUTES_TIMEOUT).await?)?;
        ai::text(&out.summary).unwrap_or_default()
    } else {
        summaries.pop().unwrap_or_default()
    };
    let todos = clean_todos(raw_todos, &dict, &starts);
    let conn = db.lock().map_err(|e| e.to_string())?;
    // 生成期间可能有待办被转为任务，所以在拿锁后再读旧列表
    let old = get(&conn, id)?.todos_json.and_then(|j| serde_json::from_str::<Vec<Todo>>(&j).ok()).unwrap_or_default();
    let json = serde_json::to_string(&merge_todos(old, todos)).map_err(|e| e.to_string())?;
    conn.execute("UPDATE meeting SET summary = ?2, todos_json = ?3 WHERE id = ?1", params![id, summary, json]).map_err(|e| e.to_string())?;
    get(&conn, id)
}

fn load_todos(m: &Meeting) -> Result<Vec<Todo>, String> {
    let json = m.todos_json.as_deref().ok_or("这场会议还没有生成待办")?;
    serde_json::from_str(json).map_err(|e| format!("待办数据损坏：{e}"))
}

/// 任务内容：待办说明 + 来源（会议标题与时间）+ 原话
pub fn todo_content(t: &Todo, meeting_title: &str) -> String {
    let mut parts = Vec::new();
    if !t.content.is_empty() {
        parts.push(t.content.clone());
    }
    parts.push(match t.start_ms {
        Some(ms) => format!("来自会议《{meeting_title}》 {}", fmt_ms(ms)),
        None => format!("来自会议《{meeting_title}》"),
    });
    if let Some(q) = &t.quote {
        parts.push(format!("> {q}"));
    }
    parts.join("\n\n")
}

/// 把一项待办转为任务（task / todo），回写 memo_id；已转过且任务还在时直接返回那条任务
pub fn todo_to_memo(conn: &Connection, meeting_id: i64, index: usize, ov: Option<&TodoOverrides>) -> Result<Memo, String> {
    let m = get(conn, meeting_id)?;
    let mut todos = load_todos(&m)?;
    let t = todos.iter_mut().find(|t| t.index == index).ok_or("待办不存在")?;
    if let Some(memo) = t.memo_id.and_then(|mid| db::get_memo(conn, mid).ok()) {
        return Ok(memo);
    }
    let (title, person_id, project_id, due_date) = match ov {
        Some(o) => {
            let due = o.due_date.as_deref().map(str::trim).filter(|d| !d.is_empty()).map(String::from);
            if due.as_deref().is_some_and(|d| !ai::is_date(d)) {
                return Err("截止日期格式不正确".into());
            }
            (o.title.clone(), o.person_id, o.project_id, due)
        }
        None => {
            let dict = Dict::load(conn)?;
            let pid = t.owner.as_deref().and_then(|n| dict.person(n)).map(|p| p.id);
            let prj = t.project.as_deref().and_then(|n| dict.project(n)).map(|p| p.id);
            (t.title.clone(), pid, prj, t.due_date.clone())
        }
    };
    let input = MemoInput {
        title,
        content: todo_content(t, &m.title),
        r#type: "task".into(),
        status: "todo".into(),
        priority: "medium".into(),
        project_id,
        person_id,
        source_channel: "会议".into(),
        due_date,
        tags: String::new(),
        local_note: None,
    };
    let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
    let memo = db::create_memo(&tx, &input)?;
    t.memo_id = Some(memo.id);
    let json = serde_json::to_string(&todos).map_err(|e| e.to_string())?;
    tx.execute("UPDATE meeting SET todos_json = ?2 WHERE id = ?1", params![meeting_id, json]).map_err(|e| e.to_string())?;
    tx.commit().map_err(|e| e.to_string())?;
    Ok(memo)
}

// ---------------------------------------------------------------- 崩溃恢复

/// 未 finalize 的 wav（hound 只在 finalize 时写长度）：按文件实际大小改写 RIFF 与 data 块长度，返回 data 字节数
pub fn repair_wav(path: &Path) -> std::io::Result<u64> {
    let bad = || std::io::Error::new(std::io::ErrorKind::InvalidData, "不是 wav 文件");
    let mut f = std::fs::OpenOptions::new().read(true).write(true).open(path)?;
    let len = f.metadata()?.len();
    let mut head = [0u8; 12];
    f.read_exact(&mut head)?;
    if &head[0..4] != b"RIFF" || &head[8..12] != b"WAVE" {
        return Err(bad());
    }
    let mut off = 12u64;
    let data_start = loop {
        let mut ch = [0u8; 8];
        f.seek(SeekFrom::Start(off))?;
        f.read_exact(&mut ch)?;
        if &ch[0..4] == b"data" {
            break off + 8;
        }
        let size = u32::from_le_bytes(ch[4..8].try_into().unwrap()) as u64;
        off += 8 + size + (size & 1);
        if off + 8 > len {
            return Err(bad());
        }
    };
    let data_len = (len - data_start) & !1; // 16-bit 单声道：块对齐 2 字节
    f.set_len(data_start + data_len)?;
    f.seek(SeekFrom::Start(4))?;
    f.write_all(&((data_start + data_len - 8) as u32).to_le_bytes())?;
    f.seek(SeekFrom::Start(data_start - 4))?;
    f.write_all(&(data_len as u32).to_le_bytes())?;
    Ok(data_len)
}

/// 启动时调用（此时不可能有录音在进行）：上次异常退出留下的 status=recording 会议，
/// 修复 wav 头后按实际时长改为 done；没有可用录音的改为 failed。
/// status=processing（离线校正没做完）的直接改为 done、保留实时标签：校正是单个事务，数据一致；
/// 不自动重跑，免得启动就占满 CPU，或校正本身导致的崩溃反复出现，需要时用 meeting_rediarize 手动重来。返回修复的条数
pub fn recover(conn: &Connection, dir: &Path) -> Result<usize, String> {
    let mut st = conn.prepare("SELECT id, audio_file FROM meeting WHERE status = 'recording'").map_err(|e| e.to_string())?;
    let stale: Vec<(i64, String)> = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).map_err(|e| e.to_string())?.collect::<Result<_, _>>().map_err(|e| e.to_string())?;
    for (id, file) in &stale {
        let bytes = wav_path(dir, file).and_then(|p| repair_wav(&p).ok()).unwrap_or(0);
        let ms = samples_to_ms(bytes / 2);
        conn.execute(
            "UPDATE meeting SET duration_ms = ?2, status = ?3,
               ended_at = strftime('%Y-%m-%dT%H:%M:%S', started_at, '+' || (?2 / 1000) || ' seconds') WHERE id = ?1",
            params![id, ms, if ms > 0 { "done" } else { "failed" }],
        )
        .map_err(|e| e.to_string())?;
    }
    let processing = conn.execute("UPDATE meeting SET status = 'done' WHERE status = 'processing'", []).map_err(|e| e.to_string())?;
    Ok(stale.len() + processing)
}

// ---------------------------------------------------------------- wmrec 协议

/// 单次响应最多返回的字节数（约 1 分钟录音），不把整个文件读进内存
const CHUNK: u64 = 2 * 1024 * 1024;

/// GUI：app_data_dir/meetings
pub fn dir_of_app(app: &AppHandle) -> Result<PathBuf, String> {
    Ok(app.path().app_data_dir().map_err(|e| e.to_string())?.join("meetings"))
}

/// 文件名只能是 <正整数>.wav
pub fn valid_name(name: &str) -> bool {
    name.strip_suffix(".wav").is_some_and(|id| !id.is_empty() && id.len() <= 18 && id.bytes().all(|b| b.is_ascii_digit()) && !id.starts_with('0'))
}

fn wav_path(dir: &Path, name: &str) -> Option<PathBuf> {
    valid_name(name).then(|| dir.join(name))
}

/// Range 头 → 闭区间 [start, end]；无 Range 视为 bytes=0-；不支持多段；越界或格式错误返回 Err（416）
pub fn parse_range(header: Option<&str>, total: u64) -> Result<(u64, u64), ()> {
    let spec = match header {
        None => "0-",
        Some(h) => h.trim().strip_prefix("bytes=").ok_or(())?,
    };
    if spec.contains(',') || total == 0 {
        return Err(());
    }
    let (a, b) = spec.split_once('-').ok_or(())?;
    let num = |s: &str| s.trim().parse::<u64>().map_err(|_| ());
    let (start, end) = match (a.trim().is_empty(), b.trim().is_empty()) {
        (true, false) => {
            let n = num(b)?;
            if n == 0 {
                return Err(());
            }
            (total.saturating_sub(n), total - 1)
        }
        (false, true) => (num(a)?, total - 1),
        (false, false) => (num(a)?, num(b)?.min(total - 1)),
        (true, true) => return Err(()),
    };
    if start >= total || start > end {
        return Err(());
    }
    Ok((start, end))
}

/// wmrec 协议：路径 /<id>.wav；非法路径 403，不存在 404，Range 越界 416，否则 206
pub fn serve(dir: &Path, uri_path: &str, range: Option<&str>) -> Response<Vec<u8>> {
    let text = |code: StatusCode, msg: &str| {
        Response::builder().status(code).header("Content-Type", "text/plain").body(msg.as_bytes().to_vec()).unwrap()
    };
    let Some(path) = wav_path(dir, uri_path.strip_prefix('/').unwrap_or("")) else {
        return text(StatusCode::FORBIDDEN, "forbidden");
    };
    let Ok(mut f) = File::open(&path) else {
        return text(StatusCode::NOT_FOUND, "not found");
    };
    let total = f.metadata().map(|m| m.len()).unwrap_or(0);
    let Ok((start, end)) = parse_range(range, total) else {
        return Response::builder()
            .status(StatusCode::RANGE_NOT_SATISFIABLE)
            .header("Content-Range", format!("bytes */{total}"))
            .body(Vec::new())
            .unwrap();
    };
    let end = end.min(start + CHUNK - 1);
    let mut body = vec![0u8; (end - start + 1) as usize];
    if f.seek(SeekFrom::Start(start)).and_then(|_| f.read_exact(&mut body)).is_err() {
        return text(StatusCode::INTERNAL_SERVER_ERROR, "read error");
    }
    Response::builder()
        .status(StatusCode::PARTIAL_CONTENT)
        .header("Content-Type", "audio/wav")
        .header("Accept-Ranges", "bytes")
        .header("Content-Range", format!("bytes {start}-{end}/{total}"))
        .header("Content-Length", body.len().to_string())
        .body(body)
        .unwrap()
}

// ---------------------------------------------------------------- 命令

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct LevelPayload {
    meeting_id: i64,
    rms: f32,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct SilentPayload {
    meeting_id: i64,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct SegmentPayload {
    meeting_id: i64,
    id: i64,
    start_ms: i64,
    end_ms: i64,
    text: String,
    speaker_idx: Option<i64>,
    speaker_label: Option<String>,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct SpeakerPayload {
    meeting_id: i64,
    idx: i64,
    label: String,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct StatePayload {
    meeting_id: i64,
    status: &'static str,
    reason: String,
    /// 离线校正进度 0..1（只有 processing 有）
    #[serde(skip_serializing_if = "Option::is_none")]
    progress: Option<f32>,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct CorrectedPayload {
    meeting_id: i64,
}

/// 离线校正进度最快这么久推送一次
const PROGRESS_EVERY: Duration = Duration::from_millis(500);

fn lock<'a>(db: &'a State<'_, Db>) -> Result<std::sync::MutexGuard<'a, Connection>, String> {
    db.lock().map_err(|e| e.to_string())
}

/// 每句转写：新说话人写 meeting_speaker 并推送 meeting://speaker，片段写 meeting_segment 并推送 meeting://segment
fn on_utterance(app: &AppHandle, meeting_id: i64, u: transcribe::Utterance) {
    let db = app.state::<Db>();
    let Ok(conn) = lock(&db) else { return };
    let label = u.speaker_idx.map(speaker_label);
    if let (true, Some(idx), Some(l)) = (u.new_speaker, u.speaker_idx, &label) {
        if add_speaker(&conn, meeting_id, idx, l).is_ok() {
            let _ = app.emit("meeting://speaker", SpeakerPayload { meeting_id, idx, label: l.clone() });
        }
    }
    let Ok(id) = add_segment(&conn, meeting_id, &u) else { return };
    drop(conn);
    let _ = app.emit(
        "meeting://segment",
        SegmentPayload { meeting_id, id, start_ms: u.start_ms, end_ms: u.end_ms, text: u.text, speaker_idx: u.speaker_idx, speaker_label: label },
    );
}

fn start(app: &AppHandle, title: &str, project_id: Option<i64>, speaker_count: Option<i64>) -> Result<Meeting, String> {
    let (db, rec) = (app.state::<Db>(), app.state::<Recorder>());
    if rec.current().is_some() {
        return Err("已有会议正在录音，请先停止".into());
    }
    let paths = models::model_paths(&models::root_of_app(app)?).map_err(|_| "请先在设置中下载会议转写模型".to_string())?;
    let dir = dir_of_app(app)?;
    std::fs::create_dir_all(&dir).map_err(|e| format!("创建录音目录失败：{e}"))?;
    let m = create(&*lock(&db)?, title, project_id, speaker_count)?;
    let id = m.id;
    let emitter = app.clone();
    let on_event = Box::new(move |e: recorder::Event| {
        let _ = match e {
            recorder::Event::Level(rms) => emitter.emit("meeting://level", LevelPayload { meeting_id: id, rms }),
            recorder::Event::Silent => emitter.emit("meeting://silent", SilentPayload { meeting_id: id }),
            // 麦克风中途断开：录音线程随后退出，另起线程走正常停止流程（stop 会等录音线程结束）
            recorder::Event::Lost(reason) => {
                let app = emitter.clone();
                std::thread::spawn(move || {
                    let _ = stop(&app, id);
                    let _ = app.emit("meeting://state", StatePayload { meeting_id: id, status: "stopped", reason, progress: None });
                });
                Ok(())
            }
        };
    });
    // 录音与转写一起成功或一起失败：先在工作线程加载模型，再打开麦克风
    let app2 = app.clone();
    let started = transcribe::spawn(paths, Box::new(move |u| on_utterance(&app2, id, u)))
        .and_then(|sink| rec.start(id, dir.join(&m.audio_file), on_event, Some(sink)));
    if let Err(e) = started {
        let _ = lock(&db)?.execute("DELETE FROM meeting WHERE id = ?1", [id]);
        return Err(e);
    }
    Ok(m)
}

/// 后台线程：离线分离整段录音并校正实时标签。成功（或没有分出说话段，保留实时标签）设为 done 并推送 meeting://corrected；
/// 失败设为 failed，实时标签、录音和文字都不动（仍可生成纪要）。最后推送 meeting://state（done / failed，失败原因在 reason）
fn spawn_correction(app: AppHandle, id: i64) {
    let _ = app.emit("meeting://state", StatePayload { meeting_id: id, status: "processing", reason: String::new(), progress: Some(0.0) });
    std::thread::spawn(move || {
        let turns = correct(&app, id);
        let r = lock(&app.state::<Db>()).and_then(|conn| settle_correction(&conn, id, turns));
        let status = if r.is_ok() { "done" } else { "failed" };
        if r.is_ok() {
            let _ = app.emit("meeting://corrected", CorrectedPayload { meeting_id: id });
        }
        let _ = app.emit("meeting://state", StatePayload { meeting_id: id, status, reason: r.err().unwrap_or_default(), progress: None });
    });
}

/// 离线分离整段录音，返回说话段（写库见 settle_correction）；没有转写文字时不分离，返回空
fn correct(app: &AppHandle, id: i64) -> Result<Vec<diarize::Turn>, String> {
    let db = app.state::<Db>();
    let (m, n): (Meeting, i64) = {
        let conn = lock(&db)?;
        let n = conn.query_row("SELECT count(*) FROM meeting_segment WHERE meeting_id = ?1", [id], |r| r.get(0)).map_err(|e| e.to_string())?;
        (get(&conn, id)?, n)
    };
    if n == 0 {
        return Ok(Vec::new()); // 没有转写文字，不用校正
    }
    let paths = models::model_paths(&models::root_of_app(app)?)?;
    let samples = read_wav(&wav_path(&dir_of_app(app)?, &m.audio_file).ok_or("录音文件名无效")?)?;
    let mut last = Instant::now();
    diarize::run(&paths, &samples, m.speaker_count, diarize::CLUSTER_THRESHOLD, &mut |p| {
        if last.elapsed() >= PROGRESS_EVERY {
            last = Instant::now();
            let _ = app.emit("meeting://state", StatePayload { meeting_id: id, status: "processing", reason: String::new(), progress: Some(p) });
        }
    })
}

/// 校正结束：分离结果写库（apply_correction），成功或没有分出说话段（保留实时标签）设为 done，出错设为 failed（实时标签不动）
pub fn settle_correction(conn: &Connection, id: i64, turns: Result<Vec<diarize::Turn>, String>) -> Result<(), String> {
    let r = turns.and_then(|t| apply_correction(conn, id, &t).map(|_| ()));
    let status = if r.is_ok() { "done" } else { "failed" };
    conn.execute("UPDATE meeting SET status = ?2 WHERE id = ?1", params![id, status]).map_err(|e| e.to_string())?;
    r
}

/// 停止录音（等 VAD 剩余音频识别完），会议转为 processing 并在后台做离线校正
fn stop(app: &AppHandle, id: i64) -> Result<Meeting, String> {
    let db = app.state::<Db>();
    match app.state::<Recorder>().stop(id) {
        Ok(n) => {
            let m = finish(&*lock(&db)?, id, samples_to_ms(n), "processing")?;
            spawn_correction(app.clone(), id);
            Ok(m)
        }
        Err(e) => {
            mark_failed(&*lock(&db)?, id)?;
            Err(e)
        }
    }
}

/// 停止出错：仍在录音中的会议标为 failed、时长 0。条件更新，不覆盖另一个 stop 已写入的 processing 与时长
fn mark_failed(conn: &Connection, id: i64) -> Result<(), String> {
    conn.execute(&format!("UPDATE meeting SET ended_at = {NOW}, duration_ms = 0, status = 'failed' WHERE id = ?1 AND status = 'recording'"), [id])
        .map(|_| ())
        .map_err(|e| e.to_string())
}

/// 重新做离线校正（例如用户填了正确的参会人数）：speaker_count 覆盖已存的人数（None 为自动判断）。
/// 录音中或正在校正时报错
fn rediarize(app: &AppHandle, id: i64, speaker_count: Option<i64>) -> Result<Meeting, String> {
    check_count(speaker_count)?;
    models::model_paths(&models::root_of_app(app)?).map_err(|_| "请先在设置中下载会议转写模型".to_string())?;
    let db = app.state::<Db>();
    let conn = lock(&db)?;
    let n = conn
        .execute("UPDATE meeting SET status = 'processing', speaker_count = ?2 WHERE id = ?1 AND status IN ('done', 'failed')", params![id, speaker_count])
        .map_err(|e| e.to_string())?;
    let m = get(&conn, id)?;
    if n == 0 {
        return Err("会议正在录音或校正中，请稍后再试".into());
    }
    drop(conn);
    spawn_correction(app.clone(), id);
    Ok(m)
}

/// 新建会议并开始录音与实时转写（需转写模型就绪）。电平经 meeting://level、开头约 3 秒全零经 meeting://silent、
/// 每句转写经 meeting://segment、新说话人经 meeting://speaker、麦克风中途断开经 meeting://state 推送。
/// 加载模型、打开麦克风较慢，放到阻塞线程
#[tauri::command]
pub async fn meeting_start(app: AppHandle, title: String, project_id: Option<i64>, speaker_count: Option<i64>) -> Result<Meeting, String> {
    tauri::async_runtime::spawn_blocking(move || start(&app, &title, project_id, speaker_count)).await.map_err(|e| e.to_string())?
}

/// 停止时要等最后一句识别完，放到阻塞线程。返回时会议为 processing，离线校正在后台进行：
/// 进度经 meeting://state {status:'processing', progress}，完成推送 meeting://corrected，最后 meeting://state done / failed
#[tauri::command]
pub async fn meeting_stop(app: AppHandle, id: i64) -> Result<Meeting, String> {
    tauri::async_runtime::spawn_blocking(move || stop(&app, id)).await.map_err(|e| e.to_string())?
}

/// 后端实际在录音的会议 id（没有为 None）：前端接上录音前确认。开始录音时会短暂持锁，放到异步命令里不卡界面
#[tauri::command]
pub async fn meeting_recording_id(rec: State<'_, Recorder>) -> Result<Option<i64>, String> {
    Ok(rec.current())
}

#[tauri::command]
pub fn meeting_list(db: State<'_, Db>) -> Result<Vec<Meeting>, String> {
    list(&*lock(&db)?)
}

#[tauri::command]
pub fn meeting_get(db: State<'_, Db>, id: i64) -> Result<MeetingDetail, String> {
    detail(&*lock(&db)?, id)
}

#[tauri::command]
pub fn meeting_rename(db: State<'_, Db>, id: i64, title: String) -> Result<Meeting, String> {
    rename(&*lock(&db)?, id, &title)
}

/// 说话人改名 / 关联人员（整场会议生效）
#[tauri::command]
pub fn meeting_speaker_set(db: State<'_, Db>, meeting_id: i64, idx: i64, label: Option<String>, person_id: Option<i64>) -> Result<Speaker, String> {
    set_speaker(&*lock(&db)?, meeting_id, idx, label.as_deref(), person_id)
}

/// 手动重新校正说话人（后台进行，事件同 meeting_stop）
#[tauri::command]
pub fn meeting_rediarize(app: AppHandle, id: i64, speaker_count: Option<i64>) -> Result<Meeting, String> {
    rediarize(&app, id, speaker_count)
}

/// AI 生成纪要与待办（覆盖原有的），返回更新后的会议；转写文字发给设置里的 AI 接口，音频不出本机
#[tauri::command]
pub async fn meeting_summarize(db: State<'_, Db>, id: i64) -> Result<Meeting, String> {
    let (cfg, _) = ai::prepare(&db)?;
    summarize(&db, &cfg, id).await
}

/// 把纪要里的一项待办转为任务；overrides 为前端改过的标题、提出人、项目、截止日期
#[tauri::command]
pub fn meeting_todo_to_memo(db: State<'_, Db>, meeting_id: i64, index: usize, overrides: Option<TodoOverrides>) -> Result<Memo, String> {
    todo_to_memo(&*lock(&db)?, meeting_id, index, overrides.as_ref())
}

#[tauri::command]
pub fn meeting_delete(app: AppHandle, db: State<'_, Db>, rec: State<'_, Recorder>, id: i64) -> Result<(), String> {
    if rec.current() == Some(id) {
        return Err("会议正在录音，请先停止".into());
    }
    if get(&*lock(&db)?, id)?.status == "processing" {
        return Err("会议正在校正说话人，请稍后再删".into());
    }
    delete(&*lock(&db)?, &dir_of_app(&app)?, id)
}

#[cfg(test)]
mod tests {
    use sherpa_onnx::{OfflineRecognizer, OfflineRecognizerConfig, OfflineSenseVoiceModelConfig, Wave};

    /// 需设置 WM_SHERPA_MODEL_DIR 指向解压后的 SenseVoice 模型目录（含 model.int8.onnx、tokens.txt、test_wavs/）；未设置则跳过
    #[test]
    fn sense_voice_recognizes_sample_wav() {
        let Ok(dir) = std::env::var("WM_SHERPA_MODEL_DIR") else {
            return;
        };
        let dir = std::path::Path::new(&dir);
        let path = |name: &str| dir.join(name).to_string_lossy().into_owned();

        let mut config = OfflineRecognizerConfig::default();
        config.model_config.sense_voice = OfflineSenseVoiceModelConfig {
            model: Some(path("model.int8.onnx")),
            language: Some("auto".into()),
            use_itn: true,
        };
        config.model_config.tokens = Some(path("tokens.txt"));

        let recognizer = OfflineRecognizer::create(&config).expect("create recognizer");
        let wave = Wave::read(&path("test_wavs/zh.wav")).expect("read wave");
        let stream = recognizer.create_stream();
        stream.accept_waveform(wave.sample_rate(), wave.samples());
        recognizer.decode(&stream);
        let text = stream.get_result().expect("result").text;
        println!("识别结果: {text}");
        assert!(!text.trim().is_empty());
    }
}

#[cfg(test)]
mod store_tests {
    use super::*;

    fn conn() -> Connection {
        let c = Connection::open_in_memory().unwrap();
        crate::db::init(&c).unwrap();
        c
    }

    fn tmp() -> PathBuf {
        let d = std::env::temp_dir().join(format!("wm-meet-{}", crate::claude::new_uuid()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn write_wav(path: &Path, n: usize) {
        let mut w = hound::WavWriter::create(path, recorder::wav_spec()).unwrap();
        for i in 0..n {
            w.write_sample((i % 1000) as i16).unwrap();
        }
        w.finalize().unwrap();
    }

    #[test]
    fn crud_and_delete_cascades() {
        let c = conn();
        let dir = tmp();
        let pid = crate::db::ensure_dict_item(&c, "project", "项目A").unwrap();
        let m = create(&c, " 周会 ", Some(pid), None).unwrap();
        assert_eq!((m.title.as_str(), m.status.as_str(), m.audio_file.clone(), m.project_id), ("周会", "recording", format!("{}.wav", m.id), Some(pid)));
        assert!(m.ended_at.is_none() && !m.started_at.is_empty() && !m.created_at.is_empty());
        assert!(create(&c, "x", Some(9999), None).unwrap_err().contains("项目不存在"));
        assert_eq!(create(&c, "  ", None, None).unwrap().title, "未命名会议");

        let f = finish(&c, m.id, 61_500, "done").unwrap();
        assert_eq!((f.status.as_str(), f.duration_ms), ("done", 61_500));
        assert!(f.ended_at.is_some());
        assert_eq!(rename(&c, m.id, "评审会").unwrap().title, "评审会");
        assert!(rename(&c, m.id, " ").is_err());
        assert!(rename(&c, 9999, "x").is_err());
        assert_eq!(list(&c).unwrap().len(), 2);

        c.execute("INSERT INTO meeting_speaker (meeting_id, idx, label) VALUES (?1, 0, '说话人 1'), (?1, 1, '说话人 2')", [m.id]).unwrap();
        assert!(c.execute("INSERT INTO meeting_speaker (meeting_id, idx, label) VALUES (?1, 1, '重复')", [m.id]).is_err(), "UNIQUE(meeting_id, idx)");
        c.execute("INSERT INTO meeting_segment (meeting_id, start_ms, end_ms, text, speaker_idx) VALUES (?1, 5000, 6000, '第二句', 1), (?1, 0, 1200, '第一句', 0)", [m.id]).unwrap();
        let d = detail(&c, m.id).unwrap();
        assert_eq!(d.speakers.len(), 2);
        assert_eq!(d.segments.iter().map(|s| s.text.as_str()).collect::<Vec<_>>(), ["第一句", "第二句"], "按开始时间排序");

        write_wav(&dir.join(&m.audio_file), 100);
        delete(&c, &dir, m.id).unwrap();
        assert!(get(&c, m.id).is_err());
        assert!(!dir.join(&m.audio_file).exists(), "录音文件已删除");
        let left: i64 = c.query_row("SELECT (SELECT count(*) FROM meeting_speaker) + (SELECT count(*) FROM meeting_segment)", [], |r| r.get(0)).unwrap();
        assert_eq!(left, 0, "说话人与片段级联删除");
        assert!(delete(&c, &dir, m.id).is_err());
        // 删除项目：会议的 project_id 置空
        let m2 = create(&c, "y", Some(pid), None).unwrap();
        c.execute("DELETE FROM memo", []).unwrap();
        crate::db::delete_dict_item(&c, "project", pid).unwrap();
        assert_eq!(get(&c, m2.id).unwrap().project_id, None);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn realtime_speaker_and_segment_rows() {
        let c = conn();
        let m = create(&c, "周会", None, None).unwrap();
        add_speaker(&c, m.id, 0, &speaker_label(0)).unwrap();
        let u = |s, e, t: &str, sp| transcribe::Utterance { start_ms: s, end_ms: e, text: t.into(), speaker_idx: sp, new_speaker: false };
        let a = add_segment(&c, m.id, &u(1200, 3400, "第一句。", Some(0))).unwrap();
        let b = add_segment(&c, m.id, &u(0, 800, "嗯。", None)).unwrap();
        assert!(b > a);
        let d = detail(&c, m.id).unwrap();
        assert_eq!(d.speakers[0].label, "说话人1");
        assert_eq!(d.segments.iter().map(|s| (s.id, s.speaker_idx)).collect::<Vec<_>>(), [(b, None), (a, Some(0))]);
    }

    #[test]
    fn set_speaker_renames_and_links_person() {
        let c = conn();
        let pid = crate::db::ensure_dict_item(&c, "person", "张三").unwrap();
        let m = create(&c, "周会", None, None).unwrap();
        let other = create(&c, "别的会", None, None).unwrap();
        add_speaker(&c, m.id, 0, &speaker_label(0)).unwrap();
        add_speaker(&c, m.id, 1, &speaker_label(1)).unwrap();
        add_speaker(&c, other.id, 1, &speaker_label(1)).unwrap();

        let s = set_speaker(&c, m.id, 1, Some(" 产品经理 "), Some(pid)).unwrap();
        assert_eq!((s.idx, s.label.as_str(), s.person_id), (1, "产品经理", Some(pid)));
        assert_eq!(speaker_rows(&c, m.id), [(0, "说话人1".into(), None), (1, "产品经理".into(), Some(pid))]);
        assert_eq!(speaker_rows(&c, other.id), [(1, "说话人2".into(), None)], "别的会议不动");
        // 名称留空恢复默认，人员为 None 取消关联
        assert_eq!(set_speaker(&c, m.id, 1, Some("  "), Some(pid)).unwrap().label, "说话人2");
        assert_eq!(set_speaker(&c, m.id, 1, None, None).unwrap().person_id, None);
        assert!(set_speaker(&c, m.id, 5, None, None).unwrap_err().contains("说话人不存在"));
        assert!(set_speaker(&c, m.id, 0, None, Some(9999)).unwrap_err().contains("人员不存在"));
        assert_eq!(speaker_rows(&c, m.id)[0], (0, "说话人1".into(), None), "失败不改动");
    }

    #[test]
    fn recover_repairs_unfinalized_wav() {
        let c = conn();
        let dir = tmp();
        // 模拟异常退出：wav 头的长度还是占位的 0，末尾还有半个样本
        let m = create(&c, "崩溃的会", None, None).unwrap();
        let path = dir.join(&m.audio_file);
        write_wav(&path, 24_000);
        let mut b = std::fs::read(&path).unwrap();
        let data = b.windows(4).position(|w| w == b"data").unwrap();
        b[4..8].copy_from_slice(&0u32.to_le_bytes());
        b[data + 4..data + 8].copy_from_slice(&0u32.to_le_bytes());
        b.push(7);
        std::fs::write(&path, &b).unwrap();
        assert_eq!(hound::WavReader::open(&path).map(|r| r.len()).unwrap_or(0), 0, "修复前读不到样本");
        let no_file = create(&c, "没有录音", None, None).unwrap();
        let done = create(&c, "正常结束", None, None).unwrap();
        finish(&c, done.id, 1000, "done").unwrap();
        let proc = create(&c, "校正到一半", None, None).unwrap();
        finish(&c, proc.id, 2000, "processing").unwrap();
        c.execute("UPDATE meeting SET started_at = '2026-12-21T10:00:00' WHERE id = ?1", [m.id]).unwrap();

        assert_eq!(recover(&c, &dir).unwrap(), 3);
        assert_eq!((get(&c, proc.id).unwrap().status.as_str(), get(&c, proc.id).unwrap().duration_ms), ("done", 2000), "没校正完的直接 done");
        let r = get(&c, m.id).unwrap();
        assert_eq!((r.status.as_str(), r.duration_ms, r.ended_at.as_deref()), ("done", 1500, Some("2026-12-21T10:00:01")));
        let rd = hound::WavReader::open(&path).unwrap();
        assert_eq!(rd.spec(), recorder::wav_spec());
        let s: Vec<i16> = rd.into_samples::<i16>().map(Result::unwrap).collect();
        assert_eq!(s.len(), 24_000);
        assert_eq!(s[999], 999);
        assert_eq!(get(&c, no_file.id).unwrap().status, "failed");
        assert_eq!(get(&c, done.id).unwrap().duration_ms, 1000, "已结束的不动");
        assert_eq!(recover(&c, &dir).unwrap(), 0);
        assert!(repair_wav(&dir.join("nope.wav")).is_err());
        std::fs::write(dir.join("x.wav"), b"not a wav file at all").unwrap();
        assert!(repair_wav(&dir.join("x.wav")).is_err());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn speaker_count_is_stored_and_validated() {
        let c = conn();
        assert_eq!(create(&c, "x", None, Some(4)).unwrap().speaker_count, Some(4));
        assert_eq!(create(&c, "x", None, None).unwrap().speaker_count, None);
        assert!(create(&c, "x", None, Some(0)).is_err());
    }

    fn seg_rows(c: &Connection, id: i64) -> Vec<(String, Option<i64>)> {
        detail(c, id).unwrap().segments.into_iter().map(|s| (s.text, s.speaker_idx)).collect()
    }

    fn speaker_rows(c: &Connection, id: i64) -> Vec<(i64, String, Option<i64>)> {
        detail(c, id).unwrap().speakers.into_iter().map(|s| (s.idx, s.label, s.person_id)).collect()
    }

    #[test]
    fn apply_correction_rewrites_speakers_and_segments() {
        let c = conn();
        let pid = crate::db::ensure_dict_item(&c, "person", "张三").unwrap();
        let m = create(&c, "周会", None, None).unwrap();
        let other = create(&c, "别的会", None, None).unwrap();
        // 实时：两个人被误合并成说话人1（已关联张三并改名），另有说话人2
        add_speaker(&c, m.id, 0, "张三").unwrap();
        add_speaker(&c, m.id, 1, &speaker_label(1)).unwrap();
        add_speaker(&c, other.id, 0, "别人").unwrap();
        c.execute("UPDATE meeting_speaker SET person_id = ?2 WHERE meeting_id = ?1 AND idx = 0", params![m.id, pid]).unwrap();
        let u = |s, e, t: &str, sp| transcribe::Utterance { start_ms: s, end_ms: e, text: t.into(), speaker_idx: sp, new_speaker: false };
        for (s, e, t, sp) in [(0, 4000, "甲1", Some(1)), (4000, 9000, "乙1", Some(0)), (9000, 12000, "丙1", Some(0)), (12000, 13000, "嗯", None)] {
            add_segment(&c, m.id, &u(s, e, t, sp)).unwrap();
        }
        add_segment(&c, other.id, &u(0, 1000, "别的", Some(0))).unwrap();
        let before = (seg_rows(&c, m.id), speaker_rows(&c, m.id));

        // 没有分离结果：保留实时标签，什么都不改
        assert_eq!(apply_correction(&c, m.id, &[]).unwrap(), 0);
        assert_eq!((seg_rows(&c, m.id), speaker_rows(&c, m.id)), before);

        let t = |s, e, speaker| diarize::Turn { start_ms: s, end_ms: e, speaker };
        assert_eq!(apply_correction(&c, m.id, &[t(0, 4000, 5), t(4000, 9000, 2), t(9000, 13000, 9)]).unwrap(), 3);
        assert_eq!(seg_rows(&c, m.id), [("甲1".into(), Some(0)), ("乙1".into(), Some(1)), ("丙1".into(), Some(2)), ("嗯".into(), Some(2))]);
        // 张三的票：簇 1 有 5s（全部）、簇 2 有 3s（3s/4s 过半）→ 簇 1 继承
        assert_eq!(speaker_rows(&c, m.id), [(0, "说话人1".into(), None), (1, "张三".into(), Some(pid)), (2, "说话人3".into(), None)]);
        assert_eq!((seg_rows(&c, other.id), speaker_rows(&c, other.id)), (vec![("别的".into(), Some(0))], vec![(0, "别人".into(), None)]), "别的会议不动");
        // 没有片段：不动
        let empty = create(&c, "空会", None, None).unwrap();
        assert_eq!(apply_correction(&c, empty.id, &[t(0, 1000, 0)]).unwrap(), 0);
    }

    #[test]
    fn settle_correction_keeps_live_labels_when_no_turns_or_error() {
        let c = conn();
        let m = create(&c, "周会", None, None).unwrap();
        add_speaker(&c, m.id, 0, &speaker_label(0)).unwrap();
        let u = |s, e, t: &str, sp| transcribe::Utterance { start_ms: s, end_ms: e, text: t.into(), speaker_idx: sp, new_speaker: false };
        add_segment(&c, m.id, &u(0, 2000, "第一句", Some(0))).unwrap();
        finish(&c, m.id, 2000, "processing").unwrap();
        let before = (seg_rows(&c, m.id), speaker_rows(&c, m.id));
        // 没有分出任何说话段：保留实时标签，算完成
        settle_correction(&c, m.id, Ok(Vec::new())).unwrap();
        assert_eq!(get(&c, m.id).unwrap().status, "done");
        assert_eq!((seg_rows(&c, m.id), speaker_rows(&c, m.id)), before);
        // 其他错误（如模型缺失）：failed，标签不动
        assert!(settle_correction(&c, m.id, Err("模型缺失".into())).is_err());
        assert_eq!(get(&c, m.id).unwrap().status, "failed");
        assert_eq!((seg_rows(&c, m.id), speaker_rows(&c, m.id)), before);
    }

    #[test]
    fn stop_error_does_not_overwrite_newer_state() {
        let c = conn();
        let m = create(&c, "周会", None, None).unwrap();
        // 另一个 stop 已经写入 processing 与时长
        finish(&c, m.id, 5000, "processing").unwrap();
        mark_failed(&c, m.id).unwrap();
        let g = get(&c, m.id).unwrap();
        assert_eq!((g.status.as_str(), g.duration_ms), ("processing", 5000));
        // 仍在录音中的才标为 failed
        let r = create(&c, "x", None, None).unwrap();
        mark_failed(&c, r.id).unwrap();
        let g = get(&c, r.id).unwrap();
        assert_eq!((g.status.as_str(), g.duration_ms), ("failed", 0));
        assert!(g.ended_at.is_some());
    }

    /// 端到端：实时转写四人样例 → 手动关联人员 → 离线分离校正。
    /// 需 WM_SHERPA_MODELS_ROOT 与 WM_SPEAKER_WAV（同 transcribe.rs 的测试）；WM_DIAR_THRESHOLDS=0.5,0.7 可比较多个阈值
    #[test]
    fn e2e_rediarize_four_speakers() {
        let (Ok(root), Ok(wav)) = (std::env::var("WM_SHERPA_MODELS_ROOT"), std::env::var("WM_SPEAKER_WAV")) else { return };
        let paths = models::model_paths(Path::new(&root)).unwrap();
        let samples = read_wav(Path::new(&wav)).unwrap();
        let secs = samples.len() as f64 / recorder::RATE as f64;
        let c = conn();
        let m = create(&c, "四人样例", None, None).unwrap();
        let mut t = transcribe::Transcriber::new(&paths, transcribe::NUM_THREADS, transcribe::SPEAKER_THRESHOLD).unwrap();
        let mut on = |u: transcribe::Utterance| {
            if let (true, Some(idx)) = (u.new_speaker, u.speaker_idx) {
                add_speaker(&c, m.id, idx, &speaker_label(idx)).unwrap();
            }
            add_segment(&c, m.id, &u).unwrap();
        };
        for chunk in samples.chunks((recorder::RATE / 10) as usize) {
            t.accept(chunk, &mut on);
        }
        t.flush(&mut on);
        // 用户把实时的说话人1 关联到张三并改名
        let pid = crate::db::ensure_dict_item(&c, "person", "张三").unwrap();
        c.execute("UPDATE meeting_speaker SET person_id = ?2, label = '张三' WHERE meeting_id = ?1 AND idx = 0", params![m.id, pid]).unwrap();
        // 模拟实时误判：最后一个说话人并进第一个（张三），看离线校正能否分开且张三只被一个人继承
        let last: i64 = c.query_row("SELECT max(idx) FROM meeting_speaker WHERE meeting_id = ?1", [m.id], |r| r.get(0)).unwrap();
        assert!(last > 0);
        c.execute("UPDATE meeting_segment SET speaker_idx = 0 WHERE meeting_id = ?1 AND speaker_idx = ?2", params![m.id, last]).unwrap();
        c.execute("DELETE FROM meeting_speaker WHERE meeting_id = ?1 AND idx = ?2", params![m.id, last]).unwrap();
        let label_of = |d: &MeetingDetail, idx: Option<i64>| idx.and_then(|i| d.speakers.iter().find(|s| s.idx == i)).map_or("-".to_string(), |s| s.label.clone());

        let thresholds: Vec<f32> = std::env::var("WM_DIAR_THRESHOLDS")
            .map(|s| s.split(',').filter_map(|x| x.trim().parse().ok()).collect())
            .unwrap_or_else(|_| vec![diarize::CLUSTER_THRESHOLD]);
        for &th in &thresholds {
            let t0 = Instant::now();
            let turns = diarize::run(&paths, &samples, None, th, &mut |_| {}).unwrap();
            let cost = t0.elapsed().as_secs_f64();
            let n = turns.iter().map(|t| t.speaker).collect::<std::collections::HashSet<_>>().len();
            println!("阈值 {th}：分离出 {n} 人，{} 段；音频 {secs:.1}s 耗时 {cost:.2}s RTF {:.3}", turns.len(), cost / secs);
        }

        for count in [None, Some(4)] {
            let before = detail(&c, m.id).unwrap();
            let mut progress = Vec::new();
            let t0 = Instant::now();
            let turns = diarize::run(&paths, &samples, count, diarize::CLUSTER_THRESHOLD, &mut |p| progress.push(p)).unwrap();
            let cost = t0.elapsed().as_secs_f64();
            let n = apply_correction(&c, m.id, &turns).unwrap();
            let after = detail(&c, m.id).unwrap();
            println!("== 人数 {count:?}：校正后 {n} 人；耗时 {cost:.2}s RTF {:.3}；进度回调 {} 次，最后 {:?}", cost / secs, progress.len(), progress.last());
            for (b, a) in before.segments.iter().zip(&after.segments) {
                println!("{:>6.2}-{:>6.2}s {:>4} → {:<4} {}", b.start_ms as f64 / 1000.0, b.end_ms as f64 / 1000.0, label_of(&before, b.speaker_idx), label_of(&after, a.speaker_idx), a.text);
            }
            println!("说话人：{:?}", after.speakers.iter().map(|s| (s.idx, s.label.as_str(), s.person_id)).collect::<Vec<_>>());
            assert_eq!(before.segments.len(), after.segments.len(), "文字不丢");
            assert!(after.segments.iter().all(|s| s.speaker_idx.is_some_and(|i| (0..n as i64).contains(&i))));
            match count {
                Some(k) => assert_eq!(n as i64, k),
                None => assert!((2..=6).contains(&n), "分出 {n} 人"),
            }
            let heirs: Vec<_> = after.speakers.iter().filter(|s| s.person_id == Some(pid)).collect();
            assert_eq!(heirs.len(), 1, "张三被且只被一个说话人继承");
            assert_eq!(heirs[0].label, "张三");
        }
    }

    // ---- 第 7 步：AI 纪要与待办

    fn dict_item(id: i64, name: &str, aliases: &str) -> db::DictItem {
        db::DictItem { id, name: name.into(), aliases: aliases.into(), active: true, memo_count: 0 }
    }

    #[test]
    fn transcript_lines_use_person_name_and_time() {
        assert_eq!((fmt_ms(0), fmt_ms(65_999), fmt_ms(3_725_000), fmt_ms(-5)), ("0:00".into(), "1:05".into(), "1:02:05".into(), "0:00".into()));
        assert_eq!((parse_time("1:05"), parse_time("1:02:05"), parse_time(" 0:00 ")), (Some(65_000), Some(3_725_000), Some(0)));
        // AI 常原样返回转写里的「[m:ss]」
        assert_eq!((parse_time("[1:05]"), parse_time(" 1:05 "), parse_time("[01:02:03]"), parse_time(" [ 0:07 ] ")), (Some(65_000), Some(65_000), Some(3_723_000), Some(7_000)));
        for bad in ["", "65", "1:5x", "1:60", "1:60:00", "1::05", "a:bc", "1:2:3:4", "[]", "[1:5x]", "[1:60]", "[[1:05]x", "1:05 [张三]"] {
            assert_eq!(parse_time(bad), None, "{bad}");
        }
        let people = vec![dict_item(7, "张三", ""), dict_item(8, "停用的人", "")];
        let d = MeetingDetail {
            meeting: Meeting {
                id: 1, title: "周会".into(), project_id: None, started_at: String::new(), ended_at: None, duration_ms: 0,
                audio_file: String::new(), status: "done".into(), summary: None, todos_json: None, speaker_count: None, created_at: String::new(),
            },
            speakers: vec![
                Speaker { id: 1, idx: 0, label: "产品经理".into(), person_id: Some(7) },
                Speaker { id: 2, idx: 1, label: "说话人2".into(), person_id: None },
                Speaker { id: 3, idx: 2, label: "老李".into(), person_id: Some(99) },
            ],
            segments: vec![
                Segment { id: 1, start_ms: 1_200, end_ms: 3_000, text: " 先过一下进度。 ".into(), speaker_idx: Some(0) },
                Segment { id: 2, start_ms: 65_000, end_ms: 66_000, text: "好的".into(), speaker_idx: Some(1) },
                Segment { id: 3, start_ms: 3_725_000, end_ms: 3_726_000, text: "嗯".into(), speaker_idx: None },
                Segment { id: 4, start_ms: 3_800_000, end_ms: 3_801_000, text: "我来".into(), speaker_idx: Some(2) },
            ],
        };
        assert_eq!(
            transcript_lines(&d, &people),
            ["[0:01] [张三] 先过一下进度。", "[1:05] [说话人2] 好的", "[1:02:05] [未识别] 嗯", "[1:03:20] [老李] 我来"],
            "关联人员用人员名，人员找不到时用 label"
        );
    }

    #[test]
    fn chunk_lines_by_chars_without_splitting() {
        let lines: Vec<String> = ["一二三四", "五六七八", "九十", "长长长长长长长长长长长", "尾"].iter().map(|s| s.to_string()).collect();
        // 每行计 字数 + 1（换行）
        assert_eq!(chunk_lines(&lines, 10), ["一二三四\n五六七八", "九十", "长长长长长长长长长长长", "尾"]);
        assert_eq!(chunk_lines(&lines, 1000), [lines.join("\n")]);
        assert!(chunk_lines(&[], 10).is_empty());
        let joined: String = chunk_lines(&lines, 6).join("\n");
        assert_eq!(joined, lines.join("\n"), "不丢字、不改顺序");
    }

    #[test]
    fn clean_todos_validates_names_dates_and_tolerates_missing() {
        let dict = Dict {
            projects: vec![dict_item(1, "项目A", "")],
            people: vec![dict_item(1, "张三", "老张"), dict_item(2, "李四", "")],
        };
        let out: MinutesOut = ai::parse(
            r#"{"summary":"- 议题","todos":[
                {"title":" 导出报表加一列 ","content":"按月份","owner":"老张","project":"项目A","due_date":"2026-12-25","quote":"报表加一列","time":"1:05"},
                {"title":"联系客户","owner":"王五","project":"项目X","due_date":"下周五","time":"9:99"},
                {"title":"  ","owner":"张三"},
                {"title":"写周报","due_date":"2026-02-30"},
                {}
            ]}"#,
        )
        .unwrap();
        let t = clean_todos(out.todos.unwrap(), &dict, &[0, 65_400, 120_000]);
        assert_eq!(t.len(), 3, "没有标题的丢弃");
        assert_eq!(t.iter().map(|x| x.index).collect::<Vec<_>>(), [0, 1, 2]);
        assert_eq!(
            t[0],
            Todo {
                index: 0, title: "导出报表加一列".into(), content: "按月份".into(), owner: Some("张三".into()), project: Some("项目A".into()),
                due_date: Some("2026-12-25".into()), quote: Some("报表加一列".into()), start_ms: Some(65_400), memo_id: None,
            },
            "别名换本名；时间对到最近的句子开始"
        );
        assert_eq!((t[1].owner.as_deref(), t[1].project.as_deref(), t[1].due_date.as_deref(), t[1].start_ms), (None, None, None, None));
        assert_eq!((t[2].title.as_str(), t[2].due_date.as_deref(), t[2].content.as_str()), ("写周报", None, ""));
        // 整体字段缺失也能解析
        let empty: MinutesOut = ai::parse("{}").unwrap();
        assert!(empty.summary.is_none() && empty.todos.is_none());
        assert!(serde_json::to_string(&t).unwrap().contains(r#""memo_id":null"#));
    }

    /// done 的会议，带两句转写（张三、说话人2）
    fn done_meeting(c: &Connection) -> Meeting {
        let pid = crate::db::ensure_dict_item(c, "person", "张三").unwrap();
        let m = create(c, "周会", None, None).unwrap();
        c.execute("UPDATE meeting SET started_at = '2026-12-16T10:00:00' WHERE id = ?1", [m.id]).unwrap();
        add_speaker(c, m.id, 0, "说话人1").unwrap();
        add_speaker(c, m.id, 1, "说话人2").unwrap();
        set_speaker(c, m.id, 0, None, Some(pid)).unwrap();
        let u = |s, e, t: &str, sp| transcribe::Utterance { start_ms: s, end_ms: e, text: t.into(), speaker_idx: sp, new_speaker: false };
        add_segment(c, m.id, &u(0, 2000, "报表下周五前加一列。", Some(0))).unwrap();
        add_segment(c, m.id, &u(65_300, 67_000, "好，我来做。", Some(1))).unwrap();
        finish(c, m.id, 70_000, "done").unwrap()
    }

    fn ai_cfg(base: &str) -> AiConfig {
        AiConfig { base_url: base.into(), model: "m".into(), api_key: "k".into() }
    }

    fn run<T>(f: impl std::future::Future<Output = T>) -> T {
        tauri::async_runtime::block_on(f)
    }

    #[test]
    fn summarize_rejects_while_busy_or_empty() {
        let c = conn();
        let m = done_meeting(&c);
        let db: Db = std::sync::Mutex::new(c);
        let srv = crate::mock::serve(|_| (500, serde_json::json!({})));
        for (st, want) in [("recording", "录音"), ("processing", "校正")] {
            db.lock().unwrap().execute("UPDATE meeting SET status = ?2 WHERE id = ?1", params![m.id, st]).unwrap();
            let e = run(summarize(&db, &ai_cfg(&srv.base), m.id)).unwrap_err();
            assert!(e.contains(want), "{st}: {e}");
        }
        assert_eq!(srv.reqs().len(), 0, "没有发请求");
        for st in ["done", "failed"] {
            let empty = create(&db.lock().unwrap(), "空会", None, None).unwrap();
            finish(&db.lock().unwrap(), empty.id, 0, st).unwrap();
            assert!(run(summarize(&db, &ai_cfg(&srv.base), empty.id)).unwrap_err().contains("没有转写"), "{st}");
        }
        assert_eq!(srv.reqs().len(), 0, "没有片段时不发请求");
        // 校正失败但实时标签还在：可以生成纪要（这里 mock 返回 500，只验证请求已发出）
        db.lock().unwrap().execute("UPDATE meeting SET status = 'failed' WHERE id = ?1", [m.id]).unwrap();
        let e = run(summarize(&db, &ai_cfg(&srv.base), m.id)).unwrap_err();
        assert!(!e.contains("处理失败"), "{e}");
        assert_eq!(srv.reqs().len(), 1, "failed 且有片段时发出请求");
    }

    #[test]
    fn summarize_round_trip_with_mock_ai() {
        let c = conn();
        crate::db::ensure_dict_item(&c, "project", "项目A").unwrap();
        let m = done_meeting(&c);
        let db: Db = std::sync::Mutex::new(c);
        let reply = serde_json::json!({
            "summary": "## 议题\n- 报表\n## 结论\n- 加一列\n## 分歧与待定\n- 暂无",
            "todos": [
                {"title": "报表加一列", "owner": "张三", "project": "项目A", "due_date": "2026-12-25", "quote": "报表下周五前加一列。", "time": "0:00"},
                {"title": "跟进", "owner": "说话人2", "project": "不存在", "due_date": "12/25", "quote": "好，我来做。", "time": "1:05"}
            ]
        });
        let srv = crate::mock::serve(move |_| (200, serde_json::json!({"choices": [{"message": {"content": reply.to_string()}}]})));
        let r = run(summarize(&db, &ai_cfg(&srv.base), m.id)).unwrap();
        let reqs = srv.reqs();
        assert_eq!(reqs.len(), 1, "短会议一次请求");
        let body = &reqs[0].body;
        assert_eq!(body["response_format"]["type"], "json_object");
        let system = body["messages"][0]["content"].as_str().unwrap();
        assert!(system.contains("2026-12-16（星期三）") && system.contains("项目：[项目A]") && system.contains("人员：[张三]"), "{system}");
        assert_eq!(body["messages"][1]["content"], "[0:00] [张三] 报表下周五前加一列。\n[1:05] [说话人2] 好，我来做。");

        assert!(r.summary.as_deref().unwrap().starts_with("## 议题"));
        let todos: Vec<Todo> = serde_json::from_str(r.todos_json.as_deref().unwrap()).unwrap();
        assert_eq!(todos.len(), 2);
        assert_eq!((todos[0].owner.as_deref(), todos[0].project.as_deref(), todos[0].start_ms), (Some("张三"), Some("项目A"), Some(0)));
        assert_eq!((todos[1].owner.as_deref(), todos[1].project.as_deref(), todos[1].due_date.as_deref(), todos[1].start_ms), (None, None, None, Some(65_300)));
        assert!(todos.iter().all(|t| t.memo_id.is_none()));
        assert_eq!(get(&db.lock().unwrap(), m.id).unwrap().summary, r.summary, "已写库");
    }

    #[test]
    fn summarize_long_transcript_in_chunks_then_merges() {
        let c = conn();
        let m = create(&c, "长会", None, None).unwrap();
        let line = "这是一句比较长的会议发言内容，用来凑够分段阈值的字数。".repeat(4);
        for i in 0..(MINUTES_CHUNK_CHARS * 3 / line.chars().count()) as i64 {
            add_segment(&c, m.id, &transcribe::Utterance { start_ms: i * 5000, end_ms: i * 5000 + 4000, text: line.clone(), speaker_idx: None, new_speaker: false }).unwrap();
        }
        finish(&c, m.id, 1_000_000, "done").unwrap();
        let db: Db = std::sync::Mutex::new(c);
        let srv = crate::mock::serve(|req| {
            let system = req.body["messages"][0]["content"].as_str().unwrap_or_default();
            let content = if system.contains("合并为一份") {
                serde_json::json!({"summary": "合并后的纪要"})
            } else {
                serde_json::json!({"summary": "分段纪要", "todos": [{"title": "分段待办", "time": "0:05"}]})
            };
            (200, serde_json::json!({"choices": [{"message": {"content": content.to_string()}}]}))
        });
        let r = run(summarize(&db, &ai_cfg(&srv.base), m.id)).unwrap();
        let reqs = srv.reqs();
        let parts = reqs.len() - 1;
        assert!(parts >= 3, "分了 {parts} 段");
        for (i, q) in reqs[..parts].iter().enumerate() {
            let user = q.body["messages"][1]["content"].as_str().unwrap();
            assert!(user.starts_with(&format!("（以下为会议第 {}/{parts} 段", i + 1)));
            assert!(user.chars().count() <= MINUTES_CHUNK_CHARS + 40);
        }
        let merge_user = reqs[parts].body["messages"][1]["content"].as_str().unwrap();
        assert!(merge_user.contains("# 第 1 段\n分段纪要"));
        assert_eq!(r.summary.as_deref(), Some("合并后的纪要"));
        let todos: Vec<Todo> = serde_json::from_str(r.todos_json.as_deref().unwrap()).unwrap();
        assert_eq!(todos.len(), parts, "各段待办拼在一起");
        assert_eq!(todos.iter().map(|t| t.index).collect::<Vec<_>>(), (0..parts).collect::<Vec<_>>());
    }

    #[test]
    fn resummarize_keeps_converted_todos_and_drops_duplicates() {
        let c = conn();
        let m = done_meeting(&c);
        let db: Db = std::sync::Mutex::new(c);
        let reply = |todos: serde_json::Value| {
            let content = serde_json::json!({"summary": "纪要", "todos": todos}).to_string();
            crate::mock::serve(move |_| (200, serde_json::json!({"choices": [{"message": {"content": content}}]})))
        };
        let srv = reply(serde_json::json!([{"title": "报表加一列"}, {"title": "跟进"}]));
        run(summarize(&db, &ai_cfg(&srv.base), m.id)).unwrap();
        let a = todo_to_memo(&db.lock().unwrap(), m.id, 0, None).unwrap();

        let srv = reply(serde_json::json!([{"title": " 报表加一列。"}, {"title": "写周报"}]));
        let r = run(summarize(&db, &ai_cfg(&srv.base), m.id)).unwrap();
        let todos: Vec<Todo> = serde_json::from_str(r.todos_json.as_deref().unwrap()).unwrap();
        let got: Vec<_> = todos.iter().map(|t| (t.index, t.title.as_str(), t.memo_id)).collect();
        assert_eq!(got, vec![(0, "报表加一列", Some(a.id)), (1, "写周报", None)], "已转换的保留在前，同名新待办丢弃，新待办追加");

        let c = db.lock().unwrap();
        let b = todo_to_memo(&c, m.id, 1, None).unwrap();
        assert_eq!(b.title, "写周报");
        assert_ne!(b.id, a.id);
        assert_eq!(todo_to_memo(&c, m.id, 0, None).unwrap().id, a.id, "已转换的仍指向原任务");
        let n: i64 = c.query_row("SELECT count(*) FROM memo", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 2);
    }

    #[test]
    fn todo_to_memo_maps_fields_and_is_idempotent() {
        let c = conn();
        let prj = crate::db::ensure_dict_item(&c, "project", "项目A").unwrap();
        let m = done_meeting(&c);
        let zs = crate::db::ensure_dict_item(&c, "person", "张三").unwrap();
        let ls = crate::db::ensure_dict_item(&c, "person", "李四").unwrap();
        assert!(todo_to_memo(&c, m.id, 0, None).unwrap_err().contains("还没有生成"));
        let todos = vec![
            Todo { index: 0, title: "报表加一列".into(), content: "按月份".into(), owner: Some("张三".into()), project: Some("项目A".into()),
                   due_date: Some("2026-12-25".into()), quote: Some("报表下周五前加一列。".into()), start_ms: Some(65_300), memo_id: None },
            Todo { index: 1, title: "跟进".into(), content: String::new(), owner: None, project: None, due_date: None, quote: None, start_ms: None, memo_id: None },
        ];
        c.execute("UPDATE meeting SET todos_json = ?2 WHERE id = ?1", params![m.id, serde_json::to_string(&todos).unwrap()]).unwrap();

        let a = todo_to_memo(&c, m.id, 0, None).unwrap();
        assert_eq!((a.title.as_str(), a.r#type.as_str(), a.status.as_str()), ("报表加一列", "task", "todo"));
        assert_eq!((a.person_id, a.project_id, a.due_date.as_deref(), a.source_channel.as_str()), (Some(zs), Some(prj), Some("2026-12-25"), "会议"));
        assert_eq!(a.content, "按月份\n\n来自会议《周会》 1:05\n\n> 报表下周五前加一列。");
        let saved: Vec<Todo> = serde_json::from_str(&get(&c, m.id).unwrap().todos_json.unwrap()).unwrap();
        assert_eq!((saved[0].memo_id, saved[1].memo_id), (Some(a.id), None), "回写 memo_id");
        // 重复调用返回同一条，不新建
        assert_eq!(todo_to_memo(&c, m.id, 0, None).unwrap().id, a.id);
        let n: i64 = c.query_row("SELECT count(*) FROM memo", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 1);

        // overrides 生效
        let ov = TodoOverrides { title: "跟进客户".into(), person_id: Some(ls), project_id: Some(prj), due_date: Some("2026-12-31".into()) };
        let b = todo_to_memo(&c, m.id, 1, Some(&ov)).unwrap();
        assert_eq!((b.title.as_str(), b.person_id, b.project_id, b.due_date.as_deref()), ("跟进客户", Some(ls), Some(prj), Some("2026-12-31")));
        assert_eq!(b.content, "来自会议《周会》");
        let bad = TodoOverrides { title: "x".into(), due_date: Some("下周".into()), ..Default::default() };
        assert!(todo_to_memo(&c, m.id, 1, Some(&bad)).is_ok(), "已转过的直接返回，不再校验");
        assert!(todo_to_memo(&c, m.id, 5, None).unwrap_err().contains("待办不存在"));

        // 日期不合法、标题为空时报错且不回写
        c.execute("UPDATE meeting SET todos_json = ?2 WHERE id = ?1", params![m.id, serde_json::to_string(&todos).unwrap()]).unwrap();
        c.execute("DELETE FROM memo", []).unwrap();
        assert!(todo_to_memo(&c, m.id, 1, Some(&bad)).unwrap_err().contains("截止日期"));
        let blank = TodoOverrides { title: " ".into(), ..Default::default() };
        assert!(todo_to_memo(&c, m.id, 1, Some(&blank)).is_err());
        let saved: Vec<Todo> = serde_json::from_str(&get(&c, m.id).unwrap().todos_json.unwrap()).unwrap();
        assert!(saved.iter().all(|t| t.memo_id.is_none()));
        // 任务被删了：重新创建
        let first = todo_to_memo(&c, m.id, 0, None).unwrap();
        crate::db::delete_memo(&c, first.id).unwrap();
        assert_ne!(todo_to_memo(&c, m.id, 0, None).unwrap().id, first.id);
    }

    #[test]
    fn range_parsing() {
        assert_eq!(parse_range(Some("bytes=0-"), 1000), Ok((0, 999)));
        assert_eq!(parse_range(None, 1000), Ok((0, 999)));
        assert_eq!(parse_range(Some("bytes=100-199"), 1000), Ok((100, 199)));
        assert_eq!(parse_range(Some("bytes=-500"), 1000), Ok((500, 999)));
        assert_eq!(parse_range(Some("bytes=-5000"), 1000), Ok((0, 999)));
        assert_eq!(parse_range(Some("bytes=900-5000"), 1000), Ok((900, 999)), "结尾越界截到文件末尾");
        for bad in ["bytes=1000-", "bytes=2000-3000", "bytes=200-100", "bytes=-0", "bytes=-", "bytes=a-b", "items=0-", "bytes=0-1,5-6"] {
            assert_eq!(parse_range(Some(bad), 1000), Err(()), "{bad}");
        }
        assert_eq!(parse_range(Some("bytes=0-"), 0), Err(()));
    }

    #[test]
    fn serve_validates_path_and_ranges() {
        let dir = tmp();
        write_wav(&dir.join("3.wav"), 1000); // 44 + 2000 字节
        let total = std::fs::metadata(dir.join("3.wav")).unwrap().len();
        let r = serve(&dir, "/3.wav", Some("bytes=100-199"));
        assert_eq!(r.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(r.headers()["Content-Type"], "audio/wav");
        assert_eq!(r.headers()["Accept-Ranges"], "bytes");
        assert_eq!(r.headers()["Content-Range"], format!("bytes 100-199/{total}"));
        assert_eq!(r.body(), &std::fs::read(dir.join("3.wav")).unwrap()[100..200]);
        let r = serve(&dir, "/3.wav", None);
        assert_eq!((r.status(), r.body().len() as u64), (StatusCode::PARTIAL_CONTENT, total));
        assert_eq!(serve(&dir, "/3.wav", Some("bytes=-500")).body().len(), 500);
        let r = serve(&dir, "/3.wav", Some("bytes=99999-"));
        assert_eq!(r.status(), StatusCode::RANGE_NOT_SATISFIABLE);
        assert_eq!(r.headers()["Content-Range"], format!("bytes */{total}"));
        assert_eq!(serve(&dir, "/4.wav", None).status(), StatusCode::NOT_FOUND);
        for p in ["/../x.wav", "/abc.wav", "/1.wav/../..", "/0.wav", "/03.wav", "/3.WAV", "/3.wav.exe", "/3", "/%2e%2e/x.wav", "//3.wav", "/sub/3.wav", "/C:/3.wav", "/-3.wav", "/.wav"] {
            assert_eq!(serve(&dir, p, None).status(), StatusCode::FORBIDDEN, "{p}");
        }
        assert!(valid_name("12.wav") && !valid_name("../x.wav") && !valid_name("abc.wav") && !valid_name("1.wav/../.."));
        // 大文件：单次最多返回 CHUNK 字节
        let big = dir.join("5.wav");
        File::create(&big).unwrap().set_len(CHUNK * 3).unwrap();
        let r = serve(&dir, "/5.wav", Some("bytes=0-"));
        assert_eq!(r.body().len() as u64, CHUNK);
        assert_eq!(r.headers()["Content-Range"], format!("bytes 0-{}/{}", CHUNK - 1, CHUNK * 3));
        let _ = std::fs::remove_dir_all(dir);
    }
}
