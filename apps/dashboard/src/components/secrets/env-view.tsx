import { ArrowLeft, Clock, Copy, CornerDownRight, Dices, Download, Folder, FolderPlus, Globe, History, Import as ImportIcon, Inbox, Link2, Lock, MoreHorizontal, Pencil, Plus, RotateCw, Search, Send, ShieldAlert, SlidersHorizontal, Trash2, Upload, User, Users } from "lucide-react";
import { copyText } from "@/lib/clipboard";
import { showNotice } from "@/lib/notice";
import { confirmAction } from "../confirm-dialog";
import { useCallback, useDeferredValue, useEffect, useMemo, useRef, useState, type KeyboardEvent as ReactKeyboardEvent, type ReactNode } from "react";
import { usePollLoop } from "@/lib/use-poll-loop";
import { Link } from "@/components/link";
import { canRotate, needsApproval, offered, SECRET_KEY, TAG, type Action, type Batch, type Environment, type ExportFormat, type Import, type KeyInsight, type Op, type Secret, type SecretType } from "@/lib/secrets-api";
import { decoyUse } from "@/lib/secrets-decoy";
import { generateValue } from "@/lib/secrets-generate";
import { childPath, folderName } from "@/lib/secrets-grid";
import { rollRef } from "@/lib/secrets-ref";
import { misfit } from "@/lib/secrets-required";
import { Menu, MenuItem, MenuPopup, MenuSeparator, MenuShortcut, MenuSub, MenuSubPopup, MenuSubTrigger, MenuTrigger } from "../agents/ui/menu";
import { Segmented } from "../agents/ui/toggle-group";
import { FolderCrumbs } from "./folders";
import { TotpCheck } from "./totp-check";
import { FolderPolicyChip } from "./folder-policy";
import { useSlashFocus } from "./grid";
import type { Drawer } from "./history";
import { ImportsPanel } from "./imports";
import { RefInput, useRefSource, useRefWarnings, type RefSource } from "./ref-input";
import type { RequestTarget } from "./request-dialog";
import type { ShareSource } from "./share-dialog";
import { Activity } from "./activity";
import { BulkBar } from "./bulk";
import { whenOpened } from "../lazy-dialogs";
import { ApprovalOffer, openRequests, RequestsPanel, type Pending } from "./requests";
import { secretsHref, useSecrets } from "./secrets-page";
import { ago, button, Chip, CommentMark, dangerButton, ErrorNote, errorText, ExpiryMark, field, ghost, iconButton, label, LinkChip, offscreenRow, PersonalMark, primary, RefMark, Reveal, saveText, TotpCode, sized, SourceMark, Teach, textareaField, until, useLoad, useRowWindow, Warnings } from "./ui";

// The view's dialogs and the history drawer open on a click: each loads once the page is idle or
// when it's first opened (components/lazy-dialogs.tsx), not with the page.
const HistoryDrawer = whenOpened(() => import("./history").then((m) => m.HistoryDrawer), (p) => p.drawer !== null);
const HostsDialog = whenOpened(() => import("./hosts-dialog").then((m) => m.HostsDialog), (p) => p.open);
const ReachDialog = whenOpened(() => import("./reach-dialog").then((m) => m.ReachDialog), (p) => p.open);
const EsoDialog = whenOpened(() => import("./eso-dialog").then((m) => m.EsoDialog), (p) => p.open);
const ImportDialog = whenOpened(() => import("./import-dialog").then((m) => m.ImportDialog), (p) => p.open);
const ShareDialog = whenOpened(() => import("./share-dialog").then((m) => m.ShareDialog), (p) => p.source !== null);
const RequestDialog = whenOpened(() => import("./request-dialog").then((m) => m.RequestDialog), (p) => p.target !== null);
const LinkDialog = whenOpened(() => import("./link-dialog").then((m) => m.LinkDialog), (p) => p.open);
const DecoyDialog = whenOpened(() => import("./decoy-dialog").then((m) => m.DecoyDialog), (p) => p.open);

/**
 * One environment: its folder's secrets (inline edit, reveal, add, delete, overrides), requests and history.
 * `compact` is the canvas's panel: the environment is already named by the panel's tabs, so the
 * page's heading and its two bars become one (filter, paste, link, new), with the rest under More
 * and the folders' line shown only where there are folders.
 */
