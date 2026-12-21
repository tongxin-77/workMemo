mod agent;
mod ai;
mod attach;
mod claude;
mod commands;
mod db;
mod diarize;
mod feishu;
pub mod mcp;
mod meeting;
mod models;
#[cfg(test)]
mod mock;
mod prefill;
mod push;
mod recorder;
mod sync;
mod transcribe;
mod zentao;

use std::sync::Mutex;
use std::time::Duration;

use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager, WindowEvent};
use tauri_plugin_notification::NotificationExt;

fn show_main(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.unminimize();
        let _ = w.show();
        let _ = w.set_focus();
    }
}

/// F9：托盘图标，菜单“显示主窗口”“退出”，左键单击也显示主窗口
fn setup_tray(app: &tauri::App) -> tauri::Result<()> {
    let show = MenuItem::with_id(app, "show", "显示主窗口", true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", "退出", true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&show, &quit])?;
    let mut tray = TrayIconBuilder::new()
        .tooltip("备忘录 workMemo")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id.as_ref() {
            "show" => show_main(app),
            "quit" => app.exit(0),
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                show_main(tray.app_handle());
            }
        });
    if let Some(icon) = app.default_window_icon() {
        tray = tray.icon(icon.clone());
    }
    tray.build(app)?;
    Ok(())
}

