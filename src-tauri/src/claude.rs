//! §15 Claude 会话联动：扫描本机 Claude Code 会话、检测 Claude / Tether / 终端、构造并启动打开命令。
//! - 会话文件：`<CLAUDE_CONFIG_DIR 或 %USERPROFILE%\.claude>\projects\<编码目录>\<session-id>.jsonl`（内部格式，宽松解析：
//!   跳过未知/坏行；cwd 取自记录本身，从不解码目录名；标题 = 最后一条 ai-title → last-prompt → 首条用户消息）。
//! - 打开：Tether ≥ 0.8.2 用 `tether.exe --new --cwd …`；否则 wt.exe → pwsh → powershell（-EncodedCommand）→ 直接在新控制台运行 claude.exe。
//!   一律 `std::process::Command` 逐个 `.arg()`，不拼 `cmd /c` 字符串。命令构造是纯函数（build_launch），可单测。

use std::collections::HashMap;
use std::ffi::OsString;
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::Serialize;
use serde_json::Value;
use tauri::State;

use crate::commands::Db;
use crate::db::{self, Memo};

/// Tether 从此版本起支持 `--new --cwd … [--resume …] [-- 命令]`
pub const TETHER_MIN: (u64, u64, u64) = (0, 8, 2);
/// 关联的会话文件已不存在（前端据此提示并提供“新开会话”）
pub const SESSION_GONE: &str = "会话已不存在（可能已被清理）";
const TITLE_MAX: usize = 60;
/// 只在前这么多行里找 cwd / 首条用户消息（会话文件可能很大）
const HEAD_LINES: usize = 50;
/// 从末尾往前找标题：每块大小与最多读取的字节数
const TAIL_CHUNK: u64 = 256 * 1024;
const TAIL_CAP: u64 = 32 * 1024 * 1024;
#[cfg(windows)]
const CREATE_NEW_CONSOLE: u32 = 0x0000_0010;
#[cfg(windows)]
pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;

// ---------------------------------------------------------------- 会话扫描

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SessionInfo {
    pub id: String,
    pub title: String,
    pub cwd: String,
    /// 最后活动时间（会话文件修改时间，Unix 毫秒）
    pub last_active: i64,
}

/// 会话根目录：CLAUDE_CONFIG_DIR 优先，否则 %USERPROFILE%\.claude；其下 projects
pub fn projects_root(config_dir: Option<OsString>, home: Option<OsString>) -> Option<PathBuf> {
    let base = config_dir.filter(|s| !s.is_empty()).map(PathBuf::from).or_else(|| home.map(|h| PathBuf::from(h).join(".claude")))?;
    Some(base.join("projects"))
}

