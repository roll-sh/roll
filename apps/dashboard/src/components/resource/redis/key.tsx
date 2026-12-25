import { useState } from "react";
import { Trash2 } from "lucide-react";
import { confirmAction } from "@/components/confirm-dialog";
import type { RedisKey } from "@/lib/redis-api";
import { Beside } from "../beside";
import { CopyButton } from "../copy";
import { Pick } from "../settings";
import { Button } from "../states";
import { run, useRedis, why } from "./data";
import { Value } from "./value";
import { span } from "../postgres/words";
import { bytes, kindOf, leaves, secondsOf, units } from "./words";

/** How long a key may stay, in seconds; 0 for as long as nobody deletes it. */
const stays = [
  [0, "Never"],
  [60, "In 1 minute"],
  [3600, "In 1 hour"],
  [86_400, "In 1 day"],
  [604_800, "In 7 days"],
  [2_592_000, "In 30 days"],
] as const;
/** What's left isn't one of the choices, and is said as it is. */
const NOW = -1;
/** A time of somebody's own, typed. */
const OTHER = -2;
const others = [...stays, [OTHER, "Other"]] as const;

/** A number and its unit. `set` hears it in seconds, or nothing while it's no time. */
function Typed({ set }: { set: (seconds: number | undefined) => void }) {
  const [n, setN] = useState("");
  const [unit, setUnit] = useState<number>(60);
  return (
    <span className="rd-typed">
      In
      <input autoFocus autoComplete="off" inputMode="decimal" aria-label="How long" placeholder="10" value={n} onChange={(e) => (setN(e.target.value), set(secondsOf(e.target.value, unit)))} />
      <Pick plain label="Unit" value={unit} options={units} onChange={(u) => (setUnit(u), set(secondsOf(n, u)))} />
    </span>
  );
}

/** One key: what it is right away, its value when it's asked for. */
export function OpenKey({ of, close, changed }: { of: RedisKey; close: () => void; /** `null`: it's gone. */ changed: (to: RedisKey | null) => void }) {
  const { db, can } = useRedis();
  // Bringing the whole database back would take back what everybody wrote since, so that isn't the advice.
  const back = db.history_retention_s ? `Its value goes with it. For ${span(db.history_retention_s)} you can get it back: make a branch from the moment before, and copy it from there.` : "Its value goes with it, and that can't be undone.";
  const [failed, fail] = useState("");
  /** The time that's being typed, once there is one. */
  const [other, type] = useState<{ s?: number }>();
  const expire = (s: number) => does(() => run(db.id, s ? ["EXPIRE", of.key, String(s)] : ["PERSIST", of.key]).then(again));
  const does = async (what: () => Promise<RedisKey | null>) => {
    fail("");
    try {
      changed(await what());
    } catch (e) {
      fail(why(e));
    }
  };
  /** As it stands after a change. */
  const again = async (): Promise<RedisKey | null> => {
    const type = await run(db.id, ["TYPE", of.key]);
    if (type === "none") return null;
    const [ttl, size] = [await run(db.id, ["PTTL", of.key]), await run(db.id, ["MEMORY", "USAGE", of.key])];
    return { key: of.key, type: String(type), ttl_ms: Number(ttl) < 0 ? null : Number(ttl), bytes: Number(size) || 0 };
  };
  const options = of.ttl_ms === null ? others : ([[NOW, leaves(of.ttl_ms).replace(/^i/, "I")], ...others] as const);
  return (
    <Beside
      label={of.key}
      close={close}
      title={<code className="rd-name">{of.key}</code>}
      actions={
        can.change && (
          <button
            className="rp-place rp-more"
            aria-label="Delete the key"
            title="Delete"
            onClick={async () => {
              if (await confirmAction(`Delete ${of.key}? ${back}`, { danger: true })) await does(() => run(db.id, ["DEL", of.key]).then(() => null));
            }}
          >
            <Trash2 />
          </button>
        )
      }
    >
      <dl className="rd-facts">
        <div>
          <dt>Type</dt>
          <dd>{kindOf(of.type)}</dd>
        </div>
        <div>
          <dt>Size</dt>
          <dd>{bytes(of.bytes)}</dd>
        </div>
        <div>
          <dt>Expires</dt>
          <dd>
            {can.change ? (
              <Pick
                plain
                label="When it expires"
                value={other ? OTHER : of.ttl_ms === null ? 0 : NOW}
                options={options}
                onChange={(s) => {
                  type(s === OTHER ? {} : undefined);
                  if (s >= 0) void expire(s);
                }}
              />
            ) : (
              leaves(of.ttl_ms)
            )}
          </dd>
        </div>
      </dl>
      {other && (
        <form
          className="rd-line rd-flush rd-other"
          onSubmit={(e) => {
            e.preventDefault();
            if (!other.s) return;
            type(undefined);
            void expire(other.s);
          }}
          onKeyDown={(e) => {
            if (e.key !== "Escape") return;
            e.preventDefault();
            e.stopPropagation();
            type(undefined);
          }}
        >
          <Typed set={(s) => type({ s })} />
          <Button data-main type="submit" disabled={!other.s}>
            Set
          </Button>
        </form>
      )}
      <p className="rd-line">
        <CopyButton plain text={of.key} label="Copy name" />
        <button className="rp-place" onClick={() => void does(again)}>
          Read again
        </button>
      </p>
      {failed && (
        <p className="rd-wrong" role="alert">
          {failed}
        </p>
      )}
      <Value of={of} changed={() => void does(again)} />
    </Beside>
  );
}

/** A new text. One that's there already is never written over. */
export function NewKey({ close, made }: { close: () => void; made: (key: RedisKey) => void }) {
  const { db } = useRedis();
  const [name, setName] = useState("");
  const [value, setValue] = useState("");
  const [pick, setPick] = useState<number>(0);
  const [typed, type] = useState<number>();
  const stay = pick === OTHER ? typed : pick;
  const [busy, set] = useState(false);
  const [failed, fail] = useState("");
  return (
    <Beside title="New key" close={close}>
      <form
        className="rd-new"
        onSubmit={async (e) => {
          e.preventDefault();
          if (!name || stay === undefined || busy) return;
          set(true);
          fail("");
          try {
            const said = await run(db.id, ["SET", name, value, "NX", ...(stay ? ["EX", String(stay)] : [])]);
            if (said === null) fail("There's a key with this name already.");
            else made({ key: name, type: "string", ttl_ms: stay ? stay * 1000 : null, bytes: Number(await run(db.id, ["MEMORY", "USAGE", name])) || 0 });
          } catch (e) {
            fail(why(e));
          }
          set(false);
        }}
      >
        <label>
          Name
          <input autoFocus autoComplete="off" spellCheck={false} placeholder="greeting" value={name} onChange={(e) => setName(e.target.value)} />
        </label>
        <label>
          Text
          <textarea rows={6} spellCheck={false} value={value} onChange={(e) => setValue(e.target.value)} />
        </label>
        <p className="rd-line">
          Expires <Pick plain label="When it expires" value={pick} options={others} onChange={(s) => (setPick(s), type(undefined))} />
          {pick === OTHER && <Typed set={type} />}
        </p>
        {failed && (
          <p className="rd-wrong" role="alert">
            {failed}
          </p>
        )}
        <Button data-main type="submit" disabled={!name || stay === undefined || busy}>
          {busy ? "Making it" : "Make key"}
        </Button>
      </form>
    </Beside>
  );
}