/// 本地日期和小时，借 SQLite 的 localtime 计算，避免额外引入时间库
fn local_now(app: &AppHandle) -> Option<(String, i64)> {
    let db = app.state::<commands::Db>();
    let conn = db.lock().ok()?;
    conn.query_row(
        "SELECT date('now', 'localtime'), CAST(strftime('%H', 'now', 'localtime') AS INTEGER)",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
    .ok()
}

/// F8：有逾期/今天到期的未完成条目时弹 Windows 通知
fn notify_due(app: &AppHandle) {
    let counts = {
        let db = app.state::<commands::Db>();
        let Ok(conn) = db.lock() else { return };
        db::due_counts(&conn)
    };
    let Ok((over, today)) = counts else { return };
    if over + today == 0 {
        return;
    }
    let body = match (over, today) {
        (0, t) => format!("今天到期 {t} 项"),
        (o, 0) => format!("已逾期 {o} 项"),
        (o, t) => format!("已逾期 {o} 项，今天到期 {t} 项"),
    };
    let _ = app.notification().builder().title("备忘录到期提醒").body(body).show();
}

/// 启动时检查一次，之后每天 9 点再检查一次（每分钟看一眼时钟；9 点前启动的当天 9 点也会提醒）
fn start_due_notifier(app: AppHandle) {
    std::thread::spawn(move || {
        notify_due(&app);
        let mut last = match local_now(&app) {
            Some((date, hour)) if hour >= 9 => date,
            _ => String::new(),
        };
        loop {
            std::thread::sleep(Duration::from_secs(60));
            if let Some((date, hour)) = local_now(&app) {
                if hour >= 9 && date != last {
                    last = date;
                    notify_due(&app);
                }
            }
        }
    });
}

/// §17：MCP 进程（`workmemo.exe --mcp`）写库后 GUI 自动刷新：每 2 秒看一次 `PRAGMA data_version`
/// （只在其他连接提交后变化，GUI 自己的写入不触发），变了就发 memos-changed，列表、计数与清单随之刷新
fn start_change_watcher(app: AppHandle) {
    std::thread::spawn(move || {
        let version = |app: &AppHandle| {
            let db = app.state::<commands::Db>();
            let conn = db.lock().ok()?;
            db::data_version(&conn).ok()
        };
        let mut last = version(&app);
        loop {
            std::thread::sleep(Duration::from_secs(2));
            let v = version(&app);
            if v.is_some() && last.is_some() && v != last {
                let _ = app.emit("memos-changed", ());
            }
            if v.is_some() {
                last = v;
            }
        }
    });
}

/// 开发版（debug）不检查更新：前端据此禁用“检查更新”
#[tauri::command]
fn is_debug() -> bool {
    cfg!(debug_assertions)
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_clipboard_manager::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(tauri_plugin_process::init())
        .plugin(tauri_plugin_dialog::init())
        // 备注图片：<img src="http://wmatt.localhost/<目录>/<文件名>">，只服务 attachments 下的合法路径
        .register_uri_scheme_protocol("wmatt", |ctx, req| match attach::root_of_app(ctx.app_handle()) {
            Ok(root) => attach::serve(&root, req.uri().path()),
            Err(_) => attach::serve(std::path::Path::new(""), "/"),
        })
        // 会议录音播放：<audio src="http://wmrec.localhost/<id>.wav">，只服务 meetings/<正整数>.wav，支持 Range（可拖动）
        .register_asynchronous_uri_scheme_protocol("wmrec", |ctx, req, responder| {
            let dir = meeting::dir_of_app(ctx.app_handle()).unwrap_or_default();
            std::thread::spawn(move || {
                let range = req.headers().get("range").and_then(|v| v.to_str().ok());
                responder.respond(meeting::serve(&dir, req.uri().path(), range));
            });
        })
        .setup(|app| {
            let dir = app.path().app_data_dir()?;
            std::fs::create_dir_all(&dir)?;
            let conn = db::open(&dir.join("workmemo.db"))?;
            // 上次没保存就关掉的新建弹窗留下的暂存图片：启动时没有打开的弹窗，直接清空
            let _ = std::fs::remove_dir_all(dir.join("attachments").join(attach::TMP));
            app.manage::<commands::Db>(Mutex::new(conn));
            app.manage::<agent::Agent>(Mutex::default());
            app.manage(sync::PendingPlan::default());
            app.manage(recorder::Recorder::default());
            // 上次异常退出时仍在录音的会议：修复 wav 头并结束；没校正完的保留实时标签
            let _ = meeting::recover(&app.state::<commands::Db>().lock().unwrap(), &dir.join("meetings"));
            setup_tray(app)?;
            start_due_notifier(app.handle().clone());
            start_change_watcher(app.handle().clone());
            Ok(())
        })
        // 关闭窗口 = 隐藏到托盘；退出走托盘菜单
        .on_window_event(|window, event| {
            if let WindowEvent::CloseRequested { api, .. } = event {
                api.prevent_close();
                let _ = window.hide();
            }
        })
        .invoke_handler(tauri::generate_handler![
            commands::list_memos,
            commands::get_memo,
            commands::create_memo,
            commands::update_memo,
            commands::set_memo_status,
            commands::delete_memo,
            commands::archive_memo,
            commands::archive_finished,
            commands::reorder_memo,
            commands::list_tags,
            commands::get_settings,
            commands::save_settings,
            commands::list_dict,
            commands::save_dict_item,
            commands::delete_dict_item,
            commands::answer_ai_question,
            ai::ai_test_connection,
            ai::ai_enrich_memo,
            ai::ai_parse_query,
            ai::ai_refine_requirement,
            ai::ai_summarize,
            agent::agent_send,
            agent::agent_confirm,
            agent::agent_reset,
            sync::sync_preview,
            sync::sync_apply,
            sync::feishu_test_connection,
            sync::zentao_test_connection,
            sync::zentao_list_projects,
            claude::claude_status,
            claude::claude_list_sessions,
            claude::claude_link_session,
            claude::claude_open_session,
            claude::claude_new_session,
            claude::set_work_dir,
            claude::list_work_dirs,
            claude::work_dir_info,
            claude::open_work_dir,
            prefill::ai_prefill_finish,
            push::zentao_push_options,
            push::zentao_push,
            attach::attachment_save,
            attach::attachment_import,
            attach::attachment_open,
            mcp::mcp_status,
            mcp::mcp_register,
            mcp::mcp_unregister,
            models::model_status,
            models::model_download,
            models::model_import,
            meeting::meeting_start,
            meeting::meeting_stop,
            meeting::meeting_list,
            meeting::meeting_recording_id,
            meeting::meeting_get,
            meeting::meeting_rename,
            meeting::meeting_delete,
            meeting::meeting_rediarize,
            meeting::meeting_speaker_set,
            meeting::meeting_summarize,
            meeting::meeting_todo_to_memo,
            is_debug,
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
