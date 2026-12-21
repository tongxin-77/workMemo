use std::collections::HashSet;

use rusqlite::types::Value;
use rusqlite::{params, params_from_iter, Connection, OptionalExtension, Row};
use serde::{Deserialize, Serialize};

pub(crate) const NOW: &str = "strftime('%Y-%m-%dT%H:%M:%S', 'now', 'localtime')";

const SCHEMA: &str = "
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
  key   TEXT PRIMARY KEY,
  value TEXT NOT NULL DEFAULT ''
);
";

/// 3.5 迁移：user_version 0 → 1（项目/人员清单 + AI 追问），见设计文档 3.4
const MIGRATION_1: &str = "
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
INSERT OR IGNORE INTO person (name)
  SELECT DISTINCT trim(source_person) FROM memo WHERE trim(source_person) <> '';
UPDATE memo SET person_id = (SELECT id FROM person WHERE name = trim(memo.source_person))
  WHERE trim(source_person) <> '';
ALTER TABLE memo DROP COLUMN source_person;
CREATE INDEX IF NOT EXISTS idx_memo_project ON memo(project_id);
CREATE INDEX IF NOT EXISTS idx_memo_person  ON memo(person_id);
PRAGMA user_version = 1;
";

/// 第 5 步迁移：user_version 1 → 2（飞书/禅道同步），见设计文档 3.4；
/// SQLite 不能 ALTER 加 UNIQUE，故用唯一索引。project_remote = 项目取自远端（弹窗中只读）
const MIGRATION_2: &str = "
ALTER TABLE memo ADD COLUMN source TEXT NOT NULL DEFAULT 'local'
  CHECK (source IN ('local', 'feishu', 'zentao'));
ALTER TABLE memo ADD COLUMN external_type     TEXT CHECK (external_type IN ('task', 'bug', 'record'));
ALTER TABLE memo ADD COLUMN external_id       TEXT;
ALTER TABLE memo ADD COLUMN external_url      TEXT;
ALTER TABLE memo ADD COLUMN synced_at         TEXT;
ALTER TABLE memo ADD COLUMN sync_error        TEXT NOT NULL DEFAULT '';
ALTER TABLE memo ADD COLUMN pending_writeback TEXT;
ALTER TABLE memo ADD COLUMN local_note        TEXT NOT NULL DEFAULT '';
ALTER TABLE memo ADD COLUMN project_remote    INTEGER NOT NULL DEFAULT 0;
CREATE UNIQUE INDEX IF NOT EXISTS uq_memo_external ON memo(source, external_type, external_id);
PRAGMA user_version = 2;
";

/// §15 迁移：user_version 2 → 3（Claude 会话联动）：关联的 Claude Code 会话 id 与任务目录（均可空）
const MIGRATION_3: &str = "
ALTER TABLE memo ADD COLUMN claude_session_id TEXT;
ALTER TABLE memo ADD COLUMN work_dir          TEXT;
PRAGMA user_version = 3;
";

/// 迁移：user_version 3 → 4（归档与拖动排序）：archived_at 非空 = 已归档；sort_key 为组内手动顺序（升序，空值排后）
const MIGRATION_4: &str = "
ALTER TABLE memo ADD COLUMN archived_at TEXT;
ALTER TABLE memo ADD COLUMN sort_key    REAL;
CREATE INDEX IF NOT EXISTS idx_memo_archived ON memo(archived_at);
CREATE INDEX IF NOT EXISTS idx_memo_sort_key ON memo(sort_key);
PRAGMA user_version = 4;
";

/// 迁移：user_version 4 → 5（会议记录）：会议、说话人、转写片段；删除会议时说话人与片段随外键级联删除
const MIGRATION_5: &str = "
CREATE TABLE IF NOT EXISTS meeting (
  id          INTEGER PRIMARY KEY AUTOINCREMENT,
  title       TEXT    NOT NULL,
  project_id  INTEGER REFERENCES project(id) ON DELETE SET NULL,
  started_at  TEXT    NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%S', 'now', 'localtime')),
  ended_at    TEXT,
  duration_ms INTEGER NOT NULL DEFAULT 0,
  audio_file  TEXT    NOT NULL DEFAULT '',
  status      TEXT    NOT NULL DEFAULT 'recording'
                      CHECK (status IN ('recording', 'processing', 'done', 'failed')),
  summary     TEXT,
  todos_json  TEXT,
  speaker_count INTEGER,
  created_at  TEXT    NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%S', 'now', 'localtime'))
);
CREATE TABLE IF NOT EXISTS meeting_speaker (
  id         INTEGER PRIMARY KEY AUTOINCREMENT,
  meeting_id INTEGER NOT NULL REFERENCES meeting(id) ON DELETE CASCADE,
  idx        INTEGER NOT NULL,
  label      TEXT    NOT NULL DEFAULT '',
  person_id  INTEGER REFERENCES person(id) ON DELETE SET NULL,
  UNIQUE (meeting_id, idx)
);
CREATE TABLE IF NOT EXISTS meeting_segment (
  id          INTEGER PRIMARY KEY AUTOINCREMENT,
  meeting_id  INTEGER NOT NULL REFERENCES meeting(id) ON DELETE CASCADE,
  start_ms    INTEGER NOT NULL,
  end_ms      INTEGER NOT NULL,
  text        TEXT    NOT NULL DEFAULT '',
  speaker_idx INTEGER
);
CREATE INDEX IF NOT EXISTS idx_meeting_segment_time ON meeting_segment(meeting_id, start_ms);
PRAGMA user_version = 5;
";

/// 按版本号依次执行的迁移；下标 i 的脚本把 user_version 从 i 升到 i + 1
const MIGRATIONS: [&str; 5] = [MIGRATION_1, MIGRATION_2, MIGRATION_3, MIGRATION_4, MIGRATION_5];

/// memo 别名 m，LEFT JOIN 项目 p、人员 pe（名称只读）
const COLUMNS: &str = "m.id, m.title, m.content, m.type, m.status, m.priority, m.source_channel, \
                       m.due_date, m.tags, m.created_at, m.updated_at, m.completed_at, \
                       m.project_id, p.name, p.active, m.person_id, pe.name, m.ai_questions, \
                       m.source, m.external_type, m.external_id, m.external_url, m.synced_at, \
                       m.sync_error, m.pending_writeback, m.local_note, m.project_remote, \
                       m.claude_session_id, m.work_dir, m.archived_at, m.sort_key";
const FROM: &str = "memo m LEFT JOIN project p ON p.id = m.project_id LEFT JOIN person pe ON pe.id = m.person_id";

/// A5 追问（设计文档 5.2 A1）：挂在条目上，用户点选回答或忽略
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AiQuestion {
    /// project | person | due_date | type
    pub field: String,
    pub question: String,
    #[serde(default)]
    pub options: Vec<String>,
    #[serde(default)]
    pub allow_new: bool,
    #[serde(default)]
    pub mention: String,
}

#[derive(Debug, Serialize)]
pub struct Memo {
    pub id: i64,
    pub title: String,
    pub content: String,
    pub r#type: String,
    pub status: String,
    pub priority: String,
    pub source_channel: String,
    pub due_date: Option<String>,
    pub tags: String,
    pub created_at: String,
    pub updated_at: String,
    pub completed_at: Option<String>,
    pub project_id: Option<i64>,
    /// 只读：项目名称与是否启用（停用项目的小标变灰）
    pub project_name: Option<String>,
    pub project_active: Option<bool>,
    pub person_id: Option<i64>,
    /// 只读：提出人姓名
    pub person_name: Option<String>,
    /// 待确认问题，无问题时为空数组（库中存 NULL）
    pub ai_questions: Vec<AiQuestion>,
    /// 第 5 步：数据来源 local / feishu / zentao 及外部条目信息（只读，由同步写入）
    pub source: String,
    pub external_type: Option<String>,
    pub external_id: Option<String>,
    pub external_url: Option<String>,
    pub synced_at: Option<String>,
    /// 空 = 正常；“来源已移除”或回写失败原因
    pub sync_error: String,
    /// 回写失败待重试的动作（JSON），如 {"consumed":2}
    pub pending_writeback: Option<String>,
    /// 备注（Markdown，所有条目；同步条目的只存本地，同步不覆盖）
    pub local_note: String,
    /// 项目取自远端（弹窗中只读）
    pub project_remote: bool,
    /// §15：关联的 Claude Code 会话 id 与任务目录（该会话的 cwd 或新开会话时所选目录）
    pub claude_session_id: Option<String>,
    pub work_dir: Option<String>,
    /// 归档时间；非空 = 已归档（只有已完成 / 已搁置的能归档，改回未完成时清空）
    pub archived_at: Option<String>,
    /// 组内手动顺序（升序，空值排在后面）
    pub sort_key: Option<f64>,
}

impl Memo {
    pub fn is_synced(&self) -> bool {
        self.source != "local"
    }
}

/// 新建/更新时前端传入的字段（不含 id 和时间字段）；只有 title 必填，其余缺省用默认值
#[derive(Debug, Clone, Deserialize)]
pub struct MemoInput {
    pub title: String,
    #[serde(default)]
    pub content: String,
    #[serde(default = "default_type")]
    pub r#type: String,
    #[serde(default = "default_status")]
    pub status: String,
    #[serde(default = "default_priority")]
    pub priority: String,
    #[serde(default)]
    pub project_id: Option<i64>,
    #[serde(default)]
    pub person_id: Option<i64>,
    #[serde(default)]
    pub source_channel: String,
    pub due_date: Option<String>,
    #[serde(default)]
    pub tags: String,
    /// 备注；None = 不修改
    #[serde(default)]
    pub local_note: Option<String>,
}

impl MemoInput {
    pub fn from_memo(m: &Memo) -> Self {
        MemoInput {
            title: m.title.clone(),
            content: m.content.clone(),
            r#type: m.r#type.clone(),
            status: m.status.clone(),
            priority: m.priority.clone(),
            project_id: m.project_id,
            person_id: m.person_id,
            source_channel: m.source_channel.clone(),
            due_date: m.due_date.clone(),
            tags: m.tags.clone(),
            local_note: Some(m.local_note.clone()),
        }
    }
}

fn default_type() -> String {
    "task".into()
}
fn default_status() -> String {
    "todo".into()
}
fn default_priority() -> String {
    "medium".into()
}

/// 列表查询条件（文档第 9 节）。字段均可省略，空字符串视为不筛选；
/// page_size <= 0 表示不分页、返回全部匹配条目（时间线/看板视图需要全量）。
#[derive(Debug, Default, Deserialize)]
pub struct ListQuery {
    #[serde(default)]
    pub r#type: Option<String>,
    #[serde(default)]
    pub status: Option<Vec<String>>,
    #[serde(default)]
    pub tag: Option<String>,
    #[serde(default)]
    pub source: Option<String>,
    /// 项目 / 提出人；0 表示“无项目 / 无提出人”
    #[serde(default)]
    pub project_id: Option<i64>,
    #[serde(default)]
    pub person_id: Option<i64>,
    /// true = 只看有待确认问题的条目
    #[serde(default)]
    pub has_questions: Option<bool>,
    #[serde(default)]
    pub due_from: Option<String>,
    #[serde(default)]
    pub due_to: Option<String>,
    #[serde(default)]
    pub keyword: Option<String>,
    /// 创建日期范围（YYYY-MM-DD，含两端），供 A4“上周提的”这类条件使用
    #[serde(default)]
    pub created_from: Option<String>,
    #[serde(default)]
    pub created_to: Option<String>,
    /// §17：完成日期范围（YYYY-MM-DD，含两端，按 completed_at），供 MCP 查询“某段时间完成的”
    #[serde(default)]
    pub completed_from: Option<String>,
    #[serde(default)]
    pub completed_to: Option<String>,
    /// 归档：空 / "exclude" = 排除已归档（默认），"only" = 只看已归档，"all" = 不限
    #[serde(default)]
    pub archived: Option<String>,
    #[serde(default = "default_page")]
    pub page: i64,
    #[serde(default = "default_page_size")]
    pub page_size: i64,
}

fn default_page() -> i64 {
    1
}
fn default_page_size() -> i64 {
    20
}

#[derive(Debug, Serialize)]
pub struct ListResult {
    pub list: Vec<Memo>,
    pub total: i64,
}

/// 建表 → 开外键 → 按 user_version 依次迁移（每个迁移一个事务，失败整体回滚）
pub fn init(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(SCHEMA)?;
    conn.execute_batch("PRAGMA foreign_keys = ON;")?;
    migrate(conn)
}

/// §17：GUI 与 MCP 进程（`workmemo.exe --mcp`）共用同一个数据库文件：
/// busy_timeout 让写写冲突排队等待（5 秒），WAL 让读写互不阻塞。切换 WAL 需要独占，
/// 若另一进程正占用（如旧版 GUI 仍在运行）则保持原模式继续，只记日志（stderr）
pub fn open(path: &std::path::Path) -> rusqlite::Result<Connection> {
    let conn = Connection::open(path)?;
    conn.busy_timeout(std::time::Duration::from_secs(5))?;
    if let Err(e) = conn.query_row("PRAGMA journal_mode = WAL", [], |_| Ok(())) {
        eprintln!("切换 WAL 失败，沿用原日志模式：{e}");
    }
    init(&conn)?;
    Ok(conn)
}

/// §17：其他连接（MCP 进程）提交写入后，本连接读到的值会变化；本连接自己的写入不改变它
pub fn data_version(conn: &Connection) -> rusqlite::Result<i64> {
    conn.query_row("PRAGMA data_version", [], |r| r.get(0))
}

pub fn user_version(conn: &Connection) -> rusqlite::Result<i64> {
    conn.query_row("PRAGMA user_version", [], |r| r.get(0))
}

fn migrate(conn: &Connection) -> rusqlite::Result<()> {
    let v = user_version(conn)?.max(0) as usize;
    for script in MIGRATIONS.iter().skip(v) {
        conn.execute_batch(&format!("BEGIN;\n{script}\nCOMMIT;")).inspect_err(|_| {
            let _ = conn.execute_batch("ROLLBACK;");
        })?;
    }
    Ok(())
}

fn row_to_memo(row: &Row) -> rusqlite::Result<Memo> {
    let questions: Option<String> = row.get(17)?;
    Ok(Memo {
        id: row.get(0)?,
        title: row.get(1)?,
        content: row.get(2)?,
        r#type: row.get(3)?,
        status: row.get(4)?,
        priority: row.get(5)?,
        source_channel: row.get(6)?,
        due_date: row.get(7)?,
        tags: row.get(8)?,
        created_at: row.get(9)?,
        updated_at: row.get(10)?,
        completed_at: row.get(11)?,
        project_id: row.get(12)?,
        project_name: row.get(13)?,
        project_active: row.get::<_, Option<i64>>(14)?.map(|a| a != 0),
        person_id: row.get(15)?,
        person_name: row.get(16)?,
        ai_questions: questions.and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default(),
        source: row.get(18)?,
        external_type: row.get(19)?,
        external_id: row.get(20)?,
        external_url: row.get(21)?,
        synced_at: row.get(22)?,
        sync_error: row.get(23)?,
        pending_writeback: row.get(24)?,
        local_note: row.get(25)?,
        project_remote: row.get::<_, i64>(26)? != 0,
        claude_session_id: row.get(27)?,
        work_dir: row.get(28)?,
        archived_at: row.get(29)?,
        sort_key: row.get(30)?,
    })
}

fn validate(m: &MemoInput) -> Result<(), String> {
    let len = m.title.trim().chars().count();
    if len == 0 || len > 200 {
        return Err("标题长度需为 1~200 字".into());
    }
    Ok(())
}

/// 空字符串的截止日期按“无”处理
fn due(m: &MemoInput) -> Option<&str> {
    m.due_date.as_deref().filter(|s| !s.is_empty())
}

/// 非空的筛选值
fn opt(v: &Option<String>) -> Option<&str> {
    v.as_deref().map(str::trim).filter(|s| !s.is_empty())
}

/// LIKE 模糊匹配的参数：转义 % _ \，配合 ESCAPE '\'
fn like(s: &str) -> String {
    let e = s.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_");
    format!("%{e}%")
}

