import { useEffect, useMemo, useRef, useState, type DragEvent } from "react";
import { Dices, FileUp } from "lucide-react";
import { forgetDrafts, useDraft, useLeaveGuard } from "@/lib/drafts";
import { FOLDER_PATH, SECRET_KEY, type Op } from "@/lib/secrets-api";
import { generateValue } from "@/lib/secrets-generate";
import { misfit } from "@/lib/secrets-required";
import { noticeFailed, showNotice } from "@/lib/notice";
import { usePageAddress } from "../address";
import type { PageProps } from "../page";
import { AskAdmins } from "../people";
import { open, read } from "../pasted";
import { Chips, Panel, Typed } from "../values";
import { useAgainst } from "./against";
import { useCame } from "./came";
import { folderOf, idOf, useApi, useFolder, useRequired, versionOf, type Project } from "./data";
import { startsIn, wentInto } from "./into";
import { Why } from "./takes";
import { useServices } from "./used";
import { listed, many } from "./words";
import { OtherWays } from "./ways-in";
import { TakesIn } from "./refs";
import { useWrite, type Part } from "./write";

/** What's typed here and not saved is kept under it, in the tab's memory only. A preview has its own. */
export const draftOf = (project: string, of: Project) => `secrets:${project}:${of.reads ? of.envs[0]?.slug : ""}:`;

