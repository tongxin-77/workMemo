import { reactive } from "vue";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";

export type MemoType = "task" | "requirement";
export type MemoStatus = "todo" | "doing" | "done" | "shelved";
export type Priority = "high" | "medium" | "low";

export interface MemoInput {
  title: string;
  content: string;
  type: MemoType;
  status: MemoStatus;
  priority: Priority;
  /** 3.5：项目 / 提出人外键，null = 未填 */
  project_id: number | null;
  person_id: number | null;
  source_channel: string;
  due_date: string | null;
  tags: string;
  /** 备注（Markdown，所有条目；同步条目的只存本地、同步不覆盖）；缺省 = 不修改 */
  local_note?: string;
}

export type QuestionField = "project" | "person" | "due_date" | "type";

/** A5 追问（设计文档 5.2 A1） */
export interface AiQuestion {
  field: QuestionField;
  question: string;
  options: string[];
  allow_new: boolean;
  mention: string;
}

export interface Memo extends MemoInput {
  id: number;
  created_at: string;
  updated_at: string;
  completed_at: string | null;
  /** 只读：项目名与是否启用、提出人姓名、待确认问题 */
  project_name: string | null;
  project_active: boolean | null;
  person_name: string | null;
  ai_questions: AiQuestion[];
  /** 第 5 步：来源与外部条目（只读，由同步写入） */
  source: MemoSource;
  external_type: "task" | "bug" | "record" | null;
  external_id: string | null;
  external_url: string | null;
  synced_at: string | null;
  /** 空 = 正常；“来源已移除”或回写失败原因 */
  sync_error: string;
  pending_writeback: string | null;
  local_note: string;
  /** 项目取自远端（弹窗中只读） */
  project_remote: boolean;
  /** §15：关联的 Claude Code 会话 id 与任务目录 */
  claude_session_id: string | null;
  work_dir: string | null;
  /** 归档时间；非空 = 已归档 */
  archived_at: string | null;
  /** 组内手动顺序（升序，空值排后） */
  sort_key: number | null;
}

export type MemoSource = "local" | "feishu" | "zentao";
export const SOURCE_LABEL: Record<MemoSource, string> = { local: "本地", feishu: "飞书", zentao: "禅道" };
/** 禅道拒绝回写（多为工时不被接受），前端据此提示补填工时重试 */
export const WB_REJECTED = "回写失败：禅道拒绝";
/** 同步的禅道任务：完成时要填本次消耗工时 */
export const isZentaoTask = (m: Pick<Memo, "source" | "external_type">) => m.source === "zentao" && m.external_type === "task";

/** 筛选条件（文档第 9 节）；page_size = 0 表示不分页、返回全部匹配条目 */
export interface ListQuery {
  type?: MemoType | null;
  status?: MemoStatus[] | null;
  tag?: string | null;
  source?: string | null;
  /** 0 = 无项目 / 无提出人 */
  project_id?: number | null;
  person_id?: number | null;
  has_questions?: boolean | null;
  due_from?: string | null;
  due_to?: string | null;
  keyword?: string | null;
  created_from?: string | null;
  created_to?: string | null;
  /** 归档：缺省 = 排除已归档，"only" = 只看已归档，"all" = 不限 */
  archived?: "exclude" | "only" | "all" | null;
  page?: number;
  page_size?: number;
}

export const listMemos = (query: ListQuery) =>
  invoke<{ list: Memo[]; total: number }>("list_memos", { query });
export const getMemo = (id: number) => invoke<Memo>("get_memo", { id });
export const createMemo = (memo: MemoInput) => invoke<Memo>("create_memo", { memo });
/** consumedHours：同步的禅道任务改为已完成时的本次消耗工时（13.4）；finishComment：完成说明（§15，非空时作为禅道备注） */
export const updateMemo = (id: number, memo: MemoInput, consumedHours?: number, finishComment?: string) =>
  invoke<Memo>("update_memo", { id, memo, consumedHours, finishComment });
