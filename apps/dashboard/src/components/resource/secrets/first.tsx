import { useRef, useState } from "react";
import { ChevronRight, FileUp, KeyRound } from "lucide-react";
import type { PageProps } from "../page";
import { open, read } from "../pasted";
import { CopyText } from "../values";
import type { Project } from "./data";
import { Unlinked } from "./side";

/** The CLI reads each on the machine that's signed in to it (docs/secrets/moving-from.md). */
const from = [
  ["Doppler", "export DOPPLER_TOKEN=…\nroll secrets import --from doppler \\\n  --source shop --all-environments"],
  ["Infisical", "roll secrets import --from infisical \\\n  --source <workspace id> \\\n  --all-environments --recursive"],
  ["1Password", "roll secrets import --from 1password \\\n  --source Prod -e production"],
  ["Vault", "roll secrets import --from vault \\\n  --source secret/shop --recursive -e production"],
  ["AWS Secrets Manager", "roll secrets import --from aws \\\n  --source prod/shop/ -e production"],
  ["Kubernetes", "kubectl get secret shop -o json \\\n  | jq '.data | map_values(@base64d)' \\\n  | roll secrets import - -e production"],
];

/** None yet: paste them, link what's on the canvas, or bring them from where they are. */
export function First({ of, project, can, take, one }: Pick<PageProps, "project" | "can"> & { of: Project; take: (text: string) => void; one: () => void }) {
  const [shown, show] = useState("");
  const [over, setOver] = useState(false);
  const [wrong, setWrong] = useState(false);
  const picker = useRef<HTMLInputElement>(null);
  const given = (text: string) => {
    if (read(text).given.length) take(text);
    else setWrong(!!text.trim());
  };
  if (!can.anywhere.change) return <p className="sk-none sk-first">No secrets yet. An admin of {project.name} can add them.</p>;
  return (
    <div className="sk-first">
      <section
        data-over={over || undefined}
        onDragOver={(e) => {
          e.preventDefault();
          setOver(true);
        }}
        onDragLeave={() => setOver(false)}
        onDrop={(e) => {
          e.preventDefault();
          setOver(false);
          if (e.dataTransfer.files.length) void open(e.dataTransfer.files[0], given);
          else given(e.dataTransfer.getData("text"));
        }}
      >
        <h2>Paste your .env</h2>
        <textarea autoFocus value="" aria-label="Paste your .env" spellCheck={false} autoComplete="off" placeholder={"DATABASE_URL=\nSTRIPE_SECRET_KEY=\nSESSION_SECRET="} onChange={(e) => given(e.target.value)} />
        <div className="sk-first-more">
          <button className="sk-button sk-outline" onClick={() => picker.current?.click()}>
            <FileUp />
            Open a file
          </button>
          <button className="sk-button sk-outline" onClick={one}>
            <KeyRound />
            Add one by hand
          </button>
          {wrong && <span role="status">There's no NAME=value in that</span>}
          <input ref={picker} type="file" hidden aria-label="Open a file" onChange={(e) => void open(e.target.files?.[0], given)} />
        </div>
      </section>
      <div>
        {can.manage && <Unlinked of={of} project={project} title="Or link these" />}
        <section>
          <h2>Or bring them from</h2>
          <div className="sk-ways">
            {from.map(([name, code]) => (
              <div key={name}>
                <button aria-expanded={shown === name} onClick={() => show(shown === name ? "" : name)}>
                  {name}
                  <ChevronRight />
                </button>
                {shown === name && (
                  <div className="sk-code">
                    <pre>{code}</pre>
                    <CopyText text={code} />
                  </div>
                )}
              </div>
            ))}
          </div>
        </section>
      </div>
    </div>
  );
}
