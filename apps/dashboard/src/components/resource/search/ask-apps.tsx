import { useEffect, useState } from "react";
import { Copy, Trash2 } from "lucide-react";
import { confirmAction } from "@/components/confirm-dialog";
import { formatCount } from "@/lib/format-count";
import { copyOrSay } from "@/lib/notice";
import { esJson } from "@/lib/search-api";
import { profileCode, profileName, type ProfileCode } from "@/lib/search-chat";
import type { Offer } from "@/lib/search-playground";
import { Beside } from "../beside";
import { Choice } from "../settings";
import { Button } from "../states";
import { differs, kept, lookedIn, wayOf, type Kept, type Settings } from "./ask";
import { useSearch, why } from "./data";

const NAME = /^[a-z0-9][a-z0-9._-]{0,127}$/;
const listed = (all: string[]) => (all.length > 1 ? `${all.slice(0, -1).join(", ")} and ${all.at(-1)}` : all[0]);

/** What's on screen under a name an app asks for: no app holds the model's key or writes to the model itself. */
export function AskFromApps({ index, now, offer, names, question, take, close }: { index: string; now: Settings; offer: Offer; names: readonly string[]; question: string; /** Puts what's saved on screen. */ take: (s: Settings) => void; close: () => void }) {
  const { cluster: c } = useSearch();
  const [all, set] = useState<Kept[]>();
  const [name, type] = useState(() => profileName(index));
  const [kind, by] = useState<ProfileCode>("answer");
  const [busy, work] = useState(false);
  const [wrong, say] = useState("");
  const read = () => esJson<{ profiles: Kept[] }>(c.id, "GET", "/_roll/chat").then((r) => set(r.profiles));
  useEffect(() => {
    let here = true;
    esJson<{ profiles: Kept[] }>(c.id, "GET", "/_roll/chat").then(
      (r) => here && set(r.profiles),
      (e) => here && say(why(e)),
    );
    return () => {
      here = false;
    };
  }, [c.id]);
  const run = async (act: () => Promise<unknown>) => {
    work(true);
    say("");
    try {
      await act();
      await read();
    } catch (e) {
      say(why(e));
    }
    work(false);
  };
  const was = all?.find((k) => k.name === name);
  const others = all?.filter((k) => k.name !== name) ?? [];
  const elsewhere = !!was && was.index !== index;
  const other = was && !elsewhere ? differs(was, now, offer) : [];
  const able = !!lookedIn(now.cfg, offer);
  const code = was && profileCode(kind, was.name, question, { url: c.url, flavor: c.flavor });
  const route = `/_roll/chat/${encodeURIComponent(name)}`;
  const save = () => run(() => esJson(c.id, "PUT", route, kept(index, now, offer, names, was)));
  const fits = NAME.test(name);
  return (
    <Beside title="Use it in an app" close={close}>
      <form
        className="se-apps"
        onSubmit={(e) => {
          e.preventDefault();
          if (all && able && fits && !elsewhere && (!was || other.length)) void save();
        }}
      >
        <label>
          What apps ask for
          <input className="ls-text" autoFocus value={name} spellCheck={false} onChange={(e) => type(e.target.value.toLowerCase())} />
        </label>
        <p role="status">
          {!name
            ? "Give it a name."
            : !fits
              ? "Small letters, digits, dots, dashes and underscores, beginning with a letter or a digit."
              : elsewhere
                ? `${name} answers from ${was.index ?? was.search_application}. Take another name for this one.`
                : !able
                  ? now.cfg.mode !== "raw" && now.cfg.semantic?.kind === "knn"
                    ? `Apps can't search by the vectors in ${now.cfg.semantic.field}: for them, meaning takes a field of type semantic_text. Choose By words to save it.`
                    : "Apps search by words, by meaning, or by both joined by place. Choose one of those to save it."
                  : !all
                    ? ""
                    : !was
                      ? "Saves the model, the instructions and how it searches under this name."
                      : other.length
                        ? `Apps that ask for ${name} get something else than what's on screen: ${listed(other)}.`
                        : `Saved. Apps that ask for ${name} are answered like this page does.`}
        </p>
        {all && fits && !elsewhere && (!was || other.length > 0) && (
          <div>
            <Button type="submit" data-main disabled={busy || !able}>
              {was ? "Change it for apps" : "Save"}
            </Button>
            {was && (
              <Button type="button" disabled={busy} onClick={() => take({ model: was.inference_id, instructions: was.instructions ?? "", cfg: wayOf(was, now.cfg, offer) })}>
                Show what apps get
              </Button>
            )}
          </div>
        )}
        {wrong && <p role="alert">{wrong}</p>}
        {code && !elsewhere && (
          <section>
            <header>
              <Choice label="Code for" value={kind} options={[["answer", "JavaScript"], ["openai", "OpenAI's client"]]} onChange={by} />
              <button type="button" className="rp-place" onClick={() => void copyOrSay(code)}>
                <Copy />
                Copy
              </button>
            </header>
            <pre tabIndex={0}>{code}</pre>
            <p>
              It asks with an API key of this cluster, which Connect makes.
              {was.max_tokens_per_day !== undefined && (was.max_tokens_per_day === "unlimited" ? " There's no limit a day." : ` All apps together get up to ${formatCount(was.max_tokens_per_day)} tokens a day.`)}
            </p>
          </section>
        )}
        {(was || others.length > 0) && (
          <section>
            <h3>Saved</h3>
            <ul>
              {all!.map((k) => (
                <li key={k.name} aria-current={k.name === name || undefined}>
                  <button type="button" onClick={() => type(k.name)}>
                    <span>{k.name}</span>
                    <small>{`from ${k.index ?? k.search_application}, by ${k.inference_id}`}</small>
                  </button>
                  <button
                    type="button"
                    className="rp-place rp-more"
                    title="Delete"
                    aria-label={`Delete ${k.name}`}
                    disabled={busy}
                    onClick={async () => {
                      if (await confirmAction(`Delete ${k.name}? Apps that ask for it get no answer from then on. The documents stay.`, { action: "Delete", danger: true })) void run(() => esJson(c.id, "DELETE", `/_roll/chat/${encodeURIComponent(k.name)}`));
                    }}
                  >
                    <Trash2 />
                  </button>
                </li>
              ))}
            </ul>
          </section>
        )}
      </form>
    </Beside>
  );
}
