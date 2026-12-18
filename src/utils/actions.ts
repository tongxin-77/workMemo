// 行 / 卡片右键菜单与详情抽屉的可用操作：纯函数（无运行时依赖，npm test 直接测）
import type { Memo, MemoStatus } from "../api";
import { canPush } from "./push.ts";
import { idChip } from "./sync.ts";

const STATUSES: MemoStatus[] = ["todo", "doing", "done", "shelved"];

export interface ActionCtx {
  zentaoReady: boolean;
  /** 本机装了 Claude Code */
  hasClaude: boolean;
}

/**
 * statuses：可直接改成的状态（与看板拖动一致，除当前状态外都可选）；
 * claude：已关联会话 → open，未关联 → new，没装 Claude → null；folder：有工作目录；push：可同步到禅道；
 * copyId：复制的 ID（与列表小标一致）
 */
export function memoActions(m: Memo, c: ActionCtx) {
  return {
    statuses: STATUSES.filter((s) => s !== m.status),
    claude: c.hasClaude ? (m.claude_session_id ? "open" : "new") : null,
    folder: !!m.work_dir,
    push: canPush(m, c.zentaoReady),
    copyId: idChip(m).text,
  } as const;
}
