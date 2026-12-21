//! 会议录音：cpal 打开默认输入设备（Windows 上为 WASAPI），回调里只把样本发进通道；
//! 录音线程负责混成单声道、重采样到 16kHz、追加写入 wav（16k / mono / 16-bit PCM）、约每 100ms 报一次电平，
//! 并把 16k 单声道样本交给可选的下游（第 4 步在这里接 VAD + 转写）。同一时间只允许一个录音。

use std::fs::File;
use std::io::{BufWriter, Seek, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SizedSample};

pub const RATE: u32 = 16_000;
/// 电平推送间隔：100ms 的 16k 样本数
const LEVEL_EVERY: usize = (RATE / 10) as usize;
/// 开头这么长都是 0 → 判定为麦克风被系统禁用
const SILENT_CHECK: u64 = 3 * RATE as u64;

pub enum Event {
    /// 最近约 100ms 的均方根电平（0..1）
    Level(f32),
    /// 开头约 3 秒样本全为 0（多为 Windows 隐私设置禁止桌面应用使用麦克风），每次录音最多一次
    Silent,
    /// 录音流出错（多为麦克风中途断开）或写盘出错：录音循环随后结束，调用方应走正常停止流程保存已录内容
    Lost(String),
}

pub type OnEvent = Box<dyn FnMut(Event) + Send>;
/// 下游钩子：收到 16k 单声道 f32 样本（第 4 步接 VAD / ASR）
pub type Sink = Box<dyn FnMut(&[f32]) + Send>;

/// 交错多声道 → 单声道（各声道取平均）
pub fn downmix(interleaved: &[f32], channels: usize) -> Vec<f32> {
    if channels <= 1 {
        return interleaved.to_vec();
    }
    interleaved.chunks_exact(channels).map(|f| f.iter().sum::<f32>() / channels as f32).collect()
}

/// 流式线性插值重采样（跨块保持状态）；语音转写用，不做抗混叠滤波
pub struct Resampler {
    step: f64,
    /// 下一个输出样本在“上一块末样本 + 本块”中的位置（0 = 上一块末样本）
    pos: f64,
    prev: f32,
}

impl Resampler {
    pub fn new(from: u32, to: u32) -> Self {
        Self { step: from as f64 / to as f64, pos: 1.0, prev: 0.0 }
    }

    pub fn process(&mut self, input: &[f32], out: &mut Vec<f32>) {
        let n = input.len();
        if n == 0 {
            return;
        }
        let prev = self.prev;
        let at = |i: usize| if i == 0 { prev } else { input[i - 1] };
        while self.pos <= n as f64 {
            let i = self.pos.floor() as usize;
            let frac = (self.pos - i as f64) as f32;
            let a = at(i);
            out.push(if i >= n { a } else { a + (at(i + 1) - a) * frac });
            self.pos += self.step;
        }
        self.pos -= n as f64;
        self.prev = input[n - 1];
    }
}

/// 录音线程的处理部分（不依赖设备，便于测试）；W 为写入层（测试可注入会失败的 writer）
pub struct Pipeline<W: Write + Seek = BufWriter<File>> {
    channels: usize,
    resampler: Resampler,
    writer: hound::WavWriter<W>,
    samples: u64,
    level_sum: f64,
    level_n: usize,
    heard: bool,
    silent_reported: bool,
    on_event: OnEvent,
    sink: Option<Sink>,
    buf: Vec<f32>,
}

pub fn wav_spec() -> hound::WavSpec {
    hound::WavSpec { channels: 1, sample_rate: RATE, bits_per_sample: 16, sample_format: hound::SampleFormat::Int }
}

impl Pipeline {
    pub fn create(path: &Path, rate: u32, channels: usize, on_event: OnEvent, sink: Option<Sink>) -> Result<Self, String> {
        let writer = hound::WavWriter::create(path, wav_spec()).map_err(|e| format!("创建录音文件失败：{e}"))?;
        Ok(Pipeline::new(writer, rate, channels, on_event, sink))
    }
}

impl<W: Write + Seek> Pipeline<W> {
    pub fn new(writer: hound::WavWriter<W>, rate: u32, channels: usize, on_event: OnEvent, sink: Option<Sink>) -> Self {
        Self {
            channels,
            resampler: Resampler::new(rate, RATE),
            writer,
            samples: 0,
            level_sum: 0.0,
            level_n: 0,
            heard: false,
            silent_reported: false,
            on_event,
            sink,
            buf: Vec::new(),
        }
    }