export const setMemoStatus = (id: number, status: MemoStatus, consumedHours?: number, finishComment?: string) =>
  invoke<Memo>("set_memo_status", { id, status, consumedHours, finishComment });
export const deleteMemo = (id: number) => invoke<void>("delete_memo", { id });
/** 归档 / 取消归档（只有已完成、已搁置的能归档） */
export const archiveMemo = (id: number, archived: boolean) => invoke<Memo>("archive_memo", { id, archived });
/** 一键归档所有已完成、已搁置的条目，返回条数 */
export const archiveFinished = () => invoke<number>("archive_finished");
/** 拖动排序：beforeId / afterId 为落点上下相邻的条目；groupIds 为拖动后该组的显示顺序 */
export const reorderMemo = (id: number, beforeId: number | null, afterId: number | null, groupIds: number[]) =>
  invoke<void>("reorder_memo", { id, beforeId, afterId, groupIds });
export const listTags = () => invoke<string[]>("list_tags");

// ---- 项目 / 人员清单与 AI 追问（3.5） ----

export type DictKind = "project" | "person";
export interface DictItem {
  id: number;
  name: string;
  /** 仅人员，逗号分隔 */
  aliases: string;
  active: boolean;
  memo_count: number;
}
export interface DictInput {
  id?: number;
  name: string;
  aliases?: string;
  active: boolean;
}

export const listDict = (kind: DictKind, includeInactive = false) =>
  invoke<DictItem[]>("list_dict", { kind, includeInactive });
export const deleteDictItem = (kind: DictKind, id: number) => invoke<void>("delete_dict_item", { kind, id });
export const answerAiQuestion = (id: number, field: QuestionField, value: string | null) =>
  invoke<Memo>("answer_ai_question", { id, field, value });

/** 全局清单（含已停用），设置抽屉与弹窗共用；改动后调用 loadDict 刷新 */
export const dict = reactive<Record<DictKind, DictItem[]>>({ project: [], person: [] });
export const loadDict = async () => {
  const [project, person] = await Promise.all([listDict("project", true), listDict("person", true)]);
  Object.assign(dict, { project, person });
};
export const saveDictItem = async (kind: DictKind, item: DictInput) => {
  const r = await invoke<DictItem>("save_dict_item", { kind, item });
  await loadDict();
  return r;
};

// ---- 设置与 AI（第 3 步） ----

/** get_settings 返回值：api_key 为掩码 */
export interface Settings {
  ai_base_url: string;
  ai_model: string;
  ai_api_key: string;
  ai_configured: boolean;
  sync_last_at: string;
  feishu_enabled: boolean;
  feishu_app_id: string;
  /** 掩码 */
  feishu_app_secret: string;
  feishu_open_id: string;
  feishu_tables: FeishuTable[];
  zentao_enabled: boolean;
  zentao_url: string;
  zentao_account: string;
  /** 掩码 */
  zentao_password: string;
  /** 要同步的禅道项目；为空时同步不拉取禅道 */
  zentao_projects: ZentaoProject[];
  /** 完成 N 天后自动归档，0 = 关闭 */
  auto_archive_days: number;
}
/** 选中的禅道项目（name 为禅道上的项目名，保存时加入项目清单） */
export interface ZentaoProject {
  id: number;
  name: string;
}
/** zentao_list_projects 的一项 */
export interface ZentaoProjectInfo extends ZentaoProject {
  /** wait / doing / suspended / closed */
  status: string;
}
export const ZT_PROJECT_STATUS: Record<string, string> = { wait: "未开始", doing: "进行中", suspended: "已挂起", closed: "已关闭" };
/** 飞书多维表格的一张表与字段映射；app_token / table_id 由 Rust 从 url 解析 */
export interface FeishuTable {
  url: string;
  app_token?: string;
  table_id?: string;
  assignee_field: string;
  status_field: string;
  done_value: string;
  title_field: string;
  content_field: string;
  due_field: string;
  project_field: string;
}
/** save_settings 参数：密钥类字段为空表示不修改，*_clear = true 表示删除 */
export interface SettingsInput {
  ai_base_url: string;
  ai_model: string;
  ai_api_key?: string;
  ai_api_key_clear?: boolean;
  feishu_enabled?: boolean;
  feishu_app_id?: string;
  feishu_app_secret?: string;
  feishu_app_secret_clear?: boolean;
  feishu_open_id?: string;
  feishu_tables?: FeishuTable[];
  zentao_enabled?: boolean;
  zentao_url?: string;
  zentao_account?: string;
  zentao_password?: string;
  zentao_password_clear?: boolean;
  zentao_projects?: ZentaoProject[];
  auto_archive_days?: number;
}
/** A4 校验后的筛选条件，字段与 ListQuery 一致 */
export type QueryFilter = Pick<
  ListQuery,
  | "type"
  | "status"
  | "tag"
  | "source"
  | "project_id"
  | "person_id"
  | "created_from"
  | "created_to"
  | "due_from"
  | "due_to"
  | "keyword"