export function EnvView({ env, compact = false }: { env: Environment; compact?: boolean }) {
  const { api, search, go, project, reloadEnvs, standard } = useSecrets();
  const path = search.path || "/";
  const tab = search.tab === "requests" ? "requests" : search.tab === "activity" ? "activity" : "secrets";
  const list = useLoad(() => api.secrets(env.slug, path), [api, env.slug, path]);
  const folders = useLoad(() => api.folders(env.slug, path), [api, env.slug, path]);
  // Every request still waiting on someone: a review, an Apply or a Reopen (the Requests tab's Open).
  const open = useLoad(() => openRequests(api, env.slug), [api, env.slug]);
  const imports = useLoad(() => api.imports(env.slug, path), [api, env.slug, path]);
  // Last changes and reads (from the audit log): one call per folder view.
  const insights = useLoad(() => api.insights(env.slug, path), [api, env.slug, path]);
  const insightOf = useMemo(() => new Map((insights.data?.keys ?? []).map((k) => [k.key, k])), [insights.data]);
  // What a teammate, a sync or an approved request changed shows without a reload: read again,
  // quietly, when the tab comes back and once a minute while it's visible (Vercel's refetch on focus).
  const quiet = useRef<() => void>(() => {});
  quiet.current = () => {
    list.refresh();
    folders.refresh();
    open.refresh();
    imports.refresh();
  };
  // The first pass is the loads above: only what follows reads again.
  const first = useRef(true);
  usePollLoop(
    useCallback(async () => {
      if (first.current) first.current = false;
      else quiet.current();
    }, []),
    60_000,
  );
  const [unread, setUnread] = useState(false);
  /** The imports panel, open with one import picked out (an imported key's source was clicked). */
  const [importsOpen, setImportsOpen] = useState<{ highlight: Import | null } | null>(null);
  const [query, setQuery] = useState("");
  /** The compact bar's folders line, asked for from More (it shows by itself once there are folders). */
  const [foldersOpen, setFoldersOpen] = useState(false);
  // `?add=secret` / `?add=paste`: an empty project's buttons open the form or the paste dialog here.
  const [adding, setAdding] = useState(search.add === "secret");
  const [importing, setImporting] = useState(search.add === "paste");
  const [reaching, setReaching] = useState<string | null>(null);
  const [binding, setBinding] = useState<string | null>(null);
  const [pulling, setPulling] = useState(false);
  const [linking, setLinking] = useState(false);
  const [decoying, setDecoying] = useState(false);
  const [drawer, setDrawer] = useState<Drawer | null>(null);
  const [sharing, setSharing] = useState<ShareSource | null>(null);
  const [asking, setAsking] = useState<RequestTarget | null>(null);
  /** Selected rows (`key:type`), and the last one clicked, for shift-click ranges. */
  const [selected, setSelected] = useState<Set<string>>(() => new Set());
  const anchor = useRef<string | null>(null);
  const [pending, setPending] = useState<Pending | null>(null);
  /** A write a 409 `confirm_required` held back: linking a public certificate whose key a protected environment shares. */
  const [confirming, setConfirming] = useState<Pending | null>(null);
  const [error, setError] = useState<string | null>(null);
  /** What the last action did; `seq`: the change it made, a click away in the history. */
  const [note, setNote] = useState<{ text: string; warnings: string[]; seq?: number } | null>(null);
  const filter = useRef<HTMLInputElement>(null);
  useSlashFocus(filter);
  const canRef = useRef<(a: Action) => boolean>(() => true);

  // Opened once: a reload doesn't open it again.
  useEffect(() => {
    if (search.add) go({ ...search, add: undefined }, true);
  }, []);

  // `n` adds a secret, `h` opens the history (not while typing).
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      const t = e.target as HTMLElement | null;
      if (e.defaultPrevented || e.metaKey || e.ctrlKey || e.altKey || t?.closest("input, textarea, [contenteditable], [role=dialog]")) return;
      if (e.key === "n") {
        if (!canRef.current("write")) return;
        e.preventDefault();
        setAdding(true);
      } else if (e.key === "h") setDrawer({ kind: "changes" });
      else if (e.key === "Escape") setSelected(new Set());
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, []);

  const secrets = list.data ?? [];
  const keys = useMemo(() => new Set(secrets.map((s) => s.key)), [secrets]);
  const refSource = useRefSource(env.slug, keys);
  // The filter follows typing at its own pace: the box stays responsive with thousands of keys,
  // and the list is filtered once per settled query, not on every render.
  const filterText = useDeferredValue(query);
  const unreadKeys = useMemo(() => new Set(secrets.filter((s) => { const k = insightOf.get(s.key); return !!k && unread90(k); }).map((s) => s.key)), [secrets, insightOf]);
  const isUnread = (s: Secret) => unreadKeys.has(s.key);
  const unreadCount = secrets.filter(isUnread).length;
  const shown = useMemo(() => {
    const words = filterText.toLowerCase().split(/\s+/).filter(Boolean);
    // A key's shared row and your override under it show together: either one matching shows both.
    const hits = new Set(secrets.filter((s) => words.every((w) => s.key.toLowerCase().includes(w) || s.comment.toLowerCase().includes(w) || s.tags.some((t) => t.includes(w)))).map((s) => s.key));
    return secrets.filter((s) => (!unread || unreadKeys.has(s.key)) && hits.has(s.key));
  }, [secrets, filterText, unread, unreadKeys]);
  // Thousands of rows mount a page at a time; a row the address names is mounted to scroll to.
  const rows = useRowWindow(shown.length, `${env.slug}\n${path}\n${filterText}\n${unread}`, search.key ? shown.findIndex((s) => s.key === search.key) : -1);
  const childFolders = folders.data?.folders ?? [];
  // What the caller may do here: only that is offered (the server still decides every request).
  const can = useMemo(() => offered(folders.data?.can), [folders.data]);
  // What acts on the whole environment (a rollback) or project (a decoy, who can read a key): a
  // caller with rights on this folder alone isn't offered it.
  const canEnv = useMemo(() => offered(folders.data?.can_environment), [folders.data]);
  const canProject = useMemo(() => offered(folders.data?.can_project), [folders.data]);
  /** Keys whose shared row the list answers above the caller's override. */
  const overridden = useMemo(() => new Set(secrets.filter((s) => s.overridden).map((s) => s.key)), [secrets]);
  const rowId = (s: Secret) => `${s.key}:${s.type}`;
  canRef.current = can;
  const selectable = can("write") || can("delete") ? shown.filter((s) => s.source.kind === "own") : [];
  const picked = secrets.filter((s) => selected.has(rowId(s)));
  useEffect(() => {
    setSelected(new Set());
    anchor.current = null;
  }, [env.slug, path]);
  const select = (s: Secret, on: boolean, range: boolean) => {
    const id = rowId(s);
    const ids = selectable.map(rowId);
    const from = anchor.current ? ids.indexOf(anchor.current) : -1;
    const span = range && from >= 0 ? ids.slice(Math.min(from, ids.indexOf(id)), Math.max(from, ids.indexOf(id)) + 1) : [id];
    anchor.current = id;
    setSelected((cur) => {
      const next = new Set(cur);
      for (const x of span) on ? next.add(x) : next.delete(x);
      return next;
    });
  };
  const p = path === "/" ? undefined : path;

  const refresh = () => {
    list.reload();
    folders.reload();
    insights.reload();
    reloadEnvs();
  };

  /** Runs a write; a protected environment's 409 turns into an offer to open a change request with the same operations. */
  const write = async (run: () => Promise<{ warnings?: string[]; change?: { seq: number } | null }>, batch: Batch, done: string): Promise<boolean> => {
    setError(null);
    try {
      const r = await run();
      setNote(r.change ? { text: done, warnings: r.warnings ?? [], seq: r.change.seq } : { text: `${done} · nothing changed`, warnings: r.warnings ?? [] });
      refresh();
      return true;
    } catch (e) {
      if (needsApproval(e)) setPending({ batch, why: e.message, label: done });
      else if ((e as { code?: string }).code === "confirm_required") setConfirming({ batch, why: errorText(e), label: done });
      else setError(errorText(e));
      // Someone changed it since it was shown: show what's there now.
      if ((e as { code?: string }).code === "stale") refresh();
      return false;
    }
  };

  const exportAs = async (format: ExportFormat) => {
    setError(null);
    try {
      const ext = { dotenv: ".env", shell: ".sh", json: ".json", yaml: ".yaml", docker: ".docker.env", kubernetes: ".secret.yaml" }[format];
      saveText(`${project.name}.${env.slug}${ext}`, await api.exportText(env.slug, format, path));
    } catch (e) {
      setError(errorText(e));
    }
  };

  const exports = can("reveal") && (
    <>
      {(["dotenv", "json", "shell", "yaml", "docker", "kubernetes"] as const).map((f) => (
        <MenuItem key={f} onClick={() => exportAs(f)}>
          {{ dotenv: ".env", json: "json", shell: "shell", yaml: "yaml", docker: "Docker env file", kubernetes: "Kubernetes Secret" }[f]} <span className="ml-auto text-[10.5px] text-subtle">audited</span>
        </MenuItem>
      ))}
      <MenuItem onClick={() => setPulling(true)}>External Secrets Operator…</MenuItem>
    </>
  );
  const folderBits = (
    <>
      <FolderCrumbs path={path} onPath={(np) => go({ env: env.slug, path: np === "/" ? undefined : np })} />
      <FolderPolicyChip env={env} path={path} />
      {childFolders.map((f) => (
        <button key={f.path} onClick={() => go({ env: env.slug, path: f.path })} className="inline-flex h-6 items-center gap-1 rounded-md border border-line-2 px-1.5 text-[11.5px] text-muted transition-colors hover:border-line-3 hover:text-fg" title={`${f.secrets} secrets, ${f.folders} folders`}>
          <Folder className="size-3.5" /> {f.name || folderName(f.path)}
          <span className="font-mono text-[10px] text-subtle">{f.secrets}</span>
        </button>
      ))}
      <button
        onClick={() => setImportsOpen((o) => (o ? null : { highlight: null }))}
        aria-expanded={!!importsOpen}
        className={`inline-flex h-6 items-center gap-1 rounded-md px-1.5 text-[11.5px] transition-colors hover:bg-fg/[0.05] hover:text-fg ${importsOpen ? "bg-fg/[0.05] text-fg" : "text-muted"}`}
        title="Folders whose keys show up here"
      >
        <ImportIcon className="size-3.5" /> Imports
        {!!imports.data?.length && <span className="font-mono text-[10px] text-subtle">{imports.data.length}</span>}
      </button>
    </>
  );
  // A folder and everything under it, as one change in its history (`DELETE …/folders`): its name
  // typed first, as GitHub asks before a repository goes. Always: the list shown can be a moment
  // old or not read, and other people's personal values under it go too without being listed.
  const deletable = path !== "/" && can("delete");
  const deleteFolder = async () => {
    const sure = await confirmAction(`Delete ${path} in ${env.name}? Every key in it and in the folders under it goes, other people's personal values too, as one change in its history.`, {
      word: folderName(path),
    });
    if (!sure) return;
    try {
      await api.deleteFolder(env.slug, path);
      showNotice({ text: `Deleted ${path} in ${env.name}.` });
      const parent = path.replace(/\/[^/]+\/?$/, "");
      go({ env: env.slug, path: parent || undefined });
    } catch (e) {
      setError(errorText(e));
    }
  };
  const newFolder = can("write") && <NewFolder path={path} onCreate={(np) => api.createFolder(env.slug, np).then(() => go({ env: env.slug, path: np }), (e) => setError(errorText(e)))} />;
  const unreadChip = insights.data && (unreadCount > 0 || unread) && (
    <Chip on={unread} onClick={() => setUnread((u) => !u)} title="Keys nobody revealed, exported, resolved or synced in 90 days: candidates to clean up">
      Not read in 90 days <span className="font-mono text-[10px] text-subtle">{unreadCount}</span>
    </Chip>
  );
  const filterBox = (cls: string) => (
    <label className={`flex h-7 items-center gap-1.5 rounded-md border border-line-2 px-2 text-subtle focus-within:border-accent/60 ${cls}`}>
      <Search className="size-3.5" />
      <input ref={filter} value={query} onChange={(e) => setQuery(e.target.value)} placeholder="Filter" aria-label="Filter secrets" className="min-w-0 flex-1 bg-transparent font-mono text-[12px] text-fg outline-none placeholder:font-sans placeholder:text-subtle" />
      <kbd className="font-mono text-[10px]">/</kbd>
    </label>
  );
  const askValue = () => setAsking({ env: env.slug, path, needsApproval: env.protected });
  const about =
    env.kind === "ephemeral" ? (
      <span>
        Preview of <b className="font-medium text-soft">{env.base}</b>: keys it doesn't set come from there
        {env.expires_at ? ` · expires ${until(env.expires_at)}` : ""}
      </span>
    ) : env.protected ? (
      <span className="flex items-center gap-1">
        {/* With no approvals asked for (a new project's production), whoever may write here writes at once (docs/secrets.md, "Protected environments and approvals"). */}
        <Lock className="size-3.5" />{" "}
        {env.approvals > 0
          ? `Protected: writes open a change request (${env.approvals} ${env.approvals > 1 ? "approvals" : "approval"})`
          : "Protected: checks, sandboxes and previews never reach it; writes apply at once"}
      </span>
    ) : null;
  // The folders' line, in the compact bar: only where there's something on it.
  const folderLine = foldersOpen || path !== "/" || childFolders.length > 0 || !!imports.data?.length || !!importsOpen || unreadCount > 0 || unread;

  return (
    <div className="flex min-h-full">
      <div className="min-w-0 flex-1">
        {compact ? (
          <div className="sticky top-0 z-10 border-b border-line bg-sheet">
            <div className="flex flex-wrap items-center gap-1.5 px-3 py-2">
              {tab === "secrets" ? (
                filterBox("min-w-40 flex-1 bg-canvas")
              ) : (
                <button className={`${ghost} mr-auto -ml-1 font-medium text-fg`} onClick={() => go({ env: env.slug, path: p }, true)} title="Back to the secrets">
                  <ArrowLeft className="size-3.5 text-muted" /> {tab === "requests" ? "Change requests" : "Activity"}
                </button>
              )}
              {tab === "secrets" && !!open.data?.length && (
                <button className={button} onClick={() => go({ env: env.slug, path: p, tab: "requests" }, true)} title="Change requests waiting for approval, ready to apply, or rejected">
                  <span className="grid h-4 min-w-4 place-items-center rounded-full bg-accent/15 px-1 font-mono text-[10px] text-accent">{open.data.length}</span> open
                </button>
              )}
              {can("write") && (
                <button className={button} onClick={() => setImporting(true)}>
                  <Upload className="size-3.5" /> Paste .env
                </button>
              )}
              {can("admin") && (
                <button className={button} onClick={() => setLinking(true)}>
                  <Link2 className="size-3.5" /> Link a resource
                </button>
              )}
              <Menu>
                <MenuTrigger className="grid size-7 shrink-0 place-items-center rounded-md border border-line-2 bg-raised text-muted inset-shadow-highlight transition-colors duration-150 hover:border-line-3 hover:text-fg" aria-label="More for this environment">
                  <MoreHorizontal className="size-3.5" />
                </MenuTrigger>
                <MenuPopup align="end" className="w-56">
                  <MenuItem onClick={() => setDrawer({ kind: "changes" })}>
                    <History className="size-3.5" /> History <MenuShortcut>h</MenuShortcut>
                  </MenuItem>
                  <MenuItem onClick={() => go({ env: env.slug, path: p, tab: "activity" }, true)}>
                    <Clock className="size-3.5" /> Activity
                  </MenuItem>
                  <MenuItem onClick={() => go({ env: env.slug, path: p, tab: "requests" }, true)}>
                    <Send className="size-3.5" /> Change requests
                    {!!open.data?.length && <span className="ml-auto font-mono text-[10.5px] text-accent">{open.data.length}</span>}
                  </MenuItem>
                  <MenuSeparator />
                  {exports && (
                    <MenuSub>
                      <MenuSubTrigger>
                        <Download className="size-3.5" /> Export
                      </MenuSubTrigger>
                      <MenuSubPopup className="w-56">{exports}</MenuSubPopup>
                    </MenuSub>
                  )}
                  <MenuItem onClick={() => setFoldersOpen((o) => !o)}>
                    <Folder className="size-3.5" /> Folders and imports
                  </MenuItem>
                  {can("write") && (
                    <MenuItem onClick={askValue}>
                      <Inbox className="size-3.5" /> Request a value…
                    </MenuItem>
                  )}
                  {canProject("admin") && (
                    <MenuItem onClick={() => setDecoying(true)}>
                      <ShieldAlert className="size-3.5" /> Add a decoy…
                    </MenuItem>
                  )}
                  {deletable && (
                    <>
                      <MenuSeparator />
                      <MenuItem variant="destructive" onClick={() => void deleteFolder()}>
                        <Trash2 className="size-3.5" /> Delete this folder…
                      </MenuItem>
                    </>
                  )}
                </MenuPopup>
              </Menu>
              {can("write") && (
                <button
                  className={primary}
                  onClick={() => {
                    if (tab !== "secrets") go({ env: env.slug, path: p }, true);
                    setAdding(true);
                  }}
                  title="Add a secret (n)"
                >
                  <Plus className="size-3.5" /> New secret
                </button>
              )}
            </div>
            {tab === "secrets" && folderLine && (
              <div className="flex flex-wrap items-center gap-2 border-t border-line px-3 py-1.5">
                {folderBits}
                {newFolder}
                <span className="ml-auto" />
                {unreadChip}
              </div>
            )}
            {about && <p className="flex flex-wrap items-center gap-x-2 border-t border-line px-3 py-1.5 text-[11.5px] text-muted">{about}</p>}
          </div>
        ) : (
          <>
        <header className="flex flex-wrap items-center gap-x-3 gap-y-2 px-4 pt-4 pb-3">
          <div className="min-w-0">
            <h1 className="flex items-center gap-2 text-[17px] font-semibold tracking-[-0.03em]">
              {env.name}
              <span className="font-mono text-[11.5px] font-normal tracking-normal text-subtle">{env.slug}</span>
            </h1>
            <p className="mt-0.5 flex flex-wrap items-center gap-x-2 text-[11.5px] text-muted">
              {about}
            </p>
          </div>
          <span className="ml-auto flex flex-wrap items-center gap-1.5">
            {can("write") && (
              <>
                <button className={primary} onClick={() => setAdding((a) => !a)} title="Add a secret (n)">
                  <Plus className="size-3.5" /> Add
                </button>
                <button className={button} onClick={() => setImporting(true)}>
                  <Upload className="size-3.5" /> Paste .env
                </button>
              </>
            )}
            {can("admin") && (
              <button className={button} onClick={() => setLinking(true)}>
                <Link2 className="size-3.5" /> Link a resource
              </button>
            )}
            {exports && (
              <Menu>
                <MenuTrigger className={button} aria-label="Export">
                  <Download className="size-3.5" /> Export
                </MenuTrigger>
                <MenuPopup align="end" className="w-56">
                  {exports}
                </MenuPopup>
              </Menu>
            )}
            <button className={button} onClick={() => setDrawer({ kind: "changes" })} title="History (h)">
              <History className="size-3.5" /> History
            </button>
            {(canProject("admin") || deletable) && (
              <Menu>
                <MenuTrigger className={iconButton} aria-label="More for this folder">
                  <MoreHorizontal className="size-3.5" />
                </MenuTrigger>
                <MenuPopup align="end" className="w-56">
                  {canProject("admin") && (
                    <MenuItem onClick={() => setDecoying(true)}>
                      <ShieldAlert className="size-3.5" /> Add a decoy…
                    </MenuItem>
                  )}
                  {canProject("admin") && deletable && <MenuSeparator />}
                  {deletable && (
                    <MenuItem variant="destructive" onClick={() => void deleteFolder()}>
                      <Trash2 className="size-3.5" /> Delete this folder…
                    </MenuItem>
                  )}
                </MenuPopup>
              </Menu>
            )}
          </span>
        </header>

        <div className="flex flex-wrap items-center gap-2 border-y border-line px-3 py-2">
          <Segmented
            label="Show"
            value={tab}
            onChange={(t) => go({ env: env.slug, path: p, tab: t === "secrets" ? undefined : t }, true)}
            options={[
              { value: "secrets", label: <span className="px-1.5 text-[11.5px]">Secrets</span> },
              {
                value: "requests",
                label: (
                  <span className="flex items-center gap-1 px-1.5 text-[11.5px]">
                    Requests
                    {!!open.data?.length && <span className="grid h-4 min-w-4 place-items-center rounded-full bg-accent/15 px-1 font-mono text-[10px] text-accent">{open.data.length}</span>}
                  </span>
                ),
              },
              { value: "activity", label: <span className="px-1.5 text-[11.5px]">Activity</span> },
            ]}
          />
          {tab === "secrets" && (
            <>
              {folderBits}
              {can("write") && (
                <button onClick={askValue} className="inline-flex h-6 items-center gap-1 rounded-md px-1.5 text-[11.5px] text-muted transition-colors hover:bg-fg/[0.05] hover:text-fg" title="Ask someone outside roll to send this folder's values in">
                  <Inbox className="size-3.5" /> Request a value…
                </button>
              )}
              {newFolder}
              <span className="ml-auto" />
              {unreadChip}
              {filterBox("w-52 bg-panel-2 max-sm:w-full")}
            </>
          )}
        </div>
          </>
        )}

        <div className="space-y-2 px-3 pt-3 empty:hidden">
          <ErrorNote error={error ?? list.error} onDismiss={error ? () => setError(null) : undefined} />
          {pending && (
            <ApprovalOffer
              env={env}
              pending={pending}
              onCancel={() => setPending(null)}
              onOpened={(r) => {
                setPending(null);
                setNote({ text: `Opened change request ${r.id}`, warnings: [] });
                open.reload();
              }}
            />
          )}
          {confirming && (
            <div className="fade-in flex flex-wrap items-start gap-x-3 gap-y-1.5 rounded-lg border border-line bg-panel px-3 py-2 text-[12px]" role="alert">
              <span className="min-w-0 flex-1 text-muted">{confirming.why}</span>
              <button
                className="text-accent hover:underline"
                onClick={() => {
                  const c = confirming;
                  setConfirming(null);
                  const confirm = [...new Set(c.batch.ops.flatMap((o) => (o.op === "set" && o.link?.kind === "public_cert" ? [o.link.ref] : [])))].join(",");
                  void write(() => api.batch(env.slug, { ...c.batch, confirm }), c.batch, c.label);
                }}
              >
                Link anyway
              </button>
              <button onClick={() => setConfirming(null)} className="text-subtle hover:text-fg">
                Cancel
              </button>
            </div>
          )}
          {note && (
            <div className="fade-in flex items-start gap-2 text-[12px] text-muted" role="status">
              <span className="min-w-0 flex-1">
                {note.text}
                {note.seq !== undefined && (
                  <>
                    {" · "}
                    <button className="text-accent hover:underline" onClick={() => setDrawer({ kind: "change", seq: note.seq! })}>
                      change #{note.seq}
                    </button>
                  </>
                )}
                <Warnings items={note.warnings} className="mt-1.5" />
              </span>
              <button onClick={() => setNote(null)} className="text-subtle hover:text-fg" aria-label="Dismiss">
                ×
              </button>
            </div>
          )}
        </div>

        {tab === "secrets" && importsOpen && imports.data && (
          <ImportsPanel
            env={env}
            path={path}
            saved={imports.data}
            highlight={importsOpen.highlight}
            onClose={() => setImportsOpen(null)}
            onSaved={(list) => {
              imports.set(list);
              setNote({ text: list.length ? `Imports saved: ${list.map((i) => `${i.environment}${i.path === "/" ? "" : i.path}`).join(", ")}` : "This folder imports nothing now", warnings: [] });
              refresh();
            }}
          />
        )}
        {tab === "activity" ? (
          <Activity env={env} />
        ) : tab === "requests" ? (
          <RequestsPanel env={env} focus={search.request} onChanged={() => (open.reload(), refresh())} />
        ) : (
          <div className="px-3 pt-2 pb-8">
            {adding && can("write") && (
              <AddSecret
                compact={compact}
                path={path}
                keys={keys}
                refs={refSource}
                onCancel={() => setAdding(false)}
                onAdd={async (op) => {
                  const batch: Batch = { path, ops: [op], message: `added ${op.key}` };
                  const ok = await write(() => api.set(env.slug, op.key, { value: op.op === "set" ? op.value : undefined, comment: op.op === "set" ? op.comment : undefined, tags: op.op === "set" ? op.tags : undefined, type: op.op === "move" ? undefined : op.type }, path), batch, `Added ${op.key}`);
                  if (ok) setAdding(false);
                  return ok;
                }}
              />
            )}
            {list.data && secrets.length === 0 && !adding && childFolders.length > 0 ? (
              // Its keys are all in folders below: say where, not "no secrets yet".
              <p className="flex flex-wrap items-center justify-center gap-1.5 px-4 py-12 text-center text-[12.5px] text-muted">
                No keys in {path} itself: {path === "/" ? `${env.name}'s` : "its"} are in
                {childFolders.map((f) => (
                  <button key={f.path} onClick={() => go({ env: env.slug, path: f.path })} className="inline-flex h-6 items-center gap-1 rounded-md border border-line-2 px-1.5 text-[11.5px] text-fg transition-colors hover:border-line-3">
                    <Folder className="size-3.5" /> {f.name || folderName(f.path)}
                    <span className="font-mono text-[10px] text-subtle">{f.secrets}</span>
                  </button>
                ))}
              </p>
            ) : list.data && secrets.length === 0 && !adding ? (
              <Teach
                login
                title={path === "/" ? `${env.name} has no secrets yet` : `${path} is empty in ${env.name}`}
                cli={[`roll secrets set -p ${project.name} -e ${env.slug} KEY=value`, `roll run -p ${project.name} --env ${env.slug} -- <cmd>`]}
                install
              >
                Add one, paste a .env file, or link a resource so its connection string and credentials stay correct when it changes.{" "}
                {env.protected && env.approvals > 0 ? "Writes here open a change request and apply once it's approved," : "Writes here apply at once,"} each one a change you can roll back.
                {standard.length > 1 && " Compare promotes keys from another environment."} From the CLI:
              </Teach>
            ) : (
              // The table holds its rows only; the bulk bar and select-all sit above it.
              <div className="@container text-[12.5px]">
                {picked.length > 0 && (
                  <BulkBar
                    env={env}
                    path={path}
                    picked={picked}
                    onWrite={write}
                    onNote={(text) => setNote({ text, warnings: [] })}
                    onClear={() => setSelected(new Set())}
                    onDone={() => {
                      setSelected(new Set());
                      refresh();
                    }}
                  />
                )}
                {selectable.length > 1 && (!compact || picked.length > 0) && (
                  <label className="flex h-7 items-center gap-2 px-2 text-[11px] text-subtle">
                    <input
                      type="checkbox"
                      checked={selectable.every((s) => selected.has(rowId(s)))}
                      ref={(el) => {
                        if (el) el.indeterminate = picked.length > 0 && !selectable.every((s) => selected.has(rowId(s)));
                      }}
                      onChange={(e) => setSelected(e.target.checked ? new Set(selectable.map(rowId)) : new Set())}
                      aria-label="Select all"
                      className="accent-[var(--accent)]"
                    />
                    {picked.length ? `${picked.length} of ${selectable.length}` : "Select"}
                    <span className="text-subtle max-sm:hidden">· shift-click a range</span>
                  </label>
                )}
                <div role="table" aria-label={`Secrets in ${env.name}`}>
                  {shown.slice(0, rows.limit).map((s) => (
                    <SecretRow
                      quiet={compact}
                      key={`${s.key}:${s.type}`}
                      env={env}
                      secret={s}
                      path={path}
                      keys={keys}
                      refs={refSource}
                      insight={insightOf.get(s.key)}
                      maxAge={insights.data?.max_age_days ?? env.max_age_days}
                      selected={selected.has(rowId(s))}
                      onSelect={s.source.kind === "own" && selectable.length > 0 ? (on, range) => select(s, on, range) : undefined}
                      focus={search.key === s.key}
                      can={can}
                      onWrite={write}
                      onHistory={() => setDrawer({ kind: "versions", key: s.key, type: s.type })}
                      onShare={() => setSharing({ kind: "secret", env: env.slug, key: s.key, path })}
                      onReach={canProject("admin") ? () => setReaching(s.key) : undefined}
                      onBind={() => setBinding(s.key)}
                      onCopied={(text) => setNote({ text, warnings: [] })}
                      sub={s.type === "personal" && overridden.has(s.key)}
                      credential={s.link ? secrets.filter((x) => x.type === "shared" && x.link?.kind === s.link!.kind && x.link.ref === s.link!.ref && x.link.mode === s.link!.mode).map((x) => x.key) : []}
                      onSource={(src) => (src.kind === "import" ? setImportsOpen({ highlight: { ...(src.project && { project: src.project }), environment: src.environment, path: src.path } }) : go({ env: src.environment, path: p, key: s.key }))}
                    />
                  ))}
                  {rows.sentinel}
                </div>
                {list.data && shown.length === 0 && secrets.length > 0 && <p className="px-2 py-6 text-center text-[12px] text-subtle">{unread && !query ? "Every key here was read in the last 90 days." : `Nothing matches "${query}".`}</p>}
              </div>
            )}
          </div>
        )}
      </div>

      <HistoryDrawer env={env} drawer={drawer} mayRollBack={canEnv("write") && canEnv("reveal")} onClose={() => setDrawer(null)} onDrawer={setDrawer} onChanged={refresh} />
      <HostsDialog open={binding !== null} onClose={() => setBinding(null)} env={env} path={path} secret={secrets.find((x) => x.key === binding && x.type !== "personal") ?? null} onSaved={refresh} />
      <ReachDialog open={reaching !== null} onClose={() => setReaching(null)} env={env} path={path} keyName={reaching ?? ""} link={secrets.find((x) => x.key === reaching)?.link} />
      <EsoDialog open={pulling} onClose={() => setPulling(false)} env={env} path={path} />
      <ImportDialog open={importing} onClose={() => setImporting(false)} env={env} path={path} current={secrets} onImported={(text, w) => (setNote({ text, warnings: w }), refresh(), open.reload())} />
      <ShareDialog source={sharing} onClose={() => setSharing(null)} onShared={() => {}} />
      <RequestDialog target={asking} onClose={() => setAsking(null)} />
      <LinkDialog open={linking} onClose={() => setLinking(false)} env={env} path={path} taken={keys} onWrite={write} />
      <DecoyDialog open={decoying} onClose={() => setDecoying(false)} env={env} path={path} taken={keys} onPlanted={(s) => (setNote({ text: `Planted decoy ${s.key}`, warnings: [] }), refresh())} />
    </div>
  );
}

