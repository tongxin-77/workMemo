//! 会议实时转写（sherpa-onnx，只用 CPU）：Silero VAD 切句 → SenseVoice 识别 → CAM++ 声纹在线聚类粗标说话人。
//! `Transcriber` 只吃 16k 单声道 PCM、结果经回调传出，不依赖 cpal / AppHandle，可离线测试；
//! `spawn` 把它放到独立工作线程，返回给录音线程用的下游钩子（recorder::Sink）。
//! sherpa-onnx 的封装类型都标了 Send + Sync，但引擎对象仍只在工作线程里创建和使用。

use std::sync::mpsc;
use std::thread::JoinHandle;

use sherpa_onnx::{
    OfflineRecognizer, OfflineRecognizerConfig, OfflineSenseVoiceModelConfig, SileroVadModelConfig, SpeakerEmbeddingExtractor,
    SpeakerEmbeddingExtractorConfig, SpeakerEmbeddingManager, VadModelConfig, VoiceActivityDetector,
};

use crate::models::ModelPaths;
use crate::recorder::{Sink, RATE};

/// 语音概率阈值
const VAD_THRESHOLD: f32 = 0.5;
/// 静音超过这么久算一句结束（秒）
const VAD_MIN_SILENCE: f32 = 0.3;
/// 短于这个的语音忽略（秒）
const VAD_MIN_SPEECH: f32 = 0.25;
/// 单句最长（秒），超过强制切开
const VAD_MAX_SPEECH: f32 = 15.0;
/// 句子不短于这个（毫秒）才提取声纹，更短的沿用上一个说话人
const MIN_EMBED_MS: i64 = 1000;
/// 与已有说话人的余弦相似度高于此值归为同一人，否则新建说话人
pub const SPEAKER_THRESHOLD: f32 = 0.6;
/// sherpa 推理线程数（见设计文档 19.4 的 RTF 测试）
pub const NUM_THREADS: i32 = 2;

/// 识别出的一句（时间相对录音开始）
#[derive(Debug, Clone)]
pub struct Utterance {
    pub start_ms: i64,
    pub end_ms: i64,
    pub text: String,
    pub speaker_idx: Option<i64>,
    /// 这一句新建了说话人 speaker_idx
    pub new_speaker: bool,
}

pub struct Transcriber {
    vad: VoiceActivityDetector,
    recognizer: OfflineRecognizer,
    extractor: SpeakerEmbeddingExtractor,
    manager: SpeakerEmbeddingManager,
    /// 每个说话人已归入的（单位化）声纹之和与条数，求累计平均
    centroids: Vec<(Vec<f32>, f32)>,
    last_speaker: Option<i64>,
    threshold: f32,
}

fn ms(samples: i64) -> i64 {
    samples * 1000 / RATE as i64
}

fn normalize(v: &mut [f32]) {
    let n = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    if n > 0.0 {
        v.iter_mut().for_each(|x| *x /= n);
    }
}

impl Transcriber {
    pub fn new(p: &ModelPaths, num_threads: i32, threshold: f32) -> Result<Self, String> {
        let s = |p: &std::path::Path| Some(p.to_string_lossy().into_owned());
        let vad_config = VadModelConfig {
            silero_vad: SileroVadModelConfig {
                model: s(&p.vad),
                threshold: VAD_THRESHOLD,
                min_silence_duration: VAD_MIN_SILENCE,
                min_speech_duration: VAD_MIN_SPEECH,
                window_size: 512,
                max_speech_duration: VAD_MAX_SPEECH,
            },
            sample_rate: RATE as i32,
            num_threads: 1,
            provider: Some("cpu".into()),
            ..Default::default()
        };
        let vad = VoiceActivityDetector::create(&vad_config, 30.0).ok_or("加载语音检测模型失败")?;

        let mut asr = OfflineRecognizerConfig::default();
        asr.model_config.sense_voice = OfflineSenseVoiceModelConfig { model: s(&p.asr_model), language: Some("auto".into()), use_itn: true };
        asr.model_config.tokens = s(&p.asr_tokens);
        asr.model_config.num_threads = num_threads;
        asr.model_config.provider = Some("cpu".into());
        let recognizer = OfflineRecognizer::create(&asr).ok_or("加载语音识别模型失败")?;

        let extractor = SpeakerEmbeddingExtractor::create(&SpeakerEmbeddingExtractorConfig {
            model: s(&p.embedding),
            num_threads,
            ..Default::default()
        })
        .ok_or("加载说话人特征模型失败")?;
        let manager = SpeakerEmbeddingManager::create(extractor.dim()).ok_or("创建说话人管理器失败")?;
        Ok(Self { vad, recognizer, extractor, manager, centroids: Vec::new(), last_speaker: None, threshold })
    }

