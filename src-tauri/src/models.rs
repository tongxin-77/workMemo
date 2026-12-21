//! 会议转写模型：下载（GitHub k2-fsa/sherpa-onnx Releases）与手动导入，存到 <app_data_dir>/models/<id>/。
//! 每个模型一个目录（压缩包解压后的内容原样保留，导入只复制必需文件）；校验通过后写 `.done`，有 `.done` 且文件都在才算就绪。音频与模型都只在本机。

use std::fs;
use std::io::{BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager};

#[derive(Clone, Copy, PartialEq)]
pub enum Kind {
    /// 单个 .onnx 文件
    File,
    /// tar.bz2，解压后通常外层套一层目录
    TarBz2,
}

pub struct Model {
    pub id: &'static str,
    pub name: &'static str,
    pub url: &'static str,
    pub kind: Kind,
    /// 模型目录下必须存在的文件
    pub files: &'static [&'static str],
}

pub const MODELS: [Model; 4] = [
    Model {
        id: "sense-voice",
        name: "语音识别（SenseVoice）",
        url: "https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models/sherpa-onnx-sense-voice-zh-en-ja-ko-yue-int8-2025-09-09.tar.bz2",
        kind: Kind::TarBz2,
        files: &["model.int8.onnx", "tokens.txt"],
    },
    Model {
        id: "silero-vad",
        name: "语音检测（Silero VAD）",
        url: "https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models/silero_vad.onnx",
        kind: Kind::File,
        files: &["silero_vad.onnx"],
    },
    Model {
        id: "segmentation",
        name: "说话人分段（pyannote）",
        url: "https://github.com/k2-fsa/sherpa-onnx/releases/download/speaker-segmentation-models/sherpa-onnx-pyannote-segmentation-3-0.tar.bz2",
        kind: Kind::TarBz2,
        files: &["model.onnx"],
    },
    Model {
        id: "speaker-embedding",
        name: "说话人特征（3D-Speaker）",
        url: "https://github.com/k2-fsa/sherpa-onnx/releases/download/speaker-recongition-models/3dspeaker_speech_campplus_sv_zh_en_16k-common_advanced.onnx",
        kind: Kind::File,
        files: &["3dspeaker_speech_campplus_sv_zh_en_16k-common_advanced.onnx"],
    },
];

impl Model {
    /// 压缩包解压后的目录名（官方结构），手动导入时据此识别 tar 类模型的目录
    fn stem(&self) -> &'static str {
        let name = self.url.rsplit('/').next().unwrap_or(self.url);
        name.strip_suffix(".tar.bz2").unwrap_or(name)
    }
}

/// GUI：app_data_dir/models
pub fn root_of_app(app: &AppHandle) -> Result<PathBuf, String> {
    Ok(app.path().app_data_dir().map_err(|e| e.to_string())?.join("models"))
}

pub fn is_ready(root: &Path, m: &Model) -> bool {
    let dir = root.join(m.id);
    dir.join(".done").is_file() && m.files.iter().all(|f| dir.join(f).is_file())
}

#[derive(Serialize)]
pub struct ModelState {
    pub id: String,
    pub name: String,
    pub ready: bool,
}

#[derive(Serialize)]
pub struct ModelStatus {
    pub dir: String,
    pub models: Vec<ModelState>,
}

pub fn status(root: &Path) -> ModelStatus {
    ModelStatus {
        dir: root.to_string_lossy().into_owned(),
        models: MODELS.iter().map(|m| ModelState { id: m.id.into(), name: m.name.into(), ready: is_ready(root, m) }).collect(),
    }
}

/// 后续转写步骤使用的模型文件绝对路径
#[allow(dead_code)]
pub struct ModelPaths {
    pub asr_model: PathBuf,
    pub asr_tokens: PathBuf,
    pub vad: PathBuf,
    pub segmentation: PathBuf,
    pub embedding: PathBuf,
}