const DAY_MS = 86_400_000;
/** Added (still its first version) inside the 90 days reads are counted over: unread, but not unused. */
const addedLately = (k: KeyInsight, now = Date.now()) => k.version === 1 && now - k.updated_at < 90 * DAY_MS;
/** Nobody read it in 90 days, and it's older than that: a candidate to clean up. */
const unread90 = (k: KeyInsight) => k.last_read_at === null && !addedLately(k);

function NewFolder({ path, onCreate }: { path: string; onCreate: (path: string) => void }) {
  const [name, setName] = useState<string | null>(null);
  if (name === null)
    return (
      <button onClick={() => setName("")} className={iconButton} title="New folder" aria-label="New folder">
        <FolderPlus className="size-3.5" />
      </button>
    );
  const ok = /^[A-Za-z0-9_-]{1,64}$/.test(name);
  return (
    <form
      className="flex items-center gap-1"
      onSubmit={(e) => {
        e.preventDefault();
        if (ok) onCreate(childPath(path, name));
        setName(null);
      }}
    >
      <input
        autoFocus
        value={name}
        onChange={(e) => setName(e.target.value)}
        onKeyDown={(e) => e.key === "Escape" && setName(null)}
        onBlur={() => !name && setName(null)}
        placeholder="folder"
        aria-label="Folder name"
        className={`${sized} h-6 w-28 font-mono text-[11.5px]`}
      />
    </form>
  );
}

