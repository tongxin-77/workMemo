//! 会后离线说话人分离（sherpa-onnx OfflineSpeakerDiarization：pyannote segmentation 3.0 + CAM++，只用 CPU），
//! 以及用分离结果校正实时粗标的纯算法 `plan`（不碰数据库，可单测）。写库见 meeting.rs 的 `apply_correction`。

use std::collections::HashMap;

use sherpa_onnx::{
    FastClusteringConfig, OfflineSpeakerDiarization, OfflineSpeakerDiarizationConfig, OfflineSpeakerSegmentationModelConfig,
    OfflineSpeakerSegmentationPyannoteModelConfig, SpeakerEmbeddingExtractorConfig,
};

use crate::models::ModelPaths;
use crate::recorder::RATE;
use crate::transcribe::NUM_THREADS;

/// 不知道人数时的聚类阈值（余弦距离，越大分出的人越少）。官方默认 0.5，样例调参见设计文档 19.5
pub const CLUSTER_THRESHOLD: f32 = 0.5;

/// 分离出的一段：某个簇（说话人）在 [start_ms, end_ms) 说话
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Turn {
    pub start_ms: i64,
    pub end_ms: i64,
    pub speaker: i32,
}

/// 对整段 16k 单声道音频做说话人分离。speaker_count 有值时按人数聚类，否则用阈值。
/// on_progress(0..1) 在每算完一块声纹后回调（分段与聚类阶段没有进度）
pub fn run(p: &ModelPaths, samples: &[f32], speaker_count: Option<i64>, threshold: f32, on_progress: &mut dyn FnMut(f32)) -> Result<Vec<Turn>, String> {
    let s = |p: &std::path::Path| Some(p.to_string_lossy().into_owned());
    let config = OfflineSpeakerDiarizationConfig {
        segmentation: OfflineSpeakerSegmentationModelConfig {
            pyannote: OfflineSpeakerSegmentationPyannoteModelConfig { model: s(&p.segmentation), ..Default::default() },
            num_threads: NUM_THREADS,
            ..Default::default()
        },
        embedding: SpeakerEmbeddingExtractorConfig { model: s(&p.embedding), num_threads: NUM_THREADS, ..Default::default() },
        clustering: FastClusteringConfig { num_clusters: speaker_count.map_or(-1, |n| n as i32), threshold, ..Default::default() },
        ..Default::default()
    };
    let sd = OfflineSpeakerDiarization::create(&config).ok_or("加载说话人分离模型失败")?;
    if sd.sample_rate() != RATE as i32 {
        return Err(format!("说话人分离模型采样率为 {}，需要 {RATE}", sd.sample_rate()));
    }
    let result = sd
        .process_with_callback(samples, |done, total| {
            if total > 0 {
                on_progress(done as f32 / total as f32);
            }
        })
        .ok_or("说话人分离失败")?;
    let ms = |t: f32| (t as f64 * 1000.0).round() as i64;
    Ok(result.sort_by_start_time().into_iter().map(|s| Turn { start_ms: ms(s.start), end_ms: ms(s.end), speaker: s.speaker }).collect())
}

// ---------------------------------------------------------------- 校正算法

/// 校正前的一句
pub struct OldSegment {
    pub id: i64,
    pub start_ms: i64,
    pub end_ms: i64,
    pub speaker_idx: Option<i64>,
}

/// 校正前的说话人
pub struct OldSpeaker {
    pub idx: i64,
    pub label: String,
    pub person_id: Option<i64>,
}

/// 校正后的说话人（idx 0..n）
#[derive(Debug, PartialEq)]
pub struct NewSpeaker {
    pub idx: i64,
    pub label: String,
    pub person_id: Option<i64>,
}

#[derive(Debug, PartialEq)]
pub struct Plan {
    pub speakers: Vec<NewSpeaker>,
    /// (片段 id, 新 speaker_idx)
    pub segments: Vec<(i64, i64)>,
}

fn overlap(a: (i64, i64), b: (i64, i64)) -> i64 {
    (a.1.min(b.1) - a.0.max(b.0)).max(0)
}

fn gap(a: (i64, i64), b: (i64, i64)) -> i64 {
    (b.0 - a.1).max(a.0 - b.1).max(0)
}