> & { /** 不在清单中而被忽略的名称 */ unknown?: string[] };
export interface Refined {
  background: string;
  goal: string;
  description: string;
  acceptance: string[];
}
export type SummaryKind = "daily" | "weekly";

/** AI 是否已配置（全局共享，设置保存后刷新） */
export const ai = reactive({ configured: false });

/** §16：禅道已启用、配置完整且选了项目 = 可以“同步到禅道”（全局共享，设置读取/保存后刷新） */
export const zentao = reactive({ ready: false });
const zentaoReady = (s: Settings) =>
  s.zentao_enabled && !!s.zentao_url && !!s.zentao_account && !!s.zentao_password && s.zentao_projects.length > 0;

export const getSettings = async () => {
  const s = await invoke<Settings>("get_settings");
  ai.configured = s.ai_configured;
  zentao.ready = zentaoReady(s);
  syncState.last = s.sync_last_at;
  return s;
};
export const saveSettings = async (settings: SettingsInput) => {
  const s = await invoke<Settings>("save_settings", { settings });
  ai.configured = s.ai_configured;
  zentao.ready = zentaoReady(s);
  return s;
};
export const aiTestConnection = () => invoke<string>("ai_test_connection");

// ---- 飞书 / 禅道同步（第 5 步，设计文档第 13 节） ----

export interface SyncResult {
  created: number;
  updated: number;
  completed: number;
  removed: number;
  /** 预览后本地已修改而跳过 */
  skipped: number;
  /** 点“同步”时重试成功的待回写 */
  writeback_ok: number;
  errors: string[];
  at: string;
}
export interface FieldChange {
  field: string;
  before: string;
  after: string;
}
/** 新增 / 更新 / 完成（远端已完成或关闭）/ 来源已移除 */
export type PlanKind = "create" | "update" | "complete" | "remove";
/** 同步预览中的一条（13.1） */
export interface PlanItem {
  /** 本次预览内唯一，确认时回传 */
  id: number;
  kind: PlanKind;
  source: MemoSource;
  external_type: "task" | "bug" | "record";
  external_id: string;
  title: string;
  memo_id: number | null;
  /** 更新/完成/移除：字段 前 → 后 */
  changes: FieldChange[];
  /** 新增：AI 建议的类型、项目（project_new = 清单中没有，确认后新建）、截止 */
  type: MemoType | "";
  project: string | null;
  project_new: boolean;
  due: string | null;
}
export interface SyncPreview {
  preview_id: string;
  items: PlanItem[];
  errors: string[];
  writeback_ok: number;
  writeback_failed: number;
  /** 没有变化时即记为已同步；有变化时为空 */
  at: string;
}
/** 同步状态（全局共享）：last 为最近一次完成时间 */
export const syncState = reactive({ busy: false, last: "" });
async function busy<T>(f: () => Promise<T>) {
  syncState.busy = true;
  try {
    return await f();
  } finally {
    syncState.busy = false;
  }
}
/** 点“同步”：重试待回写、拉取并对比，不写入拉取结果 */
export const syncPreview = () =>
  busy(async () => {
    const pv = await invoke<SyncPreview>("sync_preview", {});
    if (pv.at) syncState.last = pv.at;
    return pv;
  });