    /// 喂一块 16k 单声道样本；切出完整的句子就识别并回调
    pub fn accept(&mut self, samples: &[f32], on: &mut dyn FnMut(Utterance)) {
        self.vad.accept_waveform(samples);
        self.drain(on);
    }

    /// 录音结束：把 VAD 里剩下的音频冲刷出来识别完
    pub fn flush(&mut self, on: &mut dyn FnMut(Utterance)) {
        self.vad.flush();
        self.drain(on);
    }

    fn drain(&mut self, on: &mut dyn FnMut(Utterance)) {
        while let Some(seg) = self.vad.front() {
            let start = seg.start();
            let utt = self.process(start, seg.samples());
            drop(seg);
            self.vad.pop();
            if let Some(u) = utt {
                on(u);
            }
        }
    }

    fn process(&mut self, start: i64, samples: &[f32]) -> Option<Utterance> {
        let stream = self.recognizer.create_stream();
        stream.accept_waveform(RATE as i32, samples);
        self.recognizer.decode(&stream);
        let text = stream.get_result()?.text.trim().to_string();
        if text.is_empty() {
            return None;
        }
        let (start_ms, end_ms) = (ms(start), ms(start + samples.len() as i64));
        let mut new_speaker = false;
        // 第一句即使很短也要定一个说话人
        if end_ms - start_ms >= MIN_EMBED_MS || self.last_speaker.is_none() {
            if let Some((idx, created)) = self.embed(samples).map(|e| self.assign(e)) {
                self.last_speaker = Some(idx);
                new_speaker = created;
            }
        }
        Some(Utterance { start_ms, end_ms, text, speaker_idx: self.last_speaker, new_speaker })
    }

    fn embed(&self, samples: &[f32]) -> Option<Vec<f32>> {
        let stream = self.extractor.create_stream()?;
        stream.accept_waveform(RATE as i32, samples);
        stream.input_finished();
        if !self.extractor.is_ready(&stream) {
            return None;
        }
        let mut e = self.extractor.compute(&stream)?;
        normalize(&mut e);
        Some(e)
    }

    /// 在线聚类：返回（说话人序号，是否新建）。归入已有说话人时用累计平均更新其声纹
    fn assign(&mut self, e: Vec<f32>) -> (i64, bool) {
        if let Some(idx) = self.manager.search(&e, self.threshold).and_then(|n| n.parse::<usize>().ok()) {
            let (sum, n) = &mut self.centroids[idx];
            sum.iter_mut().zip(&e).for_each(|(a, b)| *a += b);
            *n += 1.0;
            let mut c: Vec<f32> = sum.iter().map(|x| x / *n).collect();
            normalize(&mut c);
            let name = idx.to_string();
            self.manager.remove(&name);
            self.manager.add(&name, &c);
            (idx as i64, false)
        } else {
            let idx = self.centroids.len();
            self.manager.add(&idx.to_string(), &e);
            self.centroids.push((e, 1.0));
            (idx as i64, true)
        }
    }
}

/// 转写工作线程的下游钩子：Drop 时（录音线程结束、Pipeline 被丢弃）关闭通道并等工作线程冲刷完，
/// 所以录音的 stop 返回时转写也已结束
struct Feed {
    tx: Option<mpsc::Sender<Vec<f32>>>,
    handle: Option<JoinHandle<()>>,
}

