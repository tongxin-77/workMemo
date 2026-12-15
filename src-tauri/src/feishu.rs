//! 飞书多维表格（设计文档 13.5）：tenant 级 token → records/search（按负责人字段过滤）→ 完成时 PUT 状态字段。
//! 未核实（见 13.5）：新 token 接口在本企业是否可用（失败自动改用旧接口）、人员字段 contains 过滤写法（Q11）、
//! search 返回的字段值形状（文本/数组/时间戳，均兼容解析）、record_url 是否总会返回。

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::db::FeishuTable;
use crate::sync::{http_client, Remote};

pub const ACCOUNTS_BASE: &str = "https://accounts.feishu.cn";
pub const OPEN_BASE: &str = "https://open.feishu.cn";
const PAGE_SIZE: usize = 500;
const MAX_PAGES: usize = 100;

#[derive(Debug, Clone)]
pub struct FeishuCfg {
    pub app_id: String,
    pub app_secret: String,
    /// 我在该应用下的 open_id
    pub open_id: String,
    pub tables: Vec<FeishuTable>,
    /// 接口域名（测试时指向本地 mock）
    pub accounts_base: String,
    pub open_base: String,
}

/// token 只存内存：键 = 域名|app_id，值 = (token, 过期时刻)
static TOKENS: LazyLock<Mutex<HashMap<String, (String, Instant)>>> = LazyLock::new(Default::default);

/// 百分号编码（page_token、路径段）
fn enc(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// 字段值转文本：字符串 / 数字 / 富文本数组 [{type,text}] / 多选 ["a","b"] / 人员 [{name}] / 公式与引用 {value:[...]}
pub fn text_of(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => if *b { "是" } else { "否" }.into(),
        Value::Array(a) => {
            let strings = a.iter().all(Value::is_string);
            let parts: Vec<String> = a.iter().map(text_of).filter(|s| !s.is_empty()).collect();
            parts.join(if strings { "," } else { "" })
        }
        Value::Object(o) => ["text", "name", "value"].iter().find_map(|k| o.get(*k)).map(text_of).unwrap_or_default(),
        Value::Null => String::new(),
    }
}

/// 人员字段中的 id 列表；形状不认识时返回 None（此时信任服务端过滤）
fn person_ids(v: &Value) -> Option<Vec<String>> {
    let arr = v.as_array()?;
    let ids: Vec<String> = arr.iter().filter_map(|p| p.get("id").and_then(Value::as_str).map(String::from)).collect();
    (!ids.is_empty()).then_some(ids)
}

/// 由“天数（1970-01-01 起）”求公历日期（Howard Hinnant 算法）
fn civil(days: i64) -> String {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}")
}

/// 日期字段：毫秒时间戳（按本地时区偏移 offset 秒换算）或 "YYYY-MM-DD…" 文本
pub fn date_of(v: &Value, offset: i64) -> Option<String> {
    match v {
        Value::Number(n) => n.as_i64().map(|ms| civil((ms.div_euclid(1000) + offset).div_euclid(86_400))),
        Value::String(s) => s.get(..10).filter(|d| crate::ai::is_date(d)).map(String::from),
        Value::Array(a) => a.first().and_then(|x| date_of(x, offset)),
        _ => None,
    }
}

pub struct Client {
    http: reqwest::Client,
    cfg: FeishuCfg,
    key: String,
}

impl Client {
    pub fn new(cfg: &FeishuCfg) -> Result<Client, String> {
        Ok(Client { http: http_client()?, key: format!("{}|{}", cfg.accounts_base, cfg.app_id), cfg: cfg.clone() })
    }

    fn net(e: reqwest::Error) -> String {
        if e.is_timeout() { "飞书请求超时（30 秒）".into() } else { format!("无法连接飞书：{e}") }
    }

    async fn post_json(&self, url: &str, body: &Value) -> Result<(reqwest::StatusCode, Value), String> {
        let resp = self.http.post(url).json(body).send().await.map_err(Self::net)?;
        let status = resp.status();
        let raw = resp.text().await.map_err(Self::net)?;
        Ok((status, serde_json::from_str(&raw).unwrap_or_else(|_| json!({"msg": raw.chars().take(200).collect::<String>()}))))
    }