/** 确认同步：只写入勾选的条目 */
export const syncApply = (previewId: string, selectedIds: number[]) =>
  busy(async () => {
    const r = await invoke<SyncResult>("sync_apply", { previewId, selectedIds });
    syncState.last = r.at;
    return r;
  });
// ---- §16 推送到禅道（建禅道任务） ----

export interface ZentaoExecution {
  id: number;
  name: string;
  /** wait / doing / suspended（已关闭的不返回） */
  status: string;
  begin: string;
  end: string;
}
export interface PushProject {
  id: number;
  name: string;
  /** 未关闭的执行，最近开始的在前 */
  executions: ZentaoExecution[];
  /** 取执行失败（如无权访问） */
  error: string | null;
}
export interface PushOptions {
  projects: PushProject[];
  /** 预选：条目项目与某个所选禅道项目同名时，取其最近的未关闭执行 */
  project_id: number | null;
  execution_id: number | null;
  /** 指派给 = 设置中的禅道账号 */
  account: string;
  types: { value: string; label: string }[];
}
export interface PushInput {
  project_id: number;
  execution_id: number;
  name: string;
  desc: string;
  deadline: string;
  /** 禅道优先级：高 2 / 中 3 / 低 4 */
  pri: number;
  type: string;
  estimate: number | null;
}
/** 已完成的条目推送后、还没填工时完成禅道任务 */
export const WB_NO_HOURS = "回写失败：尚未填写本次消耗工时";
export const zentaoPushOptions = (id: number) => invoke<PushOptions>("zentao_push_options", { id });
/** 在禅道建任务并把条目转为禅道任务；失败时本地不变 */
export const zentaoPush = (id: number, input: PushInput) => invoke<Memo>("zentao_push", { id, input });

export const feishuTestConnection = () => invoke<string>("feishu_test_connection");
export const zentaoTestConnection = () => invoke<string>("zentao_test_connection");
/** 用已保存的禅道配置登录并取项目列表 */
export const zentaoListProjects = (includeClosed = false) => invoke<ZentaoProjectInfo[]>("zentao_list_projects", { includeClosed });
export const aiEnrichMemo = (id: number) => invoke<Memo>("ai_enrich_memo", { id });
export const aiParseQuery = (question: string) => invoke<QueryFilter>("ai_parse_query", { question });
export const aiRefineRequirement = (content: string) => invoke<Refined>("ai_refine_requirement", { content });
export const aiSummarize = (from: string, to: string, kind: SummaryKind) =>
  invoke<string>("ai_summarize", { from, to, kind });

// ---- §15 Claude 会话联动与 AI 预填工时 ----

export interface ClaudeSession {
  id: string;
  title: string;
  cwd: string;
  /** 最后活动时间（Unix 毫秒） */
  last_active: number;
}
export interface ClaudeStatus {
  claude_path: string | null;
  claude_version: string | null;
  tether_path: string | null;
  tether_version: string | null;
  /** Tether ≥ 0.8.2 */
  tether_supported: boolean;
  /** tether / wt / pwsh / powershell / console；未装 Claude 为 null */
  opener: string | null;
}
/** 完成弹窗的预填；source：ai / rule / zentao / none */
export interface FinishPrefill {
  hours: number;
  basis: string;
  comment: string;
  source: "ai" | "rule" | "zentao" | "none";
  commits: number;
  ai_error: string | null;
}
/** 关联的会话文件已不存在 */
export const SESSION_GONE = "会话已不存在（可能已被清理）";
export const claudeStatus = () => invoke<ClaudeStatus>("claude_status");
/** dir 为空 = 全部 */
export const claudeListSessions = (dir?: string | null) => invoke<ClaudeSession[]>("claude_list_sessions", { dir: dir || null });
/** cwd：该会话的目录，只在任务还没有工作目录时填上；取消关联（sessionId = null）不清目录 */
export const claudeLinkSession = (id: number, sessionId: string | null, cwd: string | null) =>
  invoke<Memo>("claude_link_session", { id, sessionId, cwd });
