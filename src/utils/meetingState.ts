import { reactive } from "vue";
import { ElMessage, ElMessageBox } from "element-plus";
import {
  meetingGet,
  onMeetingCorrected,
  onMeetingLevel,
  onMeetingSegment,
  onMeetingSilent,
  onMeetingSpeaker,
  onMeetingState,
  type Meeting,
} from "../api";

/** 实时字幕的一句 */
export interface Line {
  id: number;
  startMs: number;
  text: string;
  speakerIdx: number | null;
}

/**
 * 当前录音（模块级 store）：会议页卸载（切到别的导航）后事件仍写到这里，回到「会议」时继续显示。
 * 后端录音本身与前端视图无关，切页面不会中断
 */
export const rec = reactive({
  meeting: null as Meeting | null,
  /** 计时起点（毫秒时间戳）：started_at 在加载模型前写入，比麦克风真正打开早几秒，新建时用前端拿到返回的时刻 */
  t0: 0,
  lines: [] as Line[],
  speakers: {} as Record<number, string>,
  level: 0,
  silent: false,
  stopping: false,
});

/** 会议页导航：detailId 为 null 时显示列表 */
export const meetingNav = reactive({ detailId: null as number | null });

/** 校正进度（会议 id → 0..1）；changed 自增 = 会议状态或说话人有变化，列表 / 详情据此刷新；memos 自增 = 待办已转为任务，条目列表据此刷新 */
export const meetingLive = reactive({ progress: {} as Record<number, number>, changed: 0, memos: 0 });

export function beginRecording(m: Meeting, t0 = Date.now()) {
  Object.assign(rec, { meeting: m, t0, lines: [], speakers: {}, level: 0, silent: false, stopping: false });
  meetingNav.detailId = null;
}

/** 录音结束（主动停止或麦克风断开）：清空 store，进入该会议详情 */
export function endRecording(id: number) {
  if (rec.meeting?.id === id) Object.assign(rec, { meeting: null, lines: [], speakers: {}, level: 0, silent: false, stopping: false });
  meetingNav.detailId = id;
  meetingLive.changed++;
}

/** store 为空而库里有录音中的会议（如界面重新加载）：按库里已转写的内容接上 */
export async function adopt(m: Meeting) {
  const d = await meetingGet(m.id);
  beginRecording(d.meeting, new Date(d.meeting.started_at).getTime()); // started_at 为本地时间，按本地解析
  rec.lines = d.segments.map((s) => ({ id: s.id, startMs: s.start_ms, text: s.text, speakerIdx: s.speaker_idx }));
  rec.speakers = Object.fromEntries(d.speakers.map((s) => [s.idx, s.label]));
}

let inited = false;
/** 全局只注册一次，不随会议页卸载而取消 */
export function initMeetingEvents() {
  if (inited) return;
  inited = true;
  const mine = (id: number) => rec.meeting?.id === id;
  onMeetingLevel((p) => mine(p.meetingId) && (rec.level = p.rms));
  onMeetingSilent((p) => mine(p.meetingId) && (rec.silent = true));
  onMeetingSpeaker((p) => {
    if (mine(p.meetingId)) rec.speakers[p.idx] = p.label;
  });
  onMeetingSegment((p) => {
    if (mine(p.meetingId) && !rec.lines.some((l) => l.id === p.id))
      rec.lines.push({ id: p.id, startMs: p.startMs, text: p.text, speakerIdx: p.speakerIdx });
  });
  onMeetingState((p) => {
    if (p.status === "processing") meetingLive.progress[p.meetingId] = p.progress ?? 0;
    else if (p.status !== "stopped") delete meetingLive.progress[p.meetingId]; // stopped 之后仍在校正
    if (p.status === "stopped" && mine(p.meetingId)) {
      ElMessageBox.alert(`${p.reason || "麦克风已断开"}。已录下的内容已保存。`, "录音已停止", { type: "warning" }).catch(() => {});
      endRecording(p.meetingId);
    } else if (p.status === "failed" && p.reason) {
      ElMessage.error(`说话人校正失败：${p.reason}`);
    }
    if (p.status !== "processing") meetingLive.changed++; // 进度只更新 progress，不重新查库
  });
  onMeetingCorrected(() => meetingLive.changed++);
}
