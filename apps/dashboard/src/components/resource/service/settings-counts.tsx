import { useState } from "react";
import { Line, Lines, Setting } from "../settings";
import { AddForm, Ask, Field, InPlace, Is } from "./settings-parts";
import type { Settings } from "./settings-save";

/** What the server takes as the name of a count. */
const NAME = /^[A-Za-z_][A-Za-z0-9_.]{0,99}$/;
/** `payment_failed` of "Payment failed!", for one nobody named. */
function countName(words: string) {
  const name = words.toLowerCase().replace(/[^a-z0-9]+/g, "_").replace(/^_+|_+$/g, "").slice(0, 90);
  return /^[a-z]/.test(name) ? name : `lines_${name}`.replace(/_$/, "");
}

/** The numbers it counts itself: where roll reads them, and what's counted in its log. */
export function Counts({ s }: { s: Settings }) {
  const { service: { run }, may, start } = s;
  const [open, set] = useState(false);
  const { metrics: at, log_metrics: counted = [] } = run;
  /** Nobody else says which port it is. */
  const asks = run.type !== "web" || !!run.tcp || !!run.udp;
  return (
    <>
      <Setting
        name="Numbers for Prometheus"
        hint="roll reads them from each instance every 15 seconds while it runs."
        control={may.service ? !at && !open && <button type="button" className="ls-button" onClick={() => set(true)}>Read them</button> : !at && <Is>None</Is>}
      >
        {at && !open && (
          <Lines>
            <Line label="Stop reading them" remove={may.service ? () => start({ metrics: null }) : undefined}>
              <code data-wide>{at.path ?? "/metrics"}</code>
              <span>{at.port ? `on port ${at.port}` : "on its own port"}</span>
              <span className="ls-gap" />
              {may.service && (
                <button type="button" className="ls-button" data-quiet aria-label="Change where they are" onClick={() => set(true)}>
                  Change
                </button>
              )}
            </Line>
          </Lines>
        )}
        {open && (
          <InPlace
            verb={at ? "Save" : "Read them"}
            close={() => set(false)}
            save={(said) => {
              const [path, port] = [said("path") || "/metrics", said("port")];
              if (!path.startsWith("/")) return "A path starts with /";
              start({ metrics: { path, ...(port && { port: Number(port) }) } });
            }}
          >
            <Ask what="Path">
              <Field name="path" says="/metrics" defaultValue={at?.path ?? "/metrics"} maxLength={200} autoFocus />
            </Ask>
            <Ask what="Port">
              <Field name="port" says={asks ? "9091" : "Its own"} aria-label="Port" type="number" min={1} max={65_535} defaultValue={at?.port} required={asks} />
            </Ask>
          </InPlace>
        )}
      </Setting>
      <Setting name="Counted in its log" hint="How many lines each minute have some words in them." control={!may.service && !counted.length && <Is>Nothing</Is>}>
        {counted.length > 0 && (
          <Lines>
            {counted.map((c) => (
              <Line key={c.name} label={`Stop counting ${c.name}`} remove={may.service ? () => start({ log_metrics: counted.filter((x) => x !== c) }) : undefined}>
                <code data-wide>{c.name}</code>
                <span data-wide>{c.pattern}</span>
                <span className="ls-gap" />
              </Line>
            ))}
          </Lines>
        )}
        {may.service && counted.length < 10 && (
          <AddForm
            label="Count something"
            save={(said) => {
              const pattern = said("pattern");
              if (!pattern) return "Say which words";
              const name = said("name") || countName(pattern);
              if (!NAME.test(name)) return "A name has letters, numbers, dots and underscores, and starts with a letter";
              if (counted.some((c) => c.name === name)) return `${name} is there already`;
              start({ log_metrics: [...counted, { name, pattern }] });
            }}
          >
            <Ask what="Lines with">
              <Field name="pattern" says="payment failed" maxLength={200} autoFocus />
            </Ask>
            <Ask what="Its name">
              <Field name="name" says="payment_failed" />
            </Ask>
          </AddForm>
        )}
      </Setting>
    </>
  );
}
