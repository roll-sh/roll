import { useEffect, useId, useMemo, useRef, useState, type ReactNode } from "react";
import { ChevronRight, Download, KeyRound, Link2, Server, ShieldAlert } from "lucide-react";
import { HorizonMark } from "@roll/brand";
import { Menu, MenuItem, MenuPopup, MenuTrigger } from "@/components/agents/ui/menu";
import { Picker, type PickerOption } from "@/components/agents/ui/picker";
import { confirmAction } from "@/components/confirm-dialog";
import { Portrait } from "@/components/repo/avatar";
import { actorOptions, usePeople } from "@/components/secrets/people";
import { saveText } from "@/components/secrets/ui";
import { useKnown } from "@/lib/known";
import { noticeFailed, showNotice } from "@/lib/notice";
import { toDo } from "@/lib/reauth";
import { qs, SecretsError, type AuditEntry, type AuditFilter, type AuditVerification, type ChangeDetail } from "@/lib/secrets-api";
import { usePageAddress } from "../address";
import type { PageProps } from "../page";
import { AskAdmins } from "../people";
import { Pick } from "../settings";
import { Failed, Wait } from "../states";
import { Fact, Origin, Unread } from "../values";
import { act, folded, isKind, kinds, more, seqOf, type Entry, type Kind } from "./acts";
import { adds, backSays, backTakes, wayBack } from "./back";
import { idOf, read, useApi, type Project } from "./data";
import { Firsts } from "./line";
import { useServices } from "./used";
import { useSomebody, type Somebody } from "./who";
import { brokenSays } from "./reason";
import { fromWhere, hasMoved, listed, many, upper } from "./words";

const PAGE = 100;
/** A kind is looked for among the lines here (`Rows`), so more of them are read at once. */
const PAGE_OF_KIND = 500;
const DAY = 86_400_000;
const times = { "": "Any time", "1": "Last day", "7": "Last 7 days", "30": "Last 30 days" } as const;
type Time = keyof typeof times;
type Room = Omit<PageProps, "card"> & { of: Project };

/** Everything that happened to this project's secrets, newest first: who, what and where. Never a value. */
export function Log({ of, project, can }: Room) {
  const { asked, go } = usePageAddress();
  const kind = isKind(asked.show) ? asked.show : undefined;
  const time: Time = asked.since && asked.since in times ? (asked.since as Time) : "";
  const cut = asked.item?.lastIndexOf("/") ?? -1;
  const item = asked.item ? { path: asked.item.slice(0, cut) || "/", key: asked.item.slice(cut + 1) } : undefined;
  const env = of.envs.find((e) => e.slug === asked.env)?.slug;
  const filter: AuditFilter = { env, key: item?.key, actor: asked.who };
  const whose = useWhose(of, project, can);
  const narrowed = !!(kind || time || item || env || asked.who);
  return (
    <div className="sk-log">
      <Firsts row>
        <Pick<Kind | ""> label="What" value={kind ?? ""} options={[["", "Everything"], ...Object.entries(kinds).map(([k, [name]]) => [k as Kind, name] as const)]} onChange={(show) => go({ show: show || null })} />
        <Picker className="sk-by" label="Who" placeholder="Anybody" searchPlaceholder="Find somebody" options={whose} value={asked.who ?? null} clearable onChange={(who) => go({ who })} />
        <Picker className="sk-by" label="Secret" placeholder="Any secret" searchPlaceholder="Find a secret" options={of.secrets.map((s) => ({ id: s.id, label: s.key, ...(s.path !== "/" && { hint: s.path.slice(1) }) }))} value={asked.item ?? null} clearable onChange={(item) => go({ item })} />
        <Pick label="Environment" value={env ?? ""} options={[["", "Everywhere"], ...of.envs.map((e) => [e.slug, e.name] as const)]} onChange={(e) => go({ env: e || null })} />
        <Pick<Time> label="When" value={time} options={Object.entries(times) as [Time, string][]} onChange={(since) => go({ since: since || null })} />
        <Take of={of} project={project} filter={filter} time={time} every={!!kind} />
      </Firsts>
      <Whole project={project.id} />
      <Rows key={JSON.stringify([filter, time, kind])} room={{ of, project, can }} filter={filter} kind={kind} time={time} path={item?.path} clear={narrowed ? () => go({ show: null, who: null, item: null, env: null, since: null }, true) : undefined} />
    </div>
  );
}

const sinceOf = (time: Time) => (time ? Date.now() - Number(time) * DAY : undefined);
const auditPath = (project: string) => `/v1/secrets/projects/${encodeURIComponent(project)}/audit`;