#[allow(dead_code)]
pub fn model_paths(root: &Path) -> Result<ModelPaths, String> {
    if let Some(m) = MODELS.iter().find(|m| !is_ready(root, m)) {
        return Err(format!("{}模型未就绪，请先在设置中下载或导入", m.name));
    }
    let p = |i: usize, f: usize| root.join(MODELS[i].id).join(MODELS[i].files[f]);
    Ok(ModelPaths { asr_model: p(0, 0), asr_tokens: p(0, 1), vad: p(1, 0), segmentation: p(2, 0), embedding: p(3, 0) })
}

fn io_err(e: std::io::Error) -> String {
    format!("文件操作失败：{e}")
}

fn net_err(e: reqwest::Error) -> String {
    format!("网络错误：{e}（请确认能访问 GitHub，或已开启系统代理）")
}

fn write_done(dir: &Path) -> Result<(), String> {
    fs::write(dir.join(".done"), b"").map_err(io_err)
}

/// 删除下载、解压留下的半成品（模型目录本身也删：没有 `.done` 就不可用）
fn cleanup(root: &Path, m: &Model) {
    let _ = fs::remove_file(root.join(format!("{}.part", m.id)));
    let _ = fs::remove_dir_all(root.join(format!("{}.unpack", m.id)));
    let _ = fs::remove_dir_all(root.join(m.id));
}

/// 解压 tar.bz2 到 work：只接受普通文件和目录条目，`unpack_in` 会跳过带 `..` 或绝对路径的条目
fn unpack(archive: &Path, work: &Path) -> Result<(), String> {
    let file = fs::File::open(archive).map_err(io_err)?;
    let mut ar = tar::Archive::new(bzip2::read::MultiBzDecoder::new(BufReader::new(file)));
    let bad = |e: std::io::Error| format!("解压失败：{e}");
    for entry in ar.entries().map_err(bad)? {
        let mut entry = entry.map_err(bad)?;
        let t = entry.header().entry_type();
        if t.is_file() || t.is_dir() {
            entry.unpack_in(work).map_err(bad)?;
        }
    }
    Ok(())
}

/// 解压压缩包 → 校验必需文件 → 放到 <root>/<id>/ → 写 `.done`
pub fn install_archive(root: &Path, m: &Model, archive: &Path) -> Result<(), String> {
    let work = root.join(format!("{}.unpack", m.id));
    let dest = root.join(m.id);
    let _ = fs::remove_dir_all(&work);
    fs::create_dir_all(&work).map_err(io_err)?;
    unpack(archive, &work)?;
    // 外层只有一个目录时，模型文件在它里面
    let children: Vec<PathBuf> = fs::read_dir(&work).map_err(io_err)?.filter_map(|e| e.ok().map(|e| e.path())).collect();
    let top = match children.as_slice() {
        [one] if one.is_dir() => one.clone(),
        _ => work.clone(),
    };
    if let Some(f) = m.files.iter().find(|f| !top.join(f).is_file()) {
        return Err(format!("压缩包中缺少 {f}"));
    }
    let _ = fs::remove_dir_all(&dest);
    fs::rename(&top, &dest).map_err(io_err)?;
    let _ = fs::remove_dir_all(&work);
    write_done(&dest)
}

fn install_file(root: &Path, m: &Model, part: &Path) -> Result<(), String> {
    let dest = root.join(m.id);
    let _ = fs::remove_dir_all(&dest);
    fs::create_dir_all(&dest).map_err(io_err)?;
    fs::rename(part, dest.join(m.files[0])).map_err(io_err)?;
    write_done(&dest)
}

/// 流式下载到 part；进度回调约每 200ms 一次（开始和结束各一次）
async fn fetch(client: &reqwest::Client, url: &str, part: &Path, on_progress: &mut impl FnMut(u64, u64)) -> Result<(), String> {
    let mut resp = client.get(url).send().await.map_err(net_err)?;
    if !resp.status().is_success() {
        return Err(format!("服务器返回 {}", resp.status()));
    }
    let total = resp.content_length().unwrap_or(0);
    let mut out = BufWriter::new(fs::File::create(part).map_err(io_err)?);
    let mut received = 0u64;
    let mut last = Instant::now();
    on_progress(0, total);
    while let Some(chunk) = resp.chunk().await.map_err(net_err)? {
        out.write_all(&chunk).map_err(io_err)?;
        received += chunk.len() as u64;
        if last.elapsed() >= Duration::from_millis(200) {
            on_progress(received, total);
            last = Instant::now();
        }
    }
    out.flush().map_err(io_err)?;
    on_progress(received, total);
    if total > 0 && received != total {
        return Err(format!("下载不完整（{received}/{total} 字节）"));
    }
    Ok(())
}

