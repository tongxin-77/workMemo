import type { DictItem, MeetingSegment, MeetingSpeaker, MeetingStatus, MeetingTodo, MeetingTodoOverrides } from "../api";

/** 说话人颜色的色相（区分度高、深浅主题都可读），按 idx 循环取用 */
export const SPEAKER_HUES = [228, 12, 150, 280, 36, 190, 330, 95];

/** 说话人 idx → 色相；没有说话人（null）返回 null，显示为灰色 */
export function speakerHue(idx: number | null): number | null {
  return idx == null || idx < 0 ? null : SPEAKER_HUES[idx % SPEAKER_HUES.length];
}

/** 毫秒 → 「m:ss」或「h:mm:ss」 */
export function fmtMs(ms: number): string {
  const t = Math.max(0, Math.floor(ms / 1000));
  const h = Math.floor(t / 3600);
  const m = Math.floor((t % 3600) / 60);
  const s = String(t % 60).padStart(2, "0");
  return h ? `${h}:${String(m).padStart(2, "0")}:${s}` : `${m}:${s}`;
}

/** 列表里有录音中的会议时是否接上：busy 为前端已有录音或正在开始录音，recordingId 为后端实际在录的会议 */
export function canAdopt(id: number, s: { busy: boolean; recordingId: number | null }): boolean {
  return !s.busy && s.recordingId === id;
}

/** 新建会议的默认标题：会议 YYYY-MM-DD HH:mm */
export function defaultTitle(d: Date): string {
  const p = (n: number) => String(n).padStart(2, "0");
  return `会议 ${d.getFullYear()}-${p(d.getMonth() + 1)}-${p(d.getDate())} ${p(d.getHours())}:${p(d.getMinutes())}`;
}

/** 列表上的状态文字；校正中带进度（0..1） */
export function statusText(status: MeetingStatus, progress?: number): string {
  if (status === "recording") return "录音中";
  if (status === "processing") return progress ? `校正中 ${Math.floor(progress * 100)}%` : "校正中";
  return status === "done" ? "完成" : "失败";
}

/** 句子上显示的说话人名：关联了人员显示人员名，否则显示说话人名称 */
export function speakerName(sp: Pick<MeetingSpeaker, "label" | "person_id"> | undefined, personName: (id: number) => string | undefined): string {
  if (!sp) return "";
  return (sp.person_id != null && personName(sp.person_id)) || sp.label;
}

/**
 * 当前播放句：开始时间 ≤ ms < 结束时间的那句（片段按开始时间升序），句间空隙返回 -1。
 * 二分找最后一个开始时间 ≤ ms 的句子
 */
export function currentIndex(segs: Pick<MeetingSegment, "start_ms" | "end_ms">[], ms: number): number {
  let lo = 0;
  let hi = segs.length - 1;
  let at = -1;
  while (lo <= hi) {
    const mid = (lo + hi) >> 1;
    if (segs[mid].start_ms <= ms) {
      at = mid;
      lo = mid + 1;
    } else hi = mid - 1;
  }
  return at >= 0 && ms < segs[at].end_ms ? at : -1;
}

/** 数据库的本地时间「YYYY-MM-DDTHH:MM:SS」→「YYYY-MM-DD HH:mm」 */
export function fmtStarted(s: string): string {
  return s.length >= 16 ? `${s.slice(0, 10)} ${s.slice(11, 16)}` : s;
}

/** 电平 rms（0..1）→ 音量条百分比：按 -60..0 dB 线性映射，说话声（约 -40..-20 dB）落在中段 */
export function levelPct(rms: number): number {
  if (!(rms > 0)) return 0;
  return Math.max(0, Math.min(100, Math.round(((20 * Math.log10(rms) + 60) / 60) * 100)));
}

/** meeting.todos_json → 待办列表；没有或损坏时为空 */
export function parseTodos(json: string | null): MeetingTodo[] {
  if (!json) return [];
  try {
    const v = JSON.parse(json);
    return Array.isArray(v) ? v : [];
  } catch {
    return [];
  }
}

/** 待办的可编辑副本：负责人、项目按名称在清单里找 id（找不到为 null） */
export function todoDraft(t: MeetingTodo, people: Pick<DictItem, "id" | "name">[], projects: Pick<DictItem, "id" | "name">[]): MeetingTodoOverrides {
  const idOf = (list: Pick<DictItem, "id" | "name">[], name: string | null) => (name ? (list.find((d) => d.name === name)?.id ?? null) : null);
  return { title: t.title, person_id: idOf(people, t.owner), project_id: idOf(projects, t.project), due_date: t.due_date };
}