impl Drop for Feed {
    fn drop(&mut self) {
        drop(self.tx.take());
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

/// 在工作线程里加载模型（失败返回中文错误），成功后返回交给 recorder 的下游钩子
pub fn spawn(paths: ModelPaths, mut on: Box<dyn FnMut(Utterance) + Send>) -> Result<Sink, String> {
    let (tx, rx) = mpsc::channel::<Vec<f32>>();
    let (ready_tx, ready_rx) = mpsc::sync_channel(1);
    let handle = std::thread::spawn(move || {
        let mut t = match Transcriber::new(&paths, NUM_THREADS, SPEAKER_THRESHOLD) {
            Ok(t) => t,
            Err(e) => {
                let _ = ready_tx.send(Err(e));
                return;
            }
        };
        let _ = ready_tx.send(Ok(()));
        for buf in rx {
            t.accept(&buf, &mut *on);
        }
        t.flush(&mut *on);
    });
    match ready_rx.recv() {
        Ok(Ok(())) => {}
        Ok(Err(e)) => return Err(e),
        Err(_) => return Err("转写线程异常退出".into()),
    }
    let feed = Feed { tx: Some(tx), handle: Some(handle) };
    Ok(Box::new(move |s: &[f32]| {
        if let Some(tx) = &feed.tx {
            let _ = tx.send(s.to_vec());
        }
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};
    use std::time::Instant;

    /// WM_SHERPA_MODELS_ROOT 指向 models.rs 目录结构的模型根目录（含 sense-voice/ silero-vad/ …）；未设置则跳过
    fn root() -> Option<PathBuf> {
        std::env::var("WM_SHERPA_MODELS_ROOT").ok().map(PathBuf::from)
    }

    fn read_16k(path: &Path) -> Vec<f32> {
        let w = sherpa_onnx::Wave::read(&path.to_string_lossy()).expect("read wave");
        assert_eq!(w.sample_rate(), RATE as i32);
        w.samples().to_vec()
    }

    /// 按 100ms 一块喂入，返回所有句子与处理耗时（秒）
    fn run(t: &mut Transcriber, samples: &[f32]) -> (Vec<Utterance>, f64) {
        let mut out = Vec::new();
        let t0 = Instant::now();
        for chunk in samples.chunks((RATE / 10) as usize) {
            t.accept(chunk, &mut |u| out.push(u));
        }
        t.flush(&mut |u| out.push(u));
        (out, t0.elapsed().as_secs_f64())
    }

    #[test]
    fn recognizes_sample_wavs_in_100ms_chunks() {
        let Some(root) = root() else { return };
        let paths = crate::models::model_paths(&root).unwrap();
        for name in ["zh.wav", "en.wav"] {
            // flush 只在录音结束时调用一次，每个文件用新的实例
            let mut t = Transcriber::new(&paths, NUM_THREADS, SPEAKER_THRESHOLD).unwrap();
            let (utts, _) = run(&mut t, &read_16k(&root.join("sense-voice/test_wavs").join(name)));
            for u in &utts {
                println!("[{name}] {}-{}ms 说话人{:?} {}", u.start_ms, u.end_ms, u.speaker_idx, u.text);
            }
            assert!(!utts.is_empty() && utts.iter().all(|u| !u.text.is_empty() && u.end_ms > u.start_ms), "{name}");
        }
    }

    /// 多人样例：WM_SPEAKER_WAV 指向 0-four-speakers-zh.wav；同时打印不同线程数下的 RTF
    #[test]
    fn online_speaker_clustering_on_four_speakers() {
        let (Some(root), Ok(wav)) = (root(), std::env::var("WM_SPEAKER_WAV")) else { return };
        let paths = crate::models::model_paths(&root).unwrap();
        let samples = read_16k(Path::new(&wav));
        let secs = samples.len() as f64 / RATE as f64;
        let thresholds: Vec<f32> = std::env::var("WM_SPEAKER_THRESHOLDS")
            .map(|s| s.split(',').filter_map(|x| x.trim().parse().ok()).collect())
            .unwrap_or_else(|_| vec![SPEAKER_THRESHOLD]);
        for &th in &thresholds {
            let mut t = Transcriber::new(&paths, NUM_THREADS, th).unwrap();
            let (utts, _) = run(&mut t, &samples);
            println!("== 阈值 {th}：{} 句，分出 {} 人", utts.len(), t.centroids.len());
            for u in &utts {
                println!("{:>6.2}-{:>6.2}s 说话人{} {}", u.start_ms as f64 / 1000.0, u.end_ms as f64 / 1000.0, u.speaker_idx.map_or(-1, |i| i + 1), u.text);
            }
            assert!(!utts.is_empty());
        }
        for threads in [1, 2, 4] {
            let mut t = Transcriber::new(&paths, threads, SPEAKER_THRESHOLD).unwrap();
            let (_, cost) = run(&mut t, &samples);
            let rtf = cost / secs;
            println!("num_threads={threads}：音频 {secs:.1}s 耗时 {cost:.2}s RTF {rtf:.3}，1 小时会议约 {:.1} 分钟", rtf * 60.0);
        }
    }
}
