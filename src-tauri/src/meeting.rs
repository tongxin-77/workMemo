//! 会议记录：本地语音转写 + 区分说话人（sherpa-onnx）。当前只验证依赖链路。

#[cfg(test)]
mod tests {
    use sherpa_onnx::{OfflineRecognizer, OfflineRecognizerConfig, OfflineSenseVoiceModelConfig, Wave};

    /// 需设置 WM_SHERPA_MODEL_DIR 指向解压后的 SenseVoice 模型目录（含 model.int8.onnx、tokens.txt、test_wavs/）；未设置则跳过
    #[test]
    fn sense_voice_recognizes_sample_wav() {
        let Ok(dir) = std::env::var("WM_SHERPA_MODEL_DIR") else {
            return;
        };
        let dir = std::path::Path::new(&dir);
        let path = |name: &str| dir.join(name).to_string_lossy().into_owned();

        let mut config = OfflineRecognizerConfig::default();
        config.model_config.sense_voice = OfflineSenseVoiceModelConfig {
            model: Some(path("model.int8.onnx")),
            language: Some("auto".into()),
            use_itn: true,
        };
        config.model_config.tokens = Some(path("tokens.txt"));

        let recognizer = OfflineRecognizer::create(&config).expect("create recognizer");
        let wave = Wave::read(&path("test_wavs/zh.wav")).expect("read wave");
        let stream = recognizer.create_stream();
        stream.accept_waveform(wave.sample_rate(), wave.samples());
        recognizer.decode(&stream);
        let text = stream.get_result().expect("result").text;
        println!("识别结果: {text}");
        assert!(!text.trim().is_empty());
    }
}