/// 根据查询条件拼出 WHERE 子句；值一律走参数，枚举值按白名单校验
fn where_clause(q: &ListQuery) -> Result<(String, Vec<Value>), String> {
    let mut conds: Vec<String> = Vec::new();
    let mut args: Vec<Value> = Vec::new();
    let mut push = |cond: &str, vals: Vec<String>, conds: &mut Vec<String>| {
        let mut c = cond.to_string();
        for v in vals {
            args.push(Value::Text(v));
            c = c.replacen("{}", &format!("?{}", args.len()), 1);
        }
        conds.push(c);
    };

    if let Some(t) = opt(&q.r#type) {
        if !["task", "requirement"].contains(&t) {
            return Err(format!("未知类型：{t}"));
        }
        push("m.type = {}", vec![t.into()], &mut conds);
    }
    if let Some(list) = &q.status {
        let list: Vec<&str> = list.iter().map(|s| s.trim()).filter(|s| !s.is_empty()).collect();
        if !list.is_empty() {
            for s in &list {
                if !["todo", "doing", "done", "shelved"].contains(s) {
                    return Err(format!("未知状态：{s}"));
                }
            }
            let marks = vec!["{}"; list.len()].join(", ");
            push(&format!("m.status IN ({marks})"), list.iter().map(|s| s.to_string()).collect(), &mut conds);
        }
    }
    if let Some(t) = opt(&q.tag) {
        push(
            "instr(',' || replace(m.tags, ', ', ',') || ',', ',' || {} || ',') > 0",
            vec![t.into()],
            &mut conds,
        );
    }
    if let Some(s) = opt(&q.source) {
        let p = like(s);
        push(
            "(pe.name LIKE {} ESCAPE '\\' OR m.source_channel LIKE {} ESCAPE '\\')",
            vec![p.clone(), p],
            &mut conds,
        );
    }
    if let Some(d) = opt(&q.due_from) {
        push("m.due_date >= {}", vec![d.into()], &mut conds);
    }
    if let Some(d) = opt(&q.due_to) {
        push("m.due_date <= {}", vec![d.into()], &mut conds);
    }
    if let Some(d) = opt(&q.created_from) {
        push("substr(m.created_at, 1, 10) >= {}", vec![d.into()], &mut conds);
    }
    if let Some(d) = opt(&q.created_to) {
        push("substr(m.created_at, 1, 10) <= {}", vec![d.into()], &mut conds);
    }
    if let Some(d) = opt(&q.completed_from) {
        push("substr(m.completed_at, 1, 10) >= {}", vec![d.into()], &mut conds);
    }
    if let Some(d) = opt(&q.completed_to) {
        push("substr(m.completed_at, 1, 10) <= {}", vec![d.into()], &mut conds);
    }
    if let Some(k) = opt(&q.keyword) {
        let p = like(k);
        let mut cond = "(m.title LIKE {} ESCAPE '\\' OR m.content LIKE {} ESCAPE '\\' OR pe.name LIKE {} ESCAPE '\\' OR pe.aliases LIKE {} ESCAPE '\\'".to_string();
        let mut vals = vec![p.clone(), p.clone(), p.clone(), p];
        // “#123” 或纯数字：再按本地 id、外部 id（禅道任务/Bug 号）精确匹配
        let n = k.strip_prefix('#').unwrap_or(k);
        if !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()) {
            cond += " OR CAST(m.id AS TEXT) = {} OR m.external_id = {}";
            vals.extend([n.to_string(), n.to_string()]);
        }
        push(&(cond + ")"), vals, &mut conds);
    }

    // 整数条件放在最后：上面的 push 闭包借用着 args
    for (col, id) in [("m.project_id", q.project_id), ("m.person_id", q.person_id)] {
        match id {
            Some(0) => conds.push(format!("{col} IS NULL")),
            Some(id) => {
                args.push(Value::Integer(id));
                conds.push(format!("{col} = ?{}", args.len()));
            }
            None => {}
        }
    }
    if q.has_questions == Some(true) {
        conds.push("m.ai_questions IS NOT NULL".into());
    }
    match opt(&q.archived).unwrap_or("exclude") {
        "exclude" => conds.push("m.archived_at IS NULL".into()),
        "only" => conds.push("m.archived_at IS NOT NULL".into()),
        "all" => {}
        a => return Err(format!("未知归档条件：{a}")),
    }
    let sql = if conds.is_empty() { String::new() } else { format!("WHERE {}", conds.join(" AND ")) };
    Ok((sql, args))
}

pub fn list_memos(conn: &Connection, q: &ListQuery) -> Result<ListResult, String> {
    let (where_sql, mut args) = where_clause(q)?;
    let total: i64 = conn
        .query_row(
            &format!("SELECT COUNT(*) FROM {FROM} {where_sql}"),
            params_from_iter(args.iter()),
            |r| r.get(0),
        )
        .map_err(|e| e.to_string())?;
    let mut sql = format!(
        "SELECT {COLUMNS} FROM {FROM} {where_sql}
         ORDER BY CASE WHEN m.status IN ('todo', 'doing') THEN 0 ELSE 1 END,
                  m.sort_key IS NULL, m.sort_key ASC, m.due_date IS NULL, m.due_date ASC, m.created_at DESC, m.id DESC"
    );
    if q.page_size > 0 {
        let size = q.page_size.min(200);
        let page = q.page.max(1);
        sql.push_str(&format!(" LIMIT ?{} OFFSET ?{}", args.len() + 1, args.len() + 2));
        args.push(Value::Integer(size));
        args.push(Value::Integer((page - 1) * size));
    }
    let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
    let list = stmt
        .query_map(params_from_iter(args.iter()), row_to_memo)
        .map_err(|e| e.to_string())?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(|e| e.to_string())?;
    Ok(ListResult { list, total })
}

/// F8：未完成（待处理/进行中）且截止日期 <= 今天（本地时间）的条目数，返回 (已逾期, 今天到期)
pub fn due_counts(conn: &Connection) -> Result<(i64, i64), String> {
    conn.query_row(
        "SELECT COALESCE(SUM(due_date < date('now', 'localtime')), 0),
                COALESCE(SUM(due_date = date('now', 'localtime')), 0)
         FROM memo WHERE status IN ('todo', 'doing') AND due_date IS NOT NULL",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
    .map_err(|e| e.to_string())
}

pub fn get_memo(conn: &Connection, id: i64) -> Result<Memo, String> {
    conn.query_row(
        &format!("SELECT {COLUMNS} FROM {FROM} WHERE m.id = ?1"),
        params![id],
        row_to_memo,
    )
    .optional()
    .map_err(|e| e.to_string())?
    .ok_or_else(|| format!("条目 {id} 不存在"))
}

pub fn create_memo(conn: &Connection, m: &MemoInput) -> Result<Memo, String> {
    validate(m)?;
    conn.execute(
        &format!(
            "INSERT INTO memo (title, content, type, status, priority, project_id, person_id,
                               source_channel, due_date, tags, local_note, completed_at, sort_key)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11,
                     CASE WHEN ?4 = 'done' THEN {NOW} ELSE NULL END, {TOP_SORT_KEY})"
        ),
        params![
            m.title.trim(),
            m.content,
            m.r#type,
            m.status,
            m.priority,
            m.project_id,
            m.person_id,
            m.source_channel,
            due(m),
            m.tags,
            m.local_note.as_deref().unwrap_or("")
        ],
    )
    .map_err(fk_err)?;
    get_memo(conn, conn.last_insert_rowid())
}

/// completed_at 规则：变为 done 时写入当前时间（原本就是 done 则保留），变为其他状态时清空。
/// UPDATE 中引用的 status 列为更新前的旧值。
fn completed_at_expr(status_param: &str) -> String {
    format!(
        "CASE WHEN {status_param} = 'done'
              THEN CASE WHEN status = 'done' THEN completed_at ELSE {NOW} END
              ELSE NULL END"
    )
}

/// 改回未完成（todo / doing）时取消归档。UPDATE 中引用的 archived_at 为更新前的旧值
fn archived_expr(status_param: &str) -> String {
    format!("archived_at = CASE WHEN {status_param} IN ('todo', 'doing') THEN NULL ELSE archived_at END")
}

/// 新条目排在组内顶部：当前最小 sort_key - 1（同步新建的远端条目同样使用）
pub(crate) const TOP_SORT_KEY: &str = "(SELECT COALESCE(MIN(sort_key), 1) - 1 FROM memo)";

/// 第 5 步完成回写（13.4）：同步条目变为 done 时排队回写（pending_writeback = '{}'，禅道工时由调用方补上）；
/// 改回其他状态时取消待回写并清掉回写失败的提示。本地条目永远为 NULL。
fn writeback_expr(status_param: &str) -> String {
    format!(
        "pending_writeback = CASE WHEN source = 'local' THEN NULL
                                  WHEN {status_param} = 'done'
                                  THEN CASE WHEN status = 'done' THEN pending_writeback ELSE '{{}}' END
                                  ELSE NULL END,
         sync_error = CASE WHEN {status_param} <> 'done' AND pending_writeback IS NOT NULL THEN '' ELSE sync_error END"
    )
}

/// 整体更新；3.5 起顺带删除值已改变字段（项目/提出人/截止/类型）的 AI 问题。
/// 第 5 步：同步条目的远端字段（标题、内容、截止；项目取自远端时含项目）保持原值（13.3）
pub fn update_memo(conn: &Connection, id: i64, m: &MemoInput) -> Result<Memo, String> {
    validate(m)?;
    let old = get_memo(conn, id)?;
    let mut m = m.clone();
    if old.is_synced() {
        m.title = old.title.clone();
        m.content = old.content.clone();
        m.due_date = old.due_date.clone();
        if old.project_remote {
            m.project_id = old.project_id;
        }
    }
    let m = &m;
    conn.execute(
        &format!(
            "UPDATE memo SET title = ?1, content = ?2, type = ?3, status = ?4, priority = ?5,
                    project_id = ?6, person_id = ?7, source_channel = ?8, due_date = ?9, tags = ?10,
                    local_note = COALESCE(?12, local_note),
                    completed_at = {}, {}, {}, updated_at = {NOW}
             WHERE id = ?11",
            completed_at_expr("?4"),
            writeback_expr("?4"),
            archived_expr("?4")
        ),
        params![
            m.title.trim(),
            m.content,
            m.r#type,
            m.status,
            m.priority,
            m.project_id,
            m.person_id,
            m.source_channel,
            due(m),
            m.tags,
            id,
            m.local_note
        ],
    )
    .map_err(fk_err)?;
    let new_due = due(m).map(String::from);
    let changed = |f: &str| match f {
        "project" => old.project_id != m.project_id,
        "person" => old.person_id != m.person_id,
        "due_date" => old.due_date != new_due,
        "type" => old.r#type != m.r#type,
        _ => false,
    };
    if old.ai_questions.iter().any(|q| changed(&q.field)) {
        let rest: Vec<AiQuestion> = old.ai_questions.into_iter().filter(|q| !changed(&q.field)).collect();
        set_questions(conn, id, &rest)?;
    }
    get_memo(conn, id)
}

/// 写入待确认问题；空数组存 NULL
pub fn set_questions(conn: &Connection, id: i64, qs: &[AiQuestion]) -> Result<(), String> {
    let v = if qs.is_empty() { None } else { Some(serde_json::to_string(qs).map_err(|e| e.to_string())?) };
    conn.execute("UPDATE memo SET ai_questions = ?1 WHERE id = ?2", params![v, id])
        .map_err(|e| e.to_string())?;
    Ok(())
}

/// 外键失败给出可读的提示
fn fk_err(e: rusqlite::Error) -> String {
    let s = e.to_string();
    if s.contains("FOREIGN KEY") { "项目或提出人不存在，请刷新后重试".into() } else { s }
}

pub fn set_memo_status(conn: &Connection, id: i64, status: &str) -> Result<Memo, String> {
    let n = conn
        .execute(
            &format!(
                "UPDATE memo SET status = ?1, completed_at = {}, {}, {}, updated_at = {NOW} WHERE id = ?2",
                completed_at_expr("?1"),
                writeback_expr("?1"),
                archived_expr("?1")
            ),
            params![status, id],
        )
        .map_err(|e| e.to_string())?;
    if n == 0 {
        return Err(format!("条目 {id} 不存在"));
    }
    get_memo(conn, id)
}

/// 归档 / 取消归档（只有已完成、已搁置的能归档；不改 updated_at，不影响同步的改动检测）
pub fn archive_memo(conn: &Connection, id: i64, archived: bool) -> Result<Memo, String> {
    let m = get_memo(conn, id)?;
    if archived {
        if !["done", "shelved"].contains(&m.status.as_str()) {
            return Err("只有已完成或已搁置的条目可以归档".into());
        }
        conn.execute(&format!("UPDATE memo SET archived_at = COALESCE(archived_at, {NOW}) WHERE id = ?1"), [id])
    } else {
        conn.execute("UPDATE memo SET archived_at = NULL WHERE id = ?1", [id])
    }
    .map_err(|e| e.to_string())?;
    get_memo(conn, id)
}

/// 一键归档：所有未归档的已完成、已搁置条目；返回归档条数
pub fn archive_finished(conn: &Connection) -> Result<usize, String> {
    conn.execute(
        &format!("UPDATE memo SET archived_at = {NOW} WHERE status IN ('done', 'shelved') AND archived_at IS NULL"),
        [],
    )
    .map_err(|e| e.to_string())
}

/// 自动归档：设置“完成 N 天后自动归档”（N <= 0 = 关闭），完成日期 <= 今天 - N 天的已完成条目归档；返回归档条数
pub fn auto_archive(conn: &Connection) -> Result<usize, String> {
    let n = auto_archive_days(conn)?;
    if n <= 0 {
        return Ok(0);
    }
    conn.execute(
        &format!(
            "UPDATE memo SET archived_at = {NOW}
             WHERE status = 'done' AND archived_at IS NULL AND completed_at IS NOT NULL
               AND substr(completed_at, 1, 10) <= date('now', 'localtime', ?1)"
        ),
        [format!("-{n} days")],
    )
    .map_err(|e| e.to_string())
}

/// 拖动排序：把 id 放到 before（上一条）与 after（下一条）之间，取两者 sort_key 的中间值；
/// 放到组首 / 组尾时取相邻值 ∓ 1。相邻条目没有 sort_key 或间隔过小（< 1e-6）时，
/// 把 group（拖动后该组的显示顺序，含 id）依次编号为 1..n。只写入涉及的行，不改 updated_at
pub fn reorder_memo(conn: &Connection, id: i64, before: Option<i64>, after: Option<i64>, group: &[i64]) -> Result<(), String> {
    let key = |i: i64| -> Result<Option<f64>, String> {
        conn.query_row("SELECT sort_key FROM memo WHERE id = ?1", [i], |r| r.get(0))
            .optional()
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("条目 {i} 不存在"))
    };
    key(id)?;
    let (b, a) = (before.map(key).transpose()?, after.map(key).transpose()?);
    let new = match (b, a) {
        (None, None) => return Ok(()),
        (Some(Some(x)), Some(Some(y))) => (y - x >= 1e-6).then_some((x + y) / 2.0),
        (Some(Some(x)), None) => Some(x + 1.0),
        (None, Some(Some(y))) => Some(y - 1.0),
        _ => None,
    };
    if let Some(k) = new {
        conn.execute("UPDATE memo SET sort_key = ?1 WHERE id = ?2", params![k, id]).map_err(|e| e.to_string())?;
        return Ok(());
    }
    for x in std::iter::once(id).chain(before).chain(after) {
        if !group.contains(&x) {
            return Err("排序所在分组不完整，请刷新后重试".into());
        }
    }
    let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
    for (i, gid) in group.iter().enumerate() {
        conn.execute("UPDATE memo SET sort_key = ?1 WHERE id = ?2", params![(i + 1) as f64, gid]).map_err(|e| e.to_string())?;
    }
    tx.commit().map_err(|e| e.to_string())
}

fn clean_opt(v: Option<&str>) -> Option<String> {
    v.map(str::trim).filter(|s| !s.is_empty()).map(String::from)
}

/// §15：关联 / 取消关联 Claude 会话（本地元数据，不改 updated_at，不影响同步与确认卡的改动检测）。
/// 任务还没有工作目录时才用会话的 cwd 填上；已有目录则保留；取消关联不清目录。空字符串按 NULL 处理
pub fn set_claude_link(conn: &Connection, id: i64, session_id: Option<&str>, cwd: Option<&str>) -> Result<Memo, String> {
    let n = conn
        .execute(
            "UPDATE memo SET claude_session_id = ?1, work_dir = COALESCE(work_dir, ?2) WHERE id = ?3",
            params![clean_opt(session_id), clean_opt(cwd), id],
        )
        .map_err(|e| e.to_string())?;
    if n == 0 {
        return Err(format!("条目 {id} 不存在"));
    }
    get_memo(conn, id)
}

