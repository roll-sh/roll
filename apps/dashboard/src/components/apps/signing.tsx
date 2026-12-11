import { FileKey2, Trash2 } from "lucide-react";
import { useCallback, useEffect, useId, useRef, useState } from "react";
import { appsApi } from "@/lib/apps-api";
import { btn, Confirm, Connecting, CopyButton, ErrorNote, input, Panel, primary, useCopy } from "../ui";
import { message, type Runner } from "./shared";

interface Rule {
  keys: string[];
  required: boolean;
  roll_key: string;
}

/** Keys a project names at most (the API's `MAX_KEYS`). */
const MAX_KEYS = 10;

const PEM = /-----BEGIN PUBLIC KEY-----[A-Za-z0-9+/=\s]+-----END PUBLIC KEY-----/g;

/** A PEM's base64, without its armour or line breaks. */
const body = (pem: string) => pem.replace(/-----[A-Z ]+-----/g, "").replace(/\s+/g, "");

/** A key in a line: the end of its base64 (every P-256 key starts alike). */
const short = (pem: string) => `…${body(pem).slice(-20)}`;

/** The public keys pasted (`cosign.pub`, one or several); `rest`: what wasn't one. */
export function pemKeys(text: string): { keys: string[]; rest: string } {
  return { keys: (text.match(PEM) ?? []).map((k) => k.trim()), rest: text.replace(PEM, "").trim() };
}

/**
 * A project's image signing rule (`roll apps signing`): the cosign public keys its image
 * services' images must be signed by, and whether that's enforced; and roll's own key for the
 * project, which signs the provenance of what roll builds.
 */
