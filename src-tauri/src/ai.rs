//! AI 能力（设计文档第 5 节）：OpenAI 兼容 `{base_url}/chat/completions`，请求只从 Rust 端发出。
//! 模型输出一律用 serde 反序列化并做白名单校验，失败即报错，不做猜测修复；AI 不生成 SQL。

use std::time::{Duration, Instant};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::json;
use tauri::State;

use crate::commands::Db;
use crate::db::{self, AiConfig, AiQuestion, DictItem, Memo, MemoInput};

pub const TIMEOUT: Duration = Duration::from_secs(30);

// ---------------------------------------------------------------- 提示词与输出 JSON 形状

pub(crate) mod prompts {
    /// A1 一句话补全 + 追问（3.5）。输出：{title, type, priority, project, person, source_channel, due_date, tags, questions}
    pub fn enrich(today: &str, dict: &str) -> String {
        format!(
            r#"你是工作备忘助手。今天是 {today}，一周从周一开始。用户会给你一句工作备忘的原话，请从中提取字段，只输出一个 JSON 对象，格式：
{{"title": "精简后的短标题", "type": "task|requirement", "priority": "high|medium|low", "project": "清单中的项目名或空字符串", "person": "清单中的人名或空字符串", "source_channel": "渠道", "due_date": "YYYY-MM-DD 或 null", "tags": ["标签"], "questions": [{{"field": "project|person|due_date|type", "question": "问题", "options": ["选项"], "allow_new": false, "mention": "原话中的称呼"}}]}}
可选清单（只能从中选择，别名对应括号前的本名）：
{dict}
规则：
- title：精简后的短标题（不超过 30 字），去掉人名、时间、语气词。
- type：别人提出、要我做的需求为 requirement；自己要做的事为 task。
- priority：“急”“尽快”“马上”为 high，“不急”“有空再做”为 low，否则 medium。
- project：原话提到的项目，必须与项目清单中的名称完全一致；person：提出人，必须是人员清单中的本名（原话用别名时填本名）。
- source_channel：沟通渠道，如 飞书、会议、口头、禅道、邮件。
- due_date：把“下周三”“月底”“明天”等相对时间按今天换算为 YYYY-MM-DD；没有提到截止时间则为 null。
- tags：0~3 个简短标签。
- 无法判断的字段留空字符串（due_date 为 null，tags 为 []）。
- questions：原话没提到的字段留空、不提问；提到了但无法唯一确定时，该字段留空并提一个问题：
  - project：匹配到 0 个或多个清单项目，options 给可能的清单项目名。
  - person：人名或别名匹配多个清单人员，options 给这些本名；不在清单中时 allow_new 为 true，mention 为原话中的称呼，options 给相近的清单人名（可为空）。
  - due_date：相对日期有歧义（如“周三”恰逢今天、“过两天”“月底前后”），options 给 2~3 个 YYYY-MM-DD。
  - type：分不清是自己的事还是别人的需求，options 为 ["task","requirement"]。
  - 优先级、标签、渠道、标题从不提问；每个字段最多 1 个问题，总数不超过 3 个，每个问题 options 不超过 5 个；question 用简短中文，如“『小王』是哪位？”。没有问题时 questions 为 []。
只输出 JSON，不要任何解释。"#
        )
    }

    /// A2 需求整理。输出：{background, goal, description, acceptance: [str]}
    pub const REFINE: &str = r#"你是需求分析助手。把用户给的原始需求描述改写为标准需求格式，只输出一个 JSON 对象，格式：
{"background": "背景", "goal": "目标", "description": "需求描述", "acceptance": ["验收标准 1", "验收标准 2"]}
规则：
- description 可分点，用换行分隔；acceptance 每条一句。
- 不编造原文没有的业务事实，缺失的信息写“待补充”。
- 使用中文。只输出 JSON，不要任何解释。"#;

    /// A3 工作总结。输出：{markdown}
    pub fn summarize(kind: &str, heading: &str) -> String {
        format!(
            r#"你是工作总结助手。根据用户提供的条目生成一份中文 Markdown {kind}，只输出一个 JSON 对象，格式：
{{"markdown": "Markdown 正文"}}
规则：
- 第一行为一级标题“{heading}”，然后依次为“## 已完成”“## 进行中”“## 风险与下一步”三节，条目用“- ”列表，简洁。
- 只根据给出的条目写，不虚构工作；某节没有内容写“- 暂无”。
只输出 JSON，不要任何解释。"#
        )
    }

    /// 第 19 节会议纪要与待办。输出：{summary, todos: [{title, content, owner, project, due_date, quote, time}]}
    pub fn meeting_minutes(date: &str, dict: &str) -> String {
        format!(
            r#"你是会议纪要助手。会议日期是 {date}，一周从周一开始。用户给你会议的逐句转写（每行格式“[时间] [说话人] 文字”，时间为 m:ss 或 h:mm:ss，转写可能有错别字），请整理纪要并提取待办，只输出一个 JSON 对象，格式：
{{"summary": "Markdown 纪要", "todos": [{{"title": "待办短标题", "content": "补充说明或空字符串", "owner": "清单中的人名或空字符串", "project": "清单中的项目名或空字符串", "due_date": "YYYY-MM-DD 或 null", "quote": "提出这项待办的原话", "time": "原话所在行的时间"}}]}}
可选清单（只能从中选择，别名对应括号前的本名）：
{dict}
规则：
- summary：中文 Markdown，依次为“## 议题”“## 结论”“## 分歧与待定”三节，条目用“- ”列表，简洁；只根据转写写，不虚构；某节没有内容写“- 暂无”。
- todos：会上明确要做的事，每项一条；没有待办时为 []。
- title：精简后的短标题（不超过 30 字），去掉人名、时间、语气词。
- owner：负责或提出这件事的人，必须是人员清单中的本名（原话用别名时填本名）；说话人名或原话里的称呼不在清单中、或无法确定时留空字符串。
- project：必须与项目清单中的名称完全一致，无法确定时留空字符串。
- due_date：把“下周五”“月底”“明天”等相对时间按会议日期换算为 YYYY-MM-DD；没有提到截止时间则为 null。
- quote：从转写中原样摘取的一句原话（不超过 60 字）；time：照抄该原话所在行开头的时间。
只输出 JSON，不要任何解释。"#
        )
    }

    /// 第 19 节长会议分段总结后合并纪要。输出：{summary}
    pub const MEETING_MERGE: &str = r#"你是会议纪要助手。用户给你同一场会议按时间顺序分段整理的几份 Markdown 纪要，请合并为一份，只输出一个 JSON 对象，格式：
{"summary": "Markdown 纪要"}
规则：
- 依次为“## 议题”“## 结论”“## 分歧与待定”三节，条目用“- ”列表，合并重复的条目，简洁；某节没有内容写“- 暂无”。
- 只根据给出的纪要写，不虚构。
只输出 JSON，不要任何解释。"#;