/// §15：单独设置 / 清除任务的工作目录（与会话无关；不改 updated_at）。目录是否存在由调用方校验
pub fn set_work_dir(conn: &Connection, id: i64, dir: Option<&str>) -> Result<Memo, String> {
    let n = conn
        .execute("UPDATE memo SET work_dir = ?1 WHERE id = ?2", params![clean_opt(dir), id])
        .map_err(|e| e.to_string())?;
    if n == 0 {
        return Err(format!("条目 {id} 不存在"));
    }
    get_memo(conn, id)
}

/// §15：其他条目用过的工作目录，最近修改的在前（大小写 / 分隔符不同的重复由前端去重）
pub fn list_work_dirs(conn: &Connection) -> Result<Vec<String>, String> {
    let mut st = conn
        .prepare("SELECT work_dir FROM memo WHERE work_dir IS NOT NULL AND work_dir <> '' GROUP BY work_dir ORDER BY MAX(updated_at) DESC LIMIT 50")
        .map_err(|e| e.to_string())?;
    let rows = st.query_map([], |r| r.get::<_, String>(0)).map_err(|e| e.to_string())?;
    rows.collect::<Result<_, _>>().map_err(|e| e.to_string())
}

pub fn delete_memo(conn: &Connection, id: i64) -> Result<(), String> {
    conn.execute("DELETE FROM memo WHERE id = ?1", params![id])
        .map_err(|e| e.to_string())?;
    // 备注图片随条目删除（GUI、MCP、应用内 AI 都走这里；附件目录与数据库同级）
    if let Some(root) = crate::attach::root_of_db(conn) {
        crate::attach::remove_memo(&root, id);
    }
    Ok(())
}

pub fn list_tags(conn: &Connection) -> Result<Vec<String>, String> {
    let mut stmt = conn
        .prepare("SELECT tags FROM memo WHERE tags <> ''")
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([], |r| r.get::<_, String>(0))
        .map_err(|e| e.to_string())?;
    let mut tags = std::collections::BTreeSet::new();
    for row in rows {
        for t in row.map_err(|e| e.to_string())?.split(',') {
            let t = t.trim();
            if !t.is_empty() {
                tags.insert(t.to_string());
            }
        }
    }
    Ok(tags.into_iter().collect())
}

// ---- 项目 / 人员清单（3.5，设计文档 3.3） ----

#[derive(Debug, Clone, Serialize)]
pub struct DictItem {
    pub id: i64,
    pub name: String,
    /// 仅人员有别名，逗号分隔；项目恒为空
    pub aliases: String,
    pub active: bool,
    pub memo_count: i64,
}

/// save_dict_item 参数：无 id 新建，有 id 改名/改别名/停用启用
#[derive(Debug, Deserialize)]
pub struct DictInput {
    #[serde(default)]
    pub id: Option<i64>,
    pub name: String,
    /// None = 不修改（新建时为空）
    #[serde(default)]
    pub aliases: Option<String>,
    #[serde(default = "yes")]
    pub active: bool,
}

fn yes() -> bool {
    true
}

/// kind 白名单 → (表名, memo 外键列)；表名只来自这里的常量，不拼接外部输入
fn dict_table(kind: &str) -> Result<(&'static str, &'static str), String> {
    match kind {
        "project" => Ok(("project", "project_id")),
        "person" => Ok(("person", "person_id")),
        _ => Err(format!("未知清单：{kind}")),
    }
}

/// 别名：中英文逗号、顿号、分号分隔，去空、去重、去掉与本名相同的
pub fn normalize_aliases(name: &str, s: &str) -> String {
    let mut out: Vec<&str> = Vec::new();
    for a in s.split([',', '，', '、', ';', '；']).map(str::trim) {
        if !a.is_empty() && a != name && !out.contains(&a) {
            out.push(a);
        }
    }
    out.join(",")
}

fn dict_select(kind: &str) -> Result<String, String> {
    let (t, col) = dict_table(kind)?;
    let aliases = if kind == "person" { "d.aliases" } else { "''" };
    Ok(format!(
        "SELECT d.id, d.name, {aliases}, d.active, (SELECT COUNT(*) FROM memo WHERE {col} = d.id) FROM {t} d"
    ))
}

fn row_to_dict(r: &Row) -> rusqlite::Result<DictItem> {
    Ok(DictItem {
        id: r.get(0)?,
        name: r.get(1)?,
        aliases: r.get(2)?,
        active: r.get::<_, i64>(3)? != 0,
        memo_count: r.get(4)?,
    })
}

pub fn list_dict(conn: &Connection, kind: &str, include_inactive: bool) -> Result<Vec<DictItem>, String> {
    let sql = format!(
        "{} {} ORDER BY d.active DESC, d.id",
        dict_select(kind)?,
        if include_inactive { "" } else { "WHERE d.active = 1" }
    );
    let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
    stmt.query_map([], row_to_dict)
        .map_err(|e| e.to_string())?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(|e| e.to_string())
}

fn get_dict_item(conn: &Connection, kind: &str, id: i64) -> Result<DictItem, String> {
    conn.query_row(&format!("{} WHERE d.id = ?1", dict_select(kind)?), params![id], row_to_dict)
        .optional()
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "清单条目不存在".to_string())
}

/// 按名称精确查找（含已停用）：(id, active)
fn find_dict(conn: &Connection, kind: &str, name: &str) -> Result<Option<(i64, bool)>, String> {
    let (t, _) = dict_table(kind)?;
    conn.query_row(&format!("SELECT id, active FROM {t} WHERE name = ?1"), params![name], |r| {
        Ok((r.get(0)?, r.get::<_, i64>(1)? != 0))
    })
    .optional()
    .map_err(|e| e.to_string())
}

fn clean_name(name: &str) -> Result<&str, String> {
    let n = name.trim();
    match n.chars().count() {
        0 => Err("名称不能为空".into()),
        c if c > 50 => Err("名称不能超过 50 字".into()),
        _ => Ok(n),
    }
}

/// 取同名条目的 id（停用的重新启用），没有则新建
pub fn ensure_dict_item(conn: &Connection, kind: &str, name: &str) -> Result<i64, String> {
    let (t, _) = dict_table(kind)?;
    let name = clean_name(name)?;
    match find_dict(conn, kind, name)? {
        Some((id, active)) => {
            if !active {
                conn.execute(&format!("UPDATE {t} SET active = 1 WHERE id = ?1"), params![id])
                    .map_err(|e| e.to_string())?;
            }
            Ok(id)
        }
        None => {
            conn.execute(&format!("INSERT INTO {t} (name) VALUES (?1)"), params![name])
                .map_err(|e| e.to_string())?;
            Ok(conn.last_insert_rowid())
        }
    }
}

/// 第 5 步同步条目的项目（13.3）：名称在清单中（含停用）直接引用、不重新启用；不在则新增（启用）。超过 50 字截断
pub fn project_ref(conn: &Connection, name: &str) -> Result<i64, String> {
    let name: String = name.trim().chars().take(50).collect();
    match find_dict(conn, "project", &name)? {
        Some((id, _)) => Ok(id),
        None => ensure_dict_item(conn, "project", &name),
    }
}

/// 只读版 project_ref（同步预览用）：返回 (规整后的名称, 已有 id)；id 为 None = 不在清单，确认同步时新增
pub fn project_lookup(conn: &Connection, name: &str) -> Result<(String, Option<i64>), String> {
    let name: String = name.trim().chars().take(50).collect();
    let id = find_dict(conn, "project", &name)?.map(|(id, _)| id);
    Ok((name, id))
}

/// 新建：同名停用项重新启用并返回它，同名启用项报错；修改：重名报错
pub fn save_dict_item(conn: &Connection, kind: &str, item: &DictInput) -> Result<DictItem, String> {
    let (t, _) = dict_table(kind)?;
    let name = clean_name(&item.name)?;
    let existing = find_dict(conn, kind, name)?;
    let id = match item.id {
        None => {
            if let Some((_, true)) = existing {
                return Err(format!("『{name}』已在清单中"));
            }
            ensure_dict_item(conn, kind, name)?
        }
        Some(id) => {
            if let Some((_, active)) = existing.filter(|(other, _)| *other != id) {
                return Err(format!("已有同名的『{name}』{}，不能重名", if active { "" } else { "（已停用）" }));
            }
            let n = conn
                .execute(&format!("UPDATE {t} SET name = ?1, active = ?2 WHERE id = ?3"), params![name, item.active, id])
                .map_err(|e| e.to_string())?;
            if n == 0 {
                return Err("清单条目不存在".into());
            }
            id
        }
    };
    if kind == "person" {
        if let Some(a) = &item.aliases {
            conn.execute("UPDATE person SET aliases = ?1 WHERE id = ?2", params![normalize_aliases(name, a), id])
                .map_err(|e| e.to_string())?;
        }
    }
    get_dict_item(conn, kind, id)
}

/// 仅未被任何备忘引用的条目可删除，否则只能停用
pub fn delete_dict_item(conn: &Connection, kind: &str, id: i64) -> Result<(), String> {
    let (t, _) = dict_table(kind)?;
    let item = get_dict_item(conn, kind, id)?;
    if item.memo_count > 0 {
        return Err(format!("已被 {} 条备忘使用，只能停用", item.memo_count));
    }
    conn.execute(&format!("DELETE FROM {t} WHERE id = ?1"), params![id])
        .map_err(|e| e.to_string())?;
    Ok(())
}

/// A5 回答一个追问：value 为 None/空 = 忽略；项目/人员的新名称自动加入清单（同名停用项重新启用）
pub fn answer_ai_question(conn: &Connection, id: i64, field: &str, value: Option<&str>) -> Result<Memo, String> {
    let m = get_memo(conn, id)?;
    if !m.ai_questions.iter().any(|q| q.field == field) {
        return Ok(m); // 已回答或已忽略
    }
    let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
    if let Some(v) = value.map(str::trim).filter(|v| !v.is_empty()) {
        let mut input = MemoInput::from_memo(&m);
        match field {
            "project" => input.project_id = Some(ensure_dict_item(conn, "project", v)?),
            "person" => input.person_id = Some(ensure_dict_item(conn, "person", v)?),
            "due_date" if crate::ai::is_date(v) => input.due_date = Some(v.into()),
            "type" if ["task", "requirement"].contains(&v) => input.r#type = v.into(),
            _ => return Err(format!("回答不合法：{field} = {v}")),
        }
        update_memo(conn, id, &input)?;
    }
    let rest: Vec<AiQuestion> = get_memo(conn, id)?.ai_questions.into_iter().filter(|q| q.field != field).collect();
    set_questions(conn, id, &rest)?;
    tx.commit().map_err(|e| e.to_string())?;
    get_memo(conn, id)
}

// ---- 设置（setting 表） ----

const KEY_BASE_URL: &str = "ai_base_url";
const KEY_MODEL: &str = "ai_model";
const KEY_API_KEY: &str = "ai_api_key";

pub(crate) fn get_setting(conn: &Connection, key: &str) -> Result<String, String> {
    conn.query_row("SELECT value FROM setting WHERE key = ?1", params![key], |r| r.get(0))
        .optional()
        .map(Option::unwrap_or_default)
        .map_err(|e| e.to_string())
}

pub(crate) fn set_setting(conn: &Connection, key: &str, value: &str) -> Result<(), String> {
    conn.execute(
        "INSERT INTO setting (key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![key, value],
    )
    .map(|_| ())
    .map_err(|e| e.to_string())
}

// 第 5 步同步配置（13.2）
pub(crate) const KEY_SYNC_LAST_AT: &str = "sync_last_at";
pub(crate) const KEY_FS_ENABLED: &str = "feishu_enabled";
pub(crate) const KEY_FS_APP_ID: &str = "feishu_app_id";
pub(crate) const KEY_FS_SECRET: &str = "feishu_app_secret";
pub(crate) const KEY_FS_OPEN_ID: &str = "feishu_open_id";
pub(crate) const KEY_FS_TABLES: &str = "feishu_tables";
pub(crate) const KEY_ZT_ENABLED: &str = "zentao_enabled";
pub(crate) const KEY_ZT_URL: &str = "zentao_url";
pub(crate) const KEY_ZT_ACCOUNT: &str = "zentao_account";
pub(crate) const KEY_ZT_PASSWORD: &str = "zentao_password";
/// 要同步的禅道项目（JSON 数组 [{id, name}]），2026-12-15 起只同步所选项目
pub(crate) const KEY_ZT_PROJECTS: &str = "zentao_projects";
/// §16：已推送到禅道的飞书记录（JSON 数组，元素为 external_id = app_token/table_id/record_id）；同步飞书时跳过，不再更新也不重新新建
pub(crate) const KEY_FS_TRANSFERRED: &str = "feishu_transferred";
/// 完成 N 天后自动归档；0 / 未设置 = 关闭
const KEY_AUTO_ARCHIVE_DAYS: &str = "auto_archive_days";

fn auto_archive_days(conn: &Connection) -> Result<i64, String> {
    Ok(get_setting(conn, KEY_AUTO_ARCHIVE_DAYS)?.parse().unwrap_or(0))
}

/// 选中的一个禅道项目；name 为保存时禅道上的项目名（同步条目的项目名即取它）
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ZentaoProject {
    pub id: i64,
    pub name: String,
}

/// 飞书多维表格的一张表及字段映射；url 为用户填写的原文，app_token / table_id 由它解析
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FeishuTable {
    pub url: String,
    pub app_token: String,
    pub table_id: String,
    pub assignee_field: String,
    pub status_field: String,
    pub done_value: String,
    pub title_field: String,
    pub content_field: String,
    pub due_field: String,
    /// 可空
    pub project_field: String,
}

/// 解析表格地址：`https://xx.feishu.cn/base/{app_token}?table={table_id}`，或手填 `app_token/table_id`（也认 + 和空格）
pub fn parse_feishu_table(s: &str) -> Result<(String, String), String> {
    let s = s.trim();
    if s.contains("/wiki/") {
        return Err("知识库（/wiki/）链接暂不支持，请手填 app_token/table_id".into());
    }
    let ok = |t: &str| !t.is_empty() && t.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    if let Some(i) = s.find("/base/") {
        let rest = &s[i + 6..];
        let token: String = rest.chars().take_while(|c| !matches!(c, '?' | '#' | '/')).collect();
        let table = rest
            .split(['?', '&', '#'])
            .find_map(|kv| kv.strip_prefix("table="))
            .unwrap_or("")
            .to_string();
        if ok(&token) && ok(&table) {
            return Ok((token, table));
        }
        return Err("没能从链接中解析出 app_token 和 table（链接须含 ?table=tbl…），请手填 app_token/table_id".into());
    }
    let parts: Vec<&str> = s.split(['/', '+', ' ']).map(str::trim).filter(|p| !p.is_empty()).collect();
    match parts.as_slice() {
        [a, t] if ok(a) && ok(t) => Ok((a.to_string(), t.to_string())),
        _ => Err("表格请填 feishu.cn/base/ 开头的链接，或 app_token/table_id".into()),
    }
}

/// 返回给前端的设置：api_key、飞书 app_secret、禅道密码只给掩码
#[derive(Debug, Serialize)]
pub struct Settings {
    pub ai_base_url: String,
    pub ai_model: String,
    pub ai_api_key: String,
    pub ai_configured: bool,
    /// 最近一次同步完成时间（ISO），空 = 从未同步
    pub sync_last_at: String,
    pub feishu_enabled: bool,
    pub feishu_app_id: String,
    pub feishu_app_secret: String,
    pub feishu_open_id: String,
    pub feishu_tables: Vec<FeishuTable>,
    pub zentao_enabled: bool,
    pub zentao_url: String,
    pub zentao_account: String,
    pub zentao_password: String,
    pub zentao_projects: Vec<ZentaoProject>,
    /// 完成 N 天后自动归档，0 = 关闭
    pub auto_archive_days: i64,
}