    /// 一块交错样本（设备采样率）
    pub fn push(&mut self, interleaved: &[f32]) -> Result<(), String> {
        let mono = downmix(interleaved, self.channels);
        self.heard |= mono.iter().any(|&s| s != 0.0);
        self.buf.clear();
        self.resampler.process(&mono, &mut self.buf);
        for &s in &self.buf {
            let v = (s.clamp(-1.0, 1.0) * i16::MAX as f32) as i16;
            self.writer.write_sample(v).map_err(|e| format!("写入录音文件失败：{e}"))?;
            self.samples += 1;
            self.level_sum += (s as f64) * (s as f64);
            self.level_n += 1;
            if self.level_n == LEVEL_EVERY {
                (self.on_event)(Event::Level((self.level_sum / LEVEL_EVERY as f64).sqrt() as f32));
                self.level_sum = 0.0;
                self.level_n = 0;
            }
        }
        if !self.heard && !self.silent_reported && self.samples >= SILENT_CHECK {
            self.silent_reported = true;
            (self.on_event)(Event::Silent);
        }
        if let Some(sink) = self.sink.as_mut() {
            sink(&self.buf);
        }
        Ok(())
    }

    /// 写好 wav 头，返回 16k 样本数
    pub fn finish(self) -> Result<u64, String> {
        self.writer.finalize().map_err(|e| format!("保存录音文件失败：{e}"))?;
        Ok(self.samples)
    }
}

fn device_error(e: cpal::Error) -> String {
    use cpal::ErrorKind::*;
    match e.kind() {
        PermissionDenied => "麦克风被系统禁止访问：请在 Windows 设置 → 隐私和安全性 → 麦克风 中允许桌面应用访问麦克风".into(),
        DeviceBusy => "麦克风正被其他程序独占，请关闭后重试".into(),
        DeviceNotAvailable => "麦克风不可用（可能已断开），请检查设备后重试".into(),
        _ => format!("打开麦克风失败：{e}"),
    }
}

/// 流错误中可以忽略的：默认设备切换后已自动跟随、实时优先级被拒、偶发欠载/溢出
fn fatal(e: &cpal::Error) -> bool {
    use cpal::ErrorKind::*;
    !matches!(e.kind(), DeviceChanged | RealtimeDenied | Xrun)
}

fn build<T>(device: &cpal::Device, config: cpal::StreamConfig, tx: mpsc::Sender<Vec<f32>>, lost: Arc<Mutex<Option<String>>>) -> Result<cpal::Stream, cpal::Error>
where
    T: SizedSample,
    f32: FromSample<T>,
{
    device.build_input_stream(
        config,
        // 回调里只转换格式并发送，不做其他事
        move |data: &[T], _: &cpal::InputCallbackInfo| {
            let _ = tx.send(data.iter().map(|s| s.to_sample::<f32>()).collect());
        },
        move |e| {
            eprintln!("录音流错误：{e}");
            if fatal(&e) {
                if let Ok(mut l) = lost.lock() {
                    l.get_or_insert_with(|| device_error(e));
                }
            }
        },
        None,
    )
}

/// 打开默认输入设备并开始录音；ready 收到 Ok 后进入循环，直到 stop 置位
fn run(path: PathBuf, stop: Arc<AtomicBool>, ready: mpsc::SyncSender<Result<(), String>>, on_event: OnEvent, sink: Option<Sink>) -> Result<u64, String> {
    let (tx, rx) = mpsc::channel::<Vec<f32>>();
    let lost = Arc::new(Mutex::new(None::<String>));
    let opened = (|| {
        let device = cpal::default_host()
            .default_input_device()
            .ok_or("未找到麦克风：请连接麦克风，或在 Windows 声音设置中启用录音设备")?;
        let supported = device.default_input_config().map_err(device_error)?;
        let (rate, channels) = (supported.sample_rate(), supported.channels() as usize);
        let config = supported.config();
        let stream = match supported.sample_format() {
            cpal::SampleFormat::F32 => build::<f32>(&device, config, tx, lost.clone()),
            cpal::SampleFormat::I16 => build::<i16>(&device, config, tx, lost.clone()),
            cpal::SampleFormat::I32 => build::<i32>(&device, config, tx, lost.clone()),
            cpal::SampleFormat::U16 => build::<u16>(&device, config, tx, lost.clone()),
            f => return Err(format!("不支持的麦克风采样格式：{f}")),
        }
        .map_err(device_error)?;
        let pipeline = Pipeline::create(&path, rate, channels, on_event, sink)?;
        stream.play().map_err(device_error)?;
        Ok::<_, String>((stream, pipeline))
    })();
    let (stream, mut pipeline) = match opened {
        Ok(v) => v,
        Err(e) => {
            let _ = std::fs::remove_file(&path);
            let _ = ready.send(Err(e.clone()));
            return Err(e);
        }
    };
    let _ = ready.send(Ok(()));
    pump(&mut pipeline, &rx, &stop, &lost, stream);
    save(pipeline, &path)
}

