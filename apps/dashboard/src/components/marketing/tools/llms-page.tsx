import { useMemo, useState } from "react";
import { checkLlms, EXAMPLE_LLMS, writeLlms, type Llms, type LlmsLink } from "@/lib/tools/llms";
import { words } from "@/lib/tools/words/llms-txt";
import { WRAP } from "../layout";
import { FOCUS } from "../nav-panels";
import { useHash } from "./hash";
import { Asked, Copy, Editor, Line, Mistakes, Pick, Read, ToolPage } from "./kit";
import "./llms.css";

const TEXT_BUTTON = `rounded text-[13px] text-accent hover:underline ${FOCUS}`;

/** The file's own marks in the page's colour, its links readable. */
function paint(line: string) {
  const head = /^(#{1,6}\s|>\s?)(.*)$/.exec(line);
  if (head) return <><span className="tl-llms-mark">{head[1]}</span><span className={head[1]!.startsWith("#") ? "text-fg" : "text-muted"}>{head[2]}</span></>;
  const link = /^(\s*[-*+]\s)(\[[^\]]*\])(\([^)]*\))(.*)$/.exec(line);
  if (link) return <><span className="tl-llms-mark">{link[1]}</span><span className="text-fg">{link[2]}</span><span className="text-subtle">{link[3]}</span><span className="text-muted">{link[4]}</span></>;
  return <span className="text-muted">{line}</span>;
}

export function LlmsPage() {
  const [mode, setMode] = useState<"write" | "check">("write");
  const [form, setForm] = useState<Llms>(EXAMPLE_LLMS);
  const made = useMemo(() => writeLlms(form), [form]);
  const [pasted, setPasted] = useState("");
  const text = mode === "write" ? made : pasted;
  const check = useMemo(() => checkLlms(text), [text]);
  const mark = (n: number) => (check.findings.some((f) => f.line === n && f.level === "bad") ? "bad" : check.findings.some((f) => f.line === n) ? "warn" : undefined);
  useHash({ do: mode }, (was) => {
    if (was.get("do") === "check") setMode("check");
  });

  const sections = (to: Llms["sections"]) => setForm({ ...form, sections: to });
  const links = (s: number, to: LlmsLink[]) => sections(form.sections.map((x, i) => (i === s ? { ...x, links: to } : x)));
  const bad = check.findings.filter((f) => f.level === "bad").length;
  const count = check.sections.reduce((a, s) => a + s.links.length, 0);

  return (
    <ToolPage slug="llms-txt" words={words} hue="var(--kind-search-mark)">
      <div className={`${WRAP} pt-6 sm:pt-8`}>
        <Pick label="What to do" of={[["write", "Write one"], ["check", "Check the one you have"]]} at={mode} pick={(m) => {
          // Whoever goes to check starts with something to look at.
          if (m === "check" && !pasted) setPasted("# Harbor Books\n\nAn independent bookshop in Lisbon.\n\n## Shop\n\n- [New this week](https://harborbooks.example/new.md)\n- https://harborbooks.example/delivery.md\n- [Returns](http://harborbooks.example/returns.md) 30 days to send a book back\n\n## Optional\n\n- [Opening hours](/hours.md): This month, holidays included\n\n# Visit\n");
          setMode(m);
        }} className="-ml-2" />
      </div>
      <div className={`${WRAP} tl-llms`}>
        <div className="min-w-0">
          {mode === "write" ? (
            <div className="space-y-5">
              <div className="grid gap-4 sm:grid-cols-[1fr_1.6fr]">
                <Line label="Name of the site" value={form.name} set={(name) => setForm({ ...form, name })} />
                <Line label="What it is, in a sentence or two" value={form.summary} set={(summary) => setForm({ ...form, summary })} />
              </div>
              <Line label="What a reader should know (optional)" value={form.details} set={(details) => setForm({ ...form, details })} />
              {form.sections.map((s, i) => (
                <fieldset key={i} className="tl-llms-section">
                  <div className="flex items-end gap-3">
                    <Line label="Section" value={s.title} set={(title) => sections(form.sections.map((x, n) => (n === i ? { ...x, title } : x)))} className="w-48" />
                    <button type="button" onClick={() => sections(form.sections.filter((_, n) => n !== i))} className={`mb-2.5 rounded text-[13px] text-muted hover:text-fg ${FOCUS}`}>Remove</button>
                  </div>
                  {s.links.map((l, n) => (
                    <div key={n} className="tl-llms-link">
                      <input aria-label="Name of the page" value={l.name} placeholder="Name" onChange={(e) => links(i, s.links.map((x, m) => (m === n ? { ...x, name: e.target.value } : x)))} />
                      <input aria-label="Its address" value={l.url} placeholder="https://…" onChange={(e) => links(i, s.links.map((x, m) => (m === n ? { ...x, url: e.target.value } : x)))} className="font-mono text-[12.5px]" />
                      <input aria-label="What it answers" value={l.note} placeholder="What it answers" onChange={(e) => links(i, s.links.map((x, m) => (m === n ? { ...x, note: e.target.value } : x)))} />
                      <button type="button" aria-label="Remove the link" onClick={() => links(i, s.links.filter((_, m) => m !== n))} className={`rounded-md text-subtle hover:text-fg ${FOCUS}`}>×</button>
                    </div>
                  ))}
                  <button type="button" onClick={() => links(i, [...s.links, { name: "", url: "", note: "" }])} className={`${TEXT_BUTTON} mt-2`}>Add a link</button>
                </fieldset>
              ))}
              <button type="button" onClick={() => sections([...form.sections, { title: "Docs", links: [{ name: "", url: "", note: "" }] }])} className={TEXT_BUTTON}>Add a section</button>
            </div>
          ) : (
            <>
              <p aria-live="polite" className="text-[clamp(1.35rem,4.5vw,1.75rem)] leading-tight font-semibold tracking-[-0.035em]">
                {!pasted.trim() ? "Paste your file on the right." : bad ? `${bad} ${bad === 1 ? "thing breaks" : "things break"} the format.` : check.findings.length ? "It’s valid, and could say more." : "It’s valid, with nothing to add."}
              </p>
              <p className="mt-2 text-[14px] text-muted">{pasted.trim() && <>{check.name ? `“${check.name}”` : "No title"}, {check.sections.length} {check.sections.length === 1 ? "section" : "sections"}, {count} {count === 1 ? "link" : "links"}.</>}</p>
              <ol className="tl-llms-found">
                {pasted.trim() && check.findings.map((f) => <li key={`${f.line}${f.text}`} data-level={f.level}><b>{f.line}</b><span>{f.text}</span></li>)}
              </ol>
            </>
          )}
        </div>
        <div className="tl-card">
          <div className="tl-card-tab"><span>llms.txt</span>{text.trim() && <Copy text={text} />}</div>
          {mode === "write" ? <pre tabIndex={0} aria-label="Your llms.txt" className="tl-file tl-card-text">{made.split("\n").map((l, i) => <span key={i}>{paint(l)}{"\n"}</span>)}</pre> : <Editor label="Your llms.txt" value={pasted} set={setPasted} paint={paint} numbers={mark} least={20} hint="# Your site" />}
        </div>
      </div>

      <div className="border-t border-line">
        <Read words={words} look="left" />
        <Mistakes words={words} look="text" />
        <Asked words={words} look="beside" />
      </div>
    </ToolPage>
  );
}