/// 保存设置：ai_api_key / feishu_app_secret / zentao_password 为空或缺省表示不修改，对应 *_clear = true 时删除；
/// 同步配置各字段缺省（None）表示不修改
#[derive(Debug, Deserialize)]
pub struct SettingsInput {
    #[serde(default)]
    pub ai_base_url: String,
    #[serde(default)]
    pub ai_model: String,
    #[serde(default)]
    pub ai_api_key: Option<String>,
    #[serde(default)]
    pub ai_api_key_clear: bool,
    #[serde(default)]
    pub feishu_enabled: Option<bool>,
    #[serde(default)]
    pub feishu_app_id: Option<String>,
    #[serde(default)]
    pub feishu_app_secret: Option<String>,
    #[serde(default)]
    pub feishu_app_secret_clear: bool,
    #[serde(default)]
    pub feishu_open_id: Option<String>,
    #[serde(default)]
    pub feishu_tables: Option<Vec<FeishuTable>>,
    #[serde(default)]
    pub zentao_enabled: Option<bool>,
    #[serde(default)]
    pub zentao_url: Option<String>,
    #[serde(default)]
    pub zentao_account: Option<String>,
    #[serde(default)]
    pub zentao_password: Option<String>,
    #[serde(default)]
    pub zentao_password_clear: bool,
    #[serde(default)]
    pub zentao_projects: Option<Vec<ZentaoProject>>,
    #[serde(default)]
    pub auto_archive_days: Option<i64>,
}

/// 掩码：sk-abcdef123456 → sk-****3456；过短的只显示 ****
pub fn mask_key(key: &str) -> String {
    let chars: Vec<char> = key.chars().collect();
    match chars.len() {
        0 => String::new(),
        n if n <= 8 => "****".into(),
        n => format!(
            "{}****{}",
            chars[..3].iter().collect::<String>(),
            chars[n - 4..].iter().collect::<String>()
        ),
    }
}

/// AI 接入配置（含明文 key，只在 Rust 端使用）
#[derive(Debug, Clone)]
pub struct AiConfig {
    pub base_url: String,
    pub model: String,
    pub api_key: String,
}

/// 三项都填了才算已配置
pub fn load_ai_config(conn: &Connection) -> Result<Option<AiConfig>, String> {
    let c = AiConfig {
        base_url: get_setting(conn, KEY_BASE_URL)?,
        model: get_setting(conn, KEY_MODEL)?,
        api_key: get_setting(conn, KEY_API_KEY)?,
    };
    Ok((!c.base_url.is_empty() && !c.model.is_empty() && !c.api_key.is_empty()).then_some(c))
}

/// 布尔设置：未设置时取默认值
pub(crate) fn get_flag(conn: &Connection, key: &str, default: bool) -> Result<bool, String> {
    let v = get_setting(conn, key)?;
    Ok(if v.is_empty() { default } else { v == "1" })
}

pub(crate) fn feishu_tables(conn: &Connection) -> Result<Vec<FeishuTable>, String> {
    let v = get_setting(conn, KEY_FS_TABLES)?;
    Ok(if v.is_empty() { Vec::new() } else { serde_json::from_str(&v).unwrap_or_default() })
}

pub(crate) fn zentao_projects(conn: &Connection) -> Result<Vec<ZentaoProject>, String> {
    let v = get_setting(conn, KEY_ZT_PROJECTS)?;
    Ok(if v.is_empty() { Vec::new() } else { serde_json::from_str(&v).unwrap_or_default() })
}

/// 禅道项目名规整为清单名称（与同步时的 project_lookup 一致：去首尾空白、最多 50 字）
pub(crate) fn zentao_project_name(name: &str) -> String {
    name.trim().chars().take(50).collect()
}

/// §16：已转给禅道的飞书记录
pub(crate) fn feishu_transferred(conn: &Connection) -> Result<HashSet<String>, String> {
    let v = get_setting(conn, KEY_FS_TRANSFERRED)?;
    Ok(if v.is_empty() { HashSet::new() } else { serde_json::from_str::<Vec<String>>(&v).unwrap_or_default().into_iter().collect() })
}

/// §16：记下一条已转给禅道的飞书记录（去重，保持加入顺序）
pub(crate) fn add_feishu_transferred(conn: &Connection, external_id: &str) -> Result<(), String> {
    let v = get_setting(conn, KEY_FS_TRANSFERRED)?;
    let mut list: Vec<String> = if v.is_empty() { Vec::new() } else { serde_json::from_str(&v).unwrap_or_default() };
    if !list.iter().any(|x| x == external_id) {
        list.push(external_id.to_string());
    }
    set_setting(conn, KEY_FS_TRANSFERRED, &serde_json::to_string(&list).map_err(|e| e.to_string())?)
}

/// 禅道密码只显示固定掩码（不透露任何字符），未设置时为空
fn mask_password(p: &str) -> String {
    if p.is_empty() { String::new() } else { "********".into() }
}

pub fn get_settings(conn: &Connection) -> Result<Settings, String> {
    let key = get_setting(conn, KEY_API_KEY)?;
    Ok(Settings {
        ai_base_url: get_setting(conn, KEY_BASE_URL)?,
        ai_model: get_setting(conn, KEY_MODEL)?,
        ai_api_key: mask_key(&key),
        ai_configured: load_ai_config(conn)?.is_some(),
        sync_last_at: get_setting(conn, KEY_SYNC_LAST_AT)?,
        feishu_enabled: get_flag(conn, KEY_FS_ENABLED, false)?,
        feishu_app_id: get_setting(conn, KEY_FS_APP_ID)?,
        feishu_app_secret: mask_key(&get_setting(conn, KEY_FS_SECRET)?),
        feishu_open_id: get_setting(conn, KEY_FS_OPEN_ID)?,
        feishu_tables: feishu_tables(conn)?,
        zentao_enabled: get_flag(conn, KEY_ZT_ENABLED, false)?,
        zentao_url: get_setting(conn, KEY_ZT_URL)?,
        zentao_account: get_setting(conn, KEY_ZT_ACCOUNT)?,
        zentao_password: mask_password(&get_setting(conn, KEY_ZT_PASSWORD)?),
        zentao_projects: zentao_projects(conn)?,
        auto_archive_days: auto_archive_days(conn)?,
    })
}

/// 密钥类字段：clear = 删除；非空 = 覆盖；空/缺省 = 不修改
fn save_secret(conn: &Connection, key: &str, v: &Option<String>, clear: bool) -> Result<(), String> {
    if clear {
        set_setting(conn, key, "")
    } else if let Some(k) = v.as_deref().map(str::trim).filter(|k| !k.is_empty()) {
        set_setting(conn, key, k)
    } else {
        Ok(())
    }
}

/// 校验并规整飞书表格列表：解析 app_token / table_id，必填映射字段不能为空
fn clean_tables(tables: &[FeishuTable]) -> Result<Vec<FeishuTable>, String> {
    let mut out = Vec::new();
    for (i, t) in tables.iter().enumerate() {
        let n = i + 1;
        let mut t = t.clone();
        for f in [
            &mut t.url,
            &mut t.assignee_field,
            &mut t.status_field,
            &mut t.done_value,
            &mut t.title_field,
            &mut t.content_field,
            &mut t.due_field,
            &mut t.project_field,
        ] {
            *f = f.trim().to_string();
        }
        let (app_token, table_id) = parse_feishu_table(&t.url).map_err(|e| format!("飞书第 {n} 张表：{e}"))?;
        (t.app_token, t.table_id) = (app_token, table_id);
        for (v, name) in [(&t.assignee_field, "负责人字段"), (&t.status_field, "状态字段"), (&t.done_value, "完成值"), (&t.title_field, "标题字段")] {
            if v.is_empty() {
                return Err(format!("飞书第 {n} 张表：{name}不能为空"));
            }
        }
        out.push(t);
    }
    Ok(out)
}

pub fn save_settings(conn: &Connection, s: &SettingsInput) -> Result<Settings, String> {
    // 先校验，全部合法再写入
    let tables = s.feishu_tables.as_deref().map(clean_tables).transpose()?;
    let zt_url = s.zentao_url.as_deref().map(|u| u.trim().trim_end_matches('/').to_string());
    if let Some(u) = zt_url.as_deref().filter(|u| !u.is_empty()) {
        if !(u.starts_with("http://") || u.starts_with("https://")) {
            return Err("禅道服务器地址需以 http:// 或 https:// 开头".into());
        }
    }
    if s.auto_archive_days.is_some_and(|n| !(0..=3650).contains(&n)) {
        return Err("自动归档天数需为 0~3650（0 = 关闭）".into());
    }
    let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
    if let Some(n) = s.auto_archive_days {
        set_setting(conn, KEY_AUTO_ARCHIVE_DAYS, &n.to_string())?;
    }
    set_setting(conn, KEY_BASE_URL, s.ai_base_url.trim().trim_end_matches('/'))?;
    set_setting(conn, KEY_MODEL, s.ai_model.trim())?;
    save_secret(conn, KEY_API_KEY, &s.ai_api_key, s.ai_api_key_clear)?;
    let flag = |b: bool| if b { "1" } else { "0" };
    if let Some(b) = s.feishu_enabled {
        set_setting(conn, KEY_FS_ENABLED, flag(b))?;
    }
    for (key, v) in [(KEY_FS_APP_ID, &s.feishu_app_id), (KEY_FS_OPEN_ID, &s.feishu_open_id), (KEY_ZT_ACCOUNT, &s.zentao_account)] {
        if let Some(v) = v {
            set_setting(conn, key, v.trim())?;
        }
    }
    save_secret(conn, KEY_FS_SECRET, &s.feishu_app_secret, s.feishu_app_secret_clear)?;
    if let Some(t) = tables {
        set_setting(conn, KEY_FS_TABLES, &serde_json::to_string(&t).map_err(|e| e.to_string())?)?;
    }
    if let Some(b) = s.zentao_enabled {
        set_setting(conn, KEY_ZT_ENABLED, flag(b))?;
    }
    if let Some(u) = zt_url {
        set_setting(conn, KEY_ZT_URL, &u)?;
    }
    // 密码不 trim（可能含空格）；空 = 不修改
    if s.zentao_password_clear {
        set_setting(conn, KEY_ZT_PASSWORD, "")?;
    } else if let Some(p) = s.zentao_password.as_deref().filter(|p| !p.is_empty()) {
        set_setting(conn, KEY_ZT_PASSWORD, p)?;
    }
    // 所选禅道项目：去重、去空名后保存，并按禅道名称加入项目清单（同名停用项重新启用）；取消勾选不动清单
    if let Some(list) = &s.zentao_projects {
        let mut ids = HashSet::new();
        let list: Vec<ZentaoProject> = list
            .iter()
            .map(|p| ZentaoProject { id: p.id, name: zentao_project_name(&p.name) })
            .filter(|p| p.id > 0 && !p.name.is_empty() && ids.insert(p.id))
            .collect();
        for p in &list {
            ensure_dict_item(conn, "project", &p.name)?;
        }
        set_setting(conn, KEY_ZT_PROJECTS, &serde_json::to_string(&list).map_err(|e| e.to_string())?)?;
    }
    tx.commit().map_err(|e| e.to_string())?;
    get_settings(conn)
}