    /// A4 自然语言查询。输出：{type, status, tag, source, project, person, created_from, created_to, due_from, due_to, keyword}
    pub fn parse_query(today: &str, dict: &str) -> String {
        format!(
            r#"你是工作备忘查询助手。今天是 {today}，一周从周一开始。把用户的问题转换为筛选条件，只输出一个 JSON 对象，格式：
{{"type": "task|requirement 或 null", "status": ["todo|doing|done|shelved"] 或 null, "tag": "标签 或 null", "source": "渠道 或 null", "project": "清单中的项目名 或 null", "person": "清单中的人名 或 null", "created_from": "YYYY-MM-DD 或 null", "created_to": "YYYY-MM-DD 或 null", "due_from": "YYYY-MM-DD 或 null", "due_to": "YYYY-MM-DD 或 null", "keyword": "关键字 或 null"}}
可选清单（project、person 只能取其中的名称，别名对应括号前的本名）：
{dict}
字段含义：
- type：task = 工作事项，requirement = 需求（别人提的通常是需求）。
- status：todo 待处理、doing 进行中、done 已完成、shelved 已搁置；“未完成”“还没做”= ["todo","doing"]。
- tag：标签；source：沟通渠道，如 飞书、会议。
- project：项目；person：提出人。问题中的名称不在清单里时照原样填写。
- created_from / created_to：创建日期范围，如“上周提的”“今天记的”。
- due_from / due_to：截止日期范围，如“本周到期”“月底前要做的”。
- keyword：标题或内容里的关键字，只在其他字段表达不了时使用。
只能使用以上字段和枚举值，用不到的字段填 null。只输出 JSON，不要任何解释。"#
        )
    }
}

/// A7（第 5 步，Q12）同步新建条目的类型判定：一次请求批量判定。输出 {"items":[{"id":1,"type":"task|requirement"}]}
const CLASSIFY: &str = r#"你是工作备忘分类助手。用户给你一组从飞书/禅道同步来的条目（JSON 数组，含 id、来源、标题、内容摘要），判断每条的类型，只输出一个 JSON 对象，格式：
{"items": [{"id": 1, "type": "task|requirement"}]}
规则：
- requirement（需求）：别人提出、要我实现或交付的功能/业务需求。
- task（工作事项）：自己要做的具体工作，如开发任务、修复 Bug、部署、整理文档。
- 拿不准时用 task。每个 id 一项，不要编造 id。只输出 JSON，不要任何解释。"#;

#[derive(Debug, Deserialize)]
struct ClassifyOut {
    items: Vec<ClassifyItem>,
}
#[derive(Debug, Deserialize)]
struct ClassifyItem {
    id: Option<i64>,
    r#type: Option<String>,
}

/// 校验：id 须在本次给出的条目中、type 须为枚举；其余丢弃（= 工作事项）
fn clean_classify(out: ClassifyOut, ids: &[i64]) -> std::collections::HashMap<i64, String> {
    let mut map = std::collections::HashMap::new();
    for it in out.items {
        if let (Some(id), Some(t)) = (it.id, text(&it.r#type)) {
            if ids.contains(&id) && TYPES.contains(&t.as_str()) {
                map.entry(id).or_insert(t);
            }
        }
    }
    map
}

/// A7：items 为 (id, 来源, 标题, 内容)；一次请求，返回 id → 类型（未返回的即工作事项）
pub async fn classify_types(cfg: &AiConfig, items: &[(i64, String, String, String)]) -> Result<std::collections::HashMap<i64, String>, String> {
    let list: Vec<serde_json::Value> = items
        .iter()
        .map(|(id, src, title, content)| {
            let brief: String = content.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(100).collect();
            json!({"id": id, "source": src, "title": title, "content": brief})
        })
        .collect();
    let user = serde_json::to_string(&list).map_err(|e| e.to_string())?;
    let out: ClassifyOut = parse(&chat(cfg, CLASSIFY, &user, true, TIMEOUT).await?)?;
    let ids: Vec<i64> = items.iter().map(|i| i.0).collect();
    Ok(clean_classify(out, &ids))
}

/// A1 输出
#[derive(Debug, Default, Deserialize)]
pub struct EnrichOut {
    pub title: Option<String>,
    pub r#type: Option<String>,
    pub priority: Option<String>,
    pub project: Option<String>,
    pub person: Option<String>,
    pub source_channel: Option<String>,
    pub due_date: Option<String>,
    pub tags: Option<Vec<String>>,
    pub questions: Option<Vec<QuestionOut>>,
}

/// A1 输出中的一个追问（模型原样，校验见 clean_questions）
#[derive(Debug, Default, Deserialize)]
pub struct QuestionOut {
    pub field: Option<String>,
    pub question: Option<String>,
    pub options: Option<Vec<String>>,
    pub allow_new: Option<bool>,
    pub mention: Option<String>,
}

/// 启用清单（停用的不发给 AI），用于提示词与名称 → id 映射
#[derive(Debug, Default)]
pub struct Dict {
    pub projects: Vec<DictItem>,
    pub people: Vec<DictItem>,
}

impl Dict {
    pub fn load(conn: &rusqlite::Connection) -> Result<Dict, String> {
        Ok(Dict { projects: db::list_dict(conn, "project", false)?, people: db::list_dict(conn, "person", false)? })
    }

    /// 提示词中的清单：项目：[项目A, 项目B]；人员：[张三(别名 老张), 李四]
    pub fn prompt(&self) -> String {
        let projects: Vec<&str> = self.projects.iter().map(|p| p.name.as_str()).collect();
        let people: Vec<String> = self
            .people
            .iter()
            .map(|p| {
                if p.aliases.is_empty() { p.name.clone() } else { format!("{}(别名 {})", p.name, p.aliases.replace(',', "、")) }
            })
            .collect();
        format!("项目：[{}]\n人员：[{}]", projects.join(", "), people.join(", "))
    }

    pub fn project(&self, name: &str) -> Option<&DictItem> {
        let name = name.trim();
        self.projects.iter().find(|p| p.name == name)
    }

    /// 本名精确匹配；否则别名唯一匹配（多人同别名视为无法确定）
    pub fn person(&self, name: &str) -> Option<&DictItem> {
        let name = name.trim();
        if name.is_empty() {
            return None;
        }
        if let Some(p) = self.people.iter().find(|p| p.name == name) {
            return Some(p);
        }
        let mut hits = self.people.iter().filter(|p| p.aliases.split(',').any(|a| a == name));
        match (hits.next(), hits.next()) {
            (Some(p), None) => Some(p),
            _ => None,
        }
    }
}

/// A2 输出
#[derive(Debug, Serialize, Deserialize)]
pub struct RefineOut {
    pub background: String,
    pub goal: String,
    pub description: String,
    pub acceptance: Vec<String>,
}

/// A3 输出
#[derive(Debug, Deserialize)]
pub struct SummaryOut {
    pub markdown: String,
}

/// A4 输出（模型原样）
#[derive(Debug, Default, Deserialize)]
pub struct QueryOut {
    pub r#type: Option<String>,
    pub status: Option<Vec<String>>,
    pub tag: Option<String>,
    pub source: Option<String>,
    pub project: Option<String>,
    pub person: Option<String>,
    pub created_from: Option<String>,
    pub created_to: Option<String>,
    pub due_from: Option<String>,
    pub due_to: Option<String>,
    pub keyword: Option<String>,
}

/// A4 校验后的筛选条件：字段与 list_memos 参数一一对应，前端回显为条件 chips
#[derive(Debug, Default, PartialEq, Serialize)]
pub struct QueryFilter {
    pub r#type: Option<String>,
    pub status: Option<Vec<String>>,
    pub tag: Option<String>,
    pub source: Option<String>,
    /// 清单中的项目 / 人员（名称已映射为 id）
    pub project_id: Option<i64>,
    pub person_id: Option<i64>,
    /// 不在清单中而被忽略的名称，筛选栏提示“未识别：xx”
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub unknown: Vec<String>,
    pub created_from: Option<String>,
    pub created_to: Option<String>,
    pub due_from: Option<String>,
    pub due_to: Option<String>,
    pub keyword: Option<String>,
}

// ---------------------------------------------------------------- 校验 / 合并（纯函数，便于测试）

pub(crate) const TYPES: [&str; 2] = ["task", "requirement"];
pub(crate) const STATUSES: [&str; 4] = ["todo", "doing", "done", "shelved"];
pub(crate) const PRIORITIES: [&str; 3] = ["high", "medium", "low"];

/// 严格的 YYYY-MM-DD，且是真实存在的日期
pub fn is_date(s: &str) -> bool {
    let b = s.as_bytes();
    let shape = b.len() == 10
        && b.iter().enumerate().all(|(i, c)| if i == 4 || i == 7 { *c == b'-' } else { c.is_ascii_digit() });
    if !shape {
        return false;
    }
    let num = |r: std::ops::Range<usize>| s[r].parse::<u32>().unwrap_or(0);
    let (y, m, d) = (num(0..4), num(5..7), num(8..10));
    let leap = (y % 4 == 0 && y % 100 != 0) || y % 400 == 0;
    let max = match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return false,
    };
    (1..=max).contains(&d)
}

