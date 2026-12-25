import { useState } from "react";
import { PRODUCTION } from "@/lib/apps-services";
import { Line, Lines, Pick, Setting } from "../settings";
import { AddForm, Field, Is } from "./settings-parts";
import type { Settings } from "./settings-save";
import { envName } from "./words";

/** Some of its visitors, or a copy of what they ask, in another environment. */
export function Elsewhere({ s: { service, env, may, put } }: { s: Settings }) {
  // Production's visitors never reach a preview.
  const targets = service.environments.filter((e) => e.name !== env.name && !(env.name === PRODUCTION && (e.ephemeral || e.name.startsWith("pv-")))).map((e) => e.name);
  const own = { may: may.deploy, targets };
  return (
    <>
      <Share {...own} name="Try another environment on some" hint="Whoever gets it stays on it." label="Send some there" most={99} now={env.split} say={(p, to) => `${p}% of visitors get ${envName(to)}`} end="Everybody gets this one again" set={(split, say) => put({ split }, say)} />
      <Share {...own} name="Copy requests to another environment" hint="To see how it does with real ones. Only pages being read, without cookies or logins. Nobody gets its answer." label="Copy some" most={100} now={env.mirror} say={(p, to) => `${p}% are copied to ${envName(to)}`} end="Nothing is copied any more" set={(mirror, say) => put({ mirror }, say)} />
    </>
  );
}

type Part = { environment: string; percent: number };
type ShareProps = { may: boolean; name: string; hint: string; label: string; most: number; now: Part | null | undefined; targets: string[]; say: (percent: number, to: string) => string; end: string; set: (to: Part | null, say: string) => void };
/** A share of its requests that goes to another environment. */
function Share({ may, name, hint, label, most, now, targets, say, end, set }: ShareProps) {
  const [to, choose] = useState(targets[0]);
  if (!now && !targets.length) return null;
  return (
    <Setting name={name} hint={hint} control={!may && !now && <Is>None</Is>}>
      {now && (
        <Lines>
          <Line remove={may ? () => set(null, end) : undefined} label="Stop it">
            <b>{now.percent}%</b>
            <span>to</span>
            <b>{envName(now.environment)}</b>
            <span className="ls-gap" />
          </Line>
        </Lines>
      )}
      {may && !now && (
        <AddForm
          label={label}
          verb="Start"
          save={(said) => {
            const percent = Number(said("percent"));
            set({ environment: to, percent }, say(percent, to));
          }}
        >
          <Field name="percent" says="How many of a hundred" type="number" min={1} max={most} defaultValue={10} required autoFocus />
          <span>% to</span>
          <Pick label="Environment" value={to} options={targets.map((n) => [n, envName(n)] as const)} onChange={choose} />
        </AddForm>
      )}
    </Setting>
  );
}
