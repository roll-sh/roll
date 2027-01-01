import { useMemo, useState } from "react";
import { checkEnv, EXAMPLE_ENV, EXAMPLE_ENV_EXAMPLE, exampleOf, type Finding } from "@/lib/tools/env";
import { words } from "@/lib/tools/words/env-checker";
import { WRAP } from "../layout";
import { FOCUS } from "../nav-panels";
import { Asked, Copy, Editor, Mistakes, Read, ToolPage } from "./kit";
import "./env.css";

const SAYS: Record<Finding["level"], string> = { bad: "Broken", leak: "Secret", warn: "Risky", note: "Look" };
const WORST: Finding["level"][] = ["leak", "bad", "warn", "note"];

/** A line with its value dimmed, so the names stand out and a shoulder-surfer has less to read. */
function paint(line: string) {
  if (/^\s*#/.test(line)) return <span className="text-subtle">{line}</span>;
  const eq = line.indexOf("=");
  return eq < 0 ? line : <><span className="text-fg">{line.slice(0, eq)}</span><span className="text-subtle">=</span><span className="text-muted">{line.slice(eq + 1)}</span></>;
}

export function EnvPage() {
  const [text, setText] = useState(EXAMPLE_ENV);
  const [example, setExample] = useState(EXAMPLE_ENV_EXAMPLE);
  const { findings, keys, missing, extra } = useMemo(() => checkEnv(text, example), [text, example]);
  const safe = useMemo(() => exampleOf(text), [text]);
  const mark = (n: number) => WORST.find((l) => findings.some((f) => f.line === n && f.level === l));
  const grave = findings.filter((f) => f.level === "bad" || f.level === "leak").length;
  const byLine = [...Map.groupBy(findings, (f) => f.line)];

  const go = (line: number) => {
    const el = document.querySelector<HTMLTextAreaElement>(".tl-env-yours textarea");
    if (!el) return;
    const from = text.split("\n").slice(0, line - 1).join("\n").length + (line > 1 ? 1 : 0);
    el.focus();
    el.setSelectionRange(from, from + (text.split("\n")[line - 1]?.length ?? 0));
  };

  return (
    <ToolPage slug="env-checker" words={words} hue="var(--kind-bucket-mark)">
      <div className={`${WRAP} tl-env`}>
        <div className="tl-env-desk">
          <div className="min-w-0">
            <div className="flex flex-wrap items-center justify-between gap-2 pb-3">
              <h2 className="font-mono text-[14px]">.env</h2>
              <button type="button" onClick={() => { setText(""); setExample(""); }} className={`rounded text-[13px] text-muted hover:text-fg ${FOCUS}`}>Clear it and paste yours</button>
            </div>
            <Editor label="Your .env file" value={text} set={setText} paint={paint} numbers={mark} least={16} hint={"DATABASE_URL=…\nSESSION_SECRET=…"} className="tl-env-yours" />
            <div className="mt-9">
              <h2 className="pb-3 text-[14px] text-muted">The <span className="font-mono text-fg">.env.example</span> you have, to compare with</h2>
              <Editor label="Your .env.example file" value={example} set={setExample} paint={paint} least={9} hint="Paste it here, or leave this empty" />
            </div>
          </div>
          <div className="min-w-0">
            <p aria-live="polite" className="pb-3 text-[14px] text-muted">
              {!keys.length && !findings.length ? "Nothing to check yet." : <><b className="font-medium text-fg">{keys.length} {keys.length === 1 ? "key" : "keys"}</b>, {grave ? <b className="font-medium text-danger">{grave} to fix now</b> : findings.length ? "nothing broken" : "and nothing wrong"}{missing.length > 0 && <>, {missing.length} missing</>}</>}
            </p>
            <ol className="tl-env-notes">
              {byLine.map(([line, list]) => (
                <li key={line} data-level={WORST.find((l) => list.some((f) => f.level === l))}>
                  <button type="button" onClick={() => go(line)} aria-label={`Go to line ${line}`} className={FOCUS}>{line}</button>
                  <div>{list.map((f) => <p key={f.text}><b>{SAYS[f.level]}</b> {f.text}</p>)}</div>
                </li>
              ))}
              {missing.length > 0 && <li data-level="bad"><span aria-hidden>+</span><div><p><b>Missing</b> Your .env.example also has {missing.map((k, i) => <span key={k}>{i > 0 && ", "}<code>{k}</code></span>)}.</p></div></li>}
              {extra.length > 0 && <li data-level="note"><span aria-hidden>?</span><div><p><b>New</b> Not in your .env.example yet: {extra.map((k, i) => <span key={k}>{i > 0 && ", "}<code>{k}</code></span>)}.</p></div></li>}
            </ol>
            <div className="mt-9">
              <div className="flex items-center justify-between gap-3 pb-1.5">
                <h2 className="text-[14px] text-muted">One that’s safe to commit, made from your .env</h2>
                <Copy text={safe} />
              </div>
              <pre tabIndex={0} aria-label="A safe .env.example" className="tl-file tl-env-safe">{safe}</pre>
            </div>
          </div>
        </div>
      </div>

      <div className="border-t border-line">
        <Read words={words} look="under" />
        <Mistakes words={words} look="text" />
        <Asked words={words} look="beside" />
      </div>
    </ToolPage>
  );
}