async fn download_one(client: &reqwest::Client, root: &Path, m: &Model, on_progress: &mut impl FnMut(&str, u64, u64)) -> Result<(), String> {
    let part = root.join(format!("{}.part", m.id));
    fetch(client, m.url, &part, &mut |r, t| on_progress(m.id, r, t)).await?;
    match m.kind {
        Kind::File => install_file(root, m, &part),
        Kind::TarBz2 => {
            let (root2, part2) = (root.to_path_buf(), part.clone());
            let id = m.id;
            // 解压 166MB 的 bz2 较耗 CPU，放到阻塞线程
            tauri::async_runtime::spawn_blocking(move || {
                let m = MODELS.iter().find(|m| m.id == id).expect("model");
                let r = install_archive(&root2, m, &part2);
                let _ = fs::remove_file(&part2);
                r
            })
            .await
            .map_err(|e| e.to_string())?
        }
    }
}

/// 依次下载所有未就绪的模型（已就绪的跳过）；失败时清理该模型的半成品并返回中文错误
pub async fn download_missing(root: &Path, mut on_progress: impl FnMut(&str, u64, u64) + Send) -> Result<(), String> {
    fs::create_dir_all(root).map_err(io_err)?;
    // 实测 GitHub 下载 HTTP/2 只有 HTTP/1.1 的约 1/4 速度，大文件下载固定用 HTTP/1.1
    let client = reqwest::Client::builder()
        .http1_only()
        .connect_timeout(Duration::from_secs(15))
        .read_timeout(Duration::from_secs(60))
        .build()
        .map_err(|e| e.to_string())?;
    for m in MODELS.iter().filter(|m| !is_ready(root, m)) {
        if let Err(e) = download_one(&client, root, m, &mut on_progress).await {
            cleanup(root, m);
            return Err(format!("下载{}失败：{e}", m.name));
        }
    }
    Ok(())
}

/// 从 src 目录（最多向下 4 层）找模型文件：单文件模型按文件名找；tar 类模型要求目录名是官方解压目录名或模型 id，
/// 且必需文件都在。复制到 <root>/<id>/ 后写 `.done`。返回导入的模型名称
pub fn import_from(root: &Path, src: &Path) -> Result<Vec<String>, String> {
    if !src.is_dir() {
        return Err("所选路径不是目录".into());
    }
    let mut dirs = vec![src.to_path_buf()];
    let mut level = vec![src.to_path_buf()];
    for _ in 0..4 {
        let next: Vec<PathBuf> = level
            .iter()
            .filter_map(|d| fs::read_dir(d).ok())
            .flatten()
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.is_dir())
            .collect();
        dirs.extend(next.iter().cloned());
        level = next;
    }
    let mut imported = Vec::new();
    for m in MODELS.iter().filter(|m| !is_ready(root, m)) {
        let found = dirs.iter().find(|d| {
            let name = d.file_name().and_then(|n| n.to_str()).unwrap_or("");
            (m.kind == Kind::File || name == m.stem() || name == m.id) && m.files.iter().all(|f| d.join(f).is_file())
        });
        let Some(from) = found else { continue };
        let dest = root.join(m.id);
        let same = matches!((from.canonicalize(), dest.canonicalize()), (Ok(a), Ok(b)) if a == b);
        if !same {
            let r = (|| {
                let _ = fs::remove_dir_all(&dest);
                fs::create_dir_all(&dest).map_err(io_err)?;
                for f in m.files {
                    fs::copy(from.join(f), dest.join(f)).map_err(io_err)?;
                }
                Ok::<_, String>(())
            })();
            if let Err(e) = r {
                cleanup(root, m);
                return Err(format!("导入{}失败：{e}", m.name));
            }
        }
        write_done(&dest)?;
        imported.push(m.name.to_string());
    }
    if imported.is_empty() && MODELS.iter().any(|m| !is_ready(root, m)) {
        return Err("所选目录中没有找到需要的模型文件".into());
    }
    Ok(imported)
}

