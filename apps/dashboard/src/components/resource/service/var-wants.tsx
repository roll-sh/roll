import { useEffect, useRef, useState, type KeyboardEvent } from "react";
import { Dices } from "lucide-react";
import { showNotice } from "@/lib/notice";
import { looksSecret } from "@/lib/secret-names";
import { generateValue } from "@/lib/secrets-generate";
import { read } from "../pasted";
import { AskAdmins } from "../people";
import { Button } from "../states";
import { Command, upCommand } from "./deploy";
import { listed } from "./model";
import { SealIt, ValueField } from "./var-value";
import { useWrite, type Vars, type Wanted } from "./vars";
import { stoppedOf } from "./stopped";
import { newestOf } from "./words";

/**
 * The keys an app's code names and nobody set, when its last deploy failed: a row for each to fill in,
 * then the deploy again. What's typed is the page's to keep (`typed`), by name.
 */
export function Wants({ of, wanted: { at, failed, missing, done }, auto, typed, set }: { of: Vars; wanted: Wanted; auto: boolean; typed: Readonly<Record<string, string>>; set: (change: Record<string, string>) => void }) {
  const { desk, service, vars } = of;
  const { act, visit } = desk;
  const { acting } = desk.app;
  const { write, busy } = useWrite(of);
  const form = useRef<HTMLFormElement>(null);
  const [says, say] = useState("");
  /** Saved here, so what's next is the deploy. */
  const [saved, setSaved] = useState(false);
  const ready = useRef<HTMLHeadingElement>(null);
  /** Saved, and somebody else still has to say yes to it. */
  const [asked, setAsked] = useState<readonly string[]>([]);
  const [seal, setSeal] = useState(true);
  // Not its button: the Enter that saved would deploy too.
  useEffect(() => {
    if (saved && done) ready.current?.focus();
  }, [saved, done]);
  if (!at || !failed || (!missing.length && !done)) return null;
  const may = at.rights.deploy;
  const see = () => visit("logs", { show: "build", item: failed.id });

  if (done) {
    const app = desk.app.service.value!;
    const deploy = async () => {
      const d = await act.deploy();
      if (d) showNotice({ text: `${service} deploys again in ${at.name}`, action: { label: "Watch it", run: () => visit("deployments", { item: d.id }) } });
    };
    return (
      <section className="ap-wants" data-done="">
        <h2 ref={ready} tabIndex={-1}>
          Ready to deploy again
        </h2>
        <p>
          What the last deploy failed without is set now.{" "}
          {app.source.kind === "upload" ? "Run this in the app's folder to deploy it again." : at.env.frozen ? stoppedOf(at.env.frozen) : may ? `${newestOf(app, at.env.branch)} goes next.` : "It needs another deploy."}
        </p>
        {may &&
          (app.source.kind === "upload" ? (
            <Command>{upCommand(app, at.slug)}</Command>
          ) : (
            <div className="ap-wants-end">
              <Button data-main="" disabled={!!acting} onClick={() => void deploy()}>
                {acting === "deploy" ? "One moment…" : "Deploy again"}
              </Button>
            </div>
          ))}
      </section>
    );
  }

  const open = missing.filter((n) => !asked.includes(n));
  const filled = open.filter((n) => typed[n]);
  const secret = open.filter(looksSecret);
  const own = vars.filter((v) => v.from === "own").map((v) => v.name);
  const save = async () => {
    if (!filled.length || busy) return;
    const sealed = seal ? filled.filter(looksSecret) : [];
    const ok = await write([{ env: at.slug, change: { set: Object.fromEntries(filled.map((n) => [n, typed[n]])), ...(sealed.length && { seal: sealed }) }, back: { unset: filled } }], { done: `Saved ${filled.length > 1 ? `${filled.length} variables` : filled[0]} in ${at.name}`, failed: `Couldn't save ${filled.length > 1 ? "them" : filled[0]}` });
    if (!ok) return;
    set(Object.fromEntries(filled.map((n) => [n, ""])));
    setAsked([...asked, ...filled]);
    setSaved(true);
    say("");
  };
  /** Enter goes to the next one that's empty, and from the last it saves. */
  const enter = () => {
    const fields = [...form.current!.querySelectorAll("textarea")];
    const from = fields.indexOf(document.activeElement as HTMLTextAreaElement);
    const next = [...fields.slice(from + 1), ...fields.slice(0, from)].find((f) => !f.value);
    if (next && (document.activeElement as HTMLTextAreaElement).value) next.focus();
    else void save();
  };
  /** A whole .env in any of them fills those it has. */
  const paste = (raw: string) => {
    const { given } = read(raw);
    const mine = given.filter((g) => open.includes(g.key));
    if (!mine.length) return false;
    set(Object.fromEntries(mine.map((g) => [g.key, g.value])));
    const rest = given.length - mine.length;
    say(rest ? `${listed(mine.map((g) => g.key))} filled in. The other ${rest > 1 ? rest + " aren't" : "one isn't"} asked for here, and left out.` : "");
    return true;
  };
  const keys = (e: KeyboardEvent) => {
    // The arrows move in what's typed, not in the list under it.
    if (e.key.startsWith("Arrow")) e.stopPropagation();
    if (e.key !== "Escape" || !(e.target instanceof HTMLTextAreaElement)) return;
    e.preventDefault();
    e.target.blur();
  };
  return (
    <form
      ref={form}
      className="ap-wants"
      aria-labelledby="ap-wants"
      onKeyDown={keys}
      onSubmit={(e) => {
        e.preventDefault();
        void save();
      }}
    >
      <h2 id="ap-wants">
        <i />
        {missing.length > 1 ? `${missing.length} keys aren't set` : `${missing[0]} isn't set`}
        {of.columns.length > 1 && ` in ${at.name}`}
      </h2>
      <p>
        {service}'s code names {missing.length > 1 ? "them" : "it"}, and the last deploy failed without {missing.length > 1 ? "them" : "it"}.{" "}
        <button type="button" className="ap-seen" onClick={see}>
          See why
        </button>
      </p>
      <ul>
        {missing.map((name) => (
          <li key={name}>
            <code title={name}>{name}</code>
            {asked.includes(name) ? (
              <span>Waits for somebody's yes in Secrets</span>
            ) : may ? (
              <>
                <ValueField bare desk={desk} own={own} auto={auto && name === open[0]} value={typed[name] ?? ""} set={(value) => set({ [name]: value })} label={name} placeholder={name === open[0] ? "Its value, or a whole .env" : "Its value"} paste={paste} enter={enter} />
                {!typed[name] && (
                  <button type="button" className="sk-button sk-icon" title="Fill in a random one" aria-label={`Fill in a random one for ${name}`} onClick={(e) => (e.currentTarget.parentElement!.querySelector("textarea")?.focus(), set({ [name]: generateValue(48) }))}>
                    <Dices />
                  </button>
                )}
              </>
            ) : null}
          </li>
        ))}
      </ul>
      {may && secret.length > 0 && (
        <SealIt on={seal} set={setSeal} service={service} many={secret.length > 1}>
          {secret.length > 3 ? `the ${secret.length} that look secret` : listed(secret)} for good
        </SealIt>
      )}
      {may ? (
        <div className="ap-wants-end">
          <span role="status">{says}</span>
          <Button data-main="" type="submit" disabled={!filled.length || busy || !!acting}>
            {busy ? "Saving…" : filled.length > 1 ? `Save ${filled.length}` : "Save"}
          </Button>
        </div>
      ) : (
        <p>
          You can't set {missing.length > 1 ? "them" : "it"} here. <AskAdmins environment={{ name: at.slug }} />
        </p>
      )}
    </form>
  );
}