/** 单独设置 / 清除（null）工作目录；目录须存在；不改 updated_at */
export const setWorkDir = (id: number, dir: string | null) => invoke<Memo>("set_work_dir", { id, dir });
/** 其他条目用过的工作目录，最近的在前 */
export const listWorkDirs = () => invoke<string[]>("list_work_dirs");
export const workDirInfo = (dir: string) => invoke<{ exists: boolean; git: boolean }>("work_dir_info", { dir });
/** 在资源管理器中打开任务的工作目录 */
export const openWorkDir = (id: number) => invoke<void>("open_work_dir", { id });
export const claudeOpenSession = (id: number) => invoke<void>("claude_open_session", { id });
export const claudeNewSession = (id: number, dir: string, prompt: string) => invoke<Memo>("claude_new_session", { id, dir, prompt });
export const aiPrefillFinish = (id: number) => invoke<FinishPrefill>("ai_prefill_finish", { id });

// ---- §17 MCP：注册到 Claude Code ----

export interface McpStatus {
  /** 未检测到 Claude Code 时为 null */
  claude_path: string | null;
  registered: boolean;
  /** `claude mcp get workmemo` 的 Scope / Status / Command / Args */
  scope: string;
  health: string;
  command: string;
  args: string;
  /** 当前程序路径（注册时使用） */
  exe: string;
  /** 已注册的命令就是当前程序 + --mcp */
  matches: boolean;
  debug: boolean;
  /** 给其他客户端的配置片段 */
  config_json: string;
  error: string;
}
export const mcpStatus = () => invoke<McpStatus>("mcp_status");
/** claude mcp add --scope user workmemo -- <当前程序> --mcp（已注册则先移除） */
export const mcpRegister = () => invoke<McpStatus>("mcp_register");
export const mcpUnregister = () => invoke<McpStatus>("mcp_unregister");

// ---- 会议转写模型：下载 / 手动导入（存到 <app_data_dir>/models） ----

export interface ModelState {
  id: string;
  name: string;
  ready: boolean;
}
export interface ModelStatus {
  dir: string;
  models: ModelState[];
}
export interface ModelProgress {
  id: string;
  received: number;
  /** 服务器未给出大小时为 0 */
  total: number;
}
export const modelStatus = () => invoke<ModelStatus>("model_status");
/** 依次下载未就绪的模型，进度经 onModelProgress 推送 */
export const modelDownload = () => invoke<ModelStatus>("model_download");
/** 从目录导入模型文件，返回导入的模型名称 */
export const modelImport = (dir: string) => invoke<string[]>("model_import", { dir });
export const onModelProgress = (cb: (p: ModelProgress) => void) => listen<ModelProgress>("model://progress", (e) => cb(e.payload));

// ---- 会议记录（设计文档第 19 节） ----

export type MeetingStatus = "recording" | "processing" | "done" | "failed";
export interface Meeting {
  id: number;
  title: string;
  project_id: number | null;
  started_at: string;
  ended_at: string | null;
  duration_ms: number;
  /** <id>.wav，播放地址见 meetingAudioUrl */
  audio_file: string;
  status: MeetingStatus;
  summary: string | null;
  todos_json: string | null;
  /** 参会人数（离线分离按此聚类），未填为 null 时自动判断 */
  speaker_count: number | null;
  created_at: string;
}
export interface MeetingSpeaker {
  id: number;
  idx: number;
  label: string;
  person_id: number | null;
}
export interface MeetingSegment {
  id: number;
  start_ms: number;
  end_ms: number;
  text: string;
  speaker_idx: number | null;
}
export interface MeetingDetail {
  meeting: Meeting;
  speakers: MeetingSpeaker[];
  segments: MeetingSegment[];
}
/** 新建会议并开始录音与实时转写（同一时间只能有一个录音；转写模型未就绪时报错且不录音） */
export const meetingStart = (title: string, projectId?: number | null, speakerCount?: number | null) =>
  invoke<Meeting>("meeting_start", { title, projectId, speakerCount });
