use std::sync::Mutex;

use rusqlite::Connection;
use tauri::State;

use crate::attach;
use crate::db::{self, DictInput, DictItem, ListQuery, ListResult, Memo, MemoInput, Settings, SettingsInput};
use crate::sync::{self, Remotes};

pub type Db = Mutex<Connection>;

fn lock<'a>(db: &'a State<'_, Db>) -> Result<std::sync::MutexGuard<'a, Connection>, String> {
    db.lock().map_err(|e| e.to_string())
}

#[tauri::command]
pub fn list_memos(db: State<'_, Db>, query: ListQuery) -> Result<ListResult, String> {
    let conn = lock(&db)?;
    // 自动归档在加载列表时执行（含启动时的首次加载），不另设定时器
    db::auto_archive(&conn)?;
    db::list_memos(&conn, &query)
}

#[tauri::command]
pub fn get_memo(db: State<'_, Db>, id: i64) -> Result<Memo, String> {
    db::get_memo(&*lock(&db)?, id)
}

#[tauri::command]
pub fn create_memo(app: tauri::AppHandle, db: State<'_, Db>, memo: MemoInput) -> Result<Memo, String> {
    let m = db::create_memo(&*lock(&db)?, &memo)?;
    // 新建前插入的备注图片暂存在 attachments/_tmp，有了 id 后移入 attachments/<id>/
    if let Ok(root) = attach::root_of_app(&app) {
        attach::claim(&root, m.id, &m.local_note);
    }
    Ok(m)
}

/// 第 5 步：本地改为已完成的同步条目随即回写（13.4）；禅道任务带本次消耗工时。
/// 回写失败不回滚本地状态，结果体现在返回条目的 sync_error 上。§15：finish_comment 非空时作为禅道 finish 的备注
pub(crate) async fn after_change(db: &Db, id: i64, consumed_hours: Option<f64>, finish_comment: Option<String>) -> Result<Memo, String> {
    let (queued, remotes) = {
        let conn = db.lock().map_err(|e| e.to_string())?;
        let m = db::get_memo(&conn, id)?;
        if let Some(h) = consumed_hours.filter(|_| m.pending_writeback.is_some()) {
            sync::set_finish(&conn, id, h, finish_comment.as_deref())?;
        }
        (m.pending_writeback.is_some() && m.status == "done", Remotes::load(&conn)?.0)
    };
    if queued {
        let _ = sync::flush(db, &remotes, id).await;
    }
    db::get_memo(&*db.lock().map_err(|e| e.to_string())?, id)
}

#[tauri::command]
pub async fn update_memo(
    app: tauri::AppHandle,
    db: State<'_, Db>,
    id: i64,
    memo: MemoInput,
    consumed_hours: Option<f64>,
    finish_comment: Option<String>,
) -> Result<Memo, String> {
    let m = db::update_memo(&*lock(&db)?, id, &memo)?;
    // 改了备注：删掉不再引用的图片（只限本条目的附件目录）
    if let (Some(_), Ok(root)) = (&memo.local_note, attach::root_of_app(&app)) {
        attach::prune(&root, id, &m.local_note);
    }
    after_change(&db, id, consumed_hours, finish_comment).await
}

/// 同一条目已完成但回写失败时再次以 done 调用 = 用新工时重试回写
#[tauri::command]
pub async fn set_memo_status(
    db: State<'_, Db>,
    id: i64,
    status: String,
    consumed_hours: Option<f64>,
    finish_comment: Option<String>,
) -> Result<Memo, String> {
    db::set_memo_status(&*lock(&db)?, id, &status)?;
    after_change(&db, id, consumed_hours, finish_comment).await
}

#[tauri::command]
pub fn archive_memo(db: State<'_, Db>, id: i64, archived: bool) -> Result<Memo, String> {
    db::archive_memo(&*lock(&db)?, id, archived)
}

/// 一键归档已完成、已搁置的条目，返回条数
#[tauri::command]
pub fn archive_finished(db: State<'_, Db>) -> Result<usize, String> {
    db::archive_finished(&*lock(&db)?)
}

/// 拖动排序；group_ids 为拖动后该组的显示顺序（相邻条目无 sort_key 时据此初始化）
#[tauri::command]
pub fn reorder_memo(db: State<'_, Db>, id: i64, before_id: Option<i64>, after_id: Option<i64>, group_ids: Vec<i64>) -> Result<(), String> {
    db::reorder_memo(&*lock(&db)?, id, before_id, after_id, &group_ids)
}

#[tauri::command]
pub fn delete_memo(db: State<'_, Db>, id: i64) -> Result<(), String> {
    db::delete_memo(&*lock(&db)?, id)
}

#[tauri::command]
pub fn list_tags(db: State<'_, Db>) -> Result<Vec<String>, String> {
    db::list_tags(&*lock(&db)?)
}

#[tauri::command]
pub fn get_settings(db: State<'_, Db>) -> Result<Settings, String> {
    db::get_settings(&*lock(&db)?)
}

#[tauri::command]
pub fn save_settings(db: State<'_, Db>, settings: SettingsInput) -> Result<Settings, String> {
    db::save_settings(&*lock(&db)?, &settings)
}

// ---- 3.5 项目 / 人员清单与 AI 追问 ----

#[tauri::command]
pub fn list_dict(db: State<'_, Db>, kind: String, include_inactive: Option<bool>) -> Result<Vec<DictItem>, String> {
    db::list_dict(&*lock(&db)?, &kind, include_inactive.unwrap_or(false))
}

#[tauri::command]
pub fn save_dict_item(db: State<'_, Db>, kind: String, item: DictInput) -> Result<DictItem, String> {
    db::save_dict_item(&*lock(&db)?, &kind, &item)
}

#[tauri::command]
pub fn delete_dict_item(db: State<'_, Db>, kind: String, id: i64) -> Result<(), String> {
    db::delete_dict_item(&*lock(&db)?, &kind, id)
}

#[tauri::command]
pub fn answer_ai_question(db: State<'_, Db>, id: i64, field: String, value: Option<String>) -> Result<Memo, String> {
    db::answer_ai_question(&*lock(&db)?, id, &field, value.as_deref())
}