const parseTags = (s: string) => s.split(/[\s,]+/).filter(Boolean);

/** Why a caller with no person of its own (the operator's token, a made token) isn't offered personal values. */
const NO_PERSONAL = "A personal value belongs to a signed-in person, and this dashboard isn't signed in as one";

function AddSecret({ path, keys, refs, onAdd, onCancel, compact = false }: { path: string; keys: Set<string>; refs: RefSource; onAdd: (op: Op) => Promise<boolean>; onCancel: () => void; /** The canvas's panel: a key and a value; its comment and tags a click away. */ compact?: boolean }) {
  const { required, personal: mayOwn } = useSecrets();
  const [key, setKey] = useState("");
  const [value, setValue] = useState("");
  const [comment, setComment] = useState("");
  const [tags, setTags] = useState("");
  const [personal, setPersonal] = useState(false);
  const [more, setMore] = useState(!compact);
  const [busy, setBusy] = useState(false);
  const valueRef = useRef<HTMLTextAreaElement>(null);
  const keyOk = SECRET_KEY.test(key);
  const tagList = parseTags(tags);
  const tagsOk = tagList.every((t) => TAG.test(t));
  const warn = useRefWarnings(value, key, refs);
  const exists = keys.has(key) && !(personal && mayOwn);
  const rule = required.find((r) => r.key === key && r.path === path);
  const unfit = misfit(rule, value);
  const submit = async () => {
    if (!keyOk || !tagsOk || unfit || busy) return;
    setBusy(true);
    const ok = await onAdd({ op: "set", key, value, comment: comment || undefined, tags: tagList.length ? tagList : undefined, type: personal && mayOwn ? "personal" : undefined });
    setBusy(false);
    if (ok) setValue("");
  };
  return (
    <form
      className={compact ? "rise mb-2 rounded-lg border border-line-2 bg-raised p-2.5 inset-shadow-highlight" : "rise mb-3 rounded-xl border border-line-2 bg-panel p-3 shadow-card inset-shadow-highlight"}
      onSubmit={(e) => {
        e.preventDefault();
        void submit();
      }}
      onKeyDown={(e) => {
        if (e.key === "Escape") onCancel();
        if (e.key === "Enter" && (e.metaKey || e.ctrlKey)) void submit();
      }}
    >
      <div className="grid gap-2 sm:grid-cols-[minmax(0,2fr)_minmax(0,3fr)]">
        <label>
          <span className={label}>Key</span>
          <input
            autoFocus
            value={key}
            onChange={(e) => setKey(e.target.value.replace(/[\s-]/g, "_"))}
            // Enter goes on to the value, as Tab does: the form isn't done yet.
            onKeyDown={(e) => {
              if (e.key === "Enter" && !e.metaKey && !e.ctrlKey) {
                e.preventDefault();
                valueRef.current?.focus();
              }
            }}
            placeholder="DATABASE_URL"
            spellCheck={false}
            className={`${field} font-mono`}
          />
          {key && !keyOk && <span className="mt-1 block text-[11px] text-danger">A letter or _ then letters, digits and _.</span>}
          {keyOk && key !== key.toUpperCase() && !keys.has(key) && (
            // Out of the tab order: Tab from the key goes to the value.
            <button type="button" tabIndex={-1} onClick={() => setKey(key.toUpperCase())} className="mt-1 block text-[11px] text-muted transition-colors hover:text-fg">
              Use <span className="font-mono text-accent">{key.toUpperCase()}</span>?
            </button>
          )}
          {exists && <span className="mt-1 block text-[11px] text-muted">{key} exists: this writes a new version.</span>}
        </label>
        <ValueField onGenerate={() => setValue(generateValue(48, rule?.password))}>
          <RefInput
            ref={valueRef}
            aria-label="Value"
            value={value}
            onValue={setValue}
            source={refs}
            rows={value.includes("\n") ? 4 : 1}
            onKeyDown={enterAdds(value, submit)}
            placeholder="value, or ${OTHER_KEY}, ${production.KEY}"
            spellCheck={false}
            autoComplete="off"
            className={`${textareaField} min-h-8 resize-y font-mono`}
          />
          {unfit && value && <span className="mt-1 block text-[11px] text-danger">{unfit}</span>}
        </ValueField>
        {more && (
          <>
            <label>
              <span className={label}>Comment</span>
              <input value={comment} onChange={(e) => setComment(e.target.value)} maxLength={1000} placeholder="What it's for" className={field} />
            </label>
            <label>
              <span className={label}>Tags</span>
              <input value={tags} onChange={(e) => setTags(e.target.value.toLowerCase())} placeholder="billing, rotate-yearly" className={`${field} font-mono`} />
              {!tagsOk && <span className="mt-1 block text-[11px] text-danger">Tags are a-z, 0-9 and -, up to 32 characters.</span>}
            </label>
          </>
        )}
      </div>
      <Warnings items={warn} className="mt-2" />
      <div className={`flex items-center gap-2 ${compact ? "mt-2" : "mt-3"}`}>
        {compact && !more && (
          <button type="button" onClick={() => setMore(true)} className={`${ghost} -ml-1`}>
            <Plus className="size-3.5" /> Comment, tags
          </button>
        )}
        {/* Where nobody is signed in there's no personal value to offer: the panel says nothing of it. */}
        {(!compact || mayOwn) && (
          <label className={`flex items-center gap-1.5 text-[12px] text-muted ${mayOwn ? "" : "opacity-60"}`} title={mayOwn ? "Only you see a personal value; it replaces the shared one when you read this environment" : NO_PERSONAL}>
            <input type="checkbox" checked={personal && mayOwn} disabled={!mayOwn} onChange={(e) => setPersonal(e.target.checked)} className="accent-[var(--accent)]" />
            <User className="size-3.5" /> Personal override
          </label>
        )}
        {!mayOwn && !compact && <span className="text-[11px] text-subtle">Needs a signed-in person</span>}
        <span className="ml-auto text-[11px] text-subtle max-sm:hidden">{compact ? "↵ adds · Esc closes" : "↵ to add · ⇧↵ new line · Esc to close"}</span>
        <button type="button" onClick={onCancel} className={ghost}>
          Cancel
        </button>
        <button type="submit" disabled={!keyOk || !tagsOk || !!unfit || busy} className={primary}>
          {busy ? "Adding…" : "Add secret"}
        </button>
      </div>
    </form>
  );
}