/** 停止录音；返回时 status 为 processing，离线校正说话人在后台进行（见 onMeetingState / onMeetingCorrected） */
export const meetingStop = (id: number) => invoke<Meeting>("meeting_stop", { id });
/** 重新离线校正说话人（如填了正确人数）；speakerCount 覆盖已存人数，null 为自动判断。录音中或校正中报错 */
export const meetingRediarize = (id: number, speakerCount?: number | null) =>
  invoke<Meeting>("meeting_rediarize", { id, speakerCount });
export const meetingList = () => invoke<Meeting[]>("meeting_list");
/** 后端实际在录音的会议 id，没有为 null */
export const meetingRecordingId = () => invoke<number | null>("meeting_recording_id");
export const meetingGet = (id: number) => invoke<MeetingDetail>("meeting_get", { id });
export const meetingRename = (id: number, title: string) => invoke<Meeting>("meeting_rename", { id, title });
/** 说话人改名 / 关联人员，整场会议生效；label 留空恢复默认「说话人N」，personId 为 null 取消关联 */
export const meetingSpeakerSet = (meetingId: number, idx: number, label: string | null, personId: number | null) =>
  invoke<MeetingSpeaker>("meeting_speaker_set", { meetingId, idx, label, personId });
/** 删除会议记录及录音文件；录音中不能删 */
export const meetingDelete = (id: number) => invoke<void>("meeting_delete", { id });
/** 录音约每 100ms 推送一次电平（rms 0..1） */
export const onMeetingLevel = (cb: (p: { meetingId: number; rms: number }) => void) =>
  listen<{ meetingId: number; rms: number }>("meeting://level", (e) => cb(e.payload));
/** 开头约 3 秒全是 0：多为 Windows 隐私设置禁止了麦克风，提示用户打开 ms-settings:privacy-microphone */
export const onMeetingSilent = (cb: (p: { meetingId: number }) => void) =>
  listen<{ meetingId: number }>("meeting://silent", (e) => cb(e.payload));
/** 实时转写的一句（时间相对录音开始，毫秒） */
export interface MeetingSegmentEvent {
  meetingId: number;
  id: number;
  startMs: number;
  endMs: number;
  text: string;
  speakerIdx: number | null;
  speakerLabel: string | null;
}
/** 实时粗标新建的说话人（label 形如「说话人1」） */
export interface MeetingSpeakerEvent {
  meetingId: number;
  idx: number;
  label: string;
}
/**
 * stopped：录音被动停止（麦克风中途断开），已录内容已按正常停止保存；
 * processing：离线校正中，progress 0..1（约 500ms 一次）；done / failed：校正结束，失败原因在 reason（实时标签保留）
 */
export interface MeetingStateEvent {
  meetingId: number;
  status: "stopped" | "processing" | "done" | "failed";
  reason: string;
  progress?: number;
}
export const onMeetingSegment = (cb: (p: MeetingSegmentEvent) => void) =>
  listen<MeetingSegmentEvent>("meeting://segment", (e) => cb(e.payload));
export const onMeetingSpeaker = (cb: (p: MeetingSpeakerEvent) => void) =>
  listen<MeetingSpeakerEvent>("meeting://speaker", (e) => cb(e.payload));
export const onMeetingState = (cb: (p: MeetingStateEvent) => void) =>
  listen<MeetingStateEvent>("meeting://state", (e) => cb(e.payload));
/** 离线校正已写入说话人与片段，重新 meetingGet */
export const onMeetingCorrected = (cb: (p: { meetingId: number }) => void) =>
  listen<{ meetingId: number }>("meeting://corrected", (e) => cb(e.payload));