/// trim 后为空视为 None
pub(crate) fn text(v: &Option<String>) -> Option<String> {
    v.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(String::from)
}

pub(crate) fn check_enum(field: &str, v: Option<String>, allowed: &[&str]) -> Result<Option<String>, String> {
    match v {
        Some(s) if !allowed.contains(&s.as_str()) => Err(format!("AI 返回的 {field} 不合法：{s}")),
        v => Ok(v),
    }
}

pub(crate) fn check_date(field: &str, v: Option<String>) -> Result<Option<String>, String> {
    match v {
        Some(s) if !is_date(&s) => Err(format!("AI 返回的 {field} 不是 YYYY-MM-DD 日期：{s}")),
        v => Ok(v),
    }
}

/// A4：白名单校验枚举值与日期格式；项目/人员只认清单名称；文本字段只作为参数化查询的值，永远不会拼进 SQL
pub fn validate_query(q: &QueryOut, dict: &Dict) -> Result<QueryFilter, String> {
    let mut unknown = Vec::new();
    let mut lookup = |v: &Option<String>, find: &dyn Fn(&str) -> Option<i64>| {
        let name = text(v)?;
        let id = find(&name);
        if id.is_none() {
            unknown.push(name);
        }
        id
    };
    let project_id = lookup(&q.project, &|n| dict.project(n).map(|p| p.id));
    let person_id = lookup(&q.person, &|n| dict.person(n).map(|p| p.id));
    let status = match &q.status {
        None => None,
        Some(list) => {
            let mut out = Vec::new();
            for s in list.iter().map(|s| s.trim()).filter(|s| !s.is_empty()) {
                if !STATUSES.contains(&s) {
                    return Err(format!("AI 返回的 status 不合法：{s}"));
                }
                if !out.iter().any(|x: &String| x == s) {
                    out.push(s.to_string());
                }
            }
            (!out.is_empty()).then_some(out)
        }
    };
    Ok(QueryFilter {
        r#type: check_enum("type", text(&q.r#type), &TYPES)?,
        status,
        tag: text(&q.tag),
        source: text(&q.source),
        project_id,
        person_id,
        unknown,
        created_from: check_date("created_from", text(&q.created_from))?,
        created_to: check_date("created_to", text(&q.created_to))?,
        due_from: check_date("due_from", text(&q.due_from))?,
        due_to: check_date("due_to", text(&q.due_to))?,
        keyword: text(&q.keyword),
    })
}

/// 校验后的筛选条件映射为 list_memos 参数（不分页）；前端拿到 QueryFilter 后同样原样作为 list_memos 的 query；3.6 Agent 的 list_memos 工具也用它
pub fn to_list_query(f: &QueryFilter) -> db::ListQuery {
    db::ListQuery {
        r#type: f.r#type.clone(),
        status: f.status.clone(),
        tag: f.tag.clone(),
        source: f.source.clone(),
        project_id: f.project_id,
        person_id: f.person_id,
        has_questions: None,
        due_from: f.due_from.clone(),
        due_to: f.due_to.clone(),
        keyword: f.keyword.clone(),
        created_from: f.created_from.clone(),
        created_to: f.created_to.clone(),
        completed_from: None,
        completed_to: None,
        archived: None,
        page: 1,
        page_size: 0,
    }
}