fn default_root() -> Option<PathBuf> {
    projects_root(std::env::var_os("CLAUDE_CONFIG_DIR"), std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")))
}

/// 用户消息正文：字符串或 [{type:"text",text}]；tool_result、命令回显等不算
fn user_text(rec: &Value) -> Option<String> {
    if rec.get("isMeta").and_then(Value::as_bool) == Some(true) {
        return None;
    }
    let c = &rec["message"]["content"];
    let s = match c {
        Value::String(s) => s.clone(),
        Value::Array(a) => a.iter().filter(|p| p["type"] == "text").filter_map(|p| p["text"].as_str()).collect::<Vec<_>>().join(" "),
        _ => return None,
    };
    let s = s.split_whitespace().collect::<Vec<_>>().join(" ");
    (!s.is_empty() && !s.starts_with('<')).then_some(s)
}

fn truncate(s: &str, n: usize) -> String {
    let s = s.trim();
    if s.chars().count() <= n { s.to_string() } else { format!("{}…", s.chars().take(n).collect::<String>()) }
}

/// 标题记录（未转义的 "type":"…" 不会出现在消息正文里，故可先按子串筛选再解析）
fn title_record(line: &[u8]) -> Option<(bool, String)> {
    let s = std::str::from_utf8(line).ok()?;
    let ai = s.contains("\"type\":\"ai-title\"");
    if !ai && !s.contains("\"type\":\"last-prompt\"") {
        return None;
    }
    let rec: Value = serde_json::from_str(s.trim()).ok()?;
    let t = match rec["type"].as_str()? {
        "ai-title" => rec["aiTitle"].as_str()?,
        "last-prompt" => rec["lastPrompt"].as_str()?,
        _ => return None,
    };
    let t = t.split_whitespace().collect::<Vec<_>>().join(" ");
    (!t.is_empty()).then_some((rec["type"] == "ai-title", t))
}

/// 从文件末尾往前按块读：遇到的第一条 ai-title 即最后一条（找到即停）；顺带记下最后一条 last-prompt。最多读 TAIL_CAP 字节
fn tail_titles(f: &mut fs::File, len: u64) -> (Option<String>, Option<String>) {
    use std::io::{Read, Seek, SeekFrom};
    let (mut pos, mut read, mut carry) = (len, 0u64, Vec::<u8>::new());
    let mut last_prompt = None;
    while pos > 0 && read < TAIL_CAP {
        let n = TAIL_CHUNK.min(pos);
        pos -= n;
        read += n;
        let mut buf = vec![0u8; n as usize];
        if f.seek(SeekFrom::Start(pos)).is_err() || f.read_exact(&mut buf).is_err() {
            break;
        }
        buf.extend_from_slice(&carry);
        let mut parts: Vec<&[u8]> = buf.split(|b| *b == b'\n').collect();
        // 块首可能是半行，留到下一块拼上
        let head = if pos > 0 { parts.remove(0).to_vec() } else { Vec::new() };
        for line in parts.iter().rev() {
            match title_record(line) {
                Some((true, t)) => return (Some(t), last_prompt),
                Some((false, t)) if last_prompt.is_none() => last_prompt = Some(t),
                _ => {}
            }
        }
        carry = head;
    }
    (None, last_prompt)
}

/// 解析一个会话文件：开头若干行取 cwd / sessionId / 首条用户消息，末尾往前找标题；不读整个文件（会话文件可达数百 MB）。
/// 没有 cwd 的会话无法打开，返回 None
pub fn parse_session(path: &Path) -> Option<SessionInfo> {
    let meta = fs::metadata(path).ok()?;
    let mtime = meta.modified().ok()?.duration_since(UNIX_EPOCH).ok()?.as_millis() as i64;
    let mut file = fs::File::open(path).ok()?;
    let stem = path.file_stem()?.to_string_lossy().to_string();
    let (mut id, mut cwd, mut first_user) = (None::<String>, None::<String>, None::<String>);
    for line in BufReader::new(&file).split(b'\n').take(HEAD_LINES) {
        let Ok(line) = line else { break };
        let Ok(rec) = serde_json::from_slice::<Value>(&line) else { continue };
        if id.is_none() {
            id = rec["sessionId"].as_str().filter(|s| !s.is_empty()).map(String::from);
        }
        if cwd.is_none() {
            cwd = rec["cwd"].as_str().filter(|s| !s.is_empty()).map(String::from);
        }
        if first_user.is_none() && rec["type"] == "user" {
            first_user = user_text(&rec);
        }
        if id.is_some() && cwd.is_some() && first_user.is_some() {
            break;
        }
    }
    let cwd = cwd?;
    let (ai_title, last_prompt) = tail_titles(&mut file, meta.len());
    let title = ai_title.or(last_prompt).or(first_user).map(|t| truncate(&t, TITLE_MAX)).unwrap_or_else(|| "（无标题）".into());
    Some(SessionInfo { id: id.unwrap_or(stem), title, cwd, last_active: mtime })
}

/// (路径) → (修改时间, 大小, 解析结果)，避免每次打开下拉都重读大文件
static CACHE: Mutex<Option<HashMap<PathBuf, (SystemTime, u64, Option<SessionInfo>)>>> = Mutex::new(None);

fn session_files(root: &Path) -> Vec<PathBuf> {
    let Ok(dirs) = fs::read_dir(root) else { return Vec::new() };
    dirs.flatten()
        .filter(|d| d.file_type().is_ok_and(|t| t.is_dir()))
        .filter_map(|d| fs::read_dir(d.path()).ok())
        .flat_map(|it| it.flatten().map(|f| f.path()))
        .filter(|p| p.extension().is_some_and(|e| e == "jsonl") && p.is_file())
        .collect()
}

/// 比较目录用：统一分隔符、去尾部分隔符、不区分大小写（Windows）
pub fn norm_dir(p: &str) -> String {
    p.trim().replace('/', "\\").trim_end_matches('\\').to_lowercase()
}

/// dir 为 Some 时只保留 cwd 等于该目录或在其之下的会话
pub fn in_dir(cwd: &str, dir: &str) -> bool {
    let (c, d) = (norm_dir(cwd), norm_dir(dir));
    !d.is_empty() && (c == d || c.starts_with(&format!("{d}\\")))
}

/// 扫描全部会话，按最后活动时间倒序；dir 过滤见 in_dir
pub fn scan(root: &Path, dir: Option<&str>) -> Vec<SessionInfo> {
    let mut guard = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    let cache = guard.get_or_insert_with(HashMap::new);
    let mut out = Vec::new();
    let files = session_files(root);
    for p in &files {
        let Ok(meta) = fs::metadata(p) else { continue };
        let (mt, len) = (meta.modified().unwrap_or(UNIX_EPOCH), meta.len());
        let info = match cache.get(p) {
            Some((m, l, info)) if *m == mt && *l == len => info.clone(),
            _ => {
                let info = parse_session(p);
                cache.insert(p.clone(), (mt, len, info.clone()));
                info
            }
        };
        if let Some(s) = info.filter(|s| dir.is_none_or(|d| in_dir(&s.cwd, d))) {
            out.push(s);
        }
    }
    cache.retain(|k, _| files.contains(k));
    out.sort_by(|a, b| b.last_active.cmp(&a.last_active).then_with(|| a.id.cmp(&b.id)));
    out
}

/// 会话文件是否还在（任一项目目录下的 <id>.jsonl）
pub fn session_exists(root: &Path, id: &str) -> bool {
    valid_id(id) && session_files(root).iter().any(|p| p.file_stem().is_some_and(|s| s == id))
}

/// 会话 id 只允许 UUID 字符，防止被当作参数或路径
pub fn valid_id(id: &str) -> bool {
    id.len() <= 64
        && id.starts_with(|c: char| c.is_ascii_hexdigit())
        && id.chars().all(|c| c.is_ascii_hexdigit() || c == '-')
}

// ---------------------------------------------------------------- 检测

/// 检测所需的外部信息（注入以便测试）
#[derive(Debug, Default, Clone)]
pub struct Probe {
    pub home: Option<PathBuf>,
    pub local_app_data: Option<PathBuf>,
    pub path_dirs: Vec<PathBuf>,
    /// 注册表 Uninstall\tether 的 (InstallLocation, DisplayVersion)
    pub tether_reg: Option<(String, String)>,
}

#[derive(Debug, Default, Clone, PartialEq)]
pub struct Env {
    pub claude: Option<PathBuf>,
    pub tether: Option<(PathBuf, String)>,
    pub wt: Option<PathBuf>,
    pub pwsh: Option<PathBuf>,
    pub powershell: Option<PathBuf>,
}

/// 存在即可（含 WindowsApps 下的应用执行别名这类重解析点，故用 symlink_metadata）
fn present(p: &Path) -> bool {
    fs::symlink_metadata(p).is_ok_and(|m| !m.is_dir())
}

fn on_path(dirs: &[PathBuf], exe: &str) -> Option<PathBuf> {
    dirs.iter().map(|d| d.join(exe)).find(|p| present(p))
}

pub fn parse_version(s: &str) -> Option<(u64, u64, u64)> {
    let s = s.trim().trim_start_matches('v');
    let core = s.split(['-', '+', ' ']).next()?;
    let mut it = core.split('.').map(|x| x.parse::<u64>().ok());
    Some((it.next()??, it.next().flatten().unwrap_or(0), it.next().flatten().unwrap_or(0)))
}

pub fn tether_supported(version: &str) -> bool {
    parse_version(version).is_some_and(|v| v >= TETHER_MIN)
}

pub fn detect(p: &Probe) -> Env {
    let claude = p
        .home
        .as_ref()
        .map(|h| h.join(".local").join("bin").join("claude.exe"))
        .filter(|x| present(x))
        .or_else(|| on_path(&p.path_dirs, "claude.exe"));
    let tether = p
        .tether_reg
        .as_ref()
        .map(|(loc, ver)| (PathBuf::from(loc.trim().trim_matches('"')).join("tether.exe"), ver.trim().to_string()))
        .filter(|(x, _)| present(x))
        .or_else(|| p.local_app_data.as_ref().map(|d| (d.join("tether").join("tether.exe"), String::new())).filter(|(x, _)| present(x)));
    Env {
        claude,
        tether,
        wt: on_path(&p.path_dirs, "wt.exe"),
        pwsh: on_path(&p.path_dirs, "pwsh.exe"),
        powershell: on_path(&p.path_dirs, "powershell.exe"),
    }
}

/// `reg query` 输出中某个值：`    DisplayVersion    REG_SZ    0.8.1`
pub fn reg_value(out: &str, name: &str) -> Option<String> {
    out.lines().find_map(|l| {
        let mut parts = l.trim().splitn(3, "    ");
        (parts.next()? == name).then_some(())?;
        parts.next()?;
        Some(parts.next()?.trim().to_string())
    })
}

/// 运行一个小命令（无窗口），超时则杀掉该子进程并返回 None
pub fn run_quiet(program: &Path, args: &[&str], timeout: Duration) -> Option<String> {
    run_output(program, args, timeout).map(|(_, out, _)| out)
}

/// 同上，返回 (是否成功退出, stdout, stderr)；§17 注册 MCP 时要看 `claude mcp …` 的退出码与错误输出
pub fn run_output(program: &Path, args: &[&str], timeout: Duration) -> Option<(bool, String, String)> {
    let mut cmd = std::process::Command::new(program);
    cmd.args(args).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped());
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut cmd, CREATE_NO_WINDOW);
    let mut child = cmd.spawn().ok()?;
    let read = |mut r: Box<dyn std::io::Read + Send>| {
        std::thread::spawn(move || {
            let mut s = Vec::new();
            let _ = r.read_to_end(&mut s);
            String::from_utf8_lossy(&s).to_string()
        })
    };
    let out = read(Box::new(child.stdout.take()?));
    let err = read(Box::new(child.stderr.take()?));
    let start = std::time::Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) if start.elapsed() < timeout => std::thread::sleep(Duration::from_millis(20)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    };
    Some((status.success(), out.join().ok()?, err.join().ok()?))
}