/** <audio> 播放地址（wmrec 协议，支持拖动） */
/** 会议待办（meeting.todos_json 的一项，第 19.7 节）；owner / project 为清单名称，转为任务后 memo_id 有值 */
export interface MeetingTodo {
  index: number;
  title: string;
  content: string;
  owner: string | null;
  project: string | null;
  due_date: string | null;
  quote: string | null;
  start_ms: number | null;
  memo_id: number | null;
}
/** 转为任务前改过的字段（整组覆盖待办里的值） */
export interface MeetingTodoOverrides {
  title: string;
  person_id: number | null;
  project_id: number | null;
  due_date: string | null;
}
/** AI 生成纪要与待办（覆盖原有的），返回更新后的会议；只有完成（done）的会议可以生成 */
export const meetingSummarize = (id: number) => invoke<Meeting>("meeting_summarize", { id });
/** 把一项待办转为任务；已转过的直接返回那条任务 */
export const meetingTodoToMemo = (meetingId: number, index: number, overrides?: MeetingTodoOverrides) =>
  invoke<Memo>("meeting_todo_to_memo", { meetingId, index, overrides });
export const meetingAudioUrl = (id: number) =>
  /Windows|Android/i.test(navigator.userAgent) ? `http://wmrec.localhost/${id}.wav` : `wmrec://localhost/${id}.wav`;

// ---- Agent 对话（3.6，设计文档 5.3 / 第 9 节） ----

export interface AgentChange {
  field: string;
  before: string;
  after: string;
  /** 清单外的新项目/人员，确认后新建 */
  is_new?: boolean;
}
export interface AgentItem {
  op: "create" | "update" | "status" | "delete" | "dict";
  memo_id?: number;
  title: string;
  changes: AgentChange[];
  /** 同步的禅道任务 → 已完成：确认前填本次消耗工时 */
  needs_hours?: boolean;
}
export interface AgentCard {
  action_id: string;
  items: AgentItem[];
  state: "pending" | "done" | "cancelled" | "failed";
  error?: string;
}
/** card：确认卡（含已执行/已取消的历史）；notice：系统提示（步数超限、回复失败） */
export interface AgentMsg {
  role: "user" | "assistant" | "card" | "notice";
  text: string;
  card?: AgentCard;
}
export interface AgentView {
  messages: AgentMsg[];
  pending: { action_id: string; items: AgentItem[] } | null;
}
export const agentSend = (text: string) => invoke<AgentView>("agent_send", { text });
/** hours：同步的禅道任务 memo_id → 本次消耗工时 */
export const agentConfirm = (actionId: string, approve: boolean, hours?: Record<string, number>) =>
  invoke<AgentView>("agent_confirm", { actionId, approve, hours });
export const agentReset = () => invoke<void>("agent_reset");

/** 预置厂商（设计文档 5.1，2026-12-14 核实） */
export const VENDORS: Record<string, { label: string; base_url: string; model: string }> = {
  deepseek: { label: "DeepSeek（默认）", base_url: "https://api.deepseek.com", model: "deepseek-flash" },
  qwen: { label: "通义千问 Qwen", base_url: "https://dashscope.aliyuncs.com/compatible-mode/v1", model: "qwen3.8-flash" },
  kimi: { label: "Kimi", base_url: "https://api.moonshot.cn/v1", model: "kimi-k3" },
};

export const TYPE_LABEL: Record<MemoType, string> = { task: "工作事项", requirement: "需求" };
export const STATUS_LABEL: Record<MemoStatus, string> = {
  todo: "待处理",
  doing: "进行中",
  done: "已完成",
  shelved: "已搁置",
};
export const PRIORITY_LABEL: Record<Priority, string> = { high: "高", medium: "中", low: "低" };

/** 按设计文档 3.2 的流转规则给出可选状态（含当前状态） */
export const NEXT_STATUS: Record<MemoStatus, MemoStatus[]> = {
  todo: ["todo", "doing", "shelved"],
  doing: ["doing", "done", "shelved"],
  done: ["done", "todo"],
  shelved: ["shelved", "todo"],
};
