//! 备注图片附件：<app_data_dir>/attachments/<memo_id>/<uuid>.<ext>，备注正文里以 `![image](att:<文件名>)` 引用，
//! 不改表结构。新建条目还没有 id 时先存到 attachments/_tmp/，新建成功后按备注中的引用移入 <id>/（文件名不变，引用无需改写）。
//! 前端经自定义协议 wmatt 读取（Windows 上为 http://wmatt.localhost/<目录>/<文件名>），只服务 attachments 下合法的目录与文件名。
//! 图片只存本机：备注不参与同步，图片也不会同步；备份时要连同 attachments 目录一起复制。

use std::path::{Path, PathBuf};

use rusqlite::Connection;
use tauri::http::{Response, StatusCode};

pub const TMP: &str = "_tmp";
pub const MAX_BYTES: u64 = 10 * 1024 * 1024;
const EXTS: [&str; 5] = ["png", "jpg", "jpeg", "gif", "webp"];

/// GUI：app_data_dir/attachments
pub fn root_of_app(app: &tauri::AppHandle) -> Result<PathBuf, String> {
    use tauri::Manager;
    Ok(app.path().app_data_dir().map_err(|e| e.to_string())?.join("attachments"))
}

/// 与数据库同目录的 attachments（GUI 与 MCP 进程共用同一数据库文件，故位置一致）；内存库返回 None
pub fn root_of_db(conn: &Connection) -> Option<PathBuf> {
    let p = conn.path().filter(|p| !p.is_empty())?;
    Some(Path::new(p).parent()?.join("attachments"))
}

/// 目录只能是 _tmp 或正整数条目 id
fn valid_dir(dir: &str) -> bool {
    dir == TMP || (!dir.is_empty() && dir.len() <= 18 && dir.bytes().all(|b| b.is_ascii_digit()) && !dir.starts_with('0'))
}

/// 文件名只能是 <字母数字-_>.<允许的扩展名>，不含路径分隔符和 ..
pub fn valid_name(name: &str) -> bool {
    let Some((stem, ext)) = name.rsplit_once('.') else { return false };
    !stem.is_empty()
        && stem.len() <= 64
        && stem.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        && EXTS.contains(&ext)
}

fn mime(ext: &str) -> &'static str {
    match ext {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        _ => "image/webp",
    }
}

/// 文件头与扩展名一致才算图片
fn magic_ok(ext: &str, b: &[u8]) -> bool {
    match ext {
        "png" => b.starts_with(b"\x89PNG\r\n\x1a\n"),
        "jpg" | "jpeg" => b.starts_with(&[0xFF, 0xD8, 0xFF]),
        "gif" => b.starts_with(b"GIF87a") || b.starts_with(b"GIF89a"),
        "webp" => b.len() >= 12 && &b[0..4] == b"RIFF" && &b[8..12] == b"WEBP",
        _ => false,
    }
}

fn norm_ext(ext: &str) -> Result<String, String> {
    let e = ext.trim().trim_start_matches('.').to_ascii_lowercase();
    if EXTS.contains(&e.as_str()) { Ok(e) } else { Err(format!("不支持的图片格式：{ext}（仅支持 png / jpg / jpeg / gif / webp）")) }
}

fn too_big() -> String {
    format!("图片超过 {} MB，请压缩后再插入", MAX_BYTES / 1024 / 1024)
}

/// 保存一张图片，返回文件名（写进备注的 att:<文件名>）
pub fn save(root: &Path, dir: &str, bytes: &[u8], ext: &str) -> Result<String, String> {
    if !valid_dir(dir) {
        return Err("附件目录无效".into());
    }
    let ext = norm_ext(ext)?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err(too_big());
    }
    if !magic_ok(&ext, bytes) {
        return Err(format!("文件内容不是 {ext} 图片"));
    }
    let d = root.join(dir);
    std::fs::create_dir_all(&d).map_err(|e| format!("创建附件目录失败：{e}"))?;
    let name = format!("{}.{ext}", crate::claude::new_uuid());
    std::fs::write(d.join(&name), bytes).map_err(|e| format!("保存图片失败：{e}"))?;
    Ok(name)
}

/// 从本机文件（文件选择框选中的路径）导入；扩展名取自源文件
pub fn import(root: &Path, dir: &str, src: &Path) -> Result<String, String> {
    let ext = src.extension().and_then(|e| e.to_str()).unwrap_or("");
    let ext = norm_ext(ext)?;
    let len = std::fs::metadata(src).map_err(|e| format!("读取文件失败：{e}"))?.len();
    if len > MAX_BYTES {
        return Err(too_big());
    }
    let bytes = std::fs::read(src).map_err(|e| format!("读取文件失败：{e}"))?;
    save(root, dir, &bytes, &ext)
}

