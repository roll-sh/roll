/**
 * What a window shows when roll can't be reached (no network, a self-hosted roll that's down):
 * the pages come from the web, so without this the window would stay black. A page of its own as
 * a data: URL (no origin, no scripts); main.ts loads the real one once roll answers.
 */
import { horizonSvg } from "@roll/brand/geometry";

/** ERR_ABORTED (superseded by another navigation) and ERR_BLOCKED_BY_CLIENT aren't failures. */
export const isUnreachable = (code: number): boolean => code !== 0 && code !== -3 && code !== -20;

export const isOfflinePage = (url: string): boolean => url.startsWith("data:text/html");

const escape = (s: string) => s.replace(/[&<>"]/g, (c) => `&#${c.charCodeAt(0)};`);

/** The page's colours are the dashboard's (`globals.css`, `[data-agents]`): it stands in for it. */
export function offlinePage(url: string): string {
  const html = `<!doctype html><meta charset="utf-8"><title>roll</title><style>
:root{color-scheme:light dark;--bg:light-dark(#f1f1f2,#08090a);--fg:light-dark(#0a0a0a,#f7f8f8);--muted:light-dark(#5a5a5a,#989da6);--line:light-dark(#dcdcdc,#2e2e2e)}
body{margin:0;height:100vh;display:grid;place-content:center;justify-items:center;background:var(--bg);color:var(--fg);font:13px/1.5 system-ui,sans-serif;-webkit-app-region:drag;user-select:none;cursor:default}
h1{margin:20px 0 4px;font-size:15px;font-weight:600;letter-spacing:-.02em}p{margin:0;color:var(--muted)}
a{margin-top:18px;padding:6px 12px;border:1px solid var(--line);border-radius:8px;color:var(--fg);text-decoration:none;-webkit-app-region:no-drag}
</style>${horizonSvg({ color: "currentColor", size: 44 })}<h1>Can’t reach roll</h1><p>${escape(new URL(url).host)} isn’t answering. Trying again.</p><a href="${escape(url)}">Try now</a>`;
  return `data:text/html;charset=utf-8,${encodeURIComponent(html)}`;
}