pub(crate) fn real_probe() -> Probe {
    let reg = run_quiet(
        Path::new("reg.exe"),
        &["query", r"HKCU\Software\Microsoft\Windows\CurrentVersion\Uninstall\tether"],
        Duration::from_secs(5),
    );
    let tether_reg = reg.and_then(|o| Some((reg_value(&o, "InstallLocation")?, reg_value(&o, "DisplayVersion").unwrap_or_default())));
    let mut path_dirs: Vec<PathBuf> = std::env::var_os("PATH").map(|p| std::env::split_paths(&p).collect()).unwrap_or_default();
    // GUI 进程的 PATH 可能不含 WindowsApps（wt.exe 别名所在）
    if let Some(l) = std::env::var_os("LOCALAPPDATA") {
        path_dirs.push(PathBuf::from(l).join("Microsoft").join("WindowsApps"));
    }
    Probe {
        home: std::env::var_os("USERPROFILE").map(PathBuf::from),
        local_app_data: std::env::var_os("LOCALAPPDATA").map(PathBuf::from),
        path_dirs,
        tether_reg,
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Status {
    pub claude_path: Option<String>,
    /// `claude --version` 的版本号；取不到为 None
    pub claude_version: Option<String>,
    pub tether_path: Option<String>,
    pub tether_version: Option<String>,
    /// Tether ≥ 0.8.2：一键在 Tether 中打开
    pub tether_supported: bool,
    /// 实际会用的打开方式：tether / wt / pwsh / powershell / console；没装 Claude 为 None
    pub opener: Option<String>,
}

pub fn opener_name(env: &Env) -> Option<&'static str> {
    env.claude.as_ref()?;
    Some(match env {
        Env { tether: Some((_, v)), .. } if tether_supported(v) => "tether",
        Env { wt: Some(_), .. } => "wt",
        Env { pwsh: Some(_), .. } => "pwsh",
        Env { powershell: Some(_), .. } => "powershell",
        _ => "console",
    })
}

// ---------------------------------------------------------------- 打开命令（纯函数）

#[derive(Debug, Clone, PartialEq)]
pub enum Launch {
    /// claude --resume <id>
    Resume { id: String, name: String },
    /// claude --session-id <uuid> -n <name> [prompt]
    New { id: String, name: String, prompt: String },
}

#[derive(Debug, Clone, PartialEq)]
pub struct Cmd {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub cwd: PathBuf,
    pub new_console: bool,
    /// Tether：等它退出（转发给已运行的实例后退出码 0；参数无效退出码 2、原因在 stderr），超时仍在运行视为已启动
    pub check_exit: bool,
}

fn claude_args(l: &Launch) -> Vec<String> {
    match l {
        Launch::Resume { id, .. } => vec!["--resume".into(), id.clone()],
        Launch::New { id, name, prompt } => {
            let mut a = vec!["--session-id".into(), id.clone(), "-n".into(), name.clone()];
            if !prompt.trim().is_empty() {
                a.push(prompt.clone());
            }
            a
        }
    }
}

/// Tether `--` 之后的参数不能含 "：成对换成中文引号 “ ”（wt / PowerShell 逐个传参，保留原文）
pub fn tether_safe(s: &str) -> String {
    let mut open = true;
    s.chars()
        .map(|c| match c {
            '"' => {
                open = !open;
                if open { '”' } else { '“' }
            }
            c => c,
        })
        .collect()
}

/// wt.exe 把参数中的 `;` 当作子命令分隔符，须写成 `\;`
pub fn wt_escape(s: &str) -> String {
    s.replace(';', "\\;")
}

/// PowerShell 单引号字面量：' 与 ‘ ’ ‚ ‛（PowerShell 也当作单引号）都要双写
pub fn ps_quote(s: &str) -> String {
    let mut out = String::from("'");
    for c in s.chars() {
        if matches!(c, '\'' | '\u{2018}' | '\u{2019}' | '\u{201A}' | '\u{201B}') {
            out.push(c);
        }
        out.push(c);
    }
    out.push('\'');
    out
}

/// -EncodedCommand：UTF-16LE 的 Base64
pub fn ps_encode(script: &str) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let bytes: Vec<u8> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
    let mut out = String::new();
    for ch in bytes.chunks(3) {
        let n = (ch[0] as u32) << 16 | (*ch.get(1).unwrap_or(&0) as u32) << 8 | *ch.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            if i <= ch.len() {
                out.push(T[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

pub fn build_launch(env: &Env, dir: &Path, l: &Launch) -> Result<Cmd, String> {
    let claude = env.claude.clone().ok_or("未检测到 Claude Code（claude.exe）")?;
    let claude_s = claude.to_string_lossy().to_string();
    let dir_s = dir.to_string_lossy().to_string();
    let cmd = |program: PathBuf, args: Vec<String>, new_console: bool| Cmd { program, args, cwd: dir.to_path_buf(), new_console, check_exit: false };
    match env {
        Env { tether: Some((t, v)), .. } if tether_supported(v) => {
            let (Launch::Resume { name, .. } | Launch::New { name, .. }) = l;
            let mut a = vec!["--new".into(), "--cwd".into(), dir_s];
            if !name.trim().is_empty() {
                a.extend(["--name".into(), name.clone()]);
            }
            match l {
                Launch::Resume { id, .. } => a.extend(["--resume".into(), id.clone()]),
                Launch::New { .. } => {
                    // Tether 守护进程拆分 `--` 之后的命令时不认转义，含 " 的参数会被拒（退出码 2）
                    a.push("--".into());
                    a.push(claude_s);
                    a.extend(claude_args(l).iter().map(|s| tether_safe(s)));
                }
            }
            Ok(Cmd { check_exit: true, ..cmd(t.clone(), a, false) })
        }
        Env { wt: Some(wt), .. } => {
            let mut a = vec!["-d".into(), dir_s, claude_s];
            a.extend(claude_args(l).iter().map(|s| wt_escape(s)));
            Ok(cmd(wt.clone(), a, false))
        }
        Env { pwsh: Some(ps), .. } | Env { powershell: Some(ps), .. } => {
            let script = std::iter::once(format!("& {}", ps_quote(&claude_s)))
                .chain(claude_args(l).iter().map(|s| ps_quote(s)))
                .collect::<Vec<_>>()
                .join(" ");
            Ok(cmd(ps.clone(), vec!["-NoLogo".into(), "-NoExit".into(), "-EncodedCommand".into(), ps_encode(&script)], true))
        }
        _ => Ok(cmd(claude, claude_args(l), true)),
    }
}

fn spawn(c: &Cmd) -> Result<(), String> {
    let mut p = std::process::Command::new(&c.program);
    p.args(&c.args).current_dir(&c.cwd);
    #[cfg(windows)]
    if c.new_console {
        std::os::windows::process::CommandExt::creation_flags(&mut p, CREATE_NEW_CONSOLE);
    }
    if !c.check_exit {
        return p.spawn().map(|_| ()).map_err(|e| format!("启动失败：{e}"));
    }
    p.stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::piped());
    let mut child = p.spawn().map_err(|e| format!("启动 Tether 失败：{e}"))?;
    let mut err = child.stderr.take();
    let start = std::time::Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(st)) if st.success() => return Ok(()),
            Ok(Some(st)) => {
                let mut msg = String::new();
                if let Some(e) = err.as_mut() {
                    let _ = std::io::Read::read_to_string(e, &mut msg);
                }
                let msg = msg.trim().chars().take(300).collect::<String>();
                return Err(format!("Tether 打开失败（退出码 {}）{}", st.code().unwrap_or(-1), if msg.is_empty() { String::new() } else { format!("：{msg}") }));
            }
            // 首个实例会一直运行（它就是 Tether 本身）：超过 5 秒仍在运行视为已启动
            Ok(None) if start.elapsed() < Duration::from_secs(5) => std::thread::sleep(Duration::from_millis(50)),
            _ => return Ok(()),
        }
    }
}

/// 新会话 id：UUID v4（随机源为 std 的 RandomState + 时间，无需额外依赖）
pub fn new_uuid() -> String {
    use std::hash::{BuildHasher, Hasher};
    let mut b = [0u8; 16];
    for (i, chunk) in b.chunks_mut(8).enumerate() {
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_u128(SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0));
        h.write_usize(i);
        chunk.copy_from_slice(&h.finish().to_le_bytes());
    }
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let x: String = b.iter().map(|v| format!("{v:02x}")).collect();
    format!("{}-{}-{}-{}-{}", &x[0..8], &x[8..12], &x[12..16], &x[16..20], &x[20..32])
}