/// 写好 wav 头，返回 16k 样本数；写头失败时按文件实际大小修复 wav 头，尽量保留已写入的内容
fn save<W: Write + Seek>(pipeline: Pipeline<W>, path: &Path) -> Result<u64, String> {
    pipeline.finish().or_else(|e| crate::meeting::repair_wav(path).map(|bytes| bytes / 2).map_err(|_| e))
}

/// 录音循环：把通道里的样本交给 pipeline，直到 stop 置位、流出错或写盘出错（都发 Lost）、或通道关闭；
/// 结束后先 drop(stream) 停止采集，再处理通道里剩下的样本（写盘出错后不再写）
fn pump<W: Write + Seek, S>(pipeline: &mut Pipeline<W>, rx: &mpsc::Receiver<Vec<f32>>, stop: &AtomicBool, lost: &Mutex<Option<String>>, stream: S) {
    let mut failed = false;
    while !stop.load(Ordering::Relaxed) {
        if let Some(reason) = lost.lock().ok().and_then(|mut l| l.take()) {
            (pipeline.on_event)(Event::Lost(reason));
            break;
        }
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(buf) => {
                if let Err(e) = pipeline.push(&buf) {
                    (pipeline.on_event)(Event::Lost(e));
                    failed = true;
                    break;
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
    drop(stream);
    if failed {
        return;
    }
    while let Ok(buf) = rx.try_recv() {
        if let Err(e) = pipeline.push(&buf) {
            eprintln!("{e}"); // 已在停止中，不再发 Lost
            break;
        }
    }
}

struct Active {
    meeting_id: i64,
    stop: Arc<AtomicBool>,
    handle: JoinHandle<Result<u64, String>>,
}

/// 全局唯一的录音（Tauri 托管状态）
#[derive(Default)]
pub struct Recorder(Mutex<Option<Active>>);

impl Recorder {
    pub fn current(&self) -> Option<i64> {
        self.0.lock().ok()?.as_ref().map(|a| a.meeting_id)
    }

    /// 打开麦克风后返回；打不开返回中文错误（不留下文件）
    pub fn start(&self, meeting_id: i64, path: PathBuf, on_event: OnEvent, sink: Option<Sink>) -> Result<(), String> {
        let mut cur = self.0.lock().map_err(|e| e.to_string())?;
        if cur.is_some() {
            return Err("已有会议正在录音，请先停止".into());
        }
        let stop = Arc::new(AtomicBool::new(false));
        let (ready_tx, ready_rx) = mpsc::sync_channel(1);
        let flag = stop.clone();
        let handle = std::thread::spawn(move || run(path, flag, ready_tx, on_event, sink));
        match ready_rx.recv() {
            Ok(Ok(())) => {
                *cur = Some(Active { meeting_id, stop, handle });
                Ok(())
            }
            Ok(Err(e)) => Err(e),
            Err(_) => Err(handle.join().ok().and_then(Result::err).unwrap_or_else(|| "录音线程异常退出".into())),
        }
    }

    /// 停止并写好 wav，返回 16k 样本数
    pub fn stop(&self, meeting_id: i64) -> Result<u64, String> {
        let active = {
            let mut cur = self.0.lock().map_err(|e| e.to_string())?;
            match cur.as_ref() {
                Some(a) if a.meeting_id == meeting_id => cur.take().unwrap(),
                _ => return Err("该会议不在录音中".into()),
            }
        };
        active.stop.store(true, Ordering::Relaxed);
        active.handle.join().map_err(|_| "录音线程异常退出".to_string())?
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("wm-rec-{}", crate::claude::new_uuid()));
        std::fs::create_dir_all(&d).unwrap();
        d.join(name)
    }

    #[test]
    fn resample_48k_stereo_to_16k_mono() {
        // 1 秒 48k 立体声 440Hz，按不规则块大小送入：输出正好 16000 个样本，与整块处理一致
        let frames: Vec<f32> = (0..48_000).flat_map(|i| {
            let s = (i as f32 * 440.0 * std::f32::consts::TAU / 48_000.0).sin() * 0.5;
            [s, s]
        }).collect();
        let whole = {
            let mut r = Resampler::new(48_000, RATE);
            let mut out = Vec::new();
            r.process(&downmix(&frames, 2), &mut out);
            out
        };
        assert_eq!(whole.len(), 16_000);
        let mut r = Resampler::new(48_000, RATE);
        let mut out = Vec::new();
        let mut rest = &frames[..];
        for n in [2, 960, 1234, 4410, 7].iter().cycle() {
            if rest.is_empty() {
                break;
            }
            let k = (n * 2).min(rest.len());
            r.process(&downmix(&rest[..k], 2), &mut out);
            rest = &rest[k..];
        }
        assert_eq!(out.len(), 16_000);
        assert!(out.iter().zip(&whole).all(|(a, b)| (a - b).abs() < 1e-5));
        // 16k → 16k 原样通过；44.1k 也大致按比例
        let mut same = Vec::new();
        Resampler::new(RATE, RATE).process(&whole, &mut same);
        assert_eq!(same, whole);
        let mut o = Vec::new();
        Resampler::new(44_100, RATE).process(&vec![0.0; 44_100], &mut o);
        assert_eq!(o.len(), 16_000);
    }

    #[test]
    fn pipeline_writes_readable_wav_and_reports_levels() {
        let path = tmp("1.wav");
        let events = Arc::new(Mutex::new(Vec::new()));
        let ev = events.clone();
        let fed = Arc::new(Mutex::new(0usize));
        let fed2 = fed.clone();
        let mut p = Pipeline::create(
            &path,
            48_000,
            2,
            Box::new(move |e| ev.lock().unwrap().push(match e { Event::Level(r) => r, Event::Silent | Event::Lost(_) => -1.0 })),
            Some(Box::new(move |s: &[f32]| *fed2.lock().unwrap() += s.len())),
        )
        .unwrap();
        let chunk: Vec<f32> = vec![0.25; 960 * 2]; // 20ms 立体声
        for _ in 0..50 {
            p.push(&chunk).unwrap();
        }
        assert_eq!(p.finish().unwrap(), 16_000);
        let mut r = hound::WavReader::open(&path).unwrap();
        assert_eq!(r.spec(), wav_spec());
        let s: Vec<i16> = r.samples::<i16>().map(Result::unwrap).collect();
        assert_eq!(s.len(), 16_000);
        assert!(s[100..].iter().all(|&v| v == (0.25 * i16::MAX as f32) as i16));
        let ev = events.lock().unwrap();
        assert_eq!(ev.len(), 10, "1 秒 = 10 次电平");
        assert!(ev[1..].iter().all(|&r| (r - 0.25).abs() < 1e-3), "{ev:?}");
        assert_eq!(*fed.lock().unwrap(), 16_000, "下游收到全部 16k 样本");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn all_zero_start_reports_silent_once() {
        let path = tmp("2.wav");
        let silent = Arc::new(Mutex::new(0));
        let s2 = silent.clone();
        let mut p = Pipeline::create(&path, RATE, 1, Box::new(move |e| if let Event::Silent = e { *s2.lock().unwrap() += 1 }), None).unwrap();
        let zeros = vec![0.0f32; 1600];
        for _ in 0..29 {
            p.push(&zeros).unwrap();
        }
        assert_eq!(*silent.lock().unwrap(), 0, "不足 3 秒不报");
        for _ in 0..20 {
            p.push(&zeros).unwrap();
        }
        assert_eq!(*silent.lock().unwrap(), 1, "满 3 秒报一次，之后不重复");
        p.finish().unwrap();
        // 开头有声音则不报
        let silent = Arc::new(Mutex::new(0));
        let s2 = silent.clone();
        let mut p = Pipeline::create(&path, RATE, 1, Box::new(move |e| if let Event::Silent = e { *s2.lock().unwrap() += 1 }), None).unwrap();
        p.push(&[0.01]).unwrap();
        for _ in 0..40 {
            p.push(&zeros).unwrap();
        }
        assert_eq!(*silent.lock().unwrap(), 0);
        p.finish().unwrap();
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    /// 写入层：plan.0 为还能成功写入的次数，用完后失败；plan.1 为 true 时只失败一次
    struct Flaky {
        f: File,
        plan: Arc<Mutex<(usize, bool)>>,
    }

    impl Write for Flaky {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            let mut p = self.plan.lock().unwrap();
            if p.0 == 0 {
                if p.1 {
                    p.0 = usize::MAX;
                }
                return Err(std::io::Error::other("磁盘已满"));
            }
            p.0 -= 1;
            self.f.write(b)
        }
        fn flush(&mut self) -> std::io::Result<()> {
            self.f.flush()
        }
    }

    impl Seek for Flaky {
        fn seek(&mut self, pos: std::io::SeekFrom) -> std::io::Result<u64> {
            self.f.seek(pos)
        }
    }

    #[test]
    fn write_error_reports_lost_and_keeps_written_samples() {
        // once：只有第 2501 次写入失败，finish 正常；否则之后一直失败，finish 也失败，靠修复 wav 头保留已写内容
        for once in [true, false] {
            let path = tmp("3.wav");
            let plan = Arc::new(Mutex::new((usize::MAX, once)));
            let w = hound::WavWriter::new(Flaky { f: File::create(&path).unwrap(), plan: plan.clone() }, wav_spec()).unwrap();
            let lost = Arc::new(Mutex::new(Vec::new()));
            let l2 = lost.clone();
            let mut p = Pipeline::new(w, RATE, 1, Box::new(move |e| if let Event::Lost(r) = e { l2.lock().unwrap().push(r) }), None);
            plan.lock().unwrap().0 = 2500;
            let (tx, rx) = mpsc::channel();
            for _ in 0..3 {
                tx.send(vec![0.1f32; 1600]).unwrap();
            }
            drop(tx);
            pump(&mut p, &rx, &AtomicBool::new(false), &Mutex::new(None), ());
            let l = lost.lock().unwrap().clone();
            assert_eq!(l.len(), 1, "once={once}：写盘出错发 Lost");
            assert!(l[0].contains("写入录音文件失败"), "{l:?}");
            assert_eq!(save(p, &path).unwrap(), 2500, "once={once}：按实际写入的样本数");
            let r = hound::WavReader::open(&path).unwrap();
            assert_eq!((r.spec(), r.len()), (wav_spec(), 2500), "once={once}");
            let _ = std::fs::remove_dir_all(path.parent().unwrap());
        }
    }

    #[test]
    fn second_start_is_rejected_while_recording() {
        let rec = Recorder::default();
        // 不依赖真实设备：直接放一个占位的录音
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let handle = std::thread::spawn(move || {
            while !flag.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(5));
            }
            Ok(42)
        });
        *rec.0.lock().unwrap() = Some(Active { meeting_id: 7, stop, handle });
        assert_eq!(rec.current(), Some(7));
        assert!(rec.start(8, tmp("8.wav"), Box::new(|_| {}), None).unwrap_err().contains("正在录音"));
        assert!(rec.stop(8).is_err());
        assert_eq!(rec.stop(7).unwrap(), 42);
        assert_eq!(rec.current(), None);
    }

    /// 真实默认麦克风录 3 秒：cargo test real_mic -- --ignored --nocapture
    #[test]
    #[ignore]
    fn real_mic_records_3s() {
        let path = PathBuf::from(r"C:\Users\96958\AppData\Local\Temp\claude\s\850038814360\scratchpad\rec-test.wav");
        let silent = Arc::new(AtomicBool::new(false));
        let s2 = silent.clone();
        let rec = Recorder::default();
        if let Err(e) = rec.start(1, path.clone(), Box::new(move |e| if let Event::Silent = e { s2.store(true, Ordering::Relaxed) }), None) {
            println!("打开麦克风失败：{e}");
            return;
        }
        std::thread::sleep(Duration::from_millis(3200));
        let n = rec.stop(1).unwrap();
        let r = hound::WavReader::open(&path).unwrap();
        let s: Vec<i16> = r.into_samples::<i16>().map(Result::unwrap).collect();
        let rms = (s.iter().map(|&v| (v as f64 / 32768.0).powi(2)).sum::<f64>() / s.len().max(1) as f64).sqrt();
        println!("样本 {n}，时长 {:.2}s，RMS {rms:.5}，全零告警 {}", s.len() as f64 / RATE as f64, silent.load(Ordering::Relaxed));
        assert_eq!(n as usize, s.len());
    }
}