/** Everybody a line can be by, to look for one of them. */
function useWhose(of: Project, project: PageProps["project"], can: PageProps["can"]): PickerOption[] {
  const { dir, me } = usePeople();
  const apps = useServices(project).value;
  const somebody = useSomebody();
  return useMemo(
    () => [
      ...actorOptions(dir, me)
        .filter((o) => o.id !== "operator")
        .map((o) => (o.group === "People" ? { ...o, key: o.hint, hint: undefined, icon: <Portrait name={o.label.replace(/ \(you\)$/, "")} size={18} /> } : o)),
      ...(apps ?? []).map((a) => ({ id: `app:${a.id}`, label: a.name, group: "Apps", icon: <Origin kind="service" /> })),
      ...(can.manage ? [{ id: "operator", label: upper(somebody("operator").name), group: "Others", icon: <Server size={14} strokeWidth={1.5} /> }] : []),
    ],
    [dir, me, apps, can.manage, somebody],
  );
}

/** The rows of these filters as a file, for whoever has to keep them. */
function Take({ of, project, filter, time, every }: { of: Project; project: PageProps["project"]; filter: AuditFilter; time: Time; /** One kind is looked at, and the file has them all. */ every: boolean }) {
  const api = useApi(project.id);
  const save = async (format: "csv" | "jsonl") => {
    try {
      saveText(`${project.name}-secrets-activity.${format}`, await api.auditText({ ...filter, since: sinceOf(time) }, format), format === "csv" ? "text/csv" : "application/x-ndjson");
      showNotice({ text: every ? "Downloaded up to 10,000 lines, of every kind" : "Downloaded what's listed here, up to 10,000 lines" });
    } catch (e) {
      noticeFailed("Couldn't download it", e);
    }
  };
  return (
    <Menu>
      <MenuTrigger className="sk-button sk-end" disabled={!of.envs.length}>
        <Download />
        Download
      </MenuTrigger>
      <MenuPopup align="end">
        <MenuItem onClick={() => void save("csv")}>For a spreadsheet (.csv)</MenuItem>
        <MenuItem onClick={() => void save("jsonl")}>For a program (.jsonl)</MenuItem>
      </MenuPopup>
    </Menu>
  );
}

/** Said only when a line was changed or taken out behind roll's back. */
function Whole({ project }: { project: string }) {
  const path = `${auditPath(project)}/verify`;
  const { value } = useKnown<AuditVerification>(path, { long: true, read: () => read(path) });
  if (!value?.broken) return null;
  return (
    <p className="sk-broken" role="alert">
      <ShieldAlert />
      {value.broken.reason === "stale" ? brokenSays(value.broken) : `Somebody changed these records from outside roll. ${brokenSays(value.broken)}`}
    </p>
  );
}

