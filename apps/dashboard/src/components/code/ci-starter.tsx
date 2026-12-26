import { FilePlus2 } from "lucide-react";
import { useEffect, useState } from "react";
import { Link } from "@/components/link";
import { changeHref } from "@/components/repo/paths";
import { codeApi, type Change, type CiStarter } from "@/lib/code-api";
import { canChange, useViewer } from "@/lib/viewer";
import { More } from "./ci-receipt";
import { Connecting, primary } from "../ui";

const TITLE = "Add checks to roll.toml";
const EXAMPLE = `[checks.test]
image = "node:22"
setup = "npm ci"
run = "npm test"`;

/** The checks a repo's own files suggest (`GET …/ci/starter`), and one button that opens them as a change. */
export function StarterChecks({ repo }: { repo: string }) {
  const viewer = useViewer();
  const [s, setS] = useState<CiStarter | null | undefined>(undefined);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [made, setMade] = useState<Change | null>(null);
  useEffect(() => {
    let alive = true;
    codeApi.ciStarter(repo).then(
      (v) => alive && setS(v),
      () => alive && setS(null),
    );
    return () => {
      alive = false;
    };
  }, [repo]);
  if (s === undefined) return <Connecting shape="lines" rows={3} label="Reading how this repository is tested…" />;
  const text = s?.files?.["roll.toml"]?.content;
  if (!s || !text)
    return (
      <div className="mt-4 space-y-3">
        {s && !s.declares && <p className="text-[13px] text-muted">roll didn&apos;t find how this repository is tested. Write a check like this one:</p>}
        <pre className="max-w-xl overflow-x-auto rounded-lg border border-line bg-bg px-4 py-3 font-mono text-[12px] leading-5">{EXAMPLE}</pre>
        {s && <LeftOut list={s.left_out} />}
      </div>
    );
  const from = [...new Set(s.checks.map((c) => c.from))];
  const open = async () => {
    setBusy(true);
    setError(null);
    try {
      setMade(await codeApi.createChange(repo, { title: TITLE, message: TITLE, body: `roll suggested these checks from ${from.join(", ")}.`, base: s.base, files: { "roll.toml": { content: text } } }));
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };
  return (
    <div className="mt-4 space-y-3">
      <p className="text-[13px]">
        roll read <span className="font-mono text-[12.5px]">{from.join(", ")}</span> and suggests {s.checks.length === 1 ? "this check" : `these ${s.checks.length} checks`}:
      </p>
      <pre className="max-h-96 max-w-3xl overflow-auto rounded-lg border border-line bg-bg px-4 py-3 font-mono text-[12px] leading-5">{text}</pre>
      <LeftOut list={s.left_out} />
      {made ? (
        <Link href={changeHref(repo, made.number)} className="inline-flex text-[13px] text-accent hover:underline">
          Change #{made.number} is open: watch its checks run
        </Link>
      ) : canChange(viewer, { owner: repo.split("/")[0]! }) ? (
        <div className="flex flex-wrap items-center gap-3">
          <button type="button" className={primary} disabled={busy} onClick={open}>
            <FilePlus2 className="size-3.5" strokeWidth={1.5} /> {busy ? "Opening…" : "Open as a change"}
          </button>
          <span className="text-[12px] text-subtle">They run once on that change, so you see them work before it lands.</span>
        </div>
      ) : null}
      {error && (
        <p role="status" className="text-[12px] text-danger">
          {error}
        </p>
      )}
    </div>
  );
}

function LeftOut({ list }: { list: CiStarter["left_out"] }) {
  if (list.length === 0) return null;
  return (
    <More label={`Left out (${list.length})`}>
      <ul className="space-y-1 pt-1.5 pl-[18px] text-[12px] text-muted">
        {list.map((l) => (
          <li key={l.what}>
            <span className="font-mono">{l.what}</span>
            <span className="text-subtle">: {l.why}</span>
          </li>
        ))}
      </ul>
    </More>
  );
}