type EditMode = "edit" | "personal" | "own";

type WriteFn = (run: () => Promise<{ warnings?: string[]; change?: { seq: number } | null }>, batch: Batch, done: string) => Promise<boolean>;

function SecretRow({
  env,
  secret: s,
  path,
  keys,
  refs,
  insight,
  maxAge,
  selected,
  onSelect,
  focus,
  can,
  onWrite,
  onHistory,
  onShare,
  onSource,
  onReach,
  onBind,
  onCopied,
  sub = false,
  credential,
  quiet = false,
}: {
  env: Environment;
  secret: Secret;
  path: string;
  keys: Set<string>;
  refs: RefSource;
  insight: KeyInsight | undefined;
  maxAge: number | null;
  selected: boolean;
  /** Imported and inherited rows aren't selectable. */
  onSelect?: (on: boolean, range: boolean) => void;
  focus: boolean;
  /** What the caller may be offered in the folder. */
  can: (a: Action) => boolean;
  onWrite: WriteFn;
  onHistory: () => void;
  onShare: () => void;
  onSource: (source: Exclude<Secret["source"], { kind: "own" }>) => void;
  /** Who and what can read it (a project admin's): not offered without it. */
  onReach?: () => void;
  /** Bind it to hosts, for placeholders (a project admin's). */
  onBind: () => void;
  /** Says what was copied. */
  onCopied: (text: string) => void;
  /** The caller's override, drawn under the shared row it replaces. */
  sub?: boolean;
  /** The keys here linked to the same resource as this one: a rotation rewrites them all. */
  credential: string[];
  /** The canvas's panel: a row's checkbox shows when the row is pointed at, not before. */
  quiet?: boolean;
}) {
  const { api, project, resourceName, required, personal: mayOwn } = useSecrets();
  const [editing, setEditing] = useState<null | EditMode>(null);
  const [confirming, setConfirming] = useState(false);
  /** A rotation waiting for its confirm (AWS Secrets Manager's "Rotate secret immediately"). */
  const [rotating, setRotating] = useState(false);
  const row = useRef<HTMLDivElement>(null);
  const totp = required.some((r) => r.key === s.key && r.path === s.path && r.type === "totp");
  const own = s.source.kind === "own";
  const personal = s.type === "personal";

  useEffect(() => {
    if (focus) row.current?.scrollIntoView({ block: "center" });
  }, [focus]);

  const del = () =>
    // The version read here: a value someone changed since isn't deleted unseen (409 stale), as an edit isn't.
    onWrite(() => api.remove(env.slug, s.key, path, personal ? "personal" : undefined, s.version), { path, ops: [{ op: "delete", key: s.key, type: personal ? "personal" : undefined, if_version: s.version }], message: `deleted ${s.key}` }, `Deleted ${s.key}${personal ? " (your override)" : ""}`).then(() => setConfirming(false));
  const rotate = () => onWrite(() => api.rotate(env.slug, s.key, path), { path, ops: [] }, `Rotated ${credential.length > 1 ? credential.join(", ") : s.key}`).then(() => setRotating(false));
  const grace = Number(s.link?.options?.grace_minutes ?? 60);
  // Config, not a secret (the `plain` tag): never exposed or weak on Health, never a leak.
  const togglePlain = () => {
    const plain = s.tags.includes("plain");
    const tags = plain ? s.tags.filter((t) => t !== "plain") : [...s.tags, "plain"];
    return onWrite(() => api.set(env.slug, s.key, { tags, if_version: s.version }, path), { path, ops: [{ op: "set", key: s.key, tags, if_version: s.version }], message: `${s.key} marked ${plain ? "secret" : "config (plain)"}` }, plain ? `${s.key} is a secret again` : `${s.key} is config (plain): not a secret`);
  };

  return (
    <div ref={row} role="row" aria-selected={onSelect ? selected : undefined} className={`group/row ${focus || editing || confirming || rotating ? "" : offscreenRow} ${sub ? "" : "border-t border-line first:border-t-0"} ${selected ? "bg-accent/[0.06]" : focus ? "bg-accent/[0.05]" : ""}`}>
      <div className="grid min-h-9 grid-cols-[minmax(0,1.1fr)_minmax(0,1.6fr)_minmax(0,1fr)_minmax(6.5rem,auto)] items-center gap-3 px-2 py-1 @max-4xl:grid-cols-[minmax(0,1fr)_minmax(0,1.6fr)_minmax(6.5rem,auto)] @max-xl:grid-cols-[minmax(0,1fr)_minmax(6.5rem,auto)] @max-xl:gap-y-0.5">
        <div role="cell" className="flex min-w-0 items-center gap-1.5">
          <input
            type="checkbox"
            checked={selected}
            disabled={!onSelect}
            onChange={() => {}}
            onClick={(e) => onSelect?.(!selected, e.shiftKey)}
            aria-label={`Select ${s.key}${personal ? " (your override)" : ""}`}
            title={onSelect ? undefined : "Read-only here: it comes from elsewhere"}
            className={`shrink-0 accent-[var(--accent)] transition-opacity ${selected ? "" : `${quiet ? "opacity-0" : "opacity-40"} group-hover/row:opacity-100 focus-visible:opacity-100`} disabled:opacity-0`}
          />
          {sub ? (
            // Your override, under the shared row it replaces (Infisical's personal-override view).
            <span className="flex min-w-0 items-center gap-1 pl-3 text-[11.5px] text-muted" title={`Your own value of ${s.key}: only you see it, and you read it in place of the shared one`}>
              <CornerDownRight className="size-3.5 shrink-0 text-faint" />
              <PersonalMark title="Your personal value: only you see it" />
              <span className="truncate">your value · only you ·</span>
              {can("delete") && (
                <button type="button" onClick={() => setConfirming(true)} className="shrink-0 text-subtle transition-colors hover:text-fg">
                  Remove
                </button>
              )}
            </span>
          ) : (
            <span className={`max-w-[70%] shrink-0 truncate font-mono text-[12px] ${own ? "text-fg" : "text-muted"}`} title={s.key}>
              {s.key}
            </span>
          )}
          {personal && !sub && <PersonalMark title="Your personal value: only you see it" />}
          {s.decoy && <DecoyMark decoy={s.decoy} />}
          {insight?.leak && own && (
            <Link
              href={secretsHref(project.id, { view: "health" })}
              className="inline-flex shrink-0 items-center gap-1 rounded border border-danger/40 px-1 font-mono text-[10px] text-danger"
              title={`Leaked: found in ${insight.leak.found}, ${ago(insight.leak.first_at)}. ${insight.leak.rotatable ? "Rotate it (More → Rotate)" : "Revoke it where it was issued and set a new value"}; it clears once the value changes. Open Health to dismiss it.`}
            >
              <ShieldAlert className="size-3.5" /> leaked
            </Link>
          )}
          {s.overridden && !personal && (
            <span className="shrink-0 text-[10.5px] text-subtle" title="Your personal value below replaces this one when you read the environment; everyone else reads this one">
              shared · overridden for you
            </span>
          )}
          {insight?.stale && own && (
            <span className="inline-flex shrink-0 text-danger" title={`Unchanged since ${ago(insight.updated_at)}: longer than this environment's ${maxAge ?? "?"}-day limit`} aria-label="Stale">
              <Clock className="size-3.5" />
            </span>
          )}
          {s.references.length > 0 && <RefMark refs={s.references} />}
          <SourceMark source={s.source} onOpen={s.source.kind === "own" ? undefined : () => s.source.kind !== "own" && onSource(s.source)} />
        </div>
        <div role="cell" className="flex min-w-0 items-center gap-1.5 @max-xl:order-last @max-xl:col-span-2">
          {s.link && <LinkChip link={s.link} name={resourceName(s.link)} />}
          {s.link?.mode === "dynamic" ? (
            <span className="text-[11px] text-subtle" title="Each resolve (roll run, an app's start) issues a fresh credential with a lease">
              issued per resolve ·{" "}
              <Link className="text-accent hover:underline" href={secretsHref(project.id, { view: "access" })}>
                leases
              </Link>
            </span>
          ) : s.tags.includes("sensitive") ? (
            <span className="flex items-center gap-1 text-[11px] text-subtle" title="Sensitive: only roll's runtimes and syncs read it, never a person or a token">
              <Lock className="size-3.5" /> sensitive, never shown
            </span>
          ) : (
            <>
              {/* The shared value under your override: its stored text (a reveal of the key would answer yours). */}
              <Reveal className="flex-1" may={can("reveal")} load={s.overridden ? () => api.versionValue(env.slug, s.key, s.version, path, "shared") : () => api.value(env.slug, s.key, path)} />
              {totp && can("reveal") && <TotpCode load={() => api.totp(env.slug, s.key, path)} />}
              {totp && can("write") && <TotpCheck name={s.key} check={(code) => api.verifyTotp(env.slug, s.key, code, path)} />}
            </>
          )}
        </div>
        <div role="cell" className="flex min-w-0 items-center gap-1.5 text-[11.5px] text-muted @max-4xl:hidden">
          {s.comment && (
            <span className="truncate" title={s.comment}>
              {s.comment}
            </span>
          )}
          {s.tags.map((t) => (
            <span
              key={t}
              className="shrink-0 rounded border border-line-2 px-1 font-mono text-[10px] text-subtle"
              title={t === "no-inherit" ? "Kept to this environment: an environment based on it doesn't inherit it" : undefined}
            >
              {t}
            </span>
          ))}
          {s.expires_at != null && <ExpiryMark at={s.expires_at} />}
          {s.weak && (
            <span className="shrink-0 rounded border border-danger/40 px-1 font-mono text-[10px] text-danger" title={`Easy to guess: ${s.weak}. Generate one (roll secrets set ${s.key} --generate 48).`}>
              weak
            </span>
          )}
          {!!insight?.exposed_in.length && (
            <span className="shrink-0 rounded border border-danger/40 px-1 font-mono text-[10px] text-danger" title={`The same value is set in ${insight.exposed_in.join(", ")}, which isn't protected: whoever reads it there has this protected value. Give each its own value.`}>
              also in {insight.exposed_in.join(", ")}
            </span>
          )}
          {!s.comment && !s.tags.length && <span className="truncate text-subtle" title={`by ${s.updated_by}`}>v{s.version} · {ago(s.updated_at)}</span>}
          {insight && (
            <span
              className={`ml-auto shrink-0 pl-2 text-[11px] text-subtle`}
              title={insight.last_read_at ? `Last read by ${insight.last_read_by ?? "?"} · ${insight.reads_30d} ${insight.reads_30d === 1 ? "read" : "reads"} in 30 days` : addedLately(insight) ? `Added ${ago(insight.updated_at)}; nobody has read it yet` : "Nobody revealed, exported, resolved or synced it in 90 days"}
            >
              {insight.last_read_at ? `read ${ago(insight.last_read_at)}` : addedLately(insight) ? "not read since added" : "never in 90 days"}
            </span>
          )}
        </div>
        <div role="cell" className="flex items-center justify-end gap-0.5">
          {confirming ? (
            <span className="fade-in flex items-center gap-1">
              <button onClick={del} className={dangerButton}>
                Delete {personal ? "override" : s.key.length > 16 ? "" : s.key}
              </button>
              <button onClick={() => setConfirming(false)} className={ghost}>
                Keep
              </button>
            </span>
          ) : (
            <span className="flex items-center gap-0.5 opacity-60 transition-opacity group-hover/row:opacity-100 focus-within:opacity-100">
              {s.comment && <CommentMark text={s.comment} />}
              {own && can("write") && (
                <button className={iconButton} onClick={() => setEditing(editing ? null : "edit")} aria-label={`Edit ${s.key}`} title="Edit">
                  <Pencil className="size-3.5" />
                </button>
              )}
              <button className={iconButton} onClick={onHistory} aria-label={`History of ${s.key}`} title="Versions">
                <History className="size-3.5" />
              </button>
              <Menu>
                <MenuTrigger className={iconButton} aria-label={`More for ${s.key}`}>
                  <MoreHorizontal className="size-3.5" />
                </MenuTrigger>
                <MenuPopup align="end" className="w-56">
                  {!personal && !s.overridden && mayOwn && can("write") && (
                    <MenuItem onClick={() => setEditing("personal")}>
                      <User className="size-3.5" /> Override for me
                    </MenuItem>
                  )}
                  {!own && can("write") && (
                    <MenuItem onClick={() => setEditing("own")}>
                      <Pencil className="size-3.5" /> Set here (own value)
                    </MenuItem>
                  )}
                  {!personal && rollRef(env.slug, path, s.key) && (
                    <MenuItem
                      onClick={() => {
                        const ref = rollRef(env.slug, path, s.key) ?? "";
                        // No clipboard on a page that isn't https: then the note shows it to copy.
                        const copy = copyText(ref);
                        copy.then(
                          () => onCopied(`Copied ${ref}: in an env file, roll run --env-file reads it`),
                          () => onCopied(`${ref}: in an env file, roll run --env-file reads it`),
                        );
                      }}
                    >
                      <Copy className="size-3.5" /> Copy reference
                    </MenuItem>
                  )}
                  {!personal && onReach && (
                    <MenuItem onClick={onReach}>
                      <Users className="size-3.5" /> Who can read it…
                    </MenuItem>
                  )}
                  {own && !personal && s.link?.mode !== "dynamic" && can("admin") && (
                    <MenuItem onClick={onBind}>
                      <Globe className="size-3.5" /> {s.hosts ? "Hosts…" : "Bind to hosts…"}
                    </MenuItem>
                  )}
                  {s.link?.mode !== "dynamic" && can("reveal") && (
                    <MenuItem onClick={onShare}>
                      <Send className="size-3.5" /> Share once…
                    </MenuItem>
                  )}
                  {s.link && canRotate(s.link) && own && can("write") && (
                    <MenuItem onClick={() => setRotating(true)}>
                      <RotateCw className="size-3.5" /> Rotate {s.link.mode === "managed" ? "credential" : "the resource's password"}…
                    </MenuItem>
                  )}
                  {own && !personal && !s.link && !s.tags.includes("sensitive") && can("write") && (
                    <MenuItem onClick={() => void togglePlain()}>
                      <SlidersHorizontal className="size-3.5" /> {s.tags.includes("plain") ? "Mark as secret" : "Mark as config (plain)"}
                    </MenuItem>
                  )}
                  {own && can("delete") && (
                    <MenuItem variant="destructive" onClick={() => setConfirming(true)}>
                      <Trash2 className="size-3.5" /> {personal ? "Remove my override" : "Delete"}
                    </MenuItem>
                  )}
                </MenuPopup>
              </Menu>
            </span>
          )}
        </div>
      </div>
      {rotating && (
        <div className="fade-in mx-2 mb-2 flex flex-wrap items-center gap-2 rounded-lg border border-line-2 bg-panel px-3 py-2 text-[12px] inset-shadow-highlight" role="alertdialog" aria-label={`Rotate ${s.key}`} onKeyDown={(e) => e.repeat && e.preventDefault()}>
          <RotateCw className="size-3.5 shrink-0 text-muted" />
          <span className="min-w-0 flex-1 text-muted">
            {credential.length > 1 ? `Rotates ${credential.join(" and ")}: they share one credential.` : `Rotates ${s.key}.`}{" "}
            {s.link?.mode === "managed" ? `The old credential keeps working for ${grace} minutes, so running services can read the new one.` : "The resource's old password stops working now."}
          </span>
          {/* Enter twice from the menu changes nothing, and a held one never answers. */}
          <button autoFocus onClick={() => setRotating(false)} className={ghost}>
            Keep
          </button>
          <button onClick={rotate} className={dangerButton}>
            Rotate
          </button>
        </div>
      )}
      {editing && (
        <Editor
          secret={s}
          refs={refs}
          mode={editing}
          onCancel={() => setEditing(null)}
          onSave={async (body) => {
            const type: SecretType | undefined = editing === "personal" || (editing === "edit" && personal) ? "personal" : undefined;
            // Editing this environment's own entry: only if nobody changed it since it was shown
            // (a change request where protected keeps that check).
            const ifVersion = editing === "edit" && own ? s.version : undefined;
            const op: Op = { op: "set", key: s.key, ...body, type, if_version: ifVersion };
            const ok = await onWrite(() => api.set(env.slug, s.key, { ...body, type, if_version: ifVersion }, path), { path, ops: [op], message: `updated ${s.key}` }, editing === "personal" ? `Set ${s.key} for you` : editing === "own" ? `Set ${s.key} here` : `Saved ${s.key}`);
            if (ok) setEditing(null);
          }}
        />
      )}
    </div>
  );
}