type RowsProps = { room: Room; filter: AuditFilter; time: Time; kind?: Kind; path?: string; clear?: () => void };
function Rows({ room, filter, time, kind, path, clear }: RowsProps) {
  const { project, of } = room;
  const page = kind ? PAGE_OF_KIND : PAGE;
  const ask = (more: AuditFilter) => read<AuditEntry[]>(auditPath(project.id) + qs({ ...filter, since: sinceOf(time), limit: page, digests: false, ...more }));
  const first = useKnown<AuditEntry[]>(`${auditPath(project.id)}${qs({ ...filter, limit: page })}#${time}`, { every: 30_000, read: () => ask({}) });
  const [older, setOlder] = useState<{ rows: AuditEntry[]; end?: boolean; wrong?: Error; busy?: boolean }>({ rows: [] });
  // What was read stays when newer lines push it off the first page.
  const seen = useRef<AuditEntry[]>([]);
  const all = useMemo(() => {
    const now = first.value;
    if (!now) return undefined;
    const known = new Set(now.map((r) => r.id));
    const kept = seen.current.filter((r) => !known.has(r.id));
    // More came at once than one page holds: what's between isn't known, so it starts over.
    const gap = kept.length === seen.current.length && now.length === page && kept.length > 0 && now.at(-1)!.id > kept[0].id + 1;
    seen.current = gap ? now : [...now, ...kept, ...older.rows.filter((r) => !known.has(r.id) && !kept.some((k) => k.id === r.id))].sort((a, b) => b.id - a.id);
    return seen.current;
  }, [first.value, older.rows]);
  const rows = useMemo(() => {
    const starts = kind && kinds[kind][1].split(",");
    return folded((all ?? []).filter((r) => (!starts || starts.some((s) => r.action.startsWith(s))) && (!path || r.path === path || r.path === null || (!!seqOf(r) && path.startsWith(r.path!)))));
  }, [all, kind, path]);
  const end = older.end ?? (first.value ? first.value.length < page : false);
  const before = async () => {
    setOlder((o) => ({ ...o, busy: true, wrong: undefined }));
    try {
      const next = await ask({ before: all!.at(-1)!.id });
      setOlder({ rows: next, end: next.length < page });
    } catch (e) {
      setOlder((o) => ({ ...o, busy: false, wrong: e as Error }));
    }
  };
  const [open, setOpen] = useState<number>();
  /** What's done from here is a line here too. */
  const here = { ...of, changed: () => (of.changed(), void first.again()) };
  if (!all) return first.error ? <Failed what="this activity" error={first.error} again={first.again} /> : <Wait />;
  if (!rows.length && end)
    return (
      <p className="sk-none">
        {clear ? "Nothing like that happened" : "Nothing happened yet"}
        {clear && (
          <button className="sk-button sk-outline" onClick={clear}>
            Show everything
          </button>
        )}
      </p>
    );
  let day = "";
  return (
    <div className="sk-days">
      <ol>
        {rows.map((r) => {
          const on = dayOf(r.at);
          const head = on !== day && (day = on);
          return (
            <li key={r.id}>
              {head && <h2>{head}</h2>}
              <Row room={{ ...room, of: here }} r={r} open={open === r.id} toggle={() => setOpen(open === r.id ? undefined : r.id)} />
            </li>
          );
        })}
      </ol>
      {!rows.length && <p className="sk-none">Nothing like that in the last {many(all.length, "line")}</p>}
      {older.wrong && <Unread what="what came before" error={older.wrong} again={before} />}
      {!end && !older.wrong && (
        <button className="sk-button sk-outline sk-before" disabled={older.busy} onClick={() => void before()}>
          {older.busy ? "Reading…" : "Show older"}
        </button>
      )}
      {end && <p className="sk-note">{time ? "That's all of it" : "That's all there is. Lines are kept for 400 days"}</p>}
    </div>
  );
}

const dayOf = (ms: number) => {
  const d = new Date(ms);
  const back = Math.round((new Date().setHours(0, 0, 0, 0) - new Date(ms).setHours(0, 0, 0, 0)) / DAY);
  return back === 0 ? "Today" : back === 1 ? "Yesterday" : d.toLocaleDateString("en-US", { weekday: "long", month: "long", day: "numeric", ...(back > 300 && { year: "numeric" }) });
};
const clock = new Intl.DateTimeFormat("en-US", { hour: "2-digit", minute: "2-digit", hourCycle: "h23" });
const exact = new Intl.DateTimeFormat("en-US", { dateStyle: "medium", timeStyle: "medium", hourCycle: "h23" });

export function Face({ who, size = 20 }: { who: Somebody; size?: number }): ReactNode {
  const marks = { app: <Origin kind="service" size={size - 4} />, key: <KeyRound />, machine: <Server />, server: <Server />, link: <Link2 />, roll: <HorizonMark size={size - 4} state="idle" interactive={false} /> };
  return <span className="sk-face">{who.is === "person" ? <Portrait name={who.name} size={size} /> : marks[who.is]}</span>;
}

const SHOWN = 2;
function Row({ room, r, open, toggle }: { room: Room; r: Entry; open: boolean; toggle: () => void }) {
  const { of } = room;
  const { go } = usePageAddress();
  const somebody = useSomebody();
  const nameOf = (slug: string) => of.envs.find((e) => e.slug === slug)?.name ?? slug;
  const who = somebody(r.actor);
  const what = act(r, nameOf);
  const details = useId();
  const n = r.more.length + 1;
  const shown = what.bare ? [] : r.keys.length > SHOWN + 1 ? r.keys.slice(0, SHOWN) : r.keys;
  const left = what.bare ? 0 : r.keys.length - shown.length;
  return (
    <div className="sk-act" data-open={open || undefined} data-bad={what.bad || undefined}>
      <Face who={who} />
      <p>
        <b>{who.you ? "You" : who.name.replace(/^(a|an|another|somebody|the)\b/, (w) => w[0].toUpperCase() + w.slice(1))}</b> <span>{what.does}</span>{" "}
        {shown.map((key, i) => {
          const s = of.secrets.find((s) => s.key === key && (r.path === null || s.id === idOf(r.path, key) || s.path.startsWith(r.path)));
          return (
            <span key={key + i} className="sk-its-name">
              {i > 0 && (i === shown.length - 1 && !left ? " and " : ", ")}
              {s ? (
                <button onClick={() => go({ place: null, item: s.id })}>
                  <code>{key}</code>
                </button>
              ) : (
                <code>{key}</code>
              )}
            </span>
          );
        })}
        {left > 0 && ` and ${many(left, "more", "more")}`}
        {!what.bare && !r.keys.length && (r.path && r.path !== "/" ? `everything in ${r.path.slice(1)}` : "everything")}
        {what.after && ` ${what.after}`}
        {n > 1 && <small>{n} times</small>}
      </p>
      <span className="sk-act-env">{r.environment && nameOf(r.environment)}</span>
      <time dateTime={new Date(r.at).toISOString()} title={exact.format(r.at)}>
        {clock.format(r.at)}
      </time>
      <button className="sk-more-of" aria-expanded={open} aria-controls={open ? details : undefined} aria-label={open ? "Show less" : "Show more"} onClick={toggle}>
        <ChevronRight />
      </button>
      {open && (
        <div id={details} className="sk-act-more">
          <Details room={room} r={r} all={!what.bare && left > 0} />
        </div>
      )}
    </div>
  );
}

