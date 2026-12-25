import { useEffect, useMemo, useState } from "react";
import { appsApi } from "@/lib/apps-api";
import type { FunctionFile } from "@/lib/apps-function";
import { ApiError } from "@/lib/roll-api";
import { Failed, Wait } from "../states";
import { changesOf } from "./code-model";
import type { Deploy } from "./data";
import type { Hand } from "./desk";
import { uploadOf } from "./model";
import "./code.css";

/** What a function's code loses and gets when another deployment goes live. Read when somebody asks to see it, and kept nowhere. */
export function CodeChanges({ desk, to, among }: { desk: Hand; to: Deploy; among: readonly Deploy[] }) {
  const { id, name, env } = desk.app;
  const now = uploadOf(among, env.value?.active?.id), then = uploadOf(among, to.id);
  const [got, set] = useState<{ was: FunctionFile[]; will: FunctionFile[] }>();
  const [no, say] = useState<Error>();
  const [tries, again] = useState(0);
  const twin = now === then;
  useEffect(() => {
    if (twin) return;
    let gone = false;
    const read = async (d: string) => {
      const out: FunctionFile[] = [];
      // One after the other: roll opens the whole upload for each of them.
      for (const { path } of (await appsApi.source(id, name, d)).files) out.push({ path, text: (await appsApi.sourceFile(id, name, d, path)).text ?? "" });
      return out;
    };
    Promise.all([read(now), read(then)]).then(
      ([was, will]) => !gone && set({ was, will }),
      (e: Error) => !gone && say(e),
    );
    return () => void (gone = true);
  }, [id, name, now, then, twin, tries]);
  const all = useMemo(() => got && changesOf(got.was, got.will), [got]);
  if (no instanceof ApiError && no.status === 404) return <p>roll doesn't have the files of both any more.</p>;
  if (no)
    return (
      <Failed
        what="its code"
        error={no}
        again={async () => {
          say(undefined);
          again(tries + 1);
        }}
      />
    );
  if (twin || all?.length === 0) return <p>The code is the same.</p>;
  if (!all) return <Wait />;
  return (
    <div className="fn-changes" tabIndex={0} role="region" aria-label="What changes in the code">
      {all.map((f) => (
        <section key={f.path}>
          <h4>
            {f.path}
            {f.is && <span>{f.is}</span>}
          </h4>
          <ol>
            {f.rows.map((r, i) => (
              <li key={i} data-is={r.kind}>
                <b>{r.kind === "add" ? <ins aria-label="Comes">+</ins> : r.kind === "del" ? <del aria-label="Goes">−</del> : null}</b>
                <code>{r.text}</code>
              </li>
            ))}
          </ol>
        </section>
      ))}
    </div>
  );
}
