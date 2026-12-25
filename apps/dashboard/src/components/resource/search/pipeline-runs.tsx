import { useState } from "react";
import { Plus, X } from "lucide-react";
import { Popover, PopoverPopup, PopoverTrigger } from "@/components/agents/ui/popover";
import { confirmAction } from "@/components/confirm-dialog";
import { esJson } from "@/lib/search-api";
import { engine, madePath, useSearch, why } from "./data";
import { IndexList } from "./index-list";
import type { Held } from "./indexes";
import type { User } from "./pipelines";

const KEY = "index.default_pipeline";
type Template = { index_patterns: string[]; template?: { settings?: Record<string, unknown> & { index?: Record<string, unknown> } } & Record<string, unknown>; _meta?: { managed?: boolean } } & Record<string, unknown>;

/** What gives a data stream's next indexes their settings, and how it's changed. */
async function templateOf(cluster: string, stream: string) {
  const [s] = (await esJson<{ data_streams: { template: string }[] }>(cluster, "GET", `/_data_stream/${encodeURIComponent(stream)}`)).data_streams;
  const path = `/_index_template/${encodeURIComponent(s!.template)}`;
  const [t] = (await esJson<{ index_templates: { index_template: Template }[] }>(cluster, "GET", path)).index_templates;
  const { created_date: _, created_date_millis: __, modified_date: ___, modified_date_millis: ____, ...of } = t!.index_template;
  const { [KEY]: flat, default_pipeline: bare, index, ...settings } = of.template?.settings ?? {};
  const { default_pipeline: nested, ...rest } = index ?? {};
  return {
    name: s!.template,
    managed: !!of._meta?.managed,
    patterns: of.index_patterns,
    has: (nested ?? flat ?? bare) as string | undefined,
    write: (id: string | null) => esJson(cluster, "PUT", path, { ...of, template: { ...of.template, settings: { ...settings, index: { ...rest, ...(id && { default_pipeline: id }) } } } }),
  };
}

/** Which indexes send what's written to them through it, and which do from now on. */
export function RunsFor({ id, users, all, indexes, again }: { id: string; users: readonly User[]; /** Every pipeline's. */ all: ReadonlyMap<string, readonly User[]>; indexes: readonly Held[]; again: () => Promise<void> }) {
  const { cluster: c } = useSearch();
  const [open, show] = useState(false);
  const [busy, work] = useState("");
  const [wrong, say] = useState("");
  const [note, tell] = useState("");
  const own = users.filter((u) => u.as === "default").map((u) => u.of);
  const set = async (h: Held, to: string | null) => {
    show(false);
    const other = to && [...all].find(([k, l]) => k !== id && l.some((u) => u.as === "default" && u.of === h))?.[0];
    if (other && !(await confirmAction(`Run ${id} for ${h.name} instead of ${other}? An index runs one. ${other} stays, and isn't run for ${h.name} any more.`, { action: "Run this one", danger: false }))) return;
    work(h.name);
    say("");
    tell("");
    try {
      await engine("PUT", `${madePath(c.id, h.name)}/settings`, { [KEY]: to });
      if (h.stream) {
        const t = await templateOf(c.id, h.name);
        if (to ? t.has !== id : t.has === id) {
          if (t.managed) tell(`${h.name} starts a new index now and then, by the template ${t.name}. That's the engine's own, so ${to ? "do this again when it did" : "the next one runs it again"}.`);
          else if (await confirmAction(`${to ? "Also for the indexes" : "Also stop it for the indexes"} ${h.name} starts later? They're made by the template ${t.name}, which is for every name like ${t.patterns.join(" or ")}. It's changed for all of those.`, { action: to ? "Also for those" : "Stop it there too", keep: "Only for now", danger: false })) await t.write(to);
          else tell(to ? `${h.name} runs it until it starts its next index.` : `The next index ${h.name} starts runs it again.`);
        }
      }
    } catch (e) {
      say(why(e));
    }
    await again();
    work("");
  };
  const free = indexes.filter((h) => !own.includes(h));
  return (
    <section className="se-runs">
      <h3>Runs for</h3>
      {users.length ? (
        <ul>
          {users.map((u) => (
            <li key={`${u.of.name} ${u.as}`} title={u.as === "final" ? "Its final pipeline: it's run after any other, and is changed with the index's settings" : undefined}>
              {u.of.name}
              {u.as === "final" ? (
                <small>last of all</small>
              ) : (
                <button type="button" disabled={!!busy} aria-label={`Stop running it for ${u.of.name}`} title="Stop running it" onClick={() => void set(u.of, null)}>
                  <X />
                </button>
              )}
            </li>
          ))}
        </ul>
      ) : (
        <p>No index yet. Choose one, and whatever is written to it goes through these steps first. An app can also name it when it writes.</p>
      )}
      {!!free.length && (
        <Popover open={open} onOpenChange={show}>
          <PopoverTrigger className="rp-place se-addstep" disabled={!!busy}>
            <Plus />
            {busy ? "Changing it" : users.length ? "Another index" : "Choose an index"}
          </PopoverTrigger>
          <PopoverPopup align="start" className="ns-pick ns-pick-table">
            <IndexList small indexes={free} pick={(h) => void set(h, id)} />
          </PopoverPopup>
        </Popover>
      )}
      {!!users.length && <p>What&apos;s stored already stays as it is.</p>}
      {note && <p role="status">{note}</p>}
      {wrong && <p role="alert">{wrong}</p>}
    </section>
  );
}