    /// 13.5 选定的新接口 POST accounts.feishu.cn/oauth/v3/token（client_credentials）；
    /// 失败时改用旧接口 tenant_access_token/internal（仍在文档中）。按 expires_in 提前 5 分钟刷新
    async fn token(&self) -> Result<String, String> {
        if let Some((t, exp)) = TOKENS.lock().unwrap_or_else(|e| e.into_inner()).get(&self.key) {
            if Instant::now() < *exp {
                return Ok(t.clone());
            }
        }
        let new = self
            .post_json(
                &format!("{}/oauth/v3/token", self.cfg.accounts_base),
                &json!({"grant_type": "client_credentials", "client_id": self.cfg.app_id, "client_secret": self.cfg.app_secret}),
            )
            .await;
        let got = match &new {
            Ok((s, v)) if s.is_success() => v["access_token"].as_str().filter(|t| !t.is_empty()).map(|t| (t.to_string(), v["expires_in"].as_u64())),
            _ => None,
        };
        let (token, ttl) = match got {
            Some(x) => x,
            None => {
                let (s, v) = self
                    .post_json(
                        &format!("{}/open-apis/auth/v3/tenant_access_token/internal", self.cfg.open_base),
                        &json!({"app_id": self.cfg.app_id, "app_secret": self.cfg.app_secret}),
                    )
                    .await?;
                match v["tenant_access_token"].as_str().filter(|t| !t.is_empty() && v["code"].as_i64() == Some(0)) {
                    Some(t) => (t.to_string(), v["expire"].as_u64()),
                    None => {
                        let why = |s: reqwest::StatusCode, v: &Value| {
                            let m = v["msg"].as_str().or(v["error_description"].as_str()).or(v["error"].as_str()).unwrap_or("");
                            format!("{s} {} {m}", v["code"])
                        };
                        let first = match &new {
                            Ok((s0, v0)) => why(*s0, v0),
                            Err(e) => e.clone(),
                        };
                        return Err(format!("飞书取 token 失败，请检查 App ID / App Secret（新接口：{first}；旧接口：{}）", why(s, &v)));
                    }
                }
            }
        };
        let ttl = Duration::from_secs(ttl.unwrap_or(7200).saturating_sub(300).max(60));
        TOKENS.lock().unwrap_or_else(|e| e.into_inner()).insert(self.key.clone(), (token.clone(), Instant::now() + ttl));
        Ok(token)
    }

    /// 带 tenant token 的开放平台请求；返回 data。token 失效（HTTP 401 或 9999166x）时刷新再试一次
    async fn call(&self, method: reqwest::Method, path: &str, body: &Value) -> Result<Value, String> {
        for attempt in 0..2 {
            let token = self.token().await?;
            let url = format!("{}{path}", self.cfg.open_base);
            let resp = self.http.request(method.clone(), &url).bearer_auth(&token).json(body).send().await.map_err(Self::net)?;
            let status = resp.status();
            let raw = resp.text().await.map_err(Self::net)?;
            let v: Value = serde_json::from_str(&raw).unwrap_or(Value::Null);
            let code = v["code"].as_i64();
            if code == Some(0) && status.is_success() {
                return Ok(v["data"].clone());
            }
            let expired = status == reqwest::StatusCode::UNAUTHORIZED || code.is_some_and(|c| (99_991_660..=99_991_669).contains(&c));
            if expired && attempt == 0 {
                TOKENS.lock().unwrap_or_else(|e| e.into_inner()).remove(&self.key);
                continue;
            }
            let msg = v["msg"].as_str().map(String::from).unwrap_or_else(|| raw.chars().take(200).collect());
            let hint = match code {
                Some(1_254_302) | Some(1_254_304) => "（表格开启了高级权限，需给应用可管理权限）",
                Some(91_402) | Some(1_254_040) | Some(1_254_003) => "（app_token / table_id 不对，或应用未被添加为表格协作者）",
                _ => "",
            };
            return Err(format!("飞书返回 {status} {}：{msg}{hint}", code.map(|c| c.to_string()).unwrap_or_default()));
        }
        unreachable!()
    }

    fn search_path(t: &FeishuTable, page_size: usize, page_token: Option<&str>) -> String {
        let mut p = format!(
            "/open-apis/bitable/v1/apps/{}/tables/{}/records/search?page_size={page_size}",
            enc(&t.app_token),
            enc(&t.table_id)
        );
        if let Some(pt) = page_token {
            p.push_str(&format!("&page_token={}", enc(pt)));
        }
        p
    }

    /// 过滤：负责人字段 contains 我（Q11：多人字段“包含我”即算我的）
    fn search_body(&self, t: &FeishuTable) -> Value {
        let fields: Vec<&str> = [&t.assignee_field, &t.status_field, &t.title_field, &t.content_field, &t.due_field, &t.project_field]
            .into_iter()
            .map(String::as_str)
            .filter(|f| !f.is_empty())
            .collect();
        json!({
            "field_names": fields,
            "filter": {"conjunction": "and", "conditions": [
                {"field_name": t.assignee_field, "operator": "contains", "value": [self.cfg.open_id]}
            ]},
            "automatic_fields": false,
        })
    }

    /// 测试连接：取 token，每张表查 1 条
    pub async fn test(&self) -> Result<String, String> {
        let mut total = 0;
        for (i, t) in self.cfg.tables.iter().enumerate() {
            let d = self
                .call(reqwest::Method::POST, &Self::search_path(t, 1, None), &self.search_body(t))
                .await
                .map_err(|e| format!("第 {} 张表：{e}", i + 1))?;
            total += d["total"].as_u64().unwrap_or(d["items"].as_array().map_or(0, |a| a.len() as u64));
        }
        Ok(format!("已连接：可读取 {} 张表，找到 {total} 条负责人是我的记录", self.cfg.tables.len()))
    }