/** The rest of what the server wrote down about it. */
function Details({ room, r, all }: { room: Room; r: Entry; all: boolean }) {
  const { of, project, can } = room;
  const api = useApi(project.id);
  const somebody = useSomebody();
  const seq = seqOf(r);
  const says = more(r);
  const env = of.envs.find((e) => e.slug === r.environment);
  const change = useKnown<ChangeDetail>(seq && env ? `/v1/secrets/projects/${encodeURIComponent(project.id)}/environments/${encodeURIComponent(env.slug)}/changes/${seq}` : null);
  const did = change.value?.items ?? [];
  const oldest = r.more.at(-1);
  const yes = r.approval?.by?.map((id) => somebody(id).name);
  return (
    <>
      <div className="sk-facts">
        <Fact name={oldest ? "Last time" : "When"}>
          <b>{exact.format(r.at)}</b>
        </Fact>
        {oldest && (
          <Fact name="First time that day">
            <b>{exact.format(oldest.at)}</b>
          </Fact>
        )}
        {change.value?.message && (
          <Fact name="Why">
            <b>{change.value.message}</b>
          </Fact>
        )}
        {!!yes?.length && (
          <Fact name="Approved by">
            <b>{listed(yes)}</b>
          </Fact>
        )}
        {r.path && r.path !== "/" && (
          <Fact name="Folder">
            <b>{r.path.slice(1)}</b>
          </Fact>
        )}
        {r.ip && (
          <Fact name="From">
            <b>{r.ip}</b>
          </Fact>
        )}
        {says && <p>{says}</p>}
      </div>
      {change.error && !change.value && <Unread what="what changed" error={change.error} again={change.again} />}
      {did.length > 0 ? (
        <ul className="sk-did">
          {did.map((i) => (
            <li key={i.path + i.key + i.type}>
              <code>{i.path === "/" ? i.key : `${i.path.slice(1)}/${i.key}`}</code>
              <span>{listed(i.what.map((w) => ({ comment: "note", link: "where it's from", expiry: "when it ends" })[w] ?? fromWhere(w)))}</span>
              {i.type === "personal" && <small>only for themselves</small>}
            </li>
          ))}
        </ul>
      ) : (
        all && (
          <ul className="sk-did">
            {r.keys.map((k) => (
              <li key={k}>
                <code>{k}</code>
              </li>
            ))}
          </ul>
        )
      )}
      {/* What going back does is said from the whole list. */}
      {seq && env && !of.half && of.may(env.slug) && of.opens(env.slug) && <Back of={of} api={api} project={project.name} r={r} seq={seq} env={env} manage={can.manage} />}
    </>
  );
}

