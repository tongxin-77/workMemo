// 内容 / 备注的 Markdown 渲染（详情抽屉、编辑弹窗预览）。纯函数，npm test 直接测。
// 备注可引用本机图片附件 ![image](att:<文件名>)，见 src-tauri/src/attach.rs；内容字段会同步到飞书/禅道，不支持附件图片。
// html: false → 原文中的任何 HTML（含 <script>）都被转义成文字；markdown-it 自带的 validateLink
// 拒绝 javascript: / vbscript: / file: / 非图片 data: 链接，故输出可以直接 v-html。
import MarkdownIt from "markdown-it";

const md = new MarkdownIt({ html: false, linkify: true, breaks: true });

// 链接一律交给系统浏览器（组件里拦截点击），这里只做标记，防止 webview 自己跳转
const linkOpen = md.renderer.rules.link_open ?? ((t, i, o, _e, s) => s.renderToken(t, i, o));
md.renderer.rules.link_open = (tokens, idx, opts, env, self) => {
  tokens[idx].attrSet("target", "_blank");
  tokens[idx].attrSet("rel", "noopener noreferrer");
  return linkOpen(tokens, idx, opts, env, self);
};

// 图片：只放行备注附件 att:<文件名>（改写成 wmatt 协议地址）和 https；其余（http、data:、file: 等）显示为替代文字
const ATT = /^att:([A-Za-z0-9_-]{1,64}\.(?:png|jpe?g|gif|webp))$/;
const esc = (s: string) => s.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;").replace(/"/g, "&quot;");

/** 附件目录（条目 id，新建时为 _tmp）对应的地址前缀；Windows / Android 上自定义协议是 http://<协议>.localhost/ */
export function attBase(dir: string, windows = /Windows|Android/i.test(globalThis.navigator?.userAgent ?? "")) {
  return windows ? `http://wmatt.localhost/${dir}/` : `wmatt://localhost/${dir}/`;
}

/** 图片地址放行规则：att:<合法文件名>（需给出 base）→ base + 文件名；https 原样；其他 null */
export function imageSrc(src: string, base?: string) {
  const m = ATT.exec(src);
  if (m) return base ? base + m[1] : null;
  return /^https:\/\/[^\s]+$/i.test(src) ? src : null;
}

md.renderer.rules.image = (tokens, idx, opts, env, self) => {
  const t = tokens[idx];
  const alt = self.renderInlineAsText(t.children ?? [], opts, env);
  const raw = String(t.attrGet("src") ?? "");
  const url = imageSrc(raw, (env as { attBase?: string } | undefined)?.attBase);
  if (!url) return `<span class="img-off" title="此图片地址不受支持">[图片${alt ? "：" + esc(alt) : ""}]</span>`;
  const att = ATT.exec(raw)?.[1];
  return `<img src="${esc(url)}" alt="${esc(alt)}" loading="lazy"${att ? ` data-att="${att}"` : ""}>`;
};

/** 渲染为 HTML；“- [ ] / - [x]”显示为勾选框（原文中的 < 已被转义，正则只会命中渲染器生成的 <li>）。
 *  attBase：备注附件地址前缀（见 attBase()），不给则 att: 图片不显示 */
export function renderMarkdown(src: string, attBase?: string) {
  return md
    .render(src, { attBase })
    .replace(/<li>(<p>)?\[([ xX])\] /g, (_, p, c) => `<li class="task">${p ?? ""}<span class="cbx${c === " " ? "" : " on"}" aria-hidden="true"></span>`);
}

/** 点击了渲染结果里的哪个外部链接：只认 http(s) 与 mailto，其他返回 null */
export function externalHref(target: EventTarget | null) {
  const a = (target as Element | null)?.closest?.("a[href]");
  const href = a?.getAttribute("href") ?? "";
  return /^(https?:|mailto:)/i.test(href) ? href : null;
}