export function SigningPanel({ project, projectName, runner }: { project: string; projectName: string; runner: Runner }) {
  const problemId = useId();
  const [rule, setRule] = useState<Rule | null>(null);
  const [failed, setFailed] = useState<string | null>(null);
  // The rule as edited: its keys (some removed), whether it's enforced, and keys pasted to add.
  const [keys, setKeys] = useState<string[]>([]);
  const [required, setRequired] = useState(true);
  const [pasted, setPasted] = useState("");
  const [removing, setRemoving] = useState(false);
  const file = useRef<HTMLInputElement>(null);
  const { copied, copy } = useCopy();

  const show = (r: Rule) => {
    setRule(r);
    setKeys(r.keys);
    // No rule yet: a new one is enforced unless said otherwise, as the API's default is.
    setRequired(r.keys.length ? r.required : true);
    setPasted("");
    setFailed(null);
  };
  const load = useCallback(() => appsApi.signing(project).then(show, (e: unknown) => setFailed(message(e))), [project]);
  useEffect(() => {
    void load();
  }, [load]);

  const added = pemKeys(pasted);
  // A key already named isn't named twice.
  const next = [...keys, ...added.keys.filter((k, i) => !keys.some((x) => body(x) === body(k)) && added.keys.findIndex((x) => body(x) === body(k)) === i)];
  const dirty = !!rule && (next.length !== rule.keys.length || next.some((k, i) => k !== rule.keys[i]) || (rule.keys.length > 0 && required !== rule.required));
  const problem = added.rest ? "Not a public key in PEM (-----BEGIN PUBLIC KEY-----, as cosign generate-key-pair writes cosign.pub)." : next.length > MAX_KEYS ? `At most ${MAX_KEYS} keys.` : null;
  const ok = dirty && !problem && next.length > 0;

  const save = () =>
    runner.run("signing", async () => {
      await appsApi.setSigning(project, { keys: next, required });
      await load();
    });
  const read = async (files: FileList | null) => {
    const texts = await Promise.all([...(files ?? [])].map((f) => f.text()));
    setPasted((p) => [p.trim(), ...texts.map((t) => t.trim())].filter(Boolean).join("\n"));
    if (file.current) file.current.value = "";
  };

  return (
    <Panel
      title="Signed images"
      aside={
        rule && (
          <span className="inline-flex items-center gap-1.5 text-[12px] text-muted">
            <i className={`size-1.5 rounded-full ${rule.keys.length && rule.required ? "bg-ok" : "bg-subtle"}`} />
            {rule.keys.length === 0 ? "no rule: any image deploys" : rule.required ? "required" : "kept, not required"}
          </span>
        )
      }
    >
      <div className="space-y-4 p-5">
        <p className="text-[13px] text-muted">
          With a rule required, <span className="text-fg">{projectName}</span>'s image services deploy only images that carry a cosign signature by one of these keys; one no key has signed fails its deploy
          before anything switches. What roll builds from source passes. Changing the rule takes an admin.
        </p>
        {failed && <ErrorNote error={`Its signing rule couldn't be read: ${failed}`} />}
        {!rule && !failed && <Connecting shape="lines" rows={2} label="Loading the signing rule…" />}

        {rule && (
          <>
            {keys.length > 0 && (
              <ul className="divide-y divide-line rounded-lg border border-line" aria-label="Signing keys">
                {keys.map((k, i) => (
                  <li key={body(k)} className="flex items-center gap-3 px-3 py-2">
                    <span className="w-6 shrink-0 font-mono text-[12px] text-subtle" title="Its number, as a deploy's log names the key that verified">
                      #{i + 1}
                    </span>
                    <span className="min-w-0 flex-1 truncate font-mono text-[12px]" title={k}>
                      {short(k)}
                    </span>
                    <CopyButton id={`key:${i}`} text={k} copied={copied} onCopy={copy} />
                    <button type="button" className="min-h-6 min-w-6 p-1 text-subtle hover:text-fg disabled:opacity-40" aria-label={`Take key ${i + 1} out of the rule`} title="Take it out (saved with Save)" disabled={runner.busy !== null} onClick={() => setKeys((ks) => ks.filter((_, j) => j !== i))}>
                      <Trash2 className="size-3.5" />
                    </button>
                  </li>
                ))}
              </ul>
            )}
            <form
              className="space-y-2"
              onSubmit={(e) => {
                e.preventDefault();
                if (ok) void save();
              }}
            >
              <textarea
                value={pasted}
                onChange={(e) => setPasted(e.target.value)}
                rows={3}
                placeholder={"Add a key: paste cosign.pub\n-----BEGIN PUBLIC KEY-----"}
                aria-label="Public keys to add, in PEM"
                aria-invalid={!!problem}
                aria-describedby={problem ? problemId : undefined}
                spellCheck={false}
                className={`${input} w-full resize-y py-1.5 font-mono text-[12px] ${problem ? "border-danger/60" : ""}`}
              />
              {problem && <p id={problemId} className="text-[12px] text-danger">{problem}</p>}
              {rule.keys.length > 0 && keys.length === 0 && added.keys.length === 0 && <p className="text-[12px] text-muted">A rule names at least one key. To let any image deploy, remove the rule.</p>}
              <div className="flex flex-wrap items-center gap-x-3 gap-y-2">
                <input ref={file} type="file" accept=".pub,.pem,text/plain" multiple hidden aria-label="Public key files" onChange={(e) => void read(e.target.files)} />
                <button type="button" className={btn} onClick={() => file.current?.click()}>
                  <FileKey2 className="size-3.5" /> Choose cosign.pub
                </button>
                <label className="inline-flex items-center gap-1.5 text-[12px] text-muted" title="Off: the keys are kept and nothing is refused">
                  <input type="checkbox" checked={required} onChange={(e) => setRequired(e.target.checked)} />
                  Required for image services' deploys
                </label>
                <span className="ml-auto flex gap-2">
                  {dirty && (
                    <button type="button" className={btn} onClick={() => show(rule)}>
                      Discard
                    </button>
                  )}
                  <button type="submit" className={primary} disabled={!ok || runner.busy !== null}>
                    {runner.busy === "signing" ? <span className="shimmer">Saving…</span> : "Save"}
                  </button>
                </span>
              </div>
            </form>

            <div className="rounded-lg border border-line bg-bg px-3 py-2">
              <p className="text-[11px] text-subtle">roll's key for {projectName}: it signs the provenance of each image roll builds here (a deployment's Provenance). Verify with it.</p>
              <div className="mt-1 flex items-center gap-1">
                <code className="min-w-0 flex-1 truncate font-mono text-[11.5px]" title={rule.roll_key}>
                  {short(rule.roll_key)}
                </code>
                <CopyButton id="roll-key" text={rule.roll_key} copied={copied} onCopy={copy} />
              </div>
            </div>

            {rule.keys.length > 0 &&
              (removing ? (
                <Confirm
                  word={projectName}
                  action="Remove the rule"
                  busy={runner.busy === "signing"}
                  onCancel={() => setRemoving(false)}
                  onConfirm={() =>
                    void runner.run("signing", async () => {
                      await appsApi.deleteSigning(project);
                      setRemoving(false);
                      await load();
                    })
                  }
                >
                  Its {rule.keys.length === 1 ? "key is" : `${rule.keys.length} keys are`} forgotten and any image deploys to <span className="text-fg">{projectName}</span>'s image services, signed or not.
                </Confirm>
              ) : (
                <div className="flex flex-wrap items-center justify-between gap-3">
                  <p className="text-[13px] text-muted">Remove the rule: any image deploys.</p>
                  <button type="button" className={btn} disabled={runner.busy !== null} onClick={() => setRemoving(true)}>
                    <Trash2 className="size-3.5" /> Remove the rule
                  </button>
                </div>
              ))}
          </>
        )}
      </div>
    </Panel>
  );
}