/** Inline edit: a new value (blank keeps the current one), the comment and the tags; a linked secret can be unlinked. */
function Editor({
  secret: s,
  refs,
  mode,
  onSave,
  onCancel,
}: {
  secret: Secret;
  refs: RefSource;
  mode: EditMode;
  onSave: (body: { value?: string; comment?: string; tags?: string[]; link?: null; expires_at?: number | null }) => Promise<void>;
  onCancel: () => void;
}) {
  const fresh = mode !== "edit";
  const [value, setValue] = useState("");
  const [touched, setTouched] = useState(fresh);
  const [comment, setComment] = useState(fresh ? "" : s.comment);
  const [tags, setTags] = useState(fresh ? "" : s.tags.join(", "));
  const day = (ms: number | null) => (ms == null ? "" : new Date(ms).toISOString().slice(0, 10));
  const [expires, setExpires] = useState(fresh ? "" : day(s.expires_at));
  const [unlink, setUnlink] = useState(false);
  const [busy, setBusy] = useState(false);
  const linked = !!s.link && !unlink && !fresh;
  const tagList = parseTags(tags);
  const tagsOk = tagList.every((t) => TAG.test(t));
  const warn = useRefWarnings(value, s.key, refs, touched && !linked);
  const { required } = useSecrets();
  const rule = required.find((r) => r.key === s.key && r.path === s.path);
  const unfit = touched && !linked ? misfit(rule, value) : null;
  const save = async () => {
    if (!tagsOk || unfit || busy) return;
    setBusy(true);
    await onSave({
      ...(touched && !linked && { value }),
      ...(comment !== s.comment || fresh ? { comment } : {}),
      ...(tags !== s.tags.join(", ") || fresh ? { tags: tagList } : {}),
      ...(unlink && { link: null }),
      ...(expires !== (fresh ? "" : day(s.expires_at)) ? { expires_at: expires ? Date.parse(`${expires}T00:00:00Z`) : null } : {}),
    });
    setBusy(false);
  };
  return (
    <form
      className="fade-in mx-2 mb-2 rounded-lg border border-line-2 bg-panel p-2.5 inset-shadow-highlight"
      onSubmit={(e) => {
        e.preventDefault();
        void save();
      }}
      onKeyDown={(e) => {
        if (e.key === "Escape") onCancel();
        if (e.key === "Enter" && (e.metaKey || e.ctrlKey)) void save();
      }}
    >
      {fresh && (
        <p className="mb-2 text-[11.5px] text-muted">
          {mode === "personal" ? (
            <>
              <User className="mr-1 inline size-3.5" />A personal value for <b className="font-mono font-medium text-fg">{s.key}</b>: only you see it, and it replaces the shared value when you read this environment.
            </>
          ) : (
            <>This folder's own value for {s.key}, in place of the one it gets from elsewhere.</>
          )}
        </p>
      )}
      <div className="grid gap-2 sm:grid-cols-[minmax(0,3fr)_minmax(0,2fr)]">
        <ValueField onGenerate={linked ? undefined : () => (setValue(generateValue(48, rule?.password)), setTouched(true))}>
          {linked ? (
            <div className="flex h-8 items-center gap-2 text-[11.5px] text-muted">
              The value comes from the link.
              <button type="button" className="text-accent hover:underline" onClick={() => setUnlink(true)}>
                Unlink and set a value
              </button>
            </div>
          ) : (
            <RefInput
              aria-label="Value"
              autoFocus
              value={value}
              source={refs}
              onValue={(v) => {
                setValue(v);
                setTouched(true);
              }}
              rows={value.includes("\n") ? 4 : 1}
              onKeyDown={enterAdds(value, save)}
              placeholder={fresh ? "value" : "unchanged: type a new value to replace it"}
              spellCheck={false}
              autoComplete="off"
              className={`${textareaField} min-h-8 resize-y font-mono`}
            />
          )}
          {unfit && <span className="mt-1 block text-[11px] text-danger">{unfit}</span>}
        </ValueField>
        <div className="grid grid-cols-[minmax(0,1fr)_minmax(0,1fr)_auto] gap-2">
          <label>
            <span className={label}>Comment</span>
            <input value={comment} onChange={(e) => setComment(e.target.value)} maxLength={1000} className={field} />
          </label>
          <label>
            <span className={label}>Tags</span>
            <input value={tags} onChange={(e) => setTags(e.target.value.toLowerCase())} className={`${field} font-mono`} />
          </label>
          <label title="When the value stops working outside roll (a vendor's key, a certificate): flagged in insights, announced two weeks ahead">
            <span className={label}>Expires</span>
            <input type="date" value={expires} onChange={(e) => setExpires(e.target.value)} className={`${field} w-34 font-mono`} />
          </label>
        </div>
      </div>
      {!tagsOk && <p className="mt-1 text-[11px] text-danger">Tags are a-z, 0-9 and -, up to 32 characters.</p>}
      <Warnings items={warn} className="mt-2" />
      <div className="mt-2 flex items-center justify-end gap-2">
        <span className="mr-auto text-[11px] text-subtle max-sm:hidden">↵ to save · ⇧↵ new line · Esc to cancel</span>
        <button type="button" onClick={onCancel} className={ghost}>
          Cancel
        </button>
        <button type="submit" disabled={!tagsOk || !!unfit || busy || (unlink && !touched)} className={primary}>
          {busy ? "Saving…" : "Save"}
        </button>
      </div>
    </form>
  );
}