type BackProps = { of: Project; api: ReturnType<typeof useApi>; project: string; r: Entry; seq: number; env: Project["envs"][number]; manage: boolean };
/** The environment as it was just before this change, and as it was right after. */
function Back({ of, api, project, r, seq, env, manage }: BackProps) {
  const somebody = useSomebody();
  const [asking, setAsking] = useState(false);
  const [why, setWhy] = useState("");
  const [busy, setBusy] = useState(false);
  const [takes, setTakes] = useState<ReactNode>();
  const approval = env.approvals > 0;
  const field = useRef<HTMLInputElement>(null);
  useEffect(() => void (asking && field.current?.focus()), [asking]);
  const run = async () => {
    setBusy(true);
    try {
      const [last, before] = await Promise.all([api.changes(env.slug, undefined, 50), api.change(env.slug, seq, true)]);
      const since = last.filter((c) => c.seq >= seq);
      // The list has somebody's own value where they set one. What everybody has is asked for.
      const mine = of.secrets.filter((s) => s.cells[env.slug]?.personal);
      const shared = await Promise.all(
        mine.map((s) =>
          api.secret(env.slug, s.key, s.path, "shared").then(
            ({ version, fp, link }) => ({ ...s, cells: { [env.slug]: { ...s.cells[env.slug]!, version, fp: fp ?? "", link } } }),
            (e) => {
              if (e instanceof SecretsError && e.status === 404) return { ...s, cells: {} };
              throw e;
            },
          ),
        ),
      );
      const way = wayBack(before, env.slug, [...of.secrets.filter((s) => !mine.includes(s)), ...shared]);
      const does = backSays(way);
      const no =
        !manage && backTakes(way) ? (
          <>
            Only an admin can go back to before this: it {backTakes(way)}. <AskAdmins environment={{ name: env.slug }} />
          </>
        ) : since.length === 1 && before.items.every((i) => i.what.every(hasMoved)) ? (
          "Going back brings older values, not folders. Move it back in its Details."
        ) : undefined;
      if (no) return setTakes(no), setBusy(false);
      const moved = before.items.some((i) => i.what.some(hasMoved)) || since.some((c) => c.message.startsWith("moved "));
      const others = [...new Set(since.map((c) => c.by))].map((id) => somebody(id).name);
      const yes = await confirmAction(`Go back to how ${env.name} was before this? ${since.length < 2 ? "This change is undone." : since.some((c) => c.seq === seq) ? `This change and ${many(since.length - 1, "later one")} by ${listed(others)} are undone.` : `This change and more than ${since.length - 1} later ones are undone.`} ${does}${mine.length ? " Values only you have go back too." : ""}${moved ? " What was moved stays in its folder." : ""} Apps get the older values with their next deploy.`, { action: "Go back", danger: false });
      if (!yes) return setBusy(false);
      const { change, items = [] } = await toDo(`Take ${env.name} back to before this`, () => api.rollback(env.slug, { to: seq - 1, message: `back to before ${exact.format(r.at)}`, ...(approval && { bypass: true, reason: why.trim() }) }));
      const undo = change && !approval && (manage || !adds(items)) ? { label: "Undo", run: () => void toDo(`Undo it in ${env.name}`, () => api.rollback(env.slug, { to: change.seq - 1, message: "undone" })).then(() => (of.changed(), showNotice({ text: `${env.name} is as it was` })), (e) => noticeFailed("Couldn't undo it", e)) } : undefined;
      showNotice({ text: change ? `${env.name} is back to how it was before` : `${env.name} was like that already`, ...(undo && { action: undo }) });
      setAsking(false);
      of.changed();
    } catch (e) {
      noticeFailed("Couldn't go back", e);
    }
    setBusy(false);
  };
  const then = async () => {
    try {
      saveText(`${project}.${env.slug}.env`, await toDo(`Download ${env.name}'s values`, () => api.exportText(env.slug, "dotenv", r.path ?? "/", seq)));
      showNotice({ text: `Downloaded ${env.name}'s values as they were then` });
    } catch (e) {
      noticeFailed("Couldn't download them", e);
    }
  };
  if (asking)
    return (
      <form
        className="sk-asking"
        onSubmit={(e) => {
          e.preventDefault();
          if (why.trim() && !busy) void run();
        }}
        onKeyDown={(e) => {
          if (e.key !== "Escape") return;
          e.preventDefault();
          e.stopPropagation();
          setAsking(false);
        }}
      >
        <span className="sk-typed">
          <input ref={field} data-words aria-label="Why" placeholder="Why it can't wait for an approval" value={why} maxLength={300} onChange={(e) => setWhy(e.target.value)} />
        </span>
        <button className="sk-button sk-outline" disabled={!why.trim() || busy}>
          Go back
        </button>
        <button type="button" className="sk-button" onClick={() => setAsking(false)}>
          Cancel
        </button>
      </form>
    );
  return (
    <div className="sk-actions">
      {takes && (
        <p className="sk-note" role="status">
          {takes}
        </p>
      )}
      {(!approval || manage) && !takes && (
        <button className="sk-button sk-outline" disabled={busy} onClick={() => (approval ? setAsking(true) : void run())}>
          {approval ? "Go back to before this, without approval" : "Go back to before this"}
        </button>
      )}
      <button className="sk-button" onClick={() => void then()}>
        Download the values as they were then
      </button>
    </div>
  );
}