/// 正文中引用的附件文件名（att:<文件名>，去重，只认合法文件名）
pub fn refs(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for (i, _) in text.match_indices("att:") {
        let rest = &text[i + 4..];
        let end = rest.find(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.')).unwrap_or(rest.len());
        let name = &rest[..end];
        if valid_name(name) && !out.iter().any(|n| n == name) {
            out.push(name.to_string());
        }
    }
    out
}

/// 合法的 <目录>/<文件名> → 绝对路径（不检查存在）
pub fn resolve(root: &Path, dir: &str, name: &str) -> Option<PathBuf> {
    (valid_dir(dir) && valid_name(name)).then(|| root.join(dir).join(name))
}

/// 新建条目后：备注引用的 _tmp 文件移入 <id>/
pub fn claim(root: &Path, id: i64, note: &str) {
    let to = root.join(id.to_string());
    for name in refs(note) {
        let from = root.join(TMP).join(&name);
        if from.is_file() && std::fs::create_dir_all(&to).is_ok() {
            let _ = std::fs::rename(&from, to.join(&name));
        }
    }
}

/// 保存备注后：删掉 <id>/ 下备注不再引用的图片（只删合法文件名的文件，其他一概不动）
pub fn prune(root: &Path, id: i64, note: &str) {
    let keep = refs(note);
    let Ok(rd) = std::fs::read_dir(root.join(id.to_string())) else { return };
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        if valid_name(&name) && !keep.contains(&name) && e.path().is_file() {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

/// 删除条目时删除其附件目录
pub fn remove_memo(root: &Path, id: i64) {
    let d = root.join(id.to_string());
    if d.is_dir() {
        let _ = std::fs::remove_dir_all(d);
    }
}

/// 备注引用且存在的附件绝对路径（MCP memo_get 返回，方便大模型自行读图）
pub fn paths(root: &Path, id: i64, note: &str) -> Vec<String> {
    refs(note)
        .into_iter()
        .map(|n| root.join(id.to_string()).join(n))
        .filter(|p| p.is_file())
        .map(|p| p.to_string_lossy().to_string())
        .collect()
}

/// wmatt 协议：路径 /<目录>/<文件名>；非法路径 403，不存在 404
pub fn serve(root: &Path, uri_path: &str) -> Response<Vec<u8>> {
    let resp = |code: StatusCode, ct: &str, body: Vec<u8>| {
        Response::builder()
            .status(code)
            .header("Content-Type", ct)
            .header("X-Content-Type-Options", "nosniff")
            .body(body)
            .unwrap()
    };
    let parts: Vec<&str> = uri_path.trim_start_matches('/').split('/').collect();
    let file = match parts.as_slice() {
        [dir, name] => resolve(root, dir, name),
        _ => None,
    };
    let Some(file) = file else {
        return resp(StatusCode::FORBIDDEN, "text/plain", b"forbidden".to_vec());
    };
    match std::fs::read(&file) {
        Ok(b) => {
            let ext = file.extension().and_then(|e| e.to_str()).unwrap_or("");
            resp(StatusCode::OK, mime(ext), b)
        }
        Err(_) => resp(StatusCode::NOT_FOUND, "text/plain", b"not found".to_vec()),
    }
}

// ---------------------------------------------------------------- 命令

/// 粘贴 / 拖入：原始字节作为 invoke 的请求体，目录与扩展名放在请求头 x-dir / x-ext
#[tauri::command]
pub fn attachment_save(app: tauri::AppHandle, request: tauri::ipc::Request<'_>) -> Result<String, String> {
    let tauri::ipc::InvokeBody::Raw(bytes) = request.body() else {
        return Err("请求体必须是图片字节".into());
    };
    let h = |k: &str| request.headers().get(k).and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
    save(&root_of_app(&app)?, &h("x-dir"), bytes, &h("x-ext"))
}

/// 文件选择框选中的图片
#[tauri::command]
pub fn attachment_import(app: tauri::AppHandle, dir: String, path: String) -> Result<String, String> {
    import(&root_of_app(&app)?, &dir, Path::new(&path))
}

/// 用系统默认程序打开
#[tauri::command]
pub fn attachment_open(app: tauri::AppHandle, dir: String, name: String) -> Result<(), String> {
    use tauri_plugin_opener::OpenerExt;
    let p = resolve(&root_of_app(&app)?, &dir, &name).filter(|p| p.is_file()).ok_or("图片不存在")?;
    app.opener().open_path(p.to_string_lossy(), None::<&str>).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR";
    const JPG: &[u8] = &[0xFF, 0xD8, 0xFF, 0xE0, 0, 0x10];

    fn tmp() -> PathBuf {
        let d = std::env::temp_dir().join(format!("wm-att-{}", crate::claude::new_uuid()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn save_lands_in_memo_dir() {
        let root = tmp();
        let n = save(&root, "12", PNG, "PNG").unwrap();
        assert!(n.ends_with(".png") && valid_name(&n), "{n}");
        assert_eq!(std::fs::read(root.join("12").join(&n)).unwrap(), PNG);
        let j = save(&root, TMP, JPG, ".jpeg").unwrap();
        assert!(root.join(TMP).join(&j).is_file());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn save_rejects_bad_input() {
        let root = tmp();
        assert!(save(&root, "1", PNG, "svg").unwrap_err().contains("不支持"));
        assert!(save(&root, "1", PNG, "exe").is_err());
        assert!(save(&root, "1", JPG, "png").unwrap_err().contains("不是 png"), "文件头与扩展名不符");
        assert!(save(&root, "1", b"<svg/>", "gif").is_err());
        assert!(save(&root, "1", b"RIFF\0\0\0\0WAVE", "webp").is_err());
        let mut big = PNG.to_vec();
        big.resize(MAX_BYTES as usize + 1, 0);
        assert!(save(&root, "1", &big, "png").unwrap_err().contains("10 MB"));
        for d in ["..", "../x", "1/../2", "/abs", "C:\\x", "", "0", "01", "-1", "abc", "_tmp/..", "1/2"] {
            assert!(save(&root, d, PNG, "png").is_err(), "目录 {d:?} 应被拒绝");
        }
        assert!(std::fs::read_dir(&root).unwrap().next().is_none(), "什么都没写");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn import_checks_size_and_ext() {
        let root = tmp();
        let src = root.join("a 图.PNG");
        std::fs::write(&src, PNG).unwrap();
        let n = import(&root, "3", &src).unwrap();
        assert!(root.join("3").join(n).is_file());
        let bad = root.join("x.txt");
        std::fs::write(&bad, PNG).unwrap();
        assert!(import(&root, "3", &bad).is_err());
        let big = root.join("big.png");
        std::fs::File::create(&big).unwrap().set_len(MAX_BYTES + 1).unwrap();
        assert!(import(&root, "3", &big).unwrap_err().contains("10 MB"));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn serve_only_valid_paths() {
        let root = tmp();
        let n = save(&root, "5", PNG, "png").unwrap();
        std::fs::write(root.join("secret.png"), PNG).unwrap();
        let r = serve(&root, &format!("/5/{n}"));
        assert_eq!(r.status(), StatusCode::OK);
        assert_eq!(r.headers()["Content-Type"], "image/png");
        assert_eq!(r.body(), PNG);
        assert_eq!(serve(&root, &format!("/6/{n}")).status(), StatusCode::NOT_FOUND, "别的条目目录里没有");
        assert_eq!(serve(&root, "/5/nope.png").status(), StatusCode::NOT_FOUND);
        for p in ["/secret.png", "/5/../secret.png", "/../5/x.png", "/5/%2e%2e%2fsecret.png", "/5/..", "/5/a/b.png", "/5/x.svg", "/abc/x.png", "//x.png", "/C:/x.png", "/5/x.png.exe"] {
            assert_eq!(serve(&root, p).status(), StatusCode::FORBIDDEN, "{p}");
        }
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn refs_claim_prune() {
        let root = tmp();
        let a = save(&root, TMP, PNG, "png").unwrap();
        let b = save(&root, TMP, PNG, "png").unwrap();
        let note = format!("截图 ![image](att:{a})\n![x](att:../../etc.png) ![y](att:{a})");
        assert_eq!(refs(&note), vec![a.clone()], "去重、忽略非法名");
        claim(&root, 9, &note);
        assert!(root.join("9").join(&a).is_file() && !root.join(TMP).join(&a).exists(), "引用的移入 <id>/");
        assert!(root.join(TMP).join(&b).is_file(), "未引用的留在 _tmp");
        let c = save(&root, "9", PNG, "png").unwrap();
        std::fs::write(root.join("9").join("notes.txt"), "x").unwrap();
        prune(&root, 9, &format!("![image](att:{c})"));
        assert!(!root.join("9").join(&a).exists(), "不再引用的删除");
        assert!(root.join("9").join(&c).is_file());
        assert!(root.join("9").join("notes.txt").is_file(), "非附件文件不动");
        assert_eq!(paths(&root, 9, &format!("att:{c} att:{a}")), vec![root.join("9").join(&c).to_string_lossy().to_string()]);
        remove_memo(&root, 9);
        assert!(!root.join("9").exists());
        let _ = std::fs::remove_dir_all(root);
    }
}