/**
 * A form's value: its "Value" label, the field, and a button in the label's corner that fills in a
 * random value (48 letters and digits). The button comes after the field in the tab order, so Tab
 * from the key lands in the value and Enter never generates over what was typed.
 */
function ValueField({ onGenerate, children }: { onGenerate?: () => void; children: ReactNode }) {
  return (
    <div className="relative">
      <span className={label}>Value</span>
      {children}
      {onGenerate && (
        <button type="button" onClick={onGenerate} className="absolute top-0 right-0 flex items-center gap-1 text-[11px] font-normal text-muted transition-colors hover:text-accent" title="A random value made here in the browser: 48 letters and digits, or what the key's password policy asks">
          <Dices className="size-3.5" /> Generate
        </button>
      )}
    </div>
  );
}

/** Enter in a one-line value submits (Shift+Enter starts a new line); a multi-line value keeps Enter for lines. */
const enterAdds = (value: string, submit: () => unknown) => (e: ReactKeyboardEvent<HTMLTextAreaElement>) => {
  if (e.key === "Enter" && !e.shiftKey && !e.metaKey && !e.ctrlKey && !value.includes("\n")) {
    e.preventDefault();
    void submit();
  }
};

/**
 * A decoy key (docs/secrets.md, "Decoys"), shown to the project's admins in a session only: the API leaves it out for
 * tokens. Who planted it and when are here, not in the audit log (a plant's only row is its key's ordinary write).
 */
function DecoyMark({ decoy }: { decoy: NonNullable<Secret["decoy"]> }) {
  const used = decoy.uses > 0;
  const planted = `Planted by ${decoy.created_by} ${ago(decoy.created_at)}.`;
  const title = used
    ? `A decoy, ${decoyUse(decoy, ago)}. Whoever used it found it where it was planted: cut them off and rotate what sits beside it. ${planted}`
    : `A decoy: its value is ${decoy.kind === "postgres" ? "a database login that never logs in" : "a roll token that opens nothing"}, and any use raises an alert. ${planted} Only admins see this mark.`;
  return (
    <span className={`shrink-0 rounded border px-1 font-mono text-[10px] ${used ? "border-danger/40 text-danger" : "border-accent/40 text-accent"}`} title={title}>
      {used ? `decoy · used ${decoy.uses}×` : "decoy"}
    </span>
  );
}
