import { CircleAlert, FlaskConical, History } from "lucide-react";
import { useState } from "react";
import { Link } from "@/components/link";
import { blobHref, runHref } from "@/components/repo/paths";
import { codeApi, type LookKind, type LookTest, type Receipt, type SecondLook } from "@/lib/code-api";
import { btn } from "../ui";
import { More, PreviewNotes, ReceiptNotes } from "./ci-receipt";

/**
 * What a change's own checks can't say (docs/code/proofs.md, "Risk", "A second look"): how risky it
 * is and why, the tests it edited, and a second look at it. A finding shows the test that proves it.
 * None of it stops a landing.
 */

const RISK = { low: "Low risk", medium: "Medium risk", high: "High risk" } as const;
const ASK: Record<LookKind, { label: string; busy: string; title: string }> = {
  old_tests: { label: "Run the old tests", busy: "Running the old tests…", title: "Runs the tests this change edited or removed, as they were, on its new code" },
  new_tests: { label: "Look for bugs", busy: "Looking for bugs…", title: "Writes a few tests of its own. One counts only if it passes before this change and fails after it" },
};

function Finding({ receipt, look, test, at, writer, onChanged }: { receipt: Receipt; look: SecondLook; test: LookTest; at: number; writer: boolean; onChanged: () => void }) {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const say = async (right: boolean) => {
    setBusy(true);
    setError(null);
    try {
      await codeApi.judgeLook(receipt.id, look.id, at, right);
      onChanged();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };
  return (
    <li className="space-y-1.5 rounded-lg border border-line-2 bg-bg px-3 py-2.5">
      <p className="flex gap-2 text-[12px]">
        <CircleAlert className="mt-0.5 size-3.5 shrink-0 text-danger" strokeWidth={1.5} />
        <span className="min-w-0">{test.why || test.checks}</span>
      </p>
      <p className="pl-[22px] text-[11.5px] text-muted">
        It checked: {test.checks} Passed 3 times before this change{" "}
        {test.before !== null && <RunLink repo={receipt.repo} run={test.before} />}, failed 3 times after {test.after !== null && <RunLink repo={receipt.repo} run={test.after} />}.
      </p>
      <div className="pl-[22px]">
        <More label="The test">
          <pre className="mt-1.5 max-h-72 overflow-auto rounded-md border border-line bg-panel px-2.5 py-2 font-mono text-[11px] leading-5">{test.content}</pre>
          <p className="mt-1 font-mono text-[11px] break-all text-subtle">
            {test.path} · {test.command}
          </p>
          {test.output && <pre className="mt-1.5 max-h-48 overflow-auto rounded-md border border-line bg-panel px-2.5 py-2 font-mono text-[11px] leading-5 text-muted">{test.output}</pre>}
        </More>
      </div>
      {(writer || test.right !== null) && (
        <div className="flex flex-wrap items-center gap-2 pl-[22px] text-[11.5px] text-subtle">
          {test.right === null ? "Is it right?" : test.right ? "Marked right" : "Marked wrong"}
          {writer && (
            <>
              <button type="button" className={btn} disabled={busy || test.right === true} aria-pressed={test.right === true} onClick={() => say(true)}>
                Right
              </button>
              <button type="button" className={btn} disabled={busy || test.right === false} aria-pressed={test.right === false} onClick={() => say(false)}>
                Wrong
              </button>
            </>
          )}
          {error && (
            <span role="status" className="text-danger">
              {error}
            </span>
          )}
        </div>
      )}
    </li>
  );
}

function RunLink({ repo, run }: { repo: string; run: number }) {
  return (
    <Link href={runHref(repo, run)} className="font-mono text-subtle hover:text-fg">
      #{run}
    </Link>
  );
}

function Look({ receipt, look, writer, onChanged }: { receipt: Receipt; look: SecondLook; writer: boolean; onChanged: () => void }) {
  const Icon = look.what === "old_tests" ? History : FlaskConical;
  const tests = look.result?.tests ?? [];
  // Found first; what was set aside is told, folded, so nothing roll threw away is hidden.
  const others = tests.filter((t) => t.state !== "found");
  const WHY: Record<LookTest["state"], string> = { found: "", passed: "passes after the change too", set_aside: "fails after it, and looks meant", unusable: "didn't pass before the change, so it says nothing" };
  return (
    <div className="flex gap-2.5">
      <Icon className="mt-0.5 size-3.5 shrink-0 text-muted" strokeWidth={1.5} />
      <div className="min-w-0 flex-1 space-y-1.5 text-[12px]">
        {look.state === "running" ? (
          <p className="shimmer">{ASK[look.what].busy}</p>
        ) : look.state === "failed" ? (
          <p className="text-muted">
            {look.what === "old_tests" ? "The old tests didn't run" : "roll couldn't look for bugs"}: {look.error}
          </p>
        ) : (
          <p>{look.result?.said}</p>
        )}
        {look.result?.checks
          ?.filter((c) => c.state !== "passed")
          .map((c) => (
            <p key={c.check} className="text-[11.5px] text-muted">
              <span className="font-mono">{c.check}</span> {c.state === "failed" ? "failed" : "couldn't run"} {c.run !== null && <RunLink repo={receipt.repo} run={c.run} />}
            </p>
          ))}
        {tests.some((t) => t.state === "found") && (
          <ul className="space-y-2">
            {tests.map((t, i) => t.state === "found" && <Finding key={t.path} receipt={receipt} look={look} test={t} at={i} writer={writer} onChanged={onChanged} />)}
          </ul>
        )}
        {others.length > 0 && (
          <More label={`${others.length} other ${others.length === 1 ? "test" : "tests"} it wrote`}>
            <ul className="space-y-1 pt-1.5 pl-[18px] text-[11.5px] text-muted">
              {others.map((t) => (
                <li key={t.path}>
                  <span className="font-mono">{t.path}</span> {WHY[t.state]}
                  {t.why && <span className="text-subtle">: {t.why}</span>}
                </li>
              ))}
            </ul>
          </More>
        )}
      </div>
    </div>
  );
}

export function SecondLookNotes({ receipt, writer, onChanged }: { receipt: Receipt; writer: boolean; onChanged: () => void }) {
  const [asking, setAsking] = useState<LookKind | null>(null);
  const [error, setError] = useState<string | null>(null);
  const { risk, tests, second_look: second } = receipt;
  const has = (what: LookKind) => second.looks.some((l) => l.what === what && l.state !== "failed");
  const edits = tests.edited.length + tests.removed.length;
  // Nothing to look at in a change of prose alone; the server says the same.
  const code = (receipt.files ?? []).some((f) => f.state !== "no_code");
  const offers = writer && code ? (["old_tests", "new_tests"] as LookKind[]).filter((w) => !has(w) && (w === "new_tests" || edits > 0)) : [];
  if (risk.level === "low" && second.looks.length === 0 && edits === 0 && offers.length === 0) return null;
  const ask = async (what: LookKind) => {
    setAsking(what);
    setError(null);
    try {
      await codeApi.secondLook(receipt.id, what);
      onChanged();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setAsking(null);
    }
  };
  return (
    <section aria-label="A second look" className="mt-3 space-y-2.5 border-t border-line pt-3">
      <div className="space-y-1">
        <p className="text-[12px]">
          <span className={risk.level === "low" ? "text-muted" : "font-medium"}>{RISK[risk.level]}</span>
          {risk.reasons.length > 0 && <span className="text-muted">: {risk.reasons.join(", ")}</span>}
        </p>
        {edits > 0 && (
          <More label={`Tests it changed (${edits})`}>
            <ul className="space-y-0.5 pt-1.5 pl-[18px] font-mono text-[11.5px] text-muted">
              {tests.edited.map((p) => (
                <li key={p} className="truncate" title={p}>
                  <Link href={blobHref(receipt.repo, receipt.head, p)} className="hover:text-fg">
                    {p}
                  </Link>
                </li>
              ))}
              {tests.removed.map((p) => (
                <li key={p} className="truncate" title={p}>
                  {p} <span className="font-sans text-danger">removed</span>
                </li>
              ))}
            </ul>
          </More>
        )}
      </div>
      {second.looks.map((l) => (
        <Look key={l.id} receipt={receipt} look={l} writer={writer} onChanged={onChanged} />
      ))}
      {offers.length > 0 && (
        <div className="flex flex-wrap items-center gap-2">
          {offers.map((w) => (
            <button key={w} type="button" className={btn} title={ASK[w].title} disabled={asking !== null} onClick={() => ask(w)}>
              {asking === w ? <span className="shimmer">Asking…</span> : ASK[w].label}
            </button>
          ))}
          <span className="text-[11.5px] text-subtle">Charged like a check. Never stops the landing.</span>
        </div>
      )}
      {error && (
        <p role="status" className="text-[11.5px] text-danger">
          {error}
        </p>
      )}
      {second.paused && <p className="text-[11.5px] text-subtle">People found only {second.right} of its last {second.judged} findings here right, so roll writes tests only when asked.</p>}
    </section>
  );
}

/** Under a change's checks: what they looked at, what its preview showed, and a second look. */
export function ChangeNotes({ receipt, writer, onChanged }: { receipt: Receipt; writer: boolean; onChanged: () => void }) {
  return (
    <>
      <ReceiptNotes receipt={receipt} />
      <PreviewNotes receipt={receipt} />
      <SecondLookNotes receipt={receipt} writer={writer} onChanged={onChanged} />
    </>
  );
}