    /// 拉取所有表中负责人是我的记录；offset 为本地时区相对 UTC 的秒数（换算日期字段）
    pub async fn pull(&self, offset: i64) -> Result<Vec<Remote>, String> {
        let mut out = Vec::new();
        for (i, t) in self.cfg.tables.iter().enumerate() {
            let mut page_token: Option<String> = None;
            for _ in 0..MAX_PAGES {
                let d = self
                    .call(reqwest::Method::POST, &Self::search_path(t, PAGE_SIZE, page_token.as_deref()), &self.search_body(t))
                    .await
                    .map_err(|e| format!("第 {} 张表：{e}", i + 1))?;
                for it in d["items"].as_array().into_iter().flatten() {
                    if let Some(r) = self.record(t, it, offset) {
                        out.push(r);
                    }
                }
                page_token = d["page_token"].as_str().filter(|p| !p.is_empty()).map(String::from);
                if d["has_more"].as_bool() != Some(true) || page_token.is_none() {
                    break;
                }
            }
        }
        Ok(out)
    }

    fn record(&self, t: &FeishuTable, it: &Value, offset: i64) -> Option<Remote> {
        let rid = it["record_id"].as_str()?;
        let f = &it["fields"];
        let get = |name: &str| if name.is_empty() { Value::Null } else { f[name].clone() };
        // 服务端已按负责人过滤；能解析出人员 id 时再核对一次（未核实 contains 的语义）
        let mine = person_ids(&get(&t.assignee_field)).is_none_or(|ids| ids.iter().any(|id| id == &self.cfg.open_id));
        let title = text_of(&get(&t.title_field)).trim().to_string();
        let url = it["record_url"].as_str().map(String::from).unwrap_or_else(|| {
            format!("https://feishu.cn/base/{}?table={}&record={rid}", t.app_token, t.table_id)
        });
        Some(Remote {
            ext_type: "record".into(),
            ext_id: format!("{}/{}/{rid}", t.app_token, t.table_id),
            title: if title.is_empty() { "（无标题）".into() } else { title.chars().take(200).collect() },
            content: text_of(&get(&t.content_field)).trim().to_string(),
            due: date_of(&get(&t.due_field), offset),
            project: Some(text_of(&get(&t.project_field)).trim().to_string()).filter(|p| !p.is_empty()),
            url,
            done: text_of(&get(&t.status_field)).trim() == t.done_value,
            mine,
        })
    }

    /// 回写：PUT …/records/{record_id} {"fields": {状态字段: 完成值}}；external_id = app_token/table_id/record_id
    pub async fn mark_done(&self, external_id: &str) -> Result<(), String> {
        let parts: Vec<&str> = external_id.split('/').collect();
        let [app, tbl, rid] = parts.as_slice() else { return Err(format!("飞书记录 id 不合法：{external_id}")) };
        let t = self
            .cfg
            .tables
            .iter()
            .find(|t| t.app_token == *app && t.table_id == *tbl)
            .ok_or("该记录所在的表已不在飞书设置中，无法回写")?;
        let path = format!("/open-apis/bitable/v1/apps/{}/tables/{}/records/{}", enc(app), enc(tbl), enc(rid));
        self.call(reqwest::Method::PUT, &path, &json!({"fields": {t.status_field.clone(): t.done_value}})).await.map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn field_values() {
        assert_eq!(text_of(&json!([{"type": "text", "text": "导出"}, {"type": "text", "text": "报表"}])), "导出报表");
        assert_eq!(text_of(&json!(["项目A", "项目B"])), "项目A,项目B");
        assert_eq!(text_of(&json!({"type": 1, "value": [{"type": "text", "text": "公式值"}]})), "公式值");
        assert_eq!(text_of(&json!([{"id": "ou_1", "name": "赵六"}])), "赵六");
        // 2026-12-15 00:00 北京时间 = 2026-12-14T16:00Z
        assert_eq!(date_of(&json!(1_797_264_000_000i64), 8 * 3600).as_deref(), Some("2026-12-15"));
        assert_eq!(date_of(&json!(1_797_264_000_000i64), 0).as_deref(), Some("2026-12-14"));
        assert_eq!(date_of(&json!("2026-12-20"), 0).as_deref(), Some("2026-12-20"));
        assert_eq!(civil(0), "1970-01-01");
        assert_eq!(enc("a b/c+="), "a%20b%2Fc%2B%3D");
        assert_eq!(person_ids(&json!([{"id": "ou_a"}, {"id": "ou_b"}])), Some(vec!["ou_a".to_string(), "ou_b".to_string()]));
        assert_eq!(person_ids(&json!("ou_a")), None);
    }
}