/** One typed in, or a whole .env pasted into either field. Closed before it's saved, it's all there when it's opened again. */
export function Add({ of, project, can, text, setText, close }: Pick<PageProps, "project" | "can"> & { of: Project; /** What was pasted. */ text: string; setText: (text: string) => void; close: () => void }) {
  const { mine: envs, secrets } = of;
  const { asked } = usePageAddress();
  const { name: named } = useCame(project.id, secrets);
  const required = useRequired(project.id).value;
  const api = useApi(project.id);
  const { write, busy } = useWrite(project.id, of);
  const inside = asked.folder && FOLDER_PATH.test("/" + asked.folder) ? asked.folder : "";
  const draft = draftOf(project.id, of);
  const [typed, setName] = useDraft(draft + "name", () => "");
  const name = typed.trim();
  const [value, setValue] = useDraft(draft + "value", () => "");
  const [why, setWhy] = useDraft(draft + "why", () => "");
  const [folder, setFolder] = useDraft(draft + "folder", () => inside);
  const [chosen, setInto] = useDraft<string[]>(draft + "into", () => startsIn(project.id, envs, asked.env));
  // One that's gone since, or that they may no longer write to, isn't one of them any more.
  const into = useMemo(() => envs.filter((e) => chosen.includes(e.slug)).map((e) => e.slug), [envs, chosen]);
  /** What somebody ticked or unticked, against what it starts as. */
  const [turned, turn] = useDraft<readonly string[]>(draft + "turned", () => []);
  const [over, setOver] = useState(false);
  const first = useRef<HTMLInputElement>(null);
  const picker = useRef<HTMLInputElement>(null);

  const path = folder ? "/" + folder : "/";
  useFolder(of, path);
  const at = (key: string) => secrets.find((s) => s.id === idOf(path, key));
  const shut = of.envs.filter((e) => !of.may(e.slug));
  const where = listed(envs.filter((e) => into.includes(e.slug)).map((e) => e.name));
  const badFolder = FOLDER_PATH.test(path) ? null : "Letters, digits, _ and -, with / between folders";
  const { given, wrong } = useMemo(() => read(text), [text]);
  const unsaved = text ? `${many(given.length, "secret")} ${given.length === 1 ? "isn't saved. It's" : "aren't saved. They're"}` : name || value ? `${name || "What you typed"} isn't saved. It's` : "";
  const left = useRef(unsaved);
  useEffect(() => void (left.current = unsaved), [unsaved]);
  /** On its way to the server, and closed meanwhile: how that went says whether it's kept. */
  const saving = useRef(false);
  const closed = useRef(false);
  useEffect(() => {
    closed.current = false;
    return () => {
      closed.current = true;
      if (saving.current) return;
      if (left.current) showNotice({ text: `${left.current} still in Add` });
      else forgetDrafts(draft);
    };
  }, [draft]);
  useLeaveGuard(!!unsaved);
  const rows = given.map((g) => {
    const cells = into.map((env) => [env, at(g.key)?.cells[env]] as const);
    const link = cells.find(([, c]) => c?.link)?.[1]?.link;
    const has = cells.filter(([, c]) => c).map(([env]) => envs.find((e) => e.slug === env)!.name);
    // What's there already stays, unless somebody ticks it.
    const mine = cells.some(([, c]) => c?.personal);
    return { ...g, cells: Object.fromEntries(cells), link, mine, has, on: !link && !mine && has.length > 0 === turned.includes(g.key) };
  });
  const going = rows.filter((r) => r.on);
  const there = rows.filter((r) => r.has.length > 0 && !r.link && !r.mine);
  const against = useAgainst(project.id, of, { text, path, into, there });
  /** What's another value there and would stay as it is. */
  const kept = there.filter((r) => !r.on && against.other.includes(r.key)).map((r) => r.key);

  const paste = (raw: string) => {
    const { given } = read(raw);
    // One value with an = in it is still one value.
    if (!given.length || (given.length === 1 && (name || !/^\s*(export\s+)?[A-Za-z_]\w*\s*=/.test(raw)))) return false;
    setText(raw);
    return true;
  };
  const drop = (e: DragEvent) => {
    e.preventDefault();
    setOver(false);
    if (e.dataTransfer.files.length) void open(e.dataTransfer.files[0], setText);
    else paste(e.dataTransfer.getData("text"));
  };

  const rule = required?.find((r) => r.key === name && r.path === path);
  const was = at(name);
  const linked = into.map((env) => was?.cells[env]?.link).find(Boolean);
  const already = envs.filter((e) => into.includes(e.slug) && was?.cells[e.slug]).map((e) => e.name);
  const odd = !!name && !SECRET_KEY.test(name);
  /** What was probably meant: `new relic-key` is NEW_RELIC_KEY. */
  const fits = name.toUpperCase().replace(/[^A-Z0-9_]+/g, "_").replace(/^_+|_+$/g, "").replace(/^(?=\d)/, "_");
  const badName = odd ? "Letters, digits and _, and no digit first" : linked ? `It comes from ${named(linked)} there` : into.some((env) => was?.cells[env]?.personal) ? "You have your own value there. Open it to change it" : null;
  const bad = value ? misfit(rule, value) : null;
  const ready = !busy && into.length > 0 && !badFolder && (text ? going.length > 0 : !!name && !!value && !badName && !bad);

  const services = useServices(project).value ?? [];
  /** What runs where, for whoever has to choose. */
  const run = into.length ? [] : envs.flatMap((e) => services.filter((s) => s.environments.some((x) => x.name === e.slug)).map((s) => [s.name, e.name] as const));
  const ran = [...new Set(run.map(([, where]) => where))];
  const names = [...new Set(run.map(([app]) => app))];
  const chips = useRef<HTMLDivElement>(null);
  /** Everything but where. */
  const nowhere = !into.length && !!(text || (name && value));
  const save = async () => {
    if (nowhere) return chips.current?.querySelector("button")?.focus();
    if (!ready) return;
    const ops = async (env: string): Promise<Op[]> => {
      if (!text) return [{ op: "set", key: name, value, if_version: versionOf(was?.cells[env]) }];
      return Promise.all(
        going.map(async (g) => {
          const cell = at(g.key)?.cells[env];
          // The tag is added to what it has: a set takes the whole list.
          const tags = g.sensitive && [...new Set([...(cell ? (await api.secret(env, g.key, path)).tags : []), "sensitive"])];
          return { op: "set" as const, key: g.key, value: g.value, if_version: versionOf(cell), ...(g.comment && { comment: g.comment }), ...(tags && { tags }) };
        }),
      );
    };
    const what = text ? many(going.length, "secret") : name;
    saving.current = true;
    let ok = false;
    try {
      const parts: Part[] = await Promise.all(into.map(async (env) => ({ env, path, ops: await ops(env) })));
      ok = !!(await write(
        parts,
        { done: `Saved ${what} in ${where}`, failed: `Couldn't save ${what}`, message: why.trim() || (text ? `added ${what}` : `${already.length ? "changed" : "added"} ${name}`) },
      ));
    } catch (e) {
      return noticeFailed(`Couldn't save ${what}`, e);
    } finally {
      saving.current = false;
    }
    if (!ok) return;
    wentInto(project.id, into);
    if (text) setText("");
    if (closed.current) return forgetDrafts(draft);
    if (text) {
      left.current = "";
      return close();
    }
    // Ready for the next one.
    setName("");
    setValue("");
    first.current?.focus({ preventScroll: true });
  };

  return (
    <Panel title={text ? `${many(given.length, "secret")} pasted` : "Add a secret"} close={close}>
      <form
        className="sk-scroll sk-add"
        data-over={over || undefined}
        onDragOver={(e) => {
          e.preventDefault();
          setOver(true);
        }}
        onDragLeave={() => setOver(false)}
        onDrop={drop}
        onKeyDown={(e) => {
          if (e.key !== "Escape" || e.defaultPrevented) return;
          e.preventDefault();
          close();
        }}
        onSubmit={(e) => {
          e.preventDefault();
          void save();
        }}
      >
        {!text && (
          <>
            <div className="sk-field">
              <span id="sk-name">Name</span>
              <span className="sk-typed">
                <input
                  ref={first}
                  autoFocus
                  aria-labelledby="sk-name"
                  aria-invalid={!!badName || undefined}
                  aria-describedby={badName ? "sk-name-bad" : undefined}
                  value={typed}
                  placeholder={asked.add === "paste" ? "Paste your .env here" : "NAME, or paste a .env"}
                  spellCheck={false}
                  autoComplete="off"
                  autoCapitalize="off"
                  onChange={(e) => setName(e.target.value)}
                  onPaste={(e) => {
                    if (paste(e.clipboardData.getData("text"))) e.preventDefault();
                  }}
                />
              </span>
              {badName && (
                <span className="sk-bad" id="sk-name-bad" role="status">
                  {badName}
                </span>
              )}
              {odd && /[A-Z0-9]/.test(fits) && (
                <button type="button" className="sk-button sk-outline sk-meant" onClick={() => (setName(fits), first.current?.focus({ preventScroll: true }))}>
                  Use <code title={fits}>{fits}</code>
                </button>
              )}
            </div>
            <div className="sk-field">
              <span>Value</span>
              <TakesIn of={of} path={path} into={into} self={name} value={value} set={setValue}>
                <Typed value={value} set={setValue} label="Value" placeholder={"Or take one in: ${OTHER_NAME}"} paste={paste} bad={bad} enter={() => void save()} />
              </TakesIn>
              {/* After the field, so Tab from the name lands in it. */}
              <button type="button" className="sk-button sk-random" onClick={() => setValue(generateValue(48, rule?.password))}>
                <Dices />
                Random
              </button>
            </div>
          </>
        )}
        <div className="sk-field" ref={chips}>
          <span>{text ? "Add to" : "In"}</span>
          <Chips label="Environments" of={envs} on={into} set={setInto} />
          {!into.length && (
            <small role="status">
              Choose where it goes.{ran.length > 0 && ` ${names.length > 3 ? "Your apps" : listed(names)} ${names.length === 1 ? "runs" : "run"} in ${listed(ran)}.`}
            </small>
          )}
          {shut.length > 0 && (
            <small>
              You can't add to {listed(shut.map((e) => e.name))}. <AskAdmins environment={{ name: shut[0].slug }} />
            </small>
          )}
        </div>
        <Why envs={envs} into={into} value={why} set={setWhy} />
        <div className="sk-field">
          <span id="sk-folder">Folder</span>
          <span className="sk-typed">
            <input list="sk-folders" aria-labelledby="sk-folder" aria-invalid={!!badFolder || undefined} aria-describedby={badFolder ? "sk-folder-bad" : undefined} value={folder} placeholder="None" spellCheck={false} autoCapitalize="off" autoComplete="off" onChange={(e) => setFolder(e.target.value.replace(/^\/+/, ""))} />
          </span>
          <datalist id="sk-folders">
            {of.folders.map((f) => (
              <option key={f} value={folderOf({ path: f })} />
            ))}
          </datalist>
          {badFolder && (
            <span className="sk-bad" id="sk-folder-bad" role="status">
              {badFolder}
            </span>
          )}
        </div>
        {there.length > 0 && against.ask && (
          <div className="sk-against">
            <span role="status">{!against.asked ? `${there.length === 1 ? "1 is" : `${there.length} are`} already there` : against.other.length ? `${many(against.other.length, "value")} ${against.other.length === 1 ? "is" : "are"} different there` : "Nothing is different there"}</span>
            {!against.asked ? (
              <button type="button" className="sk-button sk-outline" disabled={against.busy} onClick={() => void against.ask?.()}>
                {against.busy ? "Comparing…" : "Which are different?"}
              </button>
            ) : (
              kept.length > 0 && (
                <button type="button" className="sk-button sk-outline" onClick={() => turn([...turned, ...kept])}>
                  {kept.length === 1 ? "Replace it" : `Replace ${kept.length}`}
                </button>
              )
            )}
          </div>
        )}
        {text && (
          <ul className="sk-pasted">
            {rows.map((r) => (
              <li key={r.key} data-off={!r.on || undefined}>
                <label>
                  <input type="checkbox" checked={r.on} disabled={!!r.link || r.mine} onChange={() => turn(turned.includes(r.key) ? turned.filter((k) => k !== r.key) : [...turned, r.key])} />
                  <code title={r.key}>{r.key}</code>
                </label>
                <span data-replaces={(r.on && r.has.length > 0) || undefined}>{r.link ? `From ${named(r.link)}` : r.mine ? "You have your own" : !into.length ? "" : !r.has.length ? "New" : r.on ? "Replaces it" : (against.said(r) ?? (r.has.length < into.length ? `Already in ${listed(r.has)}` : "Already there"))}</span>
              </li>
            ))}
            {wrong.map((w) => (
              <li key={w} className="sk-bad">
                {w}
              </li>
            ))}
          </ul>
        )}
        <div className="sk-actions">
          {text ? (
            <button type="button" className="sk-button sk-start" onClick={() => setText("")}>
              Start over
            </button>
          ) : (
            <button type="button" className="sk-button sk-start" onClick={() => picker.current?.click()}>
              <FileUp />
              Open a .env
            </button>
          )}
          <input
            ref={picker}
            type="file"
            hidden
            aria-label="Open a .env"
            onChange={(e) => {
              void open(e.target.files?.[0], setText);
              e.target.value = "";
            }}
          />
          <button className="sk-button sk-primary" disabled={!ready && !nowhere}>
            {busy ? "Saving…" : text ? `Save ${going.length || ""}` : already.length ? "Replace it" : "Save"}
          </button>
        </div>
        {!text && !name && !value && <OtherWays can={can} />}
      </form>
    </Panel>
  );
}
