import { useState } from "react";
import { useKept } from "@/components/agents/ui/kept";
import { ShellDialog as Dialog } from "@/components/lazy-dialogs";
import { noticeFailed, showNotice } from "@/lib/notice";
import { dismissRevealAsk, useRevealAsk, type RevealAsk } from "@/lib/reveal-ask";
import { usePageAddress } from "../address";
import { Keeps, once } from "./asks";
import { useApi, type Project } from "./data";
import { listed, many } from "./words";

/** Several values, or a folder's, in one yes, as the address has it in `see`: "production:/payments:KEY,OTHER". Without names it's all of them. */
export const seeing = (env: string, path: string, keys?: readonly string[]) => [env, path, ...(keys?.length ? [keys.join()] : [])].join(":");
const seen = (project: string, see: string): RevealAsk => {
  const [env, path = "/", keys] = see.split(":");
  return { project, env, path, keys: keys?.split(",").filter(Boolean) };
};

/**
 * What waits for somebody else's yes is asked for here, filled in from what was refused: something that goes on reading an
 * environment (a sync, a link, a login), or several values at once. One value is asked for beside it. Drawn once on the page.
 */
export function AskFirst({ of, project }: { of: Project; project: string }) {
  const { asked, go } = usePageAddress();
  const refused = useRevealAsk();
  const keeps = refused?.lasting && refused.project === project ? refused : null;
  const kept = useKept(keeps ?? (asked.see ? asked.see : null));
  const close = () => (keeps ? dismissRevealAsk() : go({ see: null }, true));
  const it = kept.value;
  return it ? <Question key={kept.key} of={of} ask={typeof it === "string" ? seen(project, it) : it} open={kept.open} close={close} gone={kept.onExited} /> : null;
}

function Question({ of, ask: { project, env, path, keys, lasting }, open, close, gone }: { of: Project; ask: RevealAsk; open: boolean; close: () => void; gone: () => void }) {
  const api = useApi(project);
  const { go } = usePageAddress();
  const [why, setWhy] = useState("");
  const [busy, setBusy] = useState(false);
  const e = of.envs.find((x) => x.slug === env);
  const where = e?.name ?? env;
  const one = keys?.length === 1;
  const send = async () => {
    if (!why.trim() || busy) return;
    setBusy(true);
    try {
      const { id } = await api.openRevealRequest(env, lasting ? { kind: "lasting", lasting, reason: why.trim() } : { path, keys, reason: why.trim() });
      close();
      showNotice({ text: lasting ? "Asked. Once somebody says yes, do the same again within an hour" : `Asked. Once somebody says yes, you can see ${one ? "it" : "them"} one time, within an hour`, action: { label: "Look at it", run: () => go({ place: "approvals", item: null, see: null, ask: `${env}:${id}` }) } });
      of.changed();
    } catch (x) {
      noticeFailed("Couldn't ask", x);
    }
    setBusy(false);
  };
  return (
    <Dialog
      open={open}
      onClose={close}
      onExited={gone}
      title={lasting ? "Somebody else has to say yes first" : `Ask to see ${keys?.length ? (one ? keys[0] : many(keys.length, "secret")) : "every secret"} in ${!keys?.length && path !== "/" ? `${path.slice(1)}, in ${where}` : where}?`}
      className="w-[min(440px,100%)] wrap-anywhere"
      over
      footer={
        <>
          <button type="button" onClick={close} className="h-8 rounded-md px-3 text-[12.5px] text-muted hover:bg-fg/[0.05] hover:text-fg">
            Cancel
          </button>
          <button form="sk-ask-first" disabled={!why.trim() || busy} className="flex h-8 items-center rounded-md bg-fg px-3 text-[12.5px] font-medium text-bg transition-opacity hover:opacity-90 disabled:opacity-40">
            {busy ? "Asking…" : "Ask"}
          </button>
        </>
      }
    >
      <form
        id="sk-ask-first"
        className="sk-question"
        onSubmit={(x) => {
          x.preventDefault();
          void send();
        }}
      >
        {lasting ? (
          <Keeps lasting={lasting} where={where} name="you" />
        ) : keys?.length ? (
          !one && <p>{listed(keys)}</p>
        ) : (
          <p>The ones in its folders too.</p>
        )}
        {lasting && <p>{once(lasting) ? `It works one time, and reads ${where} for that.` : e?.lasting_days ? `It reads ${where} for ${e.lasting_days} days then, and has to ask again.` : `It reads ${where} then until somebody removes it.`}</p>}
        <label>
          <span>Why you need it</span>
          <input autoFocus data-words value={why} maxLength={500} placeholder="They'll read this" onChange={(x) => setWhy(x.target.value)} />
        </label>
      </form>
    </Dialog>
  );
}