/// 本地今天的日期与星期，如 ("2026-12-14", "星期一")
pub fn today(conn: &Connection) -> Result<(String, String), String> {
    let (date, w): (String, i64) = conn
        .query_row(
            "SELECT date('now', 'localtime'), CAST(strftime('%w', 'now', 'localtime') AS INTEGER)",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .map_err(|e| e.to_string())?;
    let wd = ["日", "一", "二", "三", "四", "五", "六"][w as usize % 7];
    Ok((date, format!("星期{wd}")))
}

/// A3 取数：completed_at 落在 [from, to]（按日期）的为“已完成”，当前状态为 doing 的为“进行中”
pub fn summary_items(conn: &Connection, from: &str, to: &str) -> Result<(Vec<Memo>, Vec<Memo>), String> {
    let query = |sql: &str, args: &[&dyn rusqlite::ToSql]| -> Result<Vec<Memo>, String> {
        let mut stmt = conn.prepare(sql).map_err(|e| e.to_string())?;
        stmt.query_map(args, row_to_memo)
            .map_err(|e| e.to_string())?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(|e| e.to_string())
    };
    let done = query(
        &format!(
            "SELECT {COLUMNS} FROM {FROM}
             WHERE m.completed_at IS NOT NULL AND substr(m.completed_at, 1, 10) BETWEEN ?1 AND ?2
             ORDER BY m.completed_at"
        ),
        &[&from, &to],
    )?;
    let doing = query(
        &format!("SELECT {COLUMNS} FROM {FROM} WHERE m.status = 'doing' ORDER BY m.due_date IS NULL, m.due_date, m.id"),
        &[],
    )?;
    Ok((done, doing))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn conn() -> Connection {
        let c = Connection::open_in_memory().unwrap();
        init(&c).unwrap();
        c
    }

    fn input(title: &str, status: &str) -> MemoInput {
        MemoInput {
            title: title.into(),
            content: "内容".into(),
            r#type: "task".into(),
            status: status.into(),
            priority: "medium".into(),
            project_id: None,
            person_id: None,
            source_channel: String::new(),
            due_date: None,
            tags: "项目A,客户甲".into(),
            local_note: None,
        }
    }

    #[test]
    fn create_and_get() {
        let c = conn();
        let m = create_memo(&c, &input("整理资料清单", "todo")).unwrap();
        assert_eq!(m.title, "整理资料清单");
        assert_eq!(m.status, "todo");
        assert!(m.completed_at.is_none());
        assert!(!m.created_at.is_empty());
        assert_eq!(get_memo(&c, m.id).unwrap().id, m.id);

        let done = create_memo(&c, &input("已做完", "done")).unwrap();
        assert!(done.completed_at.is_some());
    }

    #[test]
    fn create_with_title_only() {
        let c = conn();
        let m: MemoInput = serde_json::from_str(r#"{"title":"  张三说下周三前导出报表加一列  "}"#).unwrap();
        let m = create_memo(&c, &m).unwrap();
        assert_eq!(m.title, "张三说下周三前导出报表加一列");
        assert_eq!(m.r#type, "task");
        assert_eq!(m.status, "todo");
        assert_eq!(m.priority, "medium");
        assert_eq!(m.content, "");
        assert_eq!(m.tags, "");
        assert!(m.due_date.is_none());
        assert!(m.completed_at.is_none());
    }

    #[test]
    fn create_rejects_bad_input() {
        let c = conn();
        assert!(create_memo(&c, &input("   ", "todo")).is_err());
        let mut bad = input("x", "todo");
        bad.r#type = "other".into();
        assert!(create_memo(&c, &bad).is_err());
    }

    #[test]
    fn list_orders_and_pages() {
        let c = conn();
        let done = create_memo(&c, &input("完成的", "done")).unwrap();
        let mut late = input("晚截止", "todo");
        late.due_date = Some("2026-12-30".into());
        create_memo(&c, &late).unwrap();
        let mut early = input("早截止", "doing");
        early.due_date = Some("2026-12-20".into());
        create_memo(&c, &early).unwrap();

        let r = list_memos(&c, &ListQuery { page: 1, page_size: 20, ..Default::default() }).unwrap();
        assert_eq!(r.total, 3);
        let titles: Vec<_> = r.list.iter().map(|m| m.title.as_str()).collect();
        assert_eq!(titles, ["早截止", "晚截止", "完成的"]);
        assert_eq!(r.list[2].id, done.id);

        let p2 = list_memos(&c, &ListQuery { page: 2, page_size: 2, ..Default::default() }).unwrap();
        assert_eq!(p2.total, 3);
        assert_eq!(p2.list.len(), 1);
    }

    #[test]
    fn update_sets_and_clears_completed_at() {
        let c = conn();
        let m = create_memo(&c, &input("事项", "todo")).unwrap();

        let mut edit = input("事项-改", "done");
        edit.due_date = Some("2026-12-31".into());
        let u = update_memo(&c, m.id, &edit).unwrap();
        assert_eq!(u.title, "事项-改");
        assert_eq!(u.due_date.as_deref(), Some("2026-12-31"));
        let first = u.completed_at.clone().expect("done 时应写入 completed_at");

        // 已是 done 再次保存：保留原完成时间
        c.execute(
            "UPDATE memo SET completed_at = '2000-01-01T00:00:00' WHERE id = ?1",
            params![m.id],
        )
        .unwrap();
        let again = update_memo(&c, m.id, &edit).unwrap();
        assert_eq!(again.completed_at.as_deref(), Some("2000-01-01T00:00:00"));
        assert!(!first.is_empty());

        // done -> todo：清空
        let reopened = update_memo(&c, m.id, &input("事项-改", "todo")).unwrap();
        assert!(reopened.completed_at.is_none());

        assert!(update_memo(&c, 9999, &edit).is_err());
    }

    #[test]
    fn local_items_save_note() {
        let c = conn();
        let mut i = input("本地事项", "todo");
        i.local_note = Some("# 备注\n- 第一条".into());
        let m = create_memo(&c, &i).unwrap();
        assert_eq!(m.local_note, "# 备注\n- 第一条", "新建时写入备注");
        let mut e = input("本地事项", "doing");
        e.local_note = Some("改过的备注".into());
        assert_eq!(update_memo(&c, m.id, &e).unwrap().local_note, "改过的备注", "本地条目修改备注");
        assert_eq!(update_memo(&c, m.id, &input("本地事项", "doing")).unwrap().local_note, "改过的备注", "缺省 = 不修改");
        e.local_note = Some(String::new());
        assert_eq!(update_memo(&c, m.id, &e).unwrap().local_note, "", "可清空");
    }

    #[test]
    fn set_status_sets_and_clears_completed_at() {
        let c = conn();
        let m = create_memo(&c, &input("事项", "todo")).unwrap();
        let d = set_memo_status(&c, m.id, "done").unwrap();
        assert_eq!(d.status, "done");
        assert!(d.completed_at.is_some());
        let s = set_memo_status(&c, m.id, "shelved").unwrap();
        assert_eq!(s.status, "shelved");
        assert!(s.completed_at.is_none());
        assert!(set_memo_status(&c, m.id, "bogus").is_err());
    }

    #[test]
    fn delete_removes_row() {
        let c = conn();
        let m = create_memo(&c, &input("待删", "todo")).unwrap();
        delete_memo(&c, m.id).unwrap();
        assert!(get_memo(&c, m.id).is_err());
        assert_eq!(list_memos(&c, &ListQuery { page: 1, page_size: 20, ..Default::default() }).unwrap().total, 0);
    }

    #[test]
    fn tags_are_deduplicated() {
        let c = conn();
        create_memo(&c, &input("a", "todo")).unwrap();
        let mut b = input("b", "todo");
        b.tags = "客户甲, 项目C".into();
        create_memo(&c, &b).unwrap();
        assert_eq!(list_tags(&c).unwrap(), ["客户甲", "项目A", "项目C"]);
    }

    // ---- 步骤 2：筛选 ----

    /// 造一组覆盖各筛选字段的数据
    fn seed(c: &Connection) {
        let rows = [
            // title, type, status, person, channel, due, tags, content
            ("导出报表加一列", "requirement", "todo", "张三", "飞书", Some("2026-12-10"), "报表,客户甲", "销售提的"),
            ("整理资料清单", "task", "doing", "", "", Some("2026-12-15"), "发布", "v1.0"),
            ("统计口径调整", "requirement", "done", "王五", "会议", Some("2026-12-20"), "统计", "口径 100% 对齐"),
            ("调研自动更新", "task", "shelved", "", "", None, "技术预研", "先不做"),
            ("修复首页样式", "task", "todo", "", "", Some("2026-12-31"), "登录, 报表", "张三反馈"),
        ];
        for (title, ty, st, who, ch, due, tags, content) in rows {
            let person_id = (!who.is_empty()).then(|| ensure_dict_item(c, "person", who).unwrap());
            create_memo(
                c,
                &MemoInput {
                    title: title.into(),
                    content: content.into(),
                    r#type: ty.into(),
                    status: st.into(),
                    priority: "medium".into(),
                    project_id: None,
                    person_id,
                    source_channel: ch.into(),
                    due_date: due.map(Into::into),
                    tags: tags.into(),
                    local_note: None,
                },
            )
            .unwrap();
        }
    }

    fn titles(c: &Connection, json: &str) -> Vec<String> {
        let q: ListQuery = serde_json::from_str(json).unwrap();
        let mut t: Vec<String> = list_memos(c, &q).unwrap().list.into_iter().map(|m| m.title).collect();
        t.sort();
        t
    }

    fn sorted(v: &[&str]) -> Vec<String> {
        let mut v: Vec<String> = v.iter().map(|s| s.to_string()).collect();
        v.sort();
        v
    }

    #[test]
    fn filter_default_returns_all() {
        let c = conn();
        seed(&c);
        assert_eq!(titles(&c, "{}").len(), 5);
        // 空字符串/空数组/null 都视为不筛选
        let q = r#"{"type":"","status":[],"tag":null,"source":"","due_from":"","due_to":null,"keyword":"  "}"#;
        assert_eq!(titles(&c, q).len(), 5);
    }

    #[test]
    fn filter_by_type_and_status() {
        let c = conn();
        seed(&c);
        assert_eq!(titles(&c, r#"{"type":"requirement"}"#), sorted(&["导出报表加一列", "统计口径调整"]));
        assert_eq!(titles(&c, r#"{"status":["todo","doing"]}"#), sorted(&["导出报表加一列", "整理资料清单", "修复首页样式"]));
        assert_eq!(titles(&c, r#"{"status":["shelved"]}"#), sorted(&["调研自动更新"]));
        assert!(list_memos(&c, &serde_json::from_str(r#"{"type":"bug"}"#).unwrap()).is_err());
        assert!(list_memos(&c, &serde_json::from_str(r#"{"status":["x' OR 1=1 --"]}"#).unwrap()).is_err());
    }

    #[test]
    fn filter_by_tag_matches_whole_tag() {
        let c = conn();
        seed(&c);
        // "登录, 报表" 中带空格的标签也能匹配
        assert_eq!(titles(&c, r#"{"tag":"报表"}"#), sorted(&["导出报表加一列", "修复首页样式"]));
        assert_eq!(titles(&c, r#"{"tag":"客户甲"}"#), sorted(&["导出报表加一列"]));
        // 不做子串匹配
        assert!(titles(&c, r#"{"tag":"报"}"#).is_empty());
    }

    #[test]
    fn filter_by_source() {
        let c = conn();
        seed(&c);
        assert_eq!(titles(&c, r#"{"source":"张三"}"#), sorted(&["导出报表加一列"]));
        assert_eq!(titles(&c, r#"{"source":"会议"}"#), sorted(&["统计口径调整"]));
    }

    #[test]
    fn filter_by_due_range() {
        let c = conn();
        seed(&c);
        assert_eq!(
            titles(&c, r#"{"due_from":"2026-12-15","due_to":"2026-12-20"}"#),
            sorted(&["整理资料清单", "统计口径调整"])
        );
        assert_eq!(titles(&c, r#"{"due_to":"2026-12-14"}"#), sorted(&["导出报表加一列"]));
        // 无截止日期的条目不参与日期范围
        assert_eq!(titles(&c, r#"{"due_from":"2000-01-01"}"#).len(), 4);
    }

    #[test]
    fn filter_by_keyword() {
        let c = conn();
        seed(&c);
        // 标题、内容、提出人
        assert_eq!(titles(&c, r#"{"keyword":"清单"}"#), sorted(&["整理资料清单"]));
        assert_eq!(titles(&c, r#"{"keyword":"先不做"}"#), sorted(&["调研自动更新"]));
        assert_eq!(titles(&c, r#"{"keyword":"张三"}"#), sorted(&["导出报表加一列", "修复首页样式"]));
        // % 和 _ 按字面匹配
        assert_eq!(titles(&c, r#"{"keyword":"100%"}"#), sorted(&["统计口径调整"]));
        assert!(titles(&c, r#"{"keyword":"%"}"#).len() == 1);
        assert!(titles(&c, r#"{"keyword":"_"}"#).is_empty());
        // 注入字符串只是普通文本
        assert!(titles(&c, r#"{"keyword":"' OR 1=1 --"}"#).is_empty());
    }

    #[test]
    fn filter_by_keyword_matches_ids() {
        let c = conn();
        seed(&c);
        c.execute("UPDATE memo SET source = 'zentao', external_type = 'task', external_id = '5306' WHERE title = '整理资料清单'", [])
            .unwrap();
        // “#id” 与纯数字：本地 id 或外部 id 精确匹配
        assert_eq!(titles(&c, r##"{"keyword":"#3"}"##), sorted(&["统计口径调整"]));
        assert_eq!(titles(&c, r#"{"keyword":"5306"}"#), sorted(&["整理资料清单"]));
        assert_eq!(titles(&c, r##"{"keyword":"#5306"}"##), sorted(&["整理资料清单"]));
        // 不是子串匹配；数字仍照常匹配标题/内容
        assert!(titles(&c, r#"{"keyword":"530"}"#).is_empty());
        assert_eq!(titles(&c, r#"{"keyword":"100"}"#), sorted(&["统计口径调整"]));
    }

    #[test]
    fn filter_combinations_and_paging() {
        let c = conn();
        seed(&c);
        assert_eq!(
            titles(&c, r#"{"type":"task","status":["todo","doing"],"tag":"报表"}"#),
            sorted(&["修复首页样式"])
        );
        assert_eq!(
            titles(&c, r#"{"type":"requirement","keyword":"口径","due_from":"2026-12-01","source":"王五"}"#),
            sorted(&["统计口径调整"])
        );
        assert!(titles(&c, r#"{"type":"task","source":"张三"}"#).is_empty());

        // 分页时 total 为全部匹配数；page_size = 0 表示不分页
        let q: ListQuery = serde_json::from_str(r#"{"status":["todo","doing"],"page":2,"page_size":2}"#).unwrap();
        let r = list_memos(&c, &q).unwrap();
        assert_eq!((r.total, r.list.len()), (3, 1));
        let q: ListQuery = serde_json::from_str(r#"{"page_size":0}"#).unwrap();
        let r = list_memos(&c, &q).unwrap();
        assert_eq!((r.total, r.list.len()), (5, 5));
    }

    #[test]
    fn due_counts_only_open_items() {
        let c = conn();
        let mk = |title: &str, status: &str, due: &str| {
            let mut m = input(title, status);
            m.due_date = Some(due.into());
            create_memo(&c, &m).unwrap();
        };
        let today: String = c.query_row("SELECT date('now', 'localtime')", [], |r| r.get(0)).unwrap();
        mk("逾期", "todo", "2000-01-01");
        mk("逾期但完成", "done", "2000-01-01");
        mk("今天", "doing", &today);
        mk("今天搁置", "shelved", &today);
        mk("以后", "todo", "2999-01-01");
        assert_eq!(due_counts(&c).unwrap(), (1, 1));
    }

    // ---- 步骤 3：设置 / 总结取数 / 创建日期筛选 ----

    fn settings(json: &str) -> SettingsInput {
        serde_json::from_str(json).unwrap()
    }

    #[test]
    fn settings_round_trip_masks_key_and_keeps_on_empty() {
        let c = conn();
        let s = get_settings(&c).unwrap();
        assert_eq!((s.ai_base_url.as_str(), s.ai_api_key.as_str(), s.ai_configured), ("", "", false));
        assert!(load_ai_config(&c).unwrap().is_none());

        let s = save_settings(
            &c,
            &settings(r#"{"ai_base_url":" https://api.deepseek.com/ ","ai_model":"deepseek-flash","ai_api_key":"sk-abcdef123456"}"#),
        )
        .unwrap();
        assert_eq!(s.ai_base_url, "https://api.deepseek.com");
        assert_eq!(s.ai_model, "deepseek-flash");
        assert_eq!(s.ai_api_key, "sk-****3456");
        assert!(s.ai_configured);
        // 前端拿到的永远不含明文
        assert!(!serde_json::to_string(&get_settings(&c).unwrap()).unwrap().contains("abcdef"));
        assert_eq!(load_ai_config(&c).unwrap().unwrap().api_key, "sk-abcdef123456");

        // 空 key / 缺省 key = 不修改，其他字段照常更新
        save_settings(&c, &settings(r#"{"ai_base_url":"https://api.moonshot.cn/v1","ai_model":"kimi-k3","ai_api_key":""}"#)).unwrap();
        save_settings(&c, &settings(r#"{"ai_base_url":"https://api.moonshot.cn/v1","ai_model":"kimi-k3"}"#)).unwrap();
        let cfg = load_ai_config(&c).unwrap().unwrap();
        assert_eq!((cfg.base_url.as_str(), cfg.model.as_str(), cfg.api_key.as_str()), ("https://api.moonshot.cn/v1", "kimi-k3", "sk-abcdef123456"));

        // 新 key 覆盖
        save_settings(&c, &settings(r#"{"ai_base_url":"https://api.moonshot.cn/v1","ai_model":"kimi-k3","ai_api_key":"sk-new000000009999"}"#)).unwrap();
        assert_eq!(get_settings(&c).unwrap().ai_api_key, "sk-****9999");

        // 显式清除 → 未配置
        let s = save_settings(&c, &settings(r#"{"ai_base_url":"https://api.moonshot.cn/v1","ai_model":"kimi-k3","ai_api_key_clear":true}"#)).unwrap();
        assert_eq!((s.ai_api_key.as_str(), s.ai_configured), ("", false));
        assert!(load_ai_config(&c).unwrap().is_none());
    }

    #[test]
    fn mask_short_keys() {
        assert_eq!(mask_key(""), "");
        assert_eq!(mask_key("abc"), "****");
        assert_eq!(mask_key("12345678"), "****");
        assert_eq!(mask_key("sk-1234567890abcd"), "sk-****abcd");
    }

    #[test]
    fn summary_items_by_completed_at() {
        let c = conn();
        let mk = |title: &str, status: &str, completed: Option<&str>| {
            let m = create_memo(&c, &input(title, status)).unwrap();
            c.execute("UPDATE memo SET completed_at = ?1 WHERE id = ?2", params![completed, m.id]).unwrap();
        };
        mk("范围前完成", "done", Some("2026-12-06T23:59:59"));
        mk("周一完成", "done", Some("2026-12-07T09:00:00"));
        mk("周日完成", "done", Some("2026-12-13T23:59:59"));
        mk("范围后完成", "done", Some("2026-12-14T00:00:01"));
        mk("进行中", "doing", None);
        mk("待处理", "todo", None);
        mk("搁置", "shelved", None);
        let (done, doing) = summary_items(&c, "2026-12-07", "2026-12-13").unwrap();
        let t = |v: &[Memo]| v.iter().map(|m| m.title.clone()).collect::<Vec<_>>();
        assert_eq!(t(&done), ["周一完成", "周日完成"]);
        assert_eq!(t(&doing), ["进行中"]);
        let (done, _) = summary_items(&c, "2026-12-14", "2026-12-14").unwrap();
        assert_eq!(t(&done), ["范围后完成"]);
    }

    #[test]
    fn filter_by_created_range() {
        let c = conn();
        seed(&c);
        c.execute("UPDATE memo SET created_at = '2026-12-08T10:00:00' WHERE title = '导出报表加一列'", []).unwrap();
        c.execute("UPDATE memo SET created_at = '2026-12-14T10:00:00' WHERE title <> '导出报表加一列'", []).unwrap();
        assert_eq!(titles(&c, r#"{"created_from":"2026-12-07","created_to":"2026-12-13"}"#), sorted(&["导出报表加一列"]));
        assert_eq!(titles(&c, r#"{"created_from":"2026-12-14"}"#).len(), 4);
    }

    #[test]
    fn today_has_weekday() {
        let (d, w) = today(&conn()).unwrap();
        assert_eq!(d.len(), 10);
        assert!(w.starts_with("星期"));
    }
    // ---- 3.5：迁移 / 清单 / 外键 / 追问 ----

    fn cols(c: &Connection) -> Vec<String> {
        let mut st = c.prepare("SELECT name FROM pragma_table_info('memo')").unwrap();
        st.query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect()
    }

    #[test]
    fn migration_v0_imports_people_and_is_idempotent() {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(SCHEMA).unwrap(); // 旧版（user_version = 0）的库
        for (t, who, tags) in [("a", "张三", "项目A"), ("b", " 张三 ", ""), ("c", "李四", "项目B"), ("d", "", ""), ("e", "  ", "")] {
            c.execute("INSERT INTO memo (title, type, source_person, tags) VALUES (?1, 'requirement', ?2, ?3)", params![t, who, tags])
                .unwrap();
        }
        assert_eq!(user_version(&c).unwrap(), 0);
        init(&c).unwrap();
        assert_eq!(user_version(&c).unwrap(), 5); // 0 → 1 → … → 5 依次迁到最新
        assert!(!cols(&c).contains(&"source_person".to_string()), "旧列已删除");
        assert!(cols(&c).contains(&"ai_questions".to_string()));
        let people: Vec<String> = list_dict(&c, "person", true).unwrap().into_iter().map(|p| p.name).collect();
        assert_eq!(people, ["张三", "李四"], "去重、去空格导入");
        assert!(list_dict(&c, "project", true).unwrap().is_empty(), "标签不导入项目（Q13）");
        let who = |t: &str| list_memos(&c, &ListQuery { keyword: Some(t.into()), page_size: 0, ..Default::default() }).unwrap();
        let all = list_memos(&c, &ListQuery { page_size: 0, ..Default::default() }).unwrap().list;
        let name = |t: &str| all.iter().find(|m| m.title == t).unwrap().person_name.clone();
        assert_eq!((name("a"), name("b"), name("c"), name("d"), name("e")), (Some("张三".into()), Some("张三".into()), Some("李四".into()), None, None));
        assert_eq!(all.iter().find(|m| m.title == "a").unwrap().tags, "项目A", "标签原样保留");
        assert_eq!(who("张三").total, 2);
        assert_eq!(list_dict(&c, "person", false).unwrap()[0].memo_count, 2);

        // 再次启动：no-op
        init(&c).unwrap();
        init(&c).unwrap();
        assert_eq!(user_version(&c).unwrap(), 5); // 0 → 1 → … → 5 依次迁到最新
        assert_eq!(list_dict(&c, "person", true).unwrap().len(), 2);
        assert_eq!(list_memos(&c, &ListQuery { page_size: 0, ..Default::default() }).unwrap().total, 5);
        let fk: i64 = c.query_row("PRAGMA foreign_keys", [], |r| r.get(0)).unwrap();
        assert_eq!(fk, 1);
    }

    // ---- 第 5 步：迁移 1 → 2 / 同步配置与密钥掩码 / 同步条目字段归属 ----

    #[test]
    fn migration_v1_to_v2_keeps_data_and_is_idempotent() {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(SCHEMA).unwrap();
        c.execute_batch(&format!("BEGIN;\n{MIGRATION_1}\nCOMMIT;")).unwrap(); // 3.5 版本的库（user_version = 1）
        assert_eq!(user_version(&c).unwrap(), 1);
        let pa = ensure_dict_item(&c, "project", "项目A").unwrap();
        let zs = ensure_dict_item(&c, "person", "张三").unwrap();
        c.execute(
            "INSERT INTO memo (title, content, type, status, priority, project_id, person_id, source_channel, due_date, tags, ai_questions, completed_at)
             VALUES ('导出报表', '销售提的', 'requirement', 'done', 'high', ?1, ?2, '飞书', '2026-12-20', '报表', '[{\"field\":\"type\",\"question\":\"?\",\"options\":[\"task\"]}]', '2026-12-14T10:00:00')",
            params![pa, zs],
        )
        .unwrap();
        c.execute("INSERT INTO memo (title, type) VALUES ('整理资料清单', 'task')", []).unwrap();
        let before: Vec<String> = {
            let mut st = c.prepare("SELECT * FROM memo ORDER BY id").unwrap();
            let n = st.column_count();
            st.query_map([], |r| Ok((0..n).map(|i| format!("{:?}", r.get_ref(i).unwrap())).collect::<Vec<_>>().join("|"))).unwrap().map(Result::unwrap).collect()
        };

        init(&c).unwrap();
        assert_eq!(user_version(&c).unwrap(), 5);
        for col in ["source", "external_type", "external_id", "external_url", "synced_at", "sync_error", "pending_writeback", "local_note", "project_remote"] {
            assert!(cols(&c).contains(&col.to_string()), "{col}");
        }
        // 原有列逐字段不变，新列为默认值
        let mut st = c.prepare("SELECT * FROM memo ORDER BY id").unwrap();
        let after: Vec<String> = st
            .query_map([], |r| Ok((0..15).map(|i| format!("{:?}", r.get_ref(i).unwrap())).collect::<Vec<_>>().join("|")))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert_eq!(after, before);
        let all = list_memos(&c, &ListQuery { page_size: 0, ..Default::default() }).unwrap().list;
        let m = all.iter().find(|m| m.title == "导出报表").unwrap();
        assert_eq!((m.source.as_str(), m.sync_error.as_str(), m.local_note.as_str(), m.project_remote), ("local", "", "", false));
        assert_eq!((m.project_name.as_deref(), m.person_name.as_deref(), m.ai_questions.len()), (Some("项目A"), Some("张三"), 1));
        assert!(m.external_id.is_none() && m.pending_writeback.is_none());
        // 唯一索引：同一外部条目只能有一条；本地条目（外部 id 为 NULL）不受影响
        let ins = "INSERT INTO memo (title, type, source, external_type, external_id) VALUES ('x', 'task', 'zentao', 'task', '7')";
        c.execute(ins, []).unwrap();
        assert!(c.execute(ins, []).is_err());
        assert!(c.execute("INSERT INTO memo (title, type, source) VALUES ('x', 'task', 'jira')", []).is_err(), "source 白名单");

        // 再次启动：no-op
        init(&c).unwrap();
        init(&c).unwrap();
        assert_eq!(user_version(&c).unwrap(), 5);
        assert_eq!(list_memos(&c, &ListQuery { page_size: 0, ..Default::default() }).unwrap().total, 3);
    }

    #[test]
    fn migration_is_one_transaction() {
        // 迁移中途失败（模拟：memo 表已有同名列）→ 整体回滚，版本号不变
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(SCHEMA).unwrap();
        c.execute_batch(&format!("BEGIN;\n{MIGRATION_1}\nCOMMIT;")).unwrap();
        c.execute_batch("ALTER TABLE memo ADD COLUMN local_note TEXT").unwrap();
        assert!(init(&c).is_err());
        assert_eq!(user_version(&c).unwrap(), 1);
        assert!(!cols(&c).contains(&"source".to_string()), "前面已执行的 ALTER 也回滚了");
    }

    // ---- §15：迁移 2 → 3（Claude 会话联动） ----

    /// 全表逐行逐列的快照（不打印内容，只用于比较）
    fn snapshot(c: &Connection, table: &str, ncols: Option<usize>) -> Vec<String> {
        let mut st = c.prepare(&format!("SELECT * FROM {table} ORDER BY rowid")).unwrap();
        let n = ncols.unwrap_or(st.column_count());
        st.query_map([], |r| Ok((0..n).map(|i| format!("{:?}", r.get_ref(i).unwrap())).collect::<Vec<_>>().join("|")))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    fn v2_db() -> Connection {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(SCHEMA).unwrap();
        c.execute_batch(&format!("BEGIN;\n{MIGRATION_1}\nCOMMIT;\nBEGIN;\n{MIGRATION_2}\nCOMMIT;")).unwrap();
        assert_eq!(user_version(&c).unwrap(), 2);
        c
    }

    #[test]
    fn migration_v2_to_v3_keeps_data_and_is_idempotent() {
        let c = v2_db();
        let pa = ensure_dict_item(&c, "project", "项目A").unwrap();
        c.execute(
            "INSERT INTO memo (title, content, type, status, project_id, source, external_type, external_id, pending_writeback, sync_error, local_note)
             VALUES ('禅道任务', 'x', 'task', 'done', ?1, 'zentao', 'task', '42', '{\"consumed\":1}', '回写失败：x', '备注')",
            params![pa],
        )
        .unwrap();
        c.execute("INSERT INTO memo (title, type) VALUES ('本地', 'task')", []).unwrap();
        c.execute("INSERT INTO setting (key, value) VALUES ('ai_model', 'm')", []).unwrap();
        let ncols = cols(&c).len();
        let before = snapshot(&c, "memo", None);
        let settings = snapshot(&c, "setting", None);

        init(&c).unwrap();
        assert_eq!(user_version(&c).unwrap(), 5);
        assert_eq!(cols(&c).len(), ncols + 4);
        assert!(cols(&c).ends_with(&["claude_session_id", "work_dir", "archived_at", "sort_key"].map(String::from)));
        assert_eq!(snapshot(&c, "memo", Some(ncols)), before, "原有列逐字段不变");
        assert_eq!(snapshot(&c, "setting", None), settings);
        let all = list_memos(&c, &ListQuery { page_size: 0, ..Default::default() }).unwrap().list;
        assert!(all.iter().all(|m| m.claude_session_id.is_none() && m.work_dir.is_none()));
        assert!(all.iter().all(|m| m.archived_at.is_none() && m.sort_key.is_none()), "旧条目未归档、无手动顺序");

        // 再次启动：no-op
        init(&c).unwrap();
        init(&c).unwrap();
        assert_eq!(user_version(&c).unwrap(), 5);
        assert_eq!(cols(&c).len(), ncols + 4);
        assert_eq!(all.len(), 2);
    }

    #[test]
    fn migration_v3_is_one_transaction() {
        let c = v2_db();
        c.execute_batch("ALTER TABLE memo ADD COLUMN work_dir TEXT").unwrap(); // 模拟第二句失败
        assert!(init(&c).is_err());
        assert_eq!(user_version(&c).unwrap(), 2);
        assert!(!cols(&c).contains(&"claude_session_id".to_string()), "第一句 ALTER 也回滚了");
    }

    /// 用真实备份的副本验证迁移（不打印任何内容）：WORKMEMO_MIGRATE_COPY=<副本路径> cargo test real_backup_copy -- --nocapture。
    /// 未设置环境变量时跳过
    #[test]
    fn migration_real_backup_copy() {
        let Ok(path) = std::env::var("WORKMEMO_MIGRATE_COPY") else { return };
        let c = Connection::open(&path).unwrap();
        let v0 = user_version(&c).unwrap();
        let tables = ["memo", "project", "person", "setting"];
        let ncols = cols(&c).len();
        let before: Vec<Vec<String>> = tables.iter().map(|t| snapshot(&c, t, if *t == "memo" { Some(ncols) } else { None })).collect();
        init(&c).unwrap();
        assert_eq!(user_version(&c).unwrap(), 5);
        for (t, b) in tables.iter().zip(&before) {
            assert_eq!(&snapshot(&c, t, if *t == "memo" { Some(ncols) } else { None }), b, "{t} 不变");
        }
        let n = list_memos(&c, &ListQuery { page_size: 0, ..Default::default() }).unwrap().total;
        init(&c).unwrap();
        assert_eq!(user_version(&c).unwrap(), 5);
        let fk: Vec<String> = { let mut st = c.prepare("PRAGMA foreign_key_check").unwrap(); st.query_map([], |r| r.get::<_, String>(0)).unwrap().map(Result::unwrap).collect() };
        assert!(fk.is_empty());
        let ok: String = c.query_row("PRAGMA integrity_check", [], |r| r.get(0)).unwrap();
        println!("real backup copy: user_version {v0} -> 5, memo rows {n}, memo cols {ncols} -> {}, integrity {ok}", cols(&c).len());
    }

    #[test]
    fn claude_link_set_and_clear_without_touching_updated_at() {
        let c = conn();
        let m = create_memo(&c, &input("任务", "doing")).unwrap();
        c.execute("UPDATE memo SET updated_at = '2026-01-01T00:00:00' WHERE id = ?1", [m.id]).unwrap();
        let l = set_claude_link(&c, m.id, Some("abc-123"), Some(r"C:\代码\my app")).unwrap();
        assert_eq!((l.claude_session_id.as_deref(), l.work_dir.as_deref()), (Some("abc-123"), Some(r"C:\代码\my app")));
        assert_eq!(l.updated_at, "2026-01-01T00:00:00");
        // 整体更新不动关联
        let u = update_memo(&c, m.id, &input("任务2", "doing")).unwrap();
        assert_eq!(u.claude_session_id.as_deref(), Some("abc-123"));
        let l = set_claude_link(&c, m.id, Some(" "), Some(r"C:\代码\my app")).unwrap();
        assert_eq!((l.claude_session_id, l.work_dir.as_deref()), (None, Some(r"C:\代码\my app")));
        assert!(set_claude_link(&c, 999, None, None).is_err());
    }

    #[test]
    fn work_dir_set_clear_without_touching_updated_at() {
        let c = conn();
        let m = create_memo(&c, &input("任务", "doing")).unwrap();
        c.execute("UPDATE memo SET updated_at = '2026-01-01T00:00:00' WHERE id = ?1", [m.id]).unwrap();
        let l = set_work_dir(&c, m.id, Some(r"  C:\代码\my app ")).unwrap();
        assert_eq!((l.work_dir.as_deref(), l.claude_session_id.as_deref()), (Some(r"C:\代码\my app"), None));
        assert_eq!(l.updated_at, "2026-01-01T00:00:00");
        // 单独改目录不动会话
        set_claude_link(&c, m.id, Some("abc-1"), None).unwrap();
        let l = set_work_dir(&c, m.id, Some(r"D:\other")).unwrap();
        assert_eq!((l.work_dir.as_deref(), l.claude_session_id.as_deref()), (Some(r"D:\other"), Some("abc-1")));
        // 清除（None 与空白都算）
        assert_eq!(set_work_dir(&c, m.id, None).unwrap().work_dir, None);
        set_work_dir(&c, m.id, Some(r"D:\x")).unwrap();
        let l = set_work_dir(&c, m.id, Some("  ")).unwrap();
        assert_eq!((l.work_dir, l.updated_at.as_str()), (None, "2026-01-01T00:00:00"));
        assert!(set_work_dir(&c, 999, Some(r"D:\x")).is_err());
        // 用过的目录：去 NULL、去重，最近修改的在前
        let m2 = create_memo(&c, &input("任务2", "todo")).unwrap();
        c.execute("UPDATE memo SET updated_at = '2026-06-01T00:00:00' WHERE id = ?1", [m2.id]).unwrap();
        set_work_dir(&c, m.id, Some(r"D:\old")).unwrap();
        set_work_dir(&c, m2.id, Some(r"D:\new")).unwrap();
        let m3 = create_memo(&c, &input("任务3", "todo")).unwrap();
        set_work_dir(&c, m3.id, Some(r"D:\new")).unwrap();
        create_memo(&c, &input("无目录", "todo")).unwrap();
        assert_eq!(list_work_dirs(&c).unwrap(), [r"D:\new", r"D:\old"]);
    }

    #[test]
    fn link_session_rules_for_work_dir() {
        let c = conn();
        let m = create_memo(&c, &input("任务", "doing")).unwrap();
        c.execute("UPDATE memo SET updated_at = '2026-01-01T00:00:00' WHERE id = ?1", [m.id]).unwrap();
        // 没有目录 → 用会话 cwd
        let l = set_claude_link(&c, m.id, Some("s1"), Some(r"C:\a")).unwrap();
        assert_eq!((l.claude_session_id.as_deref(), l.work_dir.as_deref()), (Some("s1"), Some(r"C:\a")));
        // 已有不同目录 → 保留
        let l = set_claude_link(&c, m.id, Some("s2"), Some(r"C:\b")).unwrap();
        assert_eq!((l.claude_session_id.as_deref(), l.work_dir.as_deref()), (Some("s2"), Some(r"C:\a")));
        // 取消关联 → 目录不动
        let l = set_claude_link(&c, m.id, None, None).unwrap();
        assert_eq!((l.claude_session_id, l.work_dir.as_deref()), (None, Some(r"C:\a")));
        // 先单独设目录，再关联别处的会话 → 目录不变
        let m2 = create_memo(&c, &input("任务2", "doing")).unwrap();
        set_work_dir(&c, m2.id, Some(r"D:\repo")).unwrap();
        let l = set_claude_link(&c, m2.id, Some("s3"), Some(r"D:\elsewhere")).unwrap();
        assert_eq!(l.work_dir.as_deref(), Some(r"D:\repo"));
        assert_eq!(get_memo(&c, m.id).unwrap().updated_at, "2026-01-01T00:00:00");
    }

    #[test]
    fn zentao_project_selection_saved_and_added_to_dict() {
        let c = conn();
        assert!(get_settings(&c).unwrap().zentao_projects.is_empty());
        // 清单里已有停用的「演示项目甲」
        let old = save_dict_item(&c, "project", &DictInput { id: None, name: "演示项目甲".into(), aliases: None, active: true }).unwrap();
        save_dict_item(&c, "project", &DictInput { id: Some(old.id), name: "演示项目甲".into(), aliases: None, active: false }).unwrap();
        let s = save_settings(
            &c,
            &settings(r#"{"ai_base_url":"","ai_model":"","zentao_projects":[{"id":1,"name":" 演示项目甲 "},{"id":3,"name":"新项目X"},{"id":3,"name":"重复"},{"id":0,"name":"无效"},{"id":5,"name":"  "}]}"#),
        )
        .unwrap();
        let ids: Vec<(i64, &str)> = s.zentao_projects.iter().map(|p| (p.id, p.name.as_str())).collect();
        assert_eq!(ids, [(1, "演示项目甲"), (3, "新项目X")], "去重、去空、去首尾空白");
        let dict = list_dict(&c, "project", true).unwrap();
        let names: Vec<(&str, bool)> = dict.iter().map(|d| (d.name.as_str(), d.active)).collect();
        assert_eq!(names, [("演示项目甲", true), ("新项目X", true)], "新增并重新启用停用项");
        assert_eq!(dict[0].id, old.id, "复用已有条目");
        // 取消勾选：清单不删、不停用；只改 AI 配置（缺省 zentao_projects）时选择保持不变
        let s = save_settings(&c, &settings(r#"{"ai_base_url":"","ai_model":"","zentao_projects":[{"id":1,"name":"演示项目甲"}]}"#)).unwrap();
        assert_eq!(s.zentao_projects.len(), 1);
        assert_eq!(list_dict(&c, "project", false).unwrap().len(), 2, "取消勾选不移除也不停用");
        save_settings(&c, &settings(r#"{"ai_base_url":"","ai_model":""}"#)).unwrap();
        assert_eq!(zentao_projects(&c).unwrap(), [ZentaoProject { id: 1, name: "演示项目甲".into() }]);
        assert_eq!(get_setting(&c, KEY_ZT_PROJECTS).unwrap(), r#"[{"id":1,"name":"演示项目甲"}]"#);
    }

    #[test]
    fn sync_secrets_are_masked_and_kept_on_empty() {
        let c = conn();
        let s = get_settings(&c).unwrap();
        assert_eq!((s.feishu_enabled, s.zentao_enabled), (false, false));
        let s = save_settings(
            &c,
            &settings(
                r#"{"ai_base_url":"","ai_model":"","feishu_enabled":true,"feishu_app_id":" cli_xxxx ","feishu_app_secret":"SecretFeishu1234abcd",
                    "feishu_open_id":"ou_me","feishu_tables":[{"url":"https://x.feishu.cn/base/BascnAbc?table=tblXyz&view=vew1","assignee_field":"负责人",
                    "status_field":"状态","done_value":"已完成","title_field":"任务名","project_field":"所属项目"}],
                    "zentao_enabled":true,"zentao_url":"http://zentao.local/","zentao_account":"demo","zentao_password":"Pa55word-very-secret"}"#,
            ),
        )
        .unwrap();
        assert_eq!(s.feishu_app_secret, "Sec****abcd");
        assert_eq!(s.zentao_password, "********", "密码不透露任何字符");
        assert_eq!(s.zentao_url.as_str(), "http://zentao.local");
        assert_eq!((s.feishu_tables[0].app_token.as_str(), s.feishu_tables[0].table_id.as_str()), ("BascnAbc", "tblXyz"));
        let json = serde_json::to_string(&get_settings(&c).unwrap()).unwrap();
        assert!(!json.contains("SecretFeishu") && !json.contains("Pa55word"), "{json}");
        // 空 / 缺省 = 不修改；只改 AI 配置时同步配置原样保留
        save_settings(&c, &settings(r#"{"ai_base_url":"https://api.deepseek.com","ai_model":"m","feishu_app_secret":"","zentao_password":""}"#)).unwrap();
        assert_eq!(get_setting(&c, KEY_FS_SECRET).unwrap(), "SecretFeishu1234abcd");
        assert_eq!(get_setting(&c, KEY_ZT_PASSWORD).unwrap(), "Pa55word-very-secret");
        assert_eq!(feishu_tables(&c).unwrap().len(), 1);
        // 显式清除
        let s = save_settings(&c, &settings(r#"{"ai_base_url":"","ai_model":"","feishu_app_secret_clear":true,"zentao_password_clear":true}"#)).unwrap();
        assert_eq!((s.feishu_app_secret.as_str(), s.zentao_password.as_str()), ("", ""));
        // 校验失败时什么都不写
        for bad in [
            r#"{"zentao_url":"zentao.local"}"#,
            r#"{"feishu_tables":[{"url":"https://x.feishu.cn/wiki/abc","assignee_field":"a","status_field":"s","done_value":"d","title_field":"t"}]}"#,
            r#"{"feishu_tables":[{"url":"Bascn/tbl1","assignee_field":"","status_field":"s","done_value":"d","title_field":"t"}]}"#,
        ] {
            assert!(save_settings(&c, &settings(bad)).is_err(), "{bad}");
        }
        assert_eq!(get_setting(&c, KEY_ZT_URL).unwrap(), "http://zentao.local");
    }

    #[test]
    fn feishu_table_urls() {
        assert_eq!(parse_feishu_table("https://a.feishu.cn/base/BascnQ8xY2?table=tblMy7pK&view=vewX").unwrap(), ("BascnQ8xY2".into(), "tblMy7pK".into()));
        assert_eq!(parse_feishu_table(" BascnQ8xY2/tblMy7pK ").unwrap(), ("BascnQ8xY2".into(), "tblMy7pK".into()));
        assert_eq!(parse_feishu_table("BascnQ8xY2+tblMy7pK").unwrap().1, "tblMy7pK");
        assert!(parse_feishu_table("https://a.feishu.cn/base/BascnQ8xY2").is_err(), "缺 table 参数");
        assert!(parse_feishu_table("https://a.feishu.cn/wiki/xyz?table=tbl1").unwrap_err().contains("知识库"));
        assert!(parse_feishu_table("随便写的").is_err());
    }

    /// 造一条同步来的禅道任务
    fn synced(c: &Connection, ty: &str, ext: &str, project_remote: bool) -> Memo {
        let pid = ensure_dict_item(c, "project", "演示项目甲").unwrap();
        c.execute(
            "INSERT INTO memo (title, content, type, due_date, project_id, source, external_type, external_id, project_remote)
             VALUES ('远端标题', '远端内容', 'task', '2026-12-20', ?1, 'zentao', ?2, ?3, ?4)",
            params![pid, ty, ext, project_remote],
        )
        .unwrap();
        get_memo(c, c.last_insert_rowid()).unwrap()
    }

    #[test]
    fn synced_items_keep_remote_fields_and_queue_writeback() {
        let c = conn();
        let m = synced(&c, "task", "101", true);
        let other = ensure_dict_item(&c, "project", "别的项目").unwrap();
        let mut e = MemoInput::from_memo(&m);
        e.title = "本地改标题".into();
        e.content = "本地改内容".into();
        e.due_date = None;
        e.project_id = Some(other);
        e.priority = "high".into();
        e.tags = "本地标签".into();
        e.local_note = Some("我的补充".into());
        let u = update_memo(&c, m.id, &e).unwrap();
        assert_eq!((u.title.as_str(), u.content.as_str(), u.due_date.as_deref()), ("远端标题", "远端内容", Some("2026-12-20")), "远端字段不变");
        assert_eq!(u.project_name.as_deref(), Some("演示项目甲"), "项目取自远端时也不变");
        assert_eq!((u.priority.as_str(), u.tags.as_str(), u.local_note.as_str()), ("high", "本地标签", "我的补充"), "本地字段可改");
        // local_note 缺省 = 不修改
        let mut e2: MemoInput = serde_json::from_value(serde_json::json!({"title": "x", "priority": "low"})).unwrap();
        e2.status = "todo".into();
        assert_eq!(update_memo(&c, m.id, &e2).unwrap().local_note, "我的补充");
        // 远端项目为空时本地可改项目
        let free = synced(&c, "task", "102", false);
        let mut e = MemoInput::from_memo(&free);
        e.project_id = Some(other);
        assert_eq!(update_memo(&c, free.id, &e).unwrap().project_name.as_deref(), Some("别的项目"));

        // 改为已完成 → 排队回写；改回 → 取消待回写并清掉回写错误；本地条目从不排队
        assert_eq!(set_memo_status(&c, m.id, "done").unwrap().pending_writeback.as_deref(), Some("{}"));
        c.execute("UPDATE memo SET sync_error = '回写失败：x' WHERE id = ?1", [m.id]).unwrap();
        let r = set_memo_status(&c, m.id, "todo").unwrap();
        assert_eq!((r.pending_writeback.as_deref(), r.sync_error.as_str()), (None, ""));
        let mut via_dialog = MemoInput::from_memo(&r);
        via_dialog.status = "done".into();
        assert!(update_memo(&c, m.id, &via_dialog).unwrap().pending_writeback.is_some(), "弹窗里改为已完成同样排队");
        let local = create_memo(&c, &input("本地", "todo")).unwrap();
        assert!(set_memo_status(&c, local.id, "done").unwrap().pending_writeback.is_none());
        // 来源已移除 不会因改状态被清掉
        c.execute("UPDATE memo SET sync_error = '来源已移除' WHERE id = ?1", [free.id]).unwrap();
        assert_eq!(set_memo_status(&c, free.id, "doing").unwrap().sync_error, "来源已移除");
    }

    fn dict_in(id: Option<i64>, name: &str, aliases: Option<&str>, active: bool) -> DictInput {
        DictInput { id, name: name.into(), aliases: aliases.map(Into::into), active }
    }

    fn with_project(c: &Connection, title: &str, project_id: Option<i64>) -> Memo {
        let mut m = input(title, "todo");
        m.project_id = project_id;
        create_memo(c, &m).unwrap()
    }

    #[test]
    fn dict_crud_and_rules() {
        let c = conn();
        let a = save_dict_item(&c, "project", &dict_in(None, "  项目A ", None, true)).unwrap();
        assert_eq!((a.name.as_str(), a.active, a.memo_count, a.aliases.as_str()), ("项目A", true, 0, ""));
        let b = save_dict_item(&c, "project", &dict_in(None, "项目B", None, true)).unwrap();
        // 重名：新建与改名都拒绝
        assert!(save_dict_item(&c, "project", &dict_in(None, "项目A", None, true)).unwrap_err().contains("已在清单"));
        assert!(save_dict_item(&c, "project", &dict_in(Some(b.id), "项目A", None, true)).unwrap_err().contains("不能重名"));
        assert!(save_dict_item(&c, "project", &dict_in(None, "  ", None, true)).is_err());
        assert!(save_dict_item(&c, "bogus", &dict_in(None, "x", None, true)).is_err());

        // 被引用：只能停用；改名后条目显示新名
        let m = with_project(&c, "导出报表", Some(a.id));
        assert_eq!(m.project_name.as_deref(), Some("项目A"));
        assert_eq!(delete_dict_item(&c, "project", a.id).unwrap_err(), "已被 1 条备忘使用，只能停用");
        save_dict_item(&c, "project", &dict_in(Some(a.id), "项目甲", None, true)).unwrap();
        assert_eq!(get_memo(&c, m.id).unwrap().project_name.as_deref(), Some("项目甲"));
        let off = save_dict_item(&c, "project", &dict_in(Some(a.id), "项目甲", None, false)).unwrap();
        assert!(!off.active && off.memo_count == 1);
        let active: Vec<String> = list_dict(&c, "project", false).unwrap().into_iter().map(|p| p.name).collect();
        assert_eq!(active, ["项目B"], "停用后不出现在下拉");
        assert_eq!(list_dict(&c, "project", true).unwrap().len(), 2);
        let old = get_memo(&c, m.id).unwrap();
        assert_eq!((old.project_name.as_deref(), old.project_active), (Some("项目甲"), Some(false)), "老条目仍显示名称");
        // 停用项不能被改名撞上
        assert!(save_dict_item(&c, "project", &dict_in(Some(b.id), "项目甲", None, true)).unwrap_err().contains("已停用"));

        // 新建同名停用项 = 重新启用并返回它
        let again = save_dict_item(&c, "project", &dict_in(None, "项目甲", None, true)).unwrap();
        assert_eq!((again.id, again.active), (a.id, true));

        // 未引用可删除
        delete_dict_item(&c, "project", b.id).unwrap();
        assert!(list_dict(&c, "project", true).unwrap().iter().all(|p| p.id != b.id));
        assert!(delete_dict_item(&c, "project", b.id).is_err());

        // 人员别名：多种分隔符、去重、去掉本名；None = 不修改
        let p = save_dict_item(&c, "person", &dict_in(None, "张三", Some("老张， 张工、老张;张三"), true)).unwrap();
        assert_eq!(p.aliases, "老张,张工");
        let p = save_dict_item(&c, "person", &dict_in(Some(p.id), "张三丰", None, true)).unwrap();
        assert_eq!((p.name.as_str(), p.aliases.as_str()), ("张三丰", "老张,张工"));
    }

    #[test]
    fn foreign_keys_are_enforced() {
        let c = conn();
        let mut m = input("x", "todo");
        m.project_id = Some(999);
        assert!(create_memo(&c, &m).unwrap_err().contains("不存在"));
        m.project_id = None;
        m.person_id = Some(999);
        assert!(create_memo(&c, &m).is_err());
        let pid = ensure_dict_item(&c, "project", "项目A").unwrap();
        let memo = with_project(&c, "y", Some(pid));
        let mut bad = input("y", "todo");
        bad.project_id = Some(12345);
        assert!(update_memo(&c, memo.id, &bad).is_err());
        // 绕过 Rust 校验直接删被引用的项目：外键兜底
        assert!(c.execute("DELETE FROM project WHERE id = ?1", params![pid]).is_err());
        assert_eq!(c.query_row("PRAGMA foreign_key_check", [], |_| Ok(())).optional().unwrap(), None);
    }

    fn q(field: &str) -> AiQuestion {
        AiQuestion { field: field.into(), question: format!("{field}?"), options: vec![], allow_new: true, mention: String::new() }
    }

    #[test]
    fn filter_by_project_person_and_questions() {
        let c = conn();
        seed(&c);
        let a = ensure_dict_item(&c, "project", "项目A").unwrap();
        let b = ensure_dict_item(&c, "project", "项目B").unwrap();
        c.execute("UPDATE memo SET project_id = ?1 WHERE title IN ('导出报表加一列', '整理资料清单')", params![a]).unwrap();
        c.execute("UPDATE memo SET project_id = ?1 WHERE title = '统计口径调整'", params![b]).unwrap();
        let zs = find_dict(&c, "person", "张三").unwrap().unwrap().0;
        save_dict_item(&c, "person", &dict_in(Some(zs), "张三", Some("老张"), true)).unwrap();
        assert_eq!(titles(&c, &format!(r#"{{"project_id":{a}}}"#)), sorted(&["导出报表加一列", "整理资料清单"]));
        assert_eq!(titles(&c, r#"{"project_id":0}"#), sorted(&["调研自动更新", "修复首页样式"]), "0 = 无项目");
        assert_eq!(titles(&c, &format!(r#"{{"project_id":{a},"type":"task"}}"#)), sorted(&["整理资料清单"]));
        assert_eq!(titles(&c, &format!(r#"{{"person_id":{zs}}}"#)), sorted(&["导出报表加一列"]));
        assert_eq!(titles(&c, r#"{"person_id":0}"#).len(), 3);
        assert_eq!(titles(&c, r#"{"keyword":"老张"}"#), sorted(&["导出报表加一列"]), "关键字含别名");
        assert!(titles(&c, r#"{"has_questions":true}"#).is_empty());
        let id = list_memos(&c, &serde_json::from_str(r#"{"keyword":"清单"}"#).unwrap()).unwrap().list[0].id;
        set_questions(&c, id, &[q("project")]).unwrap();
        assert_eq!(titles(&c, r#"{"has_questions":true}"#), sorted(&["整理资料清单"]));
        assert_eq!(titles(&c, r#"{"has_questions":false}"#).len(), 5);
    }

    #[test]
    fn update_clears_questions_of_changed_fields_only() {
        let c = conn();
        let m = create_memo(&c, &input("小王说周三前改首页", "todo")).unwrap();
        set_questions(&c, m.id, &[q("project"), q("due_date"), q("type")]).unwrap();
        assert_eq!(get_memo(&c, m.id).unwrap().ai_questions.len(), 3);
        // 不改这些字段：问题保留
        let same = update_memo(&c, m.id, &input("改个标题", "doing")).unwrap();
        assert_eq!(same.ai_questions.len(), 3);
        // 用户在弹窗填了项目和截止：对应问题删除
        let mut e = input("改个标题", "doing");
        e.project_id = Some(ensure_dict_item(&c, "project", "项目A").unwrap());
        e.due_date = Some("2026-12-16".into());
        let u = update_memo(&c, m.id, &e).unwrap();
        assert_eq!(u.ai_questions.iter().map(|q| q.field.as_str()).collect::<Vec<_>>(), ["type"]);
        e.r#type = "requirement".into();
        let u = update_memo(&c, m.id, &e).unwrap();
        assert!(u.ai_questions.is_empty());
        let raw: Option<String> = c.query_row("SELECT ai_questions FROM memo WHERE id = ?1", params![m.id], |r| r.get(0)).unwrap();
        assert_eq!(raw, None, "空数组存 NULL");
    }

    #[test]
    fn answer_questions() {
        let c = conn();
        let m = create_memo(&c, &input("小王说周三前改首页", "todo")).unwrap();
        let old_proj = ensure_dict_item(&c, "project", "老项目").unwrap();
        save_dict_item(&c, "project", &dict_in(Some(old_proj), "老项目", None, false)).unwrap();
        set_questions(&c, m.id, &[q("person"), q("due_date"), q("project"), q("type")]).unwrap();

        // 新人名：自动加入清单并填入
        let r = answer_ai_question(&c, m.id, "person", Some(" 小王 ")).unwrap();
        assert_eq!(r.person_name.as_deref(), Some("小王"));
        assert_eq!(r.ai_questions.len(), 3);
        assert!(list_dict(&c, "person", false).unwrap().iter().any(|p| p.name == "小王"));
        // 同名停用项：重新启用
        let r = answer_ai_question(&c, m.id, "project", Some("老项目")).unwrap();
        assert_eq!((r.project_id, r.project_active), (Some(old_proj), Some(true)));
        // 非法日期：报错且问题仍在
        assert!(answer_ai_question(&c, m.id, "due_date", Some("下周三")).is_err());
        assert!(answer_ai_question(&c, m.id, "type", Some("bug")).is_err());
        assert_eq!(get_memo(&c, m.id).unwrap().ai_questions.len(), 2);
        let r = answer_ai_question(&c, m.id, "due_date", Some("2026-12-16")).unwrap();
        assert_eq!(r.due_date.as_deref(), Some("2026-12-16"));
        // 忽略：值不变、问题消失
        let r = answer_ai_question(&c, m.id, "type", None).unwrap();
        assert_eq!((r.r#type.as_str(), r.ai_questions.len()), ("task", 0));
        // 已不存在的问题：原样返回
        let r = answer_ai_question(&c, m.id, "type", Some("requirement")).unwrap();
        assert_eq!(r.r#type, "task");
        assert!(r.updated_at >= m.updated_at);
    }

    // ---- 归档 / 拖动排序（迁移 3 → 4） ----

    #[test]
    fn migration_v3_to_v4_adds_columns_and_indexes() {
        let c = v2_db();
        c.execute_batch(&format!("BEGIN;\n{MIGRATION_3}\nCOMMIT;")).unwrap();
        c.execute("INSERT INTO memo (title, type, status) VALUES ('旧条目', 'task', 'done')", []).unwrap();
        let ncols = cols(&c).len();
        let before = snapshot(&c, "memo", None);
        init(&c).unwrap();
        assert_eq!(user_version(&c).unwrap(), 5);
        assert_eq!(snapshot(&c, "memo", Some(ncols)), before, "原有列逐字段不变");
        let idx: Vec<String> = {
            let mut st = c.prepare("SELECT name FROM pragma_index_list('memo')").unwrap();
            st.query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect()
        };
        assert!(idx.contains(&"idx_memo_archived".into()) && idx.contains(&"idx_memo_sort_key".into()), "{idx:?}");
        init(&c).unwrap();
        assert_eq!(user_version(&c).unwrap(), 5);
    }

    #[test]
    fn migration_v4_to_v5_adds_meeting_tables() {
        let c = v2_db();
        c.execute_batch(&format!("BEGIN;\n{MIGRATION_3}\nCOMMIT;\nBEGIN;\n{MIGRATION_4}\nCOMMIT;")).unwrap();
        c.execute("INSERT INTO memo (title, type) VALUES ('旧条目', 'task')", []).unwrap();
        let before = snapshot(&c, "memo", None);
        init(&c).unwrap();
        assert_eq!(user_version(&c).unwrap(), 5);
        assert_eq!(snapshot(&c, "memo", None), before);
        for t in ["meeting", "meeting_speaker", "meeting_segment"] {
            let n: i64 = c.query_row("SELECT count(*) FROM sqlite_master WHERE type = 'table' AND name = ?1", [t], |r| r.get(0)).unwrap();
            assert_eq!(n, 1, "{t}");
        }
        let idx: i64 = c.query_row("SELECT count(*) FROM sqlite_master WHERE name = 'idx_meeting_segment_time'", [], |r| r.get(0)).unwrap();
        assert_eq!(idx, 1);
        assert!(c.execute("INSERT INTO meeting (title, status) VALUES ('x', 'paused')", []).is_err(), "status 白名单");
        init(&c).unwrap();
        assert_eq!(user_version(&c).unwrap(), 5);
    }

    fn archived_titles(c: &Connection, archived: &str) -> Vec<String> {
        titles(c, &format!(r#"{{"archived":"{archived}","page_size":0}}"#))
    }

    #[test]
    fn archive_and_unarchive() {
        let c = conn();
        let done = create_memo(&c, &input("已完成", "done")).unwrap();
        let todo = create_memo(&c, &input("待处理", "todo")).unwrap();
        c.execute("UPDATE memo SET updated_at = '2026-01-01T00:00:00' WHERE id = ?1", [done.id]).unwrap();
        let a = archive_memo(&c, done.id, true).unwrap();
        assert!(a.archived_at.is_some());
        assert_eq!(a.updated_at, "2026-01-01T00:00:00", "归档不改 updated_at");
        let at = a.archived_at.clone();
        assert_eq!(archive_memo(&c, done.id, true).unwrap().archived_at, at, "重复归档保留原时间");
        assert!(archive_memo(&c, todo.id, true).unwrap_err().contains("已完成或已搁置"));
        assert!(archive_memo(&c, 999, true).is_err());
        assert!(archive_memo(&c, done.id, false).unwrap().archived_at.is_none());
    }

    #[test]
    fn archive_finished_only_touches_done_and_shelved() {
        let c = conn();
        for (t, st) in [("a", "todo"), ("b", "doing"), ("c", "done"), ("d", "shelved")] {
            create_memo(&c, &input(t, st)).unwrap();
        }
        assert_eq!(archive_finished(&c).unwrap(), 2);
        assert_eq!(archived_titles(&c, "only"), sorted(&["c", "d"]));
        assert_eq!(archive_finished(&c).unwrap(), 0, "已归档的不再计入");
    }

    #[test]
    fn reopening_clears_archived_at() {
        let c = conn();
        let m = create_memo(&c, &input("事项", "done")).unwrap();
        archive_memo(&c, m.id, true).unwrap();
        assert!(set_memo_status(&c, m.id, "shelved").unwrap().archived_at.is_some(), "done → shelved 仍归档");
        assert!(set_memo_status(&c, m.id, "todo").unwrap().archived_at.is_none(), "改回 todo 清空");
        set_memo_status(&c, m.id, "done").unwrap();
        archive_memo(&c, m.id, true).unwrap();
        assert!(update_memo(&c, m.id, &input("事项", "done")).unwrap().archived_at.is_some(), "整体更新保持 done 不动归档");
        assert!(update_memo(&c, m.id, &input("事项", "doing")).unwrap().archived_at.is_none(), "整体更新改回 doing 清空");
    }

    #[test]
    fn list_excludes_archived_by_default() {
        let c = conn();
        seed(&c);
        archive_finished(&c).unwrap(); // 统计口径调整（done）、调研自动更新（shelved）
        assert_eq!(titles(&c, "{}"), sorted(&["导出报表加一列", "整理资料清单", "修复首页样式"]));
        assert_eq!(titles(&c, r#"{"archived":"exclude"}"#).len(), 3);
        assert_eq!(archived_titles(&c, "only"), sorted(&["统计口径调整", "调研自动更新"]));
        assert_eq!(archived_titles(&c, "all").len(), 5);
        // 归档视图可搜索
        assert_eq!(titles(&c, r#"{"archived":"only","keyword":"口径"}"#), sorted(&["统计口径调整"]));
        assert!(list_memos(&c, &serde_json::from_str(r#"{"archived":"bogus"}"#).unwrap()).is_err());
        // 总结照常统计已归档的
        let id = list_memos(&c, &serde_json::from_str(r#"{"archived":"only","keyword":"口径"}"#).unwrap()).unwrap().list[0].id;
        c.execute("UPDATE memo SET completed_at = '2026-12-14T10:00:00' WHERE id = ?1", [id]).unwrap();
        assert_eq!(summary_items(&c, "2026-12-14", "2026-12-14").unwrap().0.len(), 1);
    }

    #[test]
    fn auto_archive_boundary() {
        let c = conn();
        let mk = |title: &str, status: &str, days_ago: i64| {
            let m = create_memo(&c, &input(title, status)).unwrap();
            c.execute(
                "UPDATE memo SET completed_at = strftime('%Y-%m-%dT23:59:59', 'now', 'localtime', ?1) WHERE id = ?2",
                params![format!("-{days_ago} days"), m.id],
            )
            .unwrap();
        };
        mk("3 天前完成", "done", 3);
        mk("2 天前完成", "done", 2);
        mk("10 天前搁置", "shelved", 10);
        assert_eq!(auto_archive(&c).unwrap(), 0, "默认关闭");
        save_settings(&c, &settings(r#"{"ai_base_url":"","ai_model":"","auto_archive_days":3}"#)).unwrap();
        assert_eq!(get_settings(&c).unwrap().auto_archive_days, 3);
        assert_eq!(auto_archive(&c).unwrap(), 1);
        assert_eq!(archived_titles(&c, "only"), sorted(&["3 天前完成"]), "恰好 N 天归档，N-1 天不归档，搁置的不自动归档");
        save_settings(&c, &settings(r#"{"ai_base_url":"","ai_model":"","auto_archive_days":0}"#)).unwrap();
        c.execute("UPDATE memo SET archived_at = NULL", []).unwrap();
        assert_eq!(auto_archive(&c).unwrap(), 0, "0 = 关闭");
        assert!(save_settings(&c, &settings(r#"{"ai_base_url":"","ai_model":"","auto_archive_days":-1}"#)).is_err());
        // 只改 AI 配置（缺省该项）时保持原值
        save_settings(&c, &settings(r#"{"ai_base_url":"","ai_model":"","auto_archive_days":7}"#)).unwrap();
        save_settings(&c, &settings(r#"{"ai_base_url":"","ai_model":""}"#)).unwrap();
        assert_eq!(get_settings(&c).unwrap().auto_archive_days, 7);
    }

    fn sk(c: &Connection, id: i64) -> Option<f64> {
        get_memo(c, id).unwrap().sort_key
    }

    #[test]
    fn new_items_go_to_top() {
        let c = conn();
        let a = create_memo(&c, &input("a", "todo")).unwrap();
        let b = create_memo(&c, &input("b", "todo")).unwrap();
        assert_eq!((a.sort_key, b.sort_key), (Some(0.0), Some(-1.0)));
        c.execute("UPDATE memo SET sort_key = -10.5 WHERE id = ?1", [a.id]).unwrap();
        assert_eq!(create_memo(&c, &input("c", "todo")).unwrap().sort_key, Some(-11.5));
        // 有 sort_key 的排在无 sort_key 的（旧条目）前面，无 sort_key 的再按截止日期
        let mut old = input("旧条目早截止", "todo");
        old.due_date = Some("2026-01-01".into());
        let old = create_memo(&c, &old).unwrap();
        c.execute("UPDATE memo SET sort_key = NULL WHERE id = ?1", [old.id]).unwrap();
        let r = list_memos(&c, &ListQuery { page_size: 0, ..Default::default() }).unwrap();
        let t: Vec<_> = r.list.iter().map(|m| m.title.as_str()).collect();
        assert_eq!(t, ["c", "a", "b", "旧条目早截止"]);
    }

    #[test]
    fn reorder_between_and_at_ends() {
        let c = conn();
        let ids: Vec<i64> = ["a", "b", "c"].iter().map(|t| create_memo(&c, &input(t, "todo")).unwrap().id).collect();
        let (a, b, cc) = (ids[0], ids[1], ids[2]);
        for (id, k) in [(a, 1.0), (b, 2.0), (cc, 3.0)] {
            c.execute("UPDATE memo SET sort_key = ?1, updated_at = '2026-01-01T00:00:00' WHERE id = ?2", params![k, id]).unwrap();
        }
        // c 放到 a、b 之间 → 中间值
        reorder_memo(&c, cc, Some(a), Some(b), &[]).unwrap();
        assert_eq!(sk(&c, cc), Some(1.5));
        // a 放到最后 → 上一条 + 1
        reorder_memo(&c, a, Some(b), None, &[]).unwrap();
        assert_eq!(sk(&c, a), Some(3.0));
        // b 放到最前 → 下一条 - 1
        reorder_memo(&c, b, None, Some(cc), &[]).unwrap();
        assert_eq!(sk(&c, b), Some(0.5));
        assert_eq!(get_memo(&c, b).unwrap().updated_at, "2026-01-01T00:00:00", "不改 updated_at");
        // 组里只有自己：不动
        reorder_memo(&c, b, None, None, &[]).unwrap();
        assert_eq!(sk(&c, b), Some(0.5));
        assert!(reorder_memo(&c, 999, None, Some(a), &[]).is_err());
    }

    #[test]
    fn reorder_initializes_null_keys_by_group_order() {
        let c = conn();
        let ids: Vec<i64> = ["a", "b", "c", "d"].iter().map(|t| create_memo(&c, &input(t, "todo")).unwrap().id).collect();
        let other = create_memo(&c, &input("别组", "done")).unwrap();
        c.execute("UPDATE memo SET sort_key = NULL WHERE id <> ?1", [other.id]).unwrap();
        let (a, b, cc, d) = (ids[0], ids[1], ids[2], ids[3]);
        // 显示顺序 a b c d，把 d 拖到 a、b 之间 → 新顺序 a d b c
        let group = [a, d, b, cc];
        reorder_memo(&c, d, Some(a), Some(b), &group).unwrap();
        assert_eq!([a, d, b, cc].map(|i| sk(&c, i)), [Some(1.0), Some(2.0), Some(3.0), Some(4.0)]);
        assert_eq!(sk(&c, other.id), other.sort_key, "其他组不写");
        // 分组不完整：报错且不写
        c.execute("UPDATE memo SET sort_key = NULL", []).unwrap();
        assert!(reorder_memo(&c, d, Some(a), Some(b), &[a, b]).is_err());
        assert_eq!(sk(&c, a), None);
        // 只有一侧为空：同样初始化
        c.execute("UPDATE memo SET sort_key = 5 WHERE id = ?1", [a]).unwrap();
        reorder_memo(&c, cc, Some(a), Some(b), &[a, cc, b, d]).unwrap();
        assert_eq!([a, cc, b, d].map(|i| sk(&c, i)), [Some(1.0), Some(2.0), Some(3.0), Some(4.0)]);
    }

    #[test]
    fn reorder_renumbers_when_gap_too_small() {
        let c = conn();
        let ids: Vec<i64> = ["a", "b", "c"].iter().map(|t| create_memo(&c, &input(t, "todo")).unwrap().id).collect();
        let (a, b, cc) = (ids[0], ids[1], ids[2]);
        for (id, k) in [(a, 1.0), (b, 1.0 + 5e-7), (cc, 9.0)] {
            c.execute("UPDATE memo SET sort_key = ?1 WHERE id = ?2", params![k, id]).unwrap();
        }
        reorder_memo(&c, cc, Some(a), Some(b), &[a, cc, b]).unwrap();
        assert_eq!([a, cc, b].map(|i| sk(&c, i)), [Some(1.0), Some(2.0), Some(3.0)]);
        // 反复二分直到间隔过小也能继续正确插入
        for _ in 0..60 {
            reorder_memo(&c, cc, Some(a), Some(b), &[a, cc, b]).unwrap();
            let (x, y, z) = (sk(&c, a).unwrap(), sk(&c, cc).unwrap(), sk(&c, b).unwrap());
            assert!(x < y && y < z, "{x} {y} {z}");
            reorder_memo(&c, b, Some(a), Some(cc), &[a, b, cc]).unwrap();
            let (x, y, z) = (sk(&c, a).unwrap(), sk(&c, b).unwrap(), sk(&c, cc).unwrap());
            assert!(x < y && y < z, "{x} {y} {z}");
        }
    }
}