// ---------------------------------------------------------------- Commands

pub(crate) fn root() -> Result<PathBuf, String> {
    default_root().ok_or_else(|| "找不到 Claude 配置目录".into())
}

#[tauri::command]
pub async fn claude_status() -> Result<Status, String> {
    tauri::async_runtime::spawn_blocking(|| {
        let env = detect(&real_probe());
        let claude_version = env
            .claude
            .as_ref()
            .and_then(|c| run_quiet(c, &["--version"], Duration::from_secs(8)))
            .and_then(|o| o.split_whitespace().next().map(String::from));
        let tv = env.tether.as_ref().map(|t| t.1.clone()).filter(|v| !v.is_empty());
        Status {
            claude_path: env.claude.as_ref().map(|p| p.to_string_lossy().to_string()),
            claude_version,
            tether_path: env.tether.as_ref().map(|t| t.0.to_string_lossy().to_string()),
            tether_supported: tv.as_deref().is_some_and(tether_supported),
            tether_version: tv,
            opener: opener_name(&env).map(String::from),
        }
    })
    .await
    .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn claude_list_sessions(dir: Option<String>) -> Result<Vec<SessionInfo>, String> {
    let root = root()?;
    tauri::async_runtime::spawn_blocking(move || scan(&root, dir.as_deref().filter(|d| !d.trim().is_empty())))
        .await
        .map_err(|e| e.to_string())
}

/// 关联 / 取消关联会话：`cwd` 为该会话的目录，只在任务还没有工作目录时填上（见 db::set_claude_link）
#[tauri::command]
pub fn claude_link_session(db: State<'_, Db>, id: i64, session_id: Option<String>, cwd: Option<String>) -> Result<Memo, String> {
    if let Some(s) = session_id.as_deref().filter(|s| !s.trim().is_empty()) {
        if !valid_id(s.trim()) {
            return Err("会话 id 不合法".into());
        }
    }
    db::set_claude_link(&*db.lock().map_err(|e| e.to_string())?, id, session_id.as_deref(), cwd.as_deref())
}

fn check_dir(dir: &str) -> Result<PathBuf, String> {
    let p = PathBuf::from(dir.trim());
    if dir.trim().is_empty() || !p.is_absolute() || !p.is_dir() {
        return Err(format!("目录不存在：{dir}"));
    }
    Ok(p)
}

/// 工作目录：空 → 清除（None）；否则须是已存在的绝对路径目录，去首尾空白
pub fn valid_work_dir(dir: Option<&str>) -> Result<Option<String>, String> {
    match dir.map(str::trim).filter(|s| !s.is_empty()) {
        None => Ok(None),
        Some(d) => check_dir(d).map(|_| Some(d.to_string())),
    }
}

/// 在资源管理器中打开目录（只用反斜杠，explorer 不认 /）
pub fn explorer_cmd(dir: &Path) -> Cmd {
    let d = dir.to_string_lossy().replace('/', "\\");
    Cmd { program: PathBuf::from("explorer.exe"), args: vec![d], cwd: dir.to_path_buf(), new_console: false, check_exit: false }
}

/// 单独设置 / 清除任务的工作目录（与会话无关，不改 updated_at）；目录须存在
#[tauri::command]
pub fn set_work_dir(db: State<'_, Db>, id: i64, dir: Option<String>) -> Result<Memo, String> {
    let dir = valid_work_dir(dir.as_deref())?;
    db::set_work_dir(&*db.lock().map_err(|e| e.to_string())?, id, dir.as_deref())
}

/// 其他条目用过的工作目录（工作目录下拉的候选之一）
#[tauri::command]
pub fn list_work_dirs(db: State<'_, Db>) -> Result<Vec<String>, String> {
    db::list_work_dirs(&*db.lock().map_err(|e| e.to_string())?)
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DirInfo {
    pub exists: bool,
    /// `git -C <dir> rev-parse --is-inside-work-tree` 为 true（3 秒超时；没装 git 视为否）
    pub git: bool,
}

pub fn dir_info(dir: &str) -> DirInfo {
    let Ok(p) = check_dir(dir) else { return DirInfo { exists: false, git: false } };
    let p = p.to_string_lossy().to_string();
    let out = run_quiet(Path::new("git"), &["-C", &p, "rev-parse", "--is-inside-work-tree"], Duration::from_secs(3));
    DirInfo { exists: true, git: out.is_some_and(|o| o.trim() == "true") }
}

#[tauri::command]
pub async fn work_dir_info(dir: String) -> Result<DirInfo, String> {
    tauri::async_runtime::spawn_blocking(move || dir_info(&dir)).await.map_err(|e| e.to_string())
}

/// 在资源管理器中打开任务的工作目录
#[tauri::command]
pub fn open_work_dir(db: State<'_, Db>, id: i64) -> Result<(), String> {
    let m = db::get_memo(&*db.lock().map_err(|e| e.to_string())?, id)?;
    let dir = m.work_dir.ok_or("该任务还没有工作目录")?;
    spawn(&explorer_cmd(&check_dir(&dir)?))
}

/// 打开已关联的会话：claude --resume <id>。工作目录取会话自己的 cwd（Claude 按目录找会话；任务的工作目录可能与之不同），
/// 会话记录里没有 cwd 时才退回任务目录
#[tauri::command]
pub async fn claude_open_session(db: State<'_, Db>, id: i64) -> Result<(), String> {
    let m = db::get_memo(&*db.lock().map_err(|e| e.to_string())?, id)?;
    let sid = m.claude_session_id.clone().ok_or("该任务还没有关联 Claude 会话")?;
    let work_dir = m.work_dir.clone().unwrap_or_default();
    let root = root()?;
    tauri::async_runtime::spawn_blocking(move || {
        let cwd = scan(&root, None).into_iter().find(|s| s.id == sid).map(|s| s.cwd);
        if cwd.is_none() && !session_exists(&root, &sid) {
            return Err(SESSION_GONE.to_string());
        }
        let dir = cwd.unwrap_or(work_dir);
        let cmd = build_launch(&detect(&real_probe()), &check_dir(&dir)?, &Launch::Resume { id: sid, name: m.title })?;
        spawn(&cmd)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// 新开会话：生成 UUID，先把会话 id 存到任务上（任务没有工作目录时顺带存 dir），再启动 claude --session-id <uuid> -n <标题> [<初始提示>]；
/// 启动失败则撤销会话 id（目录保留）。返回更新后的条目
#[tauri::command]
pub async fn claude_new_session(db: State<'_, Db>, id: i64, dir: String, prompt: String) -> Result<Memo, String> {
    let path = check_dir(&dir)?;
    let title = db::get_memo(&*db.lock().map_err(|e| e.to_string())?, id)?.title;
    let sid = new_uuid();
    let launch = Launch::New { id: sid.clone(), name: title, prompt };
    let cmd = tauri::async_runtime::spawn_blocking(move || build_launch(&detect(&real_probe()), &path, &launch))
        .await
        .map_err(|e| e.to_string())??;
    let dir = dir.trim().to_string();
    db::set_claude_link(&*db.lock().map_err(|e| e.to_string())?, id, Some(&sid), Some(&dir))?;
    if let Err(e) = spawn(&cmd) {
        db::set_claude_link(&*db.lock().map_err(|e| e.to_string())?, id, None, Some(&dir))?;
        return Err(e);
    }
    db::get_memo(&*db.lock().map_err(|e| e.to_string())?, id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("wm-claude-{name}-{}", new_uuid()));
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn write_session(root: &Path, proj: &str, id: &str, lines: &[String], age_secs: u64) -> PathBuf {
        let d = root.join(proj);
        fs::create_dir_all(&d).unwrap();
        let p = d.join(format!("{id}.jsonl"));
        fs::write(&p, lines.join("\n")).unwrap();
        let t = SystemTime::now() - Duration::from_secs(age_secs);
        fs::File::options().write(true).open(&p).unwrap().set_modified(t).unwrap();
        p
    }

    fn user(cwd: &str, sid: &str, text: Value) -> String {
        json!({"type":"user","cwd":cwd,"sessionId":sid,"timestamp":"2026-12-16T01:00:00Z","message":{"role":"user","content":text}}).to_string()
    }

    #[test]
    fn parse_title_rules_and_bad_lines() {
        let root = tmp("parse");
        // ai-title：最后一条胜出；坏行、未知类型被跳过
        let p = write_session(
            &root,
            "C--x",
            "11111111-1111-4111-8111-111111111111",
            &[
                "{not json".into(),
                json!({"type":"summary","summary":"x"}).to_string(),
                user(r"C:\代码\my app", "11111111-1111-4111-8111-111111111111", json!("第一句话")),
                json!({"type":"ai-title","aiTitle":"旧标题"}).to_string(),
                json!({"type":"last-prompt","lastPrompt":"最后的提示"}).to_string(),
                "".into(),
                json!({"type":"ai-title","aiTitle":"新标题"}).to_string(),
                "\u{0}\u{1}garbage".into(),
            ],
            0,
        );
        let s = parse_session(&p).unwrap();
        assert_eq!((s.title.as_str(), s.cwd.as_str(), s.id.as_str()), ("新标题", r"C:\代码\my app", "11111111-1111-4111-8111-111111111111"));

        // 无 ai-title → last-prompt
        let p = write_session(&root, "C--x", "22222222-2222-4222-8222-222222222222",
            &[user(r"C:\a", "22222222-2222-4222-8222-222222222222", json!("首句")), json!({"type":"last-prompt","lastPrompt":"  修复\n登录  "}).to_string()], 0);
        assert_eq!(parse_session(&p).unwrap().title, "修复 登录");

        // 只有用户消息 → 首条（跳过 meta、命令回显、tool_result），超长截断
        let long = "很".repeat(100);
        let p = write_session(&root, "C--x", "33333333-3333-4333-8333-333333333333", &[
            json!({"type":"user","isMeta":true,"cwd":r"C:\b","message":{"content":"meta"}}).to_string(),
            user(r"C:\b", "33333333-3333-4333-8333-333333333333", json!("<command-name>/clear</command-name>")),
            user(r"C:\b", "33333333-3333-4333-8333-333333333333", json!([{"type":"tool_result","content":"x"}])),
            user(r"C:\b", "33333333-3333-4333-8333-333333333333", json!([{"type":"text","text":long}])),
        ], 0);
        let s = parse_session(&p).unwrap();
        assert_eq!(s.title.chars().count(), TITLE_MAX + 1);
        assert!(s.title.ends_with('…'));

        // 大文件：ai-title 在开头、其后 ~1 MB 填充（跨多个读取块，块边界落在行中间）→ 仍取到最后一条 ai-title
        let mut lines = vec![user(r"C:\big", "77777777-7777-4777-8777-777777777777", json!("首句"))];
        lines.push(json!({"type":"ai-title","aiTitle":"大文件早期标题"}).to_string());
        lines.push(json!({"type":"ai-title","aiTitle":"大文件标题"}).to_string());
        for k in 0..3000 {
            lines.push(json!({"type":"assistant","message":{"content": format!("{k} 正文里提到 \"type\":\"ai-title\" 也不算 {}", "x".repeat(300))}}).to_string());
        }
        lines.push(json!({"type":"last-prompt","lastPrompt":"末尾提示"}).to_string());
        let p = write_session(&root, "C--x", "77777777-7777-4777-8777-777777777777", &lines, 0);
        assert!(fs::metadata(&p).unwrap().len() > 3 * TAIL_CHUNK);
        assert_eq!(parse_session(&p).unwrap().title, "大文件标题");

        // 没有任何标题来源
        let p = write_session(&root, "C--x", "44444444-4444-4444-8444-444444444444", &[json!({"type":"system","cwd":r"C:\c"}).to_string()], 0);
        assert_eq!(parse_session(&p).unwrap().title, "（无标题）");
        // 没有 cwd → 无法打开，不列出；sessionId 缺失时用文件名
        let p = write_session(&root, "C--x", "55555555-5555-4555-8555-555555555555", &[json!({"type":"ai-title","aiTitle":"t"}).to_string()], 0);
        assert!(parse_session(&p).is_none());
        let p = write_session(&root, "C--x", "66666666-6666-4666-8666-666666666666", &[json!({"type":"system","cwd":r"C:\c"}).to_string()], 0);
        assert_eq!(parse_session(&p).unwrap().id, "66666666-6666-4666-8666-666666666666");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn scan_orders_filters_and_uses_record_cwd() {
        let root = tmp("scan");
        let s = |id: &str, cwd: &str, title: &str| vec![user(cwd, id, json!("hi")), json!({"type":"ai-title","aiTitle":title}).to_string()];
        // 目录名故意与 cwd 不一致：cwd 只取记录本身
        write_session(&root, "garbage-dir-name", "aaaaaaaa-0000-4000-8000-000000000001", &s("aaaaaaaa-0000-4000-8000-000000000001", r"C:\work\proj A", "旧"), 3600);
        write_session(&root, "C--work-proj-A", "aaaaaaaa-0000-4000-8000-000000000002", &s("aaaaaaaa-0000-4000-8000-000000000002", r"c:/work/proj A/", "新"), 10);
        write_session(&root, "C--work-proj-A", "aaaaaaaa-0000-4000-8000-000000000003", &s("aaaaaaaa-0000-4000-8000-000000000003", r"C:\work\proj A\sub", "子目录"), 600);
        write_session(&root, "C--work-proj-AB", "aaaaaaaa-0000-4000-8000-000000000004", &s("aaaaaaaa-0000-4000-8000-000000000004", r"C:\work\proj AB", "相似前缀"), 60);
        fs::write(root.join("C--work-proj-A").join("notes.txt"), "x").unwrap();
        let all = scan(&root, None);
        assert_eq!(all.iter().map(|x| x.title.as_str()).collect::<Vec<_>>(), ["新", "相似前缀", "子目录", "旧"]);
        let f = scan(&root, Some(r"C:\Work\proj A"));
        assert_eq!(f.iter().map(|x| x.title.as_str()).collect::<Vec<_>>(), ["新", "子目录", "旧"]);
        assert!(session_exists(&root, "aaaaaaaa-0000-4000-8000-000000000003"));
        assert!(!session_exists(&root, "aaaaaaaa-0000-4000-8000-00000000000f"));
        assert!(!session_exists(&root, "../x"));
        // 缓存：文件变化后重新解析
        write_session(&root, "C--work-proj-A", "aaaaaaaa-0000-4000-8000-000000000002",
            &[user(r"C:\work\proj A", "aaaaaaaa-0000-4000-8000-000000000002", json!("hi")), json!({"type":"ai-title","aiTitle":"改过的标题"}).to_string()], 5);
        assert_eq!(scan(&root, None)[0].title, "改过的标题");
        assert!(scan(&root.join("missing"), None).is_empty());
        fs::remove_dir_all(root).unwrap();
    }

    /// 真实会话目录的冒烟测试（只打印数量与耗时，不打印任何内容）：WORKMEMO_SCAN_REAL=1 cargo test scan_real -- --nocapture
    #[test]
    fn scan_real_smoke() {
        if std::env::var("WORKMEMO_SCAN_REAL").is_err() {
            return;
        }
        let root = default_root().unwrap();
        let t = std::time::Instant::now();
        let n = scan(&root, None);
        let first = t.elapsed();
        let t = std::time::Instant::now();
        assert_eq!(scan(&root, None).len(), n.len());
        let dirs: std::collections::HashSet<_> = n.iter().map(|s| norm_dir(&s.cwd)).collect();
        println!("sessions {} (dirs {}), first scan {:?}, cached {:?}, untitled {}", n.len(), dirs.len(), first, t.elapsed(), n.iter().filter(|s| s.title == "（无标题）").count());
    }

    #[test]
    fn root_prefers_config_dir() {
        assert_eq!(projects_root(Some(r"D:\cc".into()), Some(r"C:\Users\me".into())), Some(PathBuf::from(r"D:\cc\projects")));
        assert_eq!(projects_root(Some("".into()), Some(r"C:\Users\me".into())), Some(PathBuf::from(r"C:\Users\me\.claude\projects")));
        assert_eq!(projects_root(None, None), None);
    }

    fn touch(p: &Path) -> PathBuf {
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, "").unwrap();
        p.to_path_buf()
    }

    #[test]
    fn detection_with_injected_paths_and_versions() {
        let d = tmp("detect");
        let home = d.join("home");
        let lad = d.join("lad");
        let bin = d.join("bin");
        fs::create_dir_all(&bin).unwrap();
        // 什么都没装
        let p = Probe { home: Some(home.clone()), local_app_data: Some(lad.clone()), path_dirs: vec![bin.clone()], tether_reg: None };
        assert_eq!(detect(&p), Env::default());
        assert_eq!(opener_name(&detect(&p)), None);
        // PATH 上的 claude；~/.local/bin 优先
        let on_path = touch(&bin.join("claude.exe"));
        assert_eq!(detect(&p).claude, Some(on_path));
        let local = touch(&home.join(".local").join("bin").join("claude.exe"));
        assert_eq!(detect(&p).claude, Some(local));
        assert_eq!(opener_name(&detect(&p)), Some("console"));
        touch(&bin.join("powershell.exe"));
        assert_eq!(opener_name(&detect(&p)), Some("powershell"));
        touch(&bin.join("pwsh.exe"));
        assert_eq!(opener_name(&detect(&p)), Some("pwsh"));
        touch(&bin.join("wt.exe"));
        assert_eq!(opener_name(&detect(&p)), Some("wt"));
        // Tether：注册表路径带引号；0.8.1 不支持 → 仍用 wt
        let inst = d.join("Tether 安装");
        let texe = touch(&inst.join("tether.exe"));
        let mut p2 = Probe { tether_reg: Some((format!("\"{}\"", inst.display()), "0.8.1".into())), ..p.clone() };
        assert_eq!(detect(&p2).tether, Some((texe.clone(), "0.8.1".into())));
        assert_eq!(opener_name(&detect(&p2)), Some("wt"));
        p2.tether_reg = Some((inst.display().to_string(), "0.9.0".into()));
        assert_eq!(opener_name(&detect(&p2)), Some("tether"));
        // 注册表没有 → %LOCALAPPDATA%\tether\tether.exe（版本未知 = 不支持）
        let fallback = touch(&lad.join("tether").join("tether.exe"));
        assert_eq!(detect(&p).tether, Some((fallback, String::new())));
        assert_eq!(opener_name(&detect(&p)), Some("wt"));
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn versions_and_registry_parsing() {
        assert!(!tether_supported("0.8.1"));
        assert!(tether_supported("0.8.2"));
        assert!(tether_supported("0.9.0"));
        assert!(tether_supported("v0.10.2"));
        assert!(tether_supported("1.0"));
        assert!(tether_supported("0.9.0-beta.1"));
        assert!(!tether_supported(""));
        assert!(!tether_supported("abc"));
        let out = "\r\nHKEY_CURRENT_USER\\Software\\...\\tether\r\n    DisplayName    REG_SZ    tether\r\n    DisplayVersion    REG_SZ    0.8.1\r\n    InstallLocation    REG_SZ    \"C:\\Users\\me\\AppData\\Local\\tether\"\r\n";
        assert_eq!(reg_value(out, "DisplayVersion").as_deref(), Some("0.8.1"));
        assert_eq!(reg_value(out, "InstallLocation").as_deref(), Some("\"C:\\Users\\me\\AppData\\Local\\tether\""));
        assert_eq!(reg_value(out, "Missing"), None);
    }

    fn env_all(tether_ver: &str) -> Env {
        Env {
            claude: Some(PathBuf::from(r"C:\Users\me\.local\bin\claude.exe")),
            tether: Some((PathBuf::from(r"C:\Users\me\AppData\Local\tether\tether.exe"), tether_ver.into())),
            wt: Some(PathBuf::from(r"C:\WindowsApps\wt.exe")),
            pwsh: Some(PathBuf::from(r"C:\pwsh\pwsh.exe")),
            powershell: Some(PathBuf::from(r"C:\Windows\powershell.exe")),
        }
    }

    const DIR: &str = r"C:\代码\my app";
    const SID: &str = "0f1e2d3c-4b5a-4978-8a6b-5c4d3e2f1a0b";

    fn new_launch(prompt: &str) -> Launch {
        Launch::New { id: SID.into(), name: "修复 登录; 页面".into(), prompt: prompt.into() }
    }

    #[test]
    fn launch_tether_new_and_resume() {
        let env = env_all("0.9.0");
        let c = build_launch(&env, Path::new(DIR), &Launch::Resume { id: SID.into(), name: "任务 A".into() }).unwrap();
        assert_eq!(c.program, PathBuf::from(r"C:\Users\me\AppData\Local\tether\tether.exe"));
        assert_eq!(c.args, ["--new", "--cwd", DIR, "--name", "任务 A", "--resume", SID]);
        assert_eq!((c.cwd.as_path(), c.new_console), (Path::new(DIR), false));
        assert!(c.check_exit);
        // `--` 之后不能有 "：成对换成中文引号；--name 在 `--` 之前，原样
        let l = Launch::New { id: SID.into(), name: "改 \"标题\"".into(), prompt: "说明 \"引号\"\n第二行 \"未闭合".into() };
        let c = build_launch(&env, Path::new(DIR), &l).unwrap();
        assert_eq!(
            c.args,
            ["--new", "--cwd", DIR, "--name", "改 \"标题\"", "--", r"C:\Users\me\.local\bin\claude.exe", "--session-id", SID, "-n", "改 “标题”", "说明 “引号”\n第二行 “未闭合"]
        );
        assert!(c.args.iter().skip_while(|a| *a != "--").all(|a| !a.contains('"')));
        assert!(c.check_exit);
        // 空提示不传位置参数
        let c = build_launch(&env, Path::new(DIR), &new_launch("  ")).unwrap();
        assert_eq!(c.args.last().unwrap(), "修复 登录; 页面");
    }

    #[test]
    fn launch_falls_back_to_wt_when_tether_old() {
        for v in ["0.8.1", ""] {
            let c = build_launch(&env_all(v), Path::new(DIR), &new_launch("a;b")).unwrap();
            assert_eq!(c.program, PathBuf::from(r"C:\WindowsApps\wt.exe"));
            assert_eq!(c.args, ["-d", DIR, r"C:\Users\me\.local\bin\claude.exe", "--session-id", SID, "-n", r"修复 登录\; 页面", r"a\;b"]);
            assert!(!c.new_console);
        }
        let c = build_launch(&Env { tether: None, ..env_all("") }, Path::new(DIR), &Launch::Resume { id: SID.into(), name: "x".into() }).unwrap();
        assert_eq!(c.args, ["-d", DIR, r"C:\Users\me\.local\bin\claude.exe", "--resume", SID]);
    }

    fn decode_ps(b64: &str) -> String {
        const T: &str = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut bits = Vec::new();
        for c in b64.trim_end_matches('=').chars() {
            let v = T.find(c).unwrap();
            for i in (0..6).rev() {
                bits.push((v >> i) & 1);
            }
        }
        let bytes: Vec<u8> = bits.chunks(8).filter(|c| c.len() == 8).map(|c| c.iter().fold(0u8, |a, b| a << 1 | *b as u8)).collect();
        String::from_utf16(&bytes.chunks(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect::<Vec<_>>()).unwrap()
    }

    #[test]
    fn launch_pwsh_powershell_and_console() {
        let env = Env { tether: None, wt: None, ..env_all("") };
        let c = build_launch(&env, Path::new(DIR), &new_launch("别 'rm' ‘x’; $(evil) `n")).unwrap();
        assert_eq!(c.program, PathBuf::from(r"C:\pwsh\pwsh.exe"));
        assert_eq!(&c.args[..3], ["-NoLogo", "-NoExit", "-EncodedCommand"]);
        assert!(c.new_console);
        assert_eq!(
            decode_ps(&c.args[3]),
            format!("& 'C:\\Users\\me\\.local\\bin\\claude.exe' '--session-id' '{SID}' '-n' '修复 登录; 页面' '别 ''rm'' ‘‘x’’; $(evil) `n'")
        );
        let c = build_launch(&Env { pwsh: None, ..env.clone() }, Path::new(DIR), &Launch::Resume { id: SID.into(), name: "x".into() }).unwrap();
        assert_eq!(c.program, PathBuf::from(r"C:\Windows\powershell.exe"));
        assert_eq!(decode_ps(&c.args[3]), format!("& 'C:\\Users\\me\\.local\\bin\\claude.exe' '--resume' '{SID}'"));
        // 什么终端都没有：直接在新控制台运行 claude.exe
        let bare = Env { claude: env.claude.clone(), ..Env::default() };
        let c = build_launch(&bare, Path::new(DIR), &new_launch("提示")).unwrap();
        assert_eq!(c.program, PathBuf::from(r"C:\Users\me\.local\bin\claude.exe"));
        assert_eq!(c.args, ["--session-id", SID, "-n", "修复 登录; 页面", "提示"]);
        assert!(c.new_console);
        assert_eq!(c.cwd, PathBuf::from(DIR));
        // 没装 Claude
        assert!(build_launch(&Env::default(), Path::new(DIR), &new_launch("")).is_err());
    }

    #[test]
    fn tether_sanitizes_double_quotes_only() {
        assert_eq!(tether_safe(r#"a "b" c "d"#), "a “b” c “d");
        assert_eq!(tether_safe("无引号 'x' ‘y’"), "无引号 'x' ‘y’");
        // wt / PowerShell 回退保留原文
        let l = Launch::New { id: SID.into(), name: "t".into(), prompt: "say \"hi\"".into() };
        let c = build_launch(&env_all("0.8.1"), Path::new(DIR), &l).unwrap();
        assert_eq!(c.args.last().unwrap(), "say \"hi\"");
        assert!(!c.check_exit);
    }

    #[test]
    fn ps_encode_matches_reference() {
        // 与 [Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes('ab')) 一致
        assert_eq!(ps_encode("ab"), "YQBiAA==");
        assert_eq!(ps_encode("a"), "YQA=");
        assert_eq!(decode_ps(&ps_encode("中文 'x'")), "中文 'x'");
    }

    #[test]
    fn work_dir_validation_and_explorer_cmd() {
        let d = tmp("wd");
        let ds = d.to_string_lossy().to_string();
        assert_eq!(valid_work_dir(None), Ok(None));
        assert_eq!(valid_work_dir(Some("   ")), Ok(None));
        assert_eq!(valid_work_dir(Some(&format!("  {ds} "))), Ok(Some(ds.clone())));
        assert!(valid_work_dir(Some(&d.join("不存在").to_string_lossy())).is_err());
        let f = touch(&d.join("a.txt"));
        assert!(valid_work_dir(Some(&f.to_string_lossy())).is_err(), "文件不是目录");
        assert!(valid_work_dir(Some(".")).is_err(), "相对路径");
        // 不存在的目录：exists=false 且不跑 git
        assert_eq!(dir_info(&d.join("不存在").to_string_lossy()), DirInfo { exists: false, git: false });
        let c = explorer_cmd(Path::new(r"C:/代码/my app"));
        assert_eq!((c.program, c.args, c.new_console, c.check_exit), (PathBuf::from("explorer.exe"), vec![r"C:\代码\my app".to_string()], false, false));
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn dir_info_detects_git_repo() {
        if std::process::Command::new("git").arg("--version").output().is_err() {
            return;
        }
        let d = tmp("wdgit");
        assert_eq!(dir_info(&d.to_string_lossy()), DirInfo { exists: true, git: false });
        assert!(std::process::Command::new("git").arg("-C").arg(&d).args(["init", "-q"]).status().unwrap().success());
        assert_eq!(dir_info(&d.to_string_lossy()), DirInfo { exists: true, git: true });
        let sub = d.join("子目录");
        fs::create_dir_all(&sub).unwrap();
        assert!(dir_info(&sub.to_string_lossy()).git, "仓库子目录也算");
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn uuid_shape_and_ids() {
        let a = new_uuid();
        assert_eq!(a.len(), 36);
        assert_eq!(&a[14..15], "4");
        assert!(valid_id(&a));
        assert_ne!(a, new_uuid());
        assert!(!valid_id("--resume"));
        assert!(!valid_id(""));
        assert!(!valid_id("-0f1e"));
    }
}