/// 下载与导入互斥，避免同时写同一个模型目录
static BUSY: AtomicBool = AtomicBool::new(false);

struct BusyGuard;
impl BusyGuard {
    fn take() -> Result<BusyGuard, String> {
        if BUSY.swap(true, Ordering::SeqCst) {
            return Err("模型正在下载或导入，请稍候".into());
        }
        Ok(BusyGuard)
    }
}
impl Drop for BusyGuard {
    fn drop(&mut self) {
        BUSY.store(false, Ordering::SeqCst);
    }
}

#[derive(Clone, Serialize)]
struct Progress<'a> {
    id: &'a str,
    received: u64,
    total: u64,
}

#[tauri::command]
pub fn model_status(app: AppHandle) -> Result<ModelStatus, String> {
    Ok(status(&root_of_app(&app)?))
}

#[tauri::command]
pub async fn model_download(app: AppHandle) -> Result<ModelStatus, String> {
    let _busy = BusyGuard::take()?;
    let root = root_of_app(&app)?;
    download_missing(&root, |id, received, total| {
        let _ = app.emit("model://progress", Progress { id, received, total });
    })
    .await?;
    Ok(status(&root))
}

#[tauri::command]
pub async fn model_import(app: AppHandle, dir: String) -> Result<Vec<String>, String> {
    let _busy = BusyGuard::take()?;
    let root = root_of_app(&app)?;
    tauri::async_runtime::spawn_blocking(move || {
        fs::create_dir_all(&root).map_err(io_err)?;
        import_from(&root, Path::new(&dir))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp() -> PathBuf {
        let d = std::env::temp_dir().join(format!("wm-models-{}", crate::claude::new_uuid()));
        fs::create_dir_all(&d).unwrap();
        d
    }

    const TEST_MODEL: Model = Model { id: "t", name: "测试", url: "x/pkg.tar.bz2", kind: Kind::TarBz2, files: &["model.onnx", "tokens.txt"] };

    /// 构造 tar.bz2；name 以 "../" 开头时直接写入头部字节，绕过 tar::Builder 的路径检查
    fn make_archive(path: &Path, entries: &[(&str, &[u8])]) {
        let enc = bzip2::write::BzEncoder::new(fs::File::create(path).unwrap(), bzip2::Compression::fast());
        let mut b = tar::Builder::new(enc);
        for (name, data) in entries {
            let mut h = tar::Header::new_old();
            h.as_old_mut().name[..name.len()].copy_from_slice(name.as_bytes());
            h.set_size(data.len() as u64);
            h.set_mode(0o644);
            h.set_entry_type(tar::EntryType::Regular);
            h.set_cksum();
            b.append(&h, *data).unwrap();
        }
        b.into_inner().unwrap().finish().unwrap();
    }

    #[test]
    fn archive_with_top_dir_installs_and_marks_done() {
        let root = tmp();
        let ar = root.join("a.tar.bz2");
        make_archive(&ar, &[("pkg/model.onnx", b"m"), ("pkg/tokens.txt", b"t"), ("pkg/README.md", b"r")]);
        install_archive(&root, &TEST_MODEL, &ar).unwrap();
        assert!(is_ready(&root, &TEST_MODEL));
        assert_eq!(fs::read(root.join("t/model.onnx")).unwrap(), b"m");
        assert!(!root.join("t.unpack").exists());
        // 没有外层目录也可以
        let root2 = tmp();
        let ar2 = root2.join("b.tar.bz2");
        make_archive(&ar2, &[("model.onnx", b"m"), ("tokens.txt", b"t")]);
        install_archive(&root2, &TEST_MODEL, &ar2).unwrap();
        assert!(is_ready(&root2, &TEST_MODEL));
    }

    #[test]
    fn archive_missing_file_fails_without_done() {
        let root = tmp();
        let ar = root.join("a.tar.bz2");
        make_archive(&ar, &[("pkg/model.onnx", b"m")]);
        let e = install_archive(&root, &TEST_MODEL, &ar).unwrap_err();
        assert!(e.contains("tokens.txt"), "{e}");
        assert!(!is_ready(&root, &TEST_MODEL));
        assert!(!root.join("t/.done").exists());
    }

    #[test]
    fn archive_path_traversal_is_not_written_outside() {
        let base = tmp();
        let root = base.join("models");
        fs::create_dir_all(&root).unwrap();
        let ar = base.join("evil.tar.bz2");
        make_archive(&ar, &[("../../evil.txt", b"x"), ("../evil2.txt", b"x"), ("model.onnx", b"m"), ("tokens.txt", b"t")]);
        install_archive(&root, &TEST_MODEL, &ar).unwrap();
        assert!(!base.join("evil.txt").exists());
        assert!(!root.join("evil2.txt").exists());
        assert!(!base.join("evil2.txt").exists());
        assert!(is_ready(&root, &TEST_MODEL));
    }

    #[test]
    fn ready_requires_done_marker_and_files() {
        let root = tmp();
        let m = &MODELS[1];
        fs::create_dir_all(root.join(m.id)).unwrap();
        fs::write(root.join(m.id).join(m.files[0]), b"x").unwrap();
        assert!(!is_ready(&root, m));
        fs::write(root.join(m.id).join(".done"), b"").unwrap();
        assert!(is_ready(&root, m));
        fs::remove_file(root.join(m.id).join(m.files[0])).unwrap();
        assert!(!is_ready(&root, m));
        let s = status(&root);
        assert_eq!(s.models.len(), 4);
        assert!(s.models.iter().all(|m| !m.ready));
        assert!(model_paths(&root).is_err());
    }

    #[test]
    fn import_from_official_layout() {
        let src = tmp();
        let root = tmp().join("models");
        let put = |rel: &str| {
            let p = src.join(rel);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, b"x").unwrap();
        };
        put("sherpa-onnx-sense-voice-zh-en-ja-ko-yue-int8-2025-09-09/model.int8.onnx");
        put("sherpa-onnx-sense-voice-zh-en-ja-ko-yue-int8-2025-09-09/tokens.txt");
        // 名字是 model.onnx 但不在 pyannote 目录里，不应被当成分段模型
        put("other/model.onnx");
        put("silero_vad.onnx");
        put("sub/dir/sherpa-onnx-pyannote-segmentation-3-0/model.onnx");
        put("sub/3dspeaker_speech_campplus_sv_zh_en_16k-common_advanced.onnx");

        fs::create_dir_all(&root).unwrap();
        let got = import_from(&root, &src).unwrap();
        assert_eq!(got.len(), 4, "{got:?}");
        let p = model_paths(&root).unwrap();
        assert!(p.asr_model.is_file() && p.asr_tokens.is_file() && p.vad.is_file() && p.segmentation.is_file() && p.embedding.is_file());
        assert!(p.segmentation.starts_with(root.join("segmentation")));
        // 都已就绪，再导入什么也不做
        assert!(import_from(&root, &src).unwrap().is_empty());
        // 空目录：报错
        let root2 = tmp();
        assert!(import_from(&root2, &tmp()).is_err());
    }

    /// 真实下载：WM_MODELS_DL_DIR=<目录> cargo test models::tests::real_download -- --ignored --nocapture
    #[test]
    #[ignore]
    fn real_download() {
        let root = PathBuf::from(std::env::var("WM_MODELS_DL_DIR").expect("WM_MODELS_DL_DIR"));
        let mut last = String::new();
        tauri::async_runtime::block_on(download_missing(&root, |id, r, t| {
            let line = format!("{id} {}%", if t > 0 { r * 100 / t } else { 0 });
            if line != last {
                println!("{line} ({r}/{t})");
                last = line;
            }
        }))
        .unwrap();
        assert!(MODELS.iter().all(|m| is_ready(&root, m)));
        model_paths(&root).unwrap();
    }
}