/// 用分离结果校正实时标签：
/// 1. 每句取时间重叠最长的簇（同一簇的多段重叠累加），完全不重叠取时间最近的簇；
/// 2. 簇按句子里首次出现的顺序重新编号 0..n（没有句子的簇丢弃）；
/// 3. 新簇按重叠时长给句子原来的说话人投票，得票最多的旧说话人关联了人员且在新簇里过半时继承 person_id，
///    改过名的连名字一起继承；同一个旧说话人只被票数最高的那个新簇继承。
///
/// segs 须按时间排序。没有分离结果时返回 Err（调用方不改动任何数据）
pub fn plan(segs: &[OldSegment], old: &[OldSpeaker], turns: &[Turn], default_label: impl Fn(i64) -> String) -> Result<Plan, String> {
    if turns.is_empty() {
        return Err("说话人分离没有结果".into());
    }
    // 1. 每句 → (原始簇号, 重叠时长)
    let picks: Vec<(i32, i64)> = segs
        .iter()
        .map(|s| {
            let span = (s.start_ms, s.end_ms);
            let mut by: Vec<(i32, i64)> = Vec::new();
            for t in turns {
                let o = overlap(span, (t.start_ms, t.end_ms));
                match by.iter_mut().find(|(c, _)| *c == t.speaker) {
                    Some((_, v)) => *v += o,
                    None => by.push((t.speaker, o)),
                }
            }
            // 并列时取先出现的簇
            let best = by.iter().fold((by[0].0, 0), |acc, &(c, v)| if v > acc.1 { (c, v) } else { acc });
            if best.1 > 0 {
                best
            } else {
                let near = turns.iter().min_by_key(|t| gap(span, (t.start_ms, t.end_ms))).unwrap();
                (near.speaker, 0)
            }
        })
        .collect();
    // 2. 按首次出现重新编号
    let mut renum: HashMap<i32, i64> = HashMap::new();
    let segments: Vec<(i64, i64)> = segs
        .iter()
        .zip(&picks)
        .map(|(s, &(c, _))| {
            let n = renum.len() as i64;
            (s.id, *renum.entry(c).or_insert(n))
        })
        .collect();
    let n = renum.len();
    // 3. 投票：votes[新簇][旧说话人] = 重叠时长
    let mut votes: Vec<HashMap<i64, i64>> = vec![HashMap::new(); n];
    let mut totals = vec![0i64; n];
    for ((s, &(_, o)), &(_, c)) in segs.iter().zip(&picks).zip(&segments) {
        totals[c as usize] += o;
        if let Some(old_idx) = s.speaker_idx {
            *votes[c as usize].entry(old_idx).or_default() += o;
        }
    }
    // 每个新簇的得票最多的旧说话人（并列取 idx 小的），满足条件的作为候选
    let mut best_for_old: HashMap<i64, (usize, i64)> = HashMap::new();
    for (c, v) in votes.iter().enumerate() {
        let Some((&o, &cnt)) = v.iter().max_by_key(|&(&o, &cnt)| (cnt, -o)) else { continue };
        let linked = old.iter().any(|sp| sp.idx == o && sp.person_id.is_some());
        if linked && cnt * 2 > totals[c] && best_for_old.get(&o).is_none_or(|&(_, b)| cnt > b) {
            best_for_old.insert(o, (c, cnt));
        }
    }
    let speakers = (0..n)
        .map(|c| {
            let idx = c as i64;
            let inherited = best_for_old.iter().find(|(_, (bc, _))| *bc == c).and_then(|(o, _)| old.iter().find(|sp| sp.idx == *o));
            match inherited {
                Some(sp) => NewSpeaker {
                    idx,
                    label: if sp.label != default_label(sp.idx) { sp.label.clone() } else { default_label(idx) },
                    person_id: sp.person_id,
                },
                None => NewSpeaker { idx, label: default_label(idx), person_id: None },
            }
        })
        .collect();
    Ok(Plan { speakers, segments })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn label(i: i64) -> String {
        format!("说话人{}", i + 1)
    }
    fn seg(id: i64, s: i64, e: i64, sp: Option<i64>) -> OldSegment {
        OldSegment { id, start_ms: s, end_ms: e, speaker_idx: sp }
    }
    fn turn(s: i64, e: i64, speaker: i32) -> Turn {
        Turn { start_ms: s, end_ms: e, speaker }
    }
    fn sp(idx: i64, l: &str, person_id: Option<i64>) -> OldSpeaker {
        OldSpeaker { idx, label: l.into(), person_id }
    }

    #[test]
    fn longest_overlap_nearest_and_renumber() {
        let turns = [turn(0, 1000, 7), turn(1000, 3000, 3), turn(3000, 3500, 7), turn(6000, 7000, 5)];
        let segs = [
            seg(1, 500, 2500, None),  // 与 7 重叠 500、与 3 重叠 1500 → 3
            seg(2, 2800, 3600, None), // 与 3 重叠 200、与 7 重叠 500 → 7
            seg(3, 4000, 4200, None), // 不重叠：离 7（3500）500ms，离 5（6000）1800ms → 7
            seg(4, 5900, 5950, None), // 不重叠：离 5 最近
            seg(5, 0, 900, None),     // 7
        ];
        let p = plan(&segs, &[], &turns, label).unwrap();
        // 首次出现：3 → 0，7 → 1，5 → 2
        assert_eq!(p.segments, [(1, 0), (2, 1), (3, 1), (4, 2), (5, 1)]);
        assert_eq!(p.speakers.iter().map(|s| (s.idx, s.label.as_str(), s.person_id)).collect::<Vec<_>>(), [(0, "说话人1", None), (1, "说话人2", None), (2, "说话人3", None)]);
    }

    #[test]
    fn same_cluster_overlaps_are_summed() {
        // 7 分两段共重叠 800，3 一段重叠 600 → 7
        let turns = [turn(0, 400, 7), turn(400, 1000, 3), turn(1000, 1400, 7)];
        let p = plan(&[seg(1, 0, 1400, None)], &[], &turns, label).unwrap();
        assert_eq!(p.segments, [(1, 0)]);
        assert_eq!(p.speakers.len(), 1);
    }

    #[test]
    fn inherits_person_and_renamed_label() {
        let turns = [turn(0, 10_000, 0), turn(10_000, 20_000, 1)];
        let old = [sp(0, "张三", Some(11)), sp(1, "说话人2", Some(22)), sp(2, "说话人3", None)];
        let segs = [
            // 新簇 0（原始 1）：旧 1 占 6s、旧 2 占 3s → 旧 1 过半，继承 person 22，名字未改用新默认名
            seg(1, 10_000, 16_000, Some(1)),
            seg(2, 16_000, 19_000, Some(2)),
            // 新簇 1（原始 0）：旧 0 占 4s、旧 2 占 4s → 并列不过半，不继承
            seg(3, 0, 4000, Some(0)),
            seg(4, 4000, 8000, Some(2)),
        ];
        let p = plan(&segs, &old, &turns, label).unwrap();
        assert_eq!(p.segments, [(1, 0), (2, 0), (3, 1), (4, 1)]);
        assert_eq!(p.speakers, [NewSpeaker { idx: 0, label: "说话人1".into(), person_id: Some(22) }, NewSpeaker { idx: 1, label: "说话人2".into(), person_id: None }]);

        // 改过名：名字一起继承
        let segs = [seg(1, 0, 6000, Some(0)), seg(2, 6000, 8000, Some(2))];
        let p = plan(&segs, &old, &turns, label).unwrap();
        assert_eq!(p.speakers, [NewSpeaker { idx: 0, label: "张三".into(), person_id: Some(11) }]);
    }

    #[test]
    fn unlinked_old_speaker_is_not_inherited() {
        let turns = [turn(0, 10_000, 0)];
        let old = [sp(0, "改了名但没关联", None)];
        let p = plan(&[seg(1, 0, 5000, Some(0))], &old, &turns, label).unwrap();
        assert_eq!(p.speakers, [NewSpeaker { idx: 0, label: "说话人1".into(), person_id: None }]);
    }

    #[test]
    fn one_old_speaker_inherited_by_one_cluster_only() {
        // 旧 0（张三）被实时误合并：在新簇 A 占 5s、新簇 B 占 3s，都过半 → 只有票数高的 A 继承
        let turns = [turn(0, 10_000, 0), turn(10_000, 20_000, 1)];
        let old = [sp(0, "张三", Some(11)), sp(1, "说话人2", None)];
        let segs = [seg(1, 0, 5000, Some(0)), seg(2, 10_000, 13_000, Some(0)), seg(3, 13_000, 14_000, Some(1))];
        let p = plan(&segs, &old, &turns, label).unwrap();
        assert_eq!(p.speakers, [NewSpeaker { idx: 0, label: "张三".into(), person_id: Some(11) }, NewSpeaker { idx: 1, label: "说话人2".into(), person_id: None }]);
        // 反过来 B 票数更高时由 B 继承
        let segs = [seg(1, 0, 3000, Some(0)), seg(2, 10_000, 15_000, Some(0)), seg(3, 15_000, 16_000, Some(1))];
        let p = plan(&segs, &old, &turns, label).unwrap();
        assert_eq!(p.speakers.iter().map(|s| s.person_id).collect::<Vec<_>>(), [None, Some(11)]);
        assert_eq!(p.speakers[1].label, "张三");
    }

    #[test]
    fn no_turns_is_error() {
        assert!(plan(&[seg(1, 0, 1000, Some(0))], &[sp(0, "张三", Some(1))], &[], label).is_err());
    }
}