/// A1：校验枚举与日期，非法值直接报错
pub fn validate_enrich(o: &EnrichOut) -> Result<(), String> {
    check_enum("type", text(&o.r#type), &TYPES)?;
    check_enum("priority", text(&o.priority), &PRIORITIES)?;
    check_date("due_date", text(&o.due_date))?;
    Ok(())
}

const QUESTION_FIELDS: [&str; 4] = ["project", "person", "due_date", "type"];

/// A5 追问校验：field 白名单、每字段 1 个、总数 ≤ 3、options ≤ 5；
/// 项目/人员 options 只留清单名（人员别名映射到本名），日期 options 须合法，类型 options 须为枚举；
/// allow_new 只对项目/人员有效；无剩余 options 且不 allow_new 的问题丢弃
pub fn clean_questions(raw: &[QuestionOut], dict: &Dict) -> Vec<AiQuestion> {
    let mut out: Vec<AiQuestion> = Vec::new();
    for q in raw {
        let Some(field) = text(&q.field).filter(|f| QUESTION_FIELDS.contains(&f.as_str())) else { continue };
        if out.iter().any(|x| x.field == field) {
            continue;
        }
        let Some(question) = text(&q.question) else { continue };
        let allow_new = q.allow_new == Some(true) && (field == "project" || field == "person");
        let mut options: Vec<String> = Vec::new();
        for o in q.options.iter().flatten() {
            let o = o.trim();
            let v = match field.as_str() {
                "project" => dict.project(o).map(|p| p.name.clone()),
                "person" => dict.person(o).map(|p| p.name.clone()),
                "due_date" => is_date(o).then(|| o.to_string()),
                _ => TYPES.contains(&o).then(|| o.to_string()),
            };
            if let Some(v) = v.filter(|v| !options.contains(v)) {
                options.push(v);
            }
        }
        options.truncate(5);
        if options.is_empty() && !allow_new {
            continue;
        }
        let mention = if allow_new { text(&q.mention).unwrap_or_default() } else { String::new() };
        out.push(AiQuestion { field, question, options, allow_new, mention });
        if out.len() == 3 {
            break;
        }
    }
    out
}

/// A1 合并规则：只填仍为空/默认值的字段；标题仍等于原句才替换；内容为空时写入原句。
/// 项目/提出人只取启用清单中的名称（人员认别名），否则当作空。
/// `cur` 为 AI 返回后重新读取的条目，调用期间用户改过的字段因此不会被覆盖；
/// 某字段已有值（用户改过或 AI 已填）时丢弃该字段的问题。
pub fn merge_enrich(cur: &Memo, original: &str, ai: &EnrichOut, dict: &Dict) -> (MemoInput, Vec<AiQuestion>) {
    let mut m = MemoInput::from_memo(cur);
    if m.title == original {
        if let Some(t) = text(&ai.title).filter(|t| t.chars().count() <= 200) {
            m.title = t;
        }
    }
    if m.content.trim().is_empty() {
        m.content = original.to_string();
    }
    if m.r#type == "task" {
        if let Some(t) = text(&ai.r#type) {
            m.r#type = t;
        }
    }
    if m.priority == "medium" {
        if let Some(p) = text(&ai.priority) {
            m.priority = p;
        }
    }
    if m.project_id.is_none() {
        m.project_id = text(&ai.project).and_then(|n| dict.project(&n).map(|p| p.id));
    }
    if m.person_id.is_none() {
        m.person_id = text(&ai.person).and_then(|n| dict.person(&n).map(|p| p.id));
    }
    if m.source_channel.trim().is_empty() {
        m.source_channel = text(&ai.source_channel).unwrap_or_default();
    }
    if m.due_date.as_deref().unwrap_or("").is_empty() {
        m.due_date = text(&ai.due_date);
    }
    if m.tags.trim().is_empty() {
        let mut tags: Vec<String> = Vec::new();
        for t in ai.tags.iter().flatten() {
            let t = t.replace(',', "").trim().to_string();
            if !t.is_empty() && !tags.contains(&t) {
                tags.push(t);
            }
        }
        m.tags = tags.join(",");
    }
    let has_value = |f: &str| match f {
        "project" => m.project_id.is_some(),
        "person" => m.person_id.is_some(),
        "due_date" => m.due_date.is_some(),
        _ => m.r#type != "task",
    };
    let questions = clean_questions(ai.questions.as_deref().unwrap_or_default(), dict)
        .into_iter()
        .filter(|q| !has_value(&q.field))
        .collect();
    (m, questions)
}

/// A3 发给模型的条目文本：只含标题、类型、内容摘要
pub fn summary_prompt(kind: &str, from: &str, to: &str, done: &[Memo], doing: &[Memo]) -> String {
    let line = |m: &Memo| {
        let ty = if m.r#type == "requirement" { "需求" } else { "工作事项" };
        let ty = match &m.project_name {
            Some(p) => format!("{ty}·{p}"),
            None => ty.to_string(),
        };
        let brief: String = m.content.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(80).collect();
        if brief.is_empty() { format!("- [{ty}] {}", m.title) } else { format!("- [{ty}] {}：{brief}", m.title) }
    };
    let list = |v: &[Memo]| if v.is_empty() { "- 无".to_string() } else { v.iter().map(line).collect::<Vec<_>>().join("\n") };
    let range = if from == to { from.to_string() } else { format!("{from} 至 {to}") };
    format!(
        "类型：{kind}\n日期：{range}\n\n已完成（{}）：\n{}\n\n进行中（{}）：\n{}",
        done.len(),
        list(done),
        doing.len(),
        list(doing)
    )
}

// ---------------------------------------------------------------- HTTP

#[derive(Deserialize)]
struct ChatResp {
    choices: Vec<Choice>,
}
#[derive(Deserialize)]
struct Choice {
    message: ChatMsg,
}
#[derive(Deserialize)]
struct ChatMsg {
    content: Option<String>,
}

/// 调用 `{base_url}/chat/completions`，返回首条回复文本。json = true 时带 response_format json_object。
pub async fn chat(
    cfg: &AiConfig,
    system: &str,
    user: &str,
    json: bool,
    timeout: Duration,
) -> Result<String, String> {
    let mut body = json!({
        "model": cfg.model,
        "messages": [
            {"role": "system", "content": system},
            {"role": "user", "content": user},
        ],
    });
    if json {
        body["response_format"] = json!({"type": "json_object"});
    }
    let parsed: ChatResp = serde_json::from_value(post(cfg, &body, timeout).await?)
        .map_err(|e| format!("AI 接口返回的不是 chat/completions 格式：{e}"))?;
    parsed
        .choices
        .into_iter()
        .next()
        .and_then(|c| c.message.content)
        .filter(|c| !c.trim().is_empty())
        .ok_or_else(|| "AI 没有返回内容".to_string())
}

/// POST `{base_url}/chat/completions`，返回响应 JSON（A1~A4 与 3.6 Agent 共用）
pub async fn post(cfg: &AiConfig, body: &serde_json::Value, timeout: Duration) -> Result<serde_json::Value, String> {
    let url = format!("{}/chat/completions", cfg.base_url.trim_end_matches('/'));
    let client = reqwest::Client::builder().timeout(timeout).build().map_err(|e| e.to_string())?;
    let net_err = |e: reqwest::Error| {
        if e.is_timeout() {
            format!("AI 请求超时（{} 秒）", timeout.as_secs_f32())
        } else {
            format!("无法连接 AI 服务：{e}")
        }
    };
    let resp = client.post(&url).bearer_auth(&cfg.api_key).json(body).send().await.map_err(net_err)?;
    let status = resp.status();
    let text = resp.text().await.map_err(net_err)?;
    if !status.is_success() {
        let brief: String = text.chars().take(200).collect();
        return Err(format!("AI 接口返回 {status}：{brief}"));
    }
    serde_json::from_str(&text).map_err(|e| format!("AI 接口返回的不是 chat/completions 格式：{e}"))
}

/// 把模型输出按约定 JSON 解析；失败即报错，不做修复
pub fn parse<T: DeserializeOwned>(content: &str) -> Result<T, String> {
    serde_json::from_str(content.trim()).map_err(|e| format!("AI 输出不是约定的 JSON：{e}"))
}

// ---------------------------------------------------------------- Commands

const NOT_CONFIGURED: &str = "AI 未配置，请先在“设置”中填写 Base URL、Model 和 API Key";

/// 读取配置与今天日期；锁只在这里短暂持有，不跨 await
pub(crate) fn prepare(db: &State<'_, Db>) -> Result<(AiConfig, String), String> {
    let conn = db.lock().map_err(|e| e.to_string())?;
    let cfg = db::load_ai_config(&conn)?.ok_or(NOT_CONFIGURED)?;
    let (date, wd) = db::today(&conn)?;
    Ok((cfg, format!("{date}（{wd}）")))
}

#[tauri::command]
pub async fn ai_test_connection(db: State<'_, Db>) -> Result<String, String> {
    let (cfg, _) = prepare(&db)?;
    let start = Instant::now();
    chat(&cfg, "你是连通性测试助手。", "请只回复：ok", false, TIMEOUT)
        .await
        .map_err(|e| format!("{e}。请检查 Base URL、API Key 和模型名"))?;
    Ok(format!("AI 模型响应正常（{}，{:.1} 秒）", cfg.model, start.elapsed().as_secs_f32()))
}

#[tauri::command]
pub async fn ai_enrich_memo(db: State<'_, Db>, id: i64) -> Result<Memo, String> {
    let (cfg, today) = prepare(&db)?;
    enrich_memo(&db, &cfg, &today, id).await
}

/// A1 + A5：取原句与启用清单 → 调 AI → 校验 → 合并写库（含追问）；锁不跨 await
pub async fn enrich_memo(db: &Db, cfg: &AiConfig, today: &str, id: i64) -> Result<Memo, String> {
    let (original, dict) = {
        let conn = db.lock().map_err(|e| e.to_string())?;
        (db::get_memo(&conn, id)?.title, Dict::load(&conn)?)
    };
    let out: EnrichOut = parse(&chat(cfg, &prompts::enrich(today, &dict.prompt()), &original, true, TIMEOUT).await?)?;
    validate_enrich(&out)?;
    let conn = db.lock().map_err(|e| e.to_string())?;
    let cur = db::get_memo(&conn, id)?;
    let (input, questions) = merge_enrich(&cur, &original, &out, &dict);
    db::update_memo(&conn, id, &input)?;
    db::set_questions(&conn, id, &questions)?;
    db::get_memo(&conn, id)
}

#[tauri::command]
pub async fn ai_parse_query(db: State<'_, Db>, question: String) -> Result<QueryFilter, String> {
    let question = question.trim();
    if question.is_empty() {
        return Err("请输入要查询的内容".into());
    }
    let (cfg, today) = prepare(&db)?;
    let dict = Dict::load(&*db.lock().map_err(|e| e.to_string())?)?;
    let out: QueryOut = parse(&chat(&cfg, &prompts::parse_query(&today, &dict.prompt()), question, true, TIMEOUT).await?)?;
    validate_query(&out, &dict)
}

#[tauri::command]
pub async fn ai_refine_requirement(db: State<'_, Db>, content: String) -> Result<RefineOut, String> {
    let content = content.trim();
    if content.is_empty() {
        return Err("内容为空，无法整理".into());
    }
    let (cfg, _) = prepare(&db)?;
    parse(&chat(&cfg, prompts::REFINE, content, true, TIMEOUT).await?)
}

#[tauri::command]
pub async fn ai_summarize(db: State<'_, Db>, from: String, to: String, kind: String) -> Result<String, String> {
    let (label, heading) = match kind.as_str() {
        "daily" => ("日报", format!("# 日报 · {from}")),
        "weekly" => ("周报", format!("# 周报 · {from} 至 {to}")),
        _ => return Err(format!("未知总结类型：{kind}")),
    };
    if !is_date(&from) || !is_date(&to) || from > to {
        return Err("日期范围不正确".into());
    }
    let (cfg, _) = prepare(&db)?;
    let user = {
        let conn = db.lock().map_err(|e| e.to_string())?;
        let (done, doing) = db::summary_items(&conn, &from, &to)?;
        summary_prompt(label, &from, &to, &done, &doing)
    };
    let out: SummaryOut = parse(&chat(&cfg, &prompts::summarize(label, &heading), &user, true, TIMEOUT).await?)?;
    Ok(out.markdown)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::thread::JoinHandle;

    fn memo(title: &str) -> Memo {
        Memo {
            id: 1,
            title: title.into(),
            content: String::new(),
            r#type: "task".into(),
            status: "todo".into(),
            priority: "medium".into(),
            source_channel: String::new(),
            due_date: None,
            tags: String::new(),
            created_at: "2026-12-14T09:00:00".into(),
            updated_at: "2026-12-14T09:00:00".into(),
            completed_at: None,
            project_id: None,
            project_name: None,
            project_active: None,
            person_id: None,
            person_name: None,
            ai_questions: Vec::new(),
            source: "local".into(),
            external_type: None,
            external_id: None,
            external_url: None,
            synced_at: None,
            sync_error: String::new(),
            pending_writeback: None,
            local_note: String::new(),
            project_remote: false,
            claude_session_id: None,
            work_dir: None,
            archived_at: None,
            sort_key: None,
        }
    }

    fn item(id: i64, name: &str, aliases: &str) -> DictItem {
        DictItem { id, name: name.into(), aliases: aliases.into(), active: true, memo_count: 0 }
    }

    /// 项目A(1)、项目B(2)；张三(1, 别名 老张)、王小明(2)、王小红(3)、李四(4)
    fn dict() -> Dict {
        Dict {
            projects: vec![item(1, "项目A", ""), item(2, "项目B", "")],
            people: vec![item(1, "张三", "老张,张工"), item(2, "王小明", ""), item(3, "王小红", ""), item(4, "李四", "")],
        }
    }

    const SAMPLE: &str = "张三飞书说下周三前导出报表加一列，挺急的";
    const AI_JSON: &str = r#"{"title":"导出报表加一列","type":"requirement","priority":"high","project":"项目A","person":"张三","source_channel":"飞书","due_date":"2026-12-23","tags":["报表","报表"," "],"questions":[]}"#;

    // ---- A1 合并规则 ----

    #[test]
    fn enrich_fills_defaults() {
        let ai: EnrichOut = parse(AI_JSON).unwrap();
        validate_enrich(&ai).unwrap();
        let (m, qs) = merge_enrich(&memo(SAMPLE), SAMPLE, &ai, &dict());
        assert!(qs.is_empty());
        assert_eq!(m.title, "导出报表加一列");
        assert_eq!(m.content, SAMPLE, "内容为空时写入原句");
        assert_eq!((m.r#type.as_str(), m.priority.as_str()), ("requirement", "high"));
        assert_eq!((m.project_id, m.person_id, m.source_channel.as_str()), (Some(1), Some(1), "飞书"));
        assert_eq!(m.due_date.as_deref(), Some("2026-12-23"));
        assert_eq!(m.tags, "报表");
        assert_eq!(m.status, "todo");
    }

    #[test]
    fn enrich_keeps_user_edited_fields() {
        let ai: EnrichOut = parse(AI_JSON).unwrap();
        let mut cur = memo("我改过的标题");
        cur.content = "我写的内容".into();
        cur.priority = "low".into();
        cur.person_id = Some(4);
        cur.project_id = Some(2);
        cur.due_date = Some("2026-12-31".into());
        cur.tags = "自定义".into();
        cur.status = "doing".into();
        let (m, _) = merge_enrich(&cur, SAMPLE, &ai, &dict());
        assert_eq!(m.title, "我改过的标题", "标题已不等于原句时不替换");
        assert_eq!(m.content, "我写的内容");
        assert_eq!(m.priority, "low");
        assert_eq!((m.project_id, m.person_id), (Some(2), Some(4)));
        assert_eq!(m.source_channel, "飞书", "仍为空的字段照常补全");
        assert_eq!(m.due_date.as_deref(), Some("2026-12-31"));
        assert_eq!(m.tags, "自定义");
        assert_eq!(m.status, "doing");
        // 类型已改为需求时不动；AI 判为 task 也不会把需求改回去
        let mut req = memo(SAMPLE);
        req.r#type = "requirement".into();
        let ai_task: EnrichOut = parse(r#"{"type":"task"}"#).unwrap();
        assert_eq!(merge_enrich(&req, SAMPLE, &ai_task, &dict()).0.r#type, "requirement");
    }

    #[test]
    fn enrich_blank_ai_fields_change_nothing_but_content() {
        let ai: EnrichOut = parse(
            r#"{"title":"","type":"","priority":null,"project":"","person":"","source_channel":null,"due_date":null,"tags":[]}"#,
        )
        .unwrap();
        validate_enrich(&ai).unwrap();
        let (m, qs) = merge_enrich(&memo(SAMPLE), SAMPLE, &ai, &dict());
        assert!(qs.is_empty());
        assert_eq!(m.title, SAMPLE);
        assert_eq!(m.content, SAMPLE);
        assert_eq!((m.r#type.as_str(), m.priority.as_str()), ("task", "medium"));
        assert!(m.due_date.is_none() && m.tags.is_empty() && m.person_id.is_none() && m.project_id.is_none());
    }

    #[test]
    fn enrich_rejects_bad_values() {
        for bad in [
            r#"{"type":"bug"}"#,
            r#"{"priority":"urgent"}"#,
            r#"{"due_date":"下周三"}"#,
            r#"{"due_date":"2026-02-30"}"#,
        ] {
            assert!(validate_enrich(&parse::<EnrichOut>(bad).unwrap()).is_err(), "{bad}");
        }
        // 不是 JSON / 被代码块包裹：直接报错，不做修复
        assert!(parse::<EnrichOut>("好的，结果如下").is_err());
        assert!(parse::<EnrichOut>("```json\n{}\n```").is_err());
    }

    // ---- A4 白名单 ----

    #[test]
    fn query_whitelist() {
        let q: QueryOut = parse(
            r#"{"type":"requirement","status":["todo","doing","todo"],"tag":null,"source":" 张三 ","created_from":"2026-12-07","created_to":"2026-12-13","due_from":null,"due_to":"","keyword":null,"sql":"DROP TABLE memo"}"#,
        )
        .unwrap();
        let f = validate_query(&q, &dict()).unwrap();
        assert_eq!(
            f,
            QueryFilter {
                r#type: Some("requirement".into()),
                status: Some(vec!["todo".into(), "doing".into()]),
                source: Some("张三".into()),
                created_from: Some("2026-12-07".into()),
                created_to: Some("2026-12-13".into()),
                ..Default::default()
            }
        );
        // 多余字段（如 sql）被忽略，不会出现在输出中
        assert!(!serde_json::to_string(&f).unwrap().contains("DROP"));

        for bad in [
            r#"{"type":"bug"}"#,
            r#"{"type":"task' OR 1=1 --"}"#,
            r#"{"status":["todo","closed"]}"#,
            r#"{"due_from":"2026/12/01"}"#,
            r#"{"due_to":"2026-13-01"}"#,
            r#"{"created_from":"last week"}"#,
        ] {
            assert!(validate_query(&parse::<QueryOut>(bad).unwrap(), &dict()).is_err(), "{bad}");
        }
        // status 类型不对属于 JSON 形状错误
        assert!(parse::<QueryOut>(r#"{"status":"todo"}"#).is_err());
    }

    #[test]
    fn query_text_only_reaches_sql_as_parameter() {
        let c = rusqlite::Connection::open_in_memory().unwrap();
        db::init(&c).unwrap();
        let zs = db::ensure_dict_item(&c, "person", "张三").unwrap();
        for (title, ty, st, who) in [("导出报表加一列", "requirement", "todo", Some(zs)), ("整理资料清单", "task", "doing", None)] {
            db::create_memo(
                &c,
                &serde_json::from_value(json!({"title": title, "type": ty, "status": st, "person_id": who})).unwrap(),
            )
            .unwrap();
        }
        let run = |js: &str| {
            let f = validate_query(&parse::<QueryOut>(js).unwrap(), &Dict::load(&c).unwrap()).unwrap();
            db::list_memos(&c, &to_list_query(&f)).unwrap().list.into_iter().map(|m| m.title).collect::<Vec<_>>()
        };
        assert_eq!(run(r#"{"type":"requirement","status":["todo","doing"],"source":"张三"}"#), ["导出报表加一列"]);
        assert!(run(r#"{"keyword":"' OR 1=1 --"}"#).is_empty());
        assert!(run(r#"{"tag":"x'); DROP TABLE memo; --"}"#).is_empty());
        assert_eq!(run("{}").len(), 2, "注入文本只是普通参数，表仍在");
    }

    #[test]
    fn dates() {
        assert!(is_date("2026-12-14") && is_date("2028-02-29"));
        assert!(!is_date("2026-02-29") && !is_date("2026-1-01") && !is_date("２０２６-12-14") && !is_date(""));
    }

    #[test]
    fn summary_prompt_only_has_title_type_brief() {
        let mut a = memo("接口日志补全");
        a.content = "请求入参、返回结果\n处理耗时都落日志。".into();
        a.person_name = Some("王五".into());
        let mut b = memo("导出报表加一列");
        b.r#type = "requirement".into();
        b.project_name = Some("项目A".into());
        let s = summary_prompt("周报", "2026-12-07", "2026-12-13", &[a, b], &[]);
        assert!(s.contains("- [工作事项] 接口日志补全：请求入参、返回结果 处理耗时都落日志。"));
        assert!(s.contains("- [需求·项目A] 导出报表加一列"), "{s}");
        assert!(s.contains("进行中（0）：\n- 无"));
        assert!(!s.contains("王五"));
    }

    // ---- HTTP：本地 mock 服务器 ----

    /// 接收一个请求，等 delay 后回 status + body；返回 base_url 和收到的原始请求
    fn serve(status: &str, body: &str, delay: Duration) -> (String, JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}/v1/", listener.local_addr().unwrap());
        let resp = format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let h = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let mut buf = Vec::new();
            let mut chunk = [0u8; 4096];
            loop {
                let n = s.read(&mut chunk).unwrap();
                buf.extend_from_slice(&chunk[..n]);
                let text = String::from_utf8_lossy(&buf).to_string();
                if let Some(end) = text.find("\r\n\r\n") {
                    let len = text[..end]
                        .lines()
                        .find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse::<usize>().unwrap()))
                        .unwrap_or(0);
                    if buf.len() >= end + 4 + len {
                        break;
                    }
                }
                if n == 0 {
                    break;
                }
            }
            std::thread::sleep(delay);
            let _ = s.write_all(resp.as_bytes());
            String::from_utf8_lossy(&buf).to_string()
        });
        (base, h)
    }

    fn cfg(base: &str) -> AiConfig {
        AiConfig { base_url: base.into(), model: "deepseek-flash".into(), api_key: "sk-test".into() }
    }

    fn completion(content: &str) -> String {
        json!({"choices": [{"index": 0, "message": {"role": "assistant", "content": content}}]}).to_string()
    }

    fn run<T>(f: impl std::future::Future<Output = T>) -> T {
        tauri::async_runtime::block_on(f)
    }

    #[test]
    fn http_success_round_trip() {
        let (base, h) = serve("200 OK", &completion(AI_JSON), Duration::ZERO);
        let out = run(chat(&cfg(&base), "sys", SAMPLE, true, Duration::from_secs(5))).unwrap();
        let req = h.join().unwrap();
        assert!(req.starts_with("POST /v1/chat/completions "), "{req}");
        assert!(req.to_ascii_lowercase().contains("authorization: bearer sk-test"));
        let body: serde_json::Value = serde_json::from_str(&req[req.find("\r\n\r\n").unwrap() + 4..]).unwrap();
        assert_eq!(body["model"], "deepseek-flash");
        assert_eq!(body["response_format"]["type"], "json_object");
        assert_eq!(body["messages"][1]["content"], SAMPLE);
        let ai: EnrichOut = parse(&out).unwrap();
        assert_eq!(ai.title.as_deref(), Some("导出报表加一列"));

        // json = false（测试连接）不带 response_format
        let (base, h) = serve("200 OK", &completion("ok"), Duration::ZERO);
        assert_eq!(run(chat(&cfg(&base), "s", "u", false, Duration::from_secs(5))).unwrap(), "ok");
        assert!(!h.join().unwrap().contains("response_format"));
    }

    #[test]
    fn http_non_json_content_is_error() {
        let (base, h) = serve("200 OK", &completion("好的，这是结果：标题是导出报表"), Duration::ZERO);
        let out = run(chat(&cfg(&base), "s", "u", true, Duration::from_secs(5))).unwrap();
        h.join().unwrap();
        let err = parse::<EnrichOut>(&out).unwrap_err();
        assert!(err.contains("不是约定的 JSON"), "{err}");
    }

    #[test]
    fn http_non_json_body_and_error_status() {
        let (base, h) = serve("200 OK", "<html>gateway</html>", Duration::ZERO);
        let err = run(chat(&cfg(&base), "s", "u", true, Duration::from_secs(5))).unwrap_err();
        h.join().unwrap();
        assert!(err.contains("chat/completions"), "{err}");

        let (base, h) = serve("401 Unauthorized", r#"{"error":{"message":"invalid api key"}}"#, Duration::ZERO);
        let err = run(chat(&cfg(&base), "s", "u", true, Duration::from_secs(5))).unwrap_err();
        h.join().unwrap();
        assert!(err.contains("401") && err.contains("invalid api key"), "{err}");

        let (base, h) = serve("200 OK", r#"{"choices":[]}"#, Duration::ZERO);
        let err = run(chat(&cfg(&base), "s", "u", true, Duration::from_secs(5))).unwrap_err();
        h.join().unwrap();
        assert!(err.contains("没有返回内容"), "{err}");
    }

    #[test]
    fn http_timeout_and_refused() {
        let (base, h) = serve("200 OK", &completion("{}"), Duration::from_millis(1500));
        let err = run(chat(&cfg(&base), "s", "u", true, Duration::from_millis(300))).unwrap_err();
        assert!(err.contains("超时"), "{err}");
        h.join().unwrap();

        // 端口无人监听
        let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let err = run(chat(&cfg(&format!("http://127.0.0.1:{port}")), "s", "u", true, Duration::from_secs(5))).unwrap_err();
        assert!(err.contains("无法连接"), "{err}");
    }
    // ---- 3.5：清单 + 追问 ----

    fn qs_of(js: &str) -> Vec<AiQuestion> {
        let ai: EnrichOut = parse(js).unwrap();
        clean_questions(ai.questions.as_deref().unwrap_or_default(), &dict())
    }

    #[test]
    fn enrich_maps_names_and_aliases_from_list_only() {
        let ai: EnrichOut = parse(r#"{"project":"项目C","person":"老张"}"#).unwrap();
        let (m, _) = merge_enrich(&memo(SAMPLE), SAMPLE, &ai, &dict());
        assert_eq!((m.project_id, m.person_id), (None, Some(1)), "不在清单的项目当作空；别名映射到本名");
        let ai: EnrichOut = parse(r#"{"project":" 项目B ","person":"王五"}"#).unwrap();
        let (m, _) = merge_enrich(&memo(SAMPLE), SAMPLE, &ai, &dict());
        assert_eq!((m.project_id, m.person_id), (Some(2), None));
        // 多人同别名 → 无法确定
        let mut d = dict();
        d.people[1].aliases = "小王".into();
        d.people[2].aliases = "小王".into();
        assert!(d.person("小王").is_none());
        d.people[2].aliases = String::new();
        assert_eq!(d.person("小王").map(|p| p.id), Some(2));
        assert_eq!(dict().prompt(), "项目：[项目A, 项目B]\n人员：[张三(别名 老张、张工), 王小明, 王小红, 李四]");
    }

    #[test]
    fn questions_are_validated_and_capped() {
        let qs = qs_of(
            r#"{"questions":[
                {"field":"priority","question":"急吗？","options":["high"]},
                {"field":"person","question":"『小王』是哪位？","options":["王小明","王小红","王五","王小明"," 老张 "],"allow_new":true,"mention":"小王"},
                {"field":"person","question":"重复的字段","options":["李四"]},
                {"field":"due_date","question":"『周三』是指？","options":["2026-12-16","下周三","2026-02-30","2026-12-23"]},
                {"field":"project","question":"哪个项目？","options":["项目Z"],"allow_new":false},
                {"field":"type","question":"","options":["task","requirement"]},
                {"field":"type","question":"是谁的事？","options":["task","requirement","bug"],"allow_new":true,"mention":"x"},
                {"field":"project","question":"第四个","options":["项目A"]}
            ]}"#,
        );
        assert_eq!(qs.len(), 3, "总数 ≤ 3：{qs:?}");
        assert_eq!(qs[0].field, "person");
        assert_eq!(qs[0].options, ["王小明", "王小红", "张三"], "不在清单的丢弃、别名映射、去重");
        assert_eq!((qs[0].allow_new, qs[0].mention.as_str()), (true, "小王"));
        assert_eq!(qs[1].field, "due_date");
        assert_eq!(qs[1].options, ["2026-12-16", "2026-12-23"], "非法日期丢弃");
        // 项目问题无剩余 options 且不 allow_new → 丢弃；空 question 丢弃；type 不能 allow_new
        assert_eq!(qs[2].field, "type");
        assert_eq!((qs[2].options.len(), qs[2].allow_new, qs[2].mention.as_str()), (2, false, ""));

        // options ≤ 5
        let many = qs_of(r#"{"questions":[{"field":"due_date","question":"哪天？","options":["2026-12-16","2026-12-17","2026-12-18","2026-12-19","2026-12-20","2026-12-21"]}]}"#);
        assert_eq!(many[0].options.len(), 5);
        // 没有 questions 字段也可以
        assert!(qs_of("{}").is_empty());
    }

    #[test]
    fn questions_dropped_when_field_has_value() {
        let js = r#"{"person":"张三","questions":[
            {"field":"person","question":"是哪位？","options":["张三","李四"]},
            {"field":"project","question":"哪个项目？","options":["项目A","项目B"]},
            {"field":"due_date","question":"哪天？","options":["2026-12-16","2026-12-23"]}]}"#;
        let ai: EnrichOut = parse(js).unwrap();
        // AI 已填提出人 → 丢弃提出人问题；调用期间用户手填了项目 → 不覆盖也不追问
        let mut cur = memo(SAMPLE);
        cur.project_id = Some(2);
        let (m, qs) = merge_enrich(&cur, SAMPLE, &ai, &dict());
        assert_eq!((m.project_id, m.person_id), (Some(2), Some(1)));
        assert_eq!(qs.iter().map(|q| q.field.as_str()).collect::<Vec<_>>(), ["due_date"]);
        // 截止也已有值 → 没有问题
        cur.due_date = Some("2026-12-31".into());
        assert!(merge_enrich(&cur, SAMPLE, &ai, &dict()).1.is_empty());
        // 类型：需求即有值
        let ai: EnrichOut = parse(r#"{"type":"requirement","questions":[{"field":"type","question":"谁的事？","options":["task","requirement"]}]}"#).unwrap();
        assert!(merge_enrich(&memo(SAMPLE), SAMPLE, &ai, &dict()).1.is_empty());
        let ai: EnrichOut = parse(r#"{"type":"","questions":[{"field":"type","question":"谁的事？","options":["task","requirement"]}]}"#).unwrap();
        assert_eq!(merge_enrich(&memo(SAMPLE), SAMPLE, &ai, &dict()).1.len(), 1);
    }

    #[test]
    fn query_only_accepts_list_names() {
        let f = validate_query(&parse::<QueryOut>(r#"{"project":"项目A","person":"老张","type":"requirement"}"#).unwrap(), &dict()).unwrap();
        assert_eq!((f.project_id, f.person_id), (Some(1), Some(1)));
        assert!(f.unknown.is_empty());
        assert!(!serde_json::to_string(&f).unwrap().contains("unknown"));
        let f = validate_query(&parse::<QueryOut>(r#"{"project":"项目Z' OR 1=1 --","person":"王五"}"#).unwrap(), &dict()).unwrap();
        assert_eq!((f.project_id, f.person_id), (None, None), "不在清单的名称不成为条件");
        assert_eq!(f.unknown, ["项目Z' OR 1=1 --", "王五"]);
        // 停用的不在 Dict 中（Dict 只装启用项），同样被拒
        let c = rusqlite::Connection::open_in_memory().unwrap();
        db::init(&c).unwrap();
        let id = db::ensure_dict_item(&c, "project", "旧项目").unwrap();
        db::save_dict_item(&c, "project", &serde_json::from_value(json!({"id": id, "name": "旧项目", "active": false})).unwrap()).unwrap();
        let f = validate_query(&parse::<QueryOut>(r#"{"project":"旧项目"}"#).unwrap(), &Dict::load(&c).unwrap()).unwrap();
        assert_eq!((f.project_id, f.unknown.len()), (None, 1));
    }

    #[test]
    fn http_enrich_round_trip_with_questions() {
        let c = rusqlite::Connection::open_in_memory().unwrap();
        db::init(&c).unwrap();
        for n in ["王小明", "王小红"] {
            db::ensure_dict_item(&c, "person", n).unwrap();
        }
        db::ensure_dict_item(&c, "project", "项目A").unwrap();
        let line = "小王说周三前把首页样式改好";
        let id = db::create_memo(&c, &serde_json::from_value(json!({"title": line})).unwrap()).unwrap().id;
        let db: Db = std::sync::Mutex::new(c);

        let ai = json!({
            "title": "首页样式修改", "type": "requirement", "priority": "", "project": "", "person": "",
            "source_channel": "", "due_date": null, "tags": [],
            "questions": [
                {"field": "person", "question": "『小王』是哪位？", "options": ["王小明", "王小红"], "allow_new": true, "mention": "小王"},
                {"field": "due_date", "question": "『周三』是指？", "options": ["2026-12-16", "2026-12-23"], "allow_new": false, "mention": ""}
            ]
        })
        .to_string();
        let (base, h) = serve("200 OK", &completion(&ai), Duration::ZERO);
        let m = run(enrich_memo(&db, &cfg(&base), "2026-12-16（星期三）", id)).unwrap();
        let req = h.join().unwrap();
        let body: serde_json::Value = serde_json::from_str(&req[req.find("\r\n\r\n").unwrap() + 4..]).unwrap();
        let system = body["messages"][0]["content"].as_str().unwrap();
        assert!(system.contains("项目：[项目A]") && system.contains("人员：[王小明, 王小红]"), "{system}");
        assert_eq!(body["messages"][1]["content"], line);

        assert_eq!((m.title.as_str(), m.r#type.as_str(), m.person_id, m.due_date.as_deref()), ("首页样式修改", "requirement", None, None));
        assert_eq!(m.ai_questions.len(), 2);
        assert_eq!(m.ai_questions[0].options, ["王小明", "王小红"]);
        let listed = db::list_memos(&db.lock().unwrap(), &serde_json::from_str(r#"{"has_questions":true,"page_size":0}"#).unwrap()).unwrap();
        assert_eq!(listed.total, 1);
        assert_eq!(listed.list[0].ai_questions.len(), 2);

        // 回答提出人、忽略日期 → 问题清空，导航“待确认”计数归零
        let conn = db.lock().unwrap();
        let m = db::answer_ai_question(&conn, id, "person", Some("王小红")).unwrap();
        assert_eq!((m.person_name.as_deref(), m.ai_questions.len()), (Some("王小红"), 1));
        let m = db::answer_ai_question(&conn, id, "due_date", None).unwrap();
        assert!(m.ai_questions.is_empty() && m.due_date.is_none());
        assert_eq!(db::list_memos(&conn, &serde_json::from_str(r#"{"has_questions":true}"#).unwrap()).unwrap().total, 0);
    }
}
