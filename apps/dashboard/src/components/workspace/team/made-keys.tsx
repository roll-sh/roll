import { useEffect, useState } from "react";
import { Link } from "@/components/link";
import { Connecting } from "@/components/loading";
import { useSession } from "@/lib/accounts-session";
import type { WorkspaceProject } from "@/lib/workspace-api";
import { ago } from "../../resource/service/words";
import { MANY, ROLES_HAD, SECRETS, signs, useMade, type MadeKey, type Whose } from "./keys";
import { knewSecrets, secretsKnown, type Opened } from "./opened";
import { Unheard, useCards } from "./parts";
import type { SaidYes } from "./role";
import type { Left } from "./to-change";
import { list } from "./words";

/** How long the question waits for a card that doesn't answer (ms). */
const PATIENCE = 8_000;

/** What somebody may still know once they're out. Never which password, only whose. */
function MayKnow({ who, cards, secrets, called, then }: { who: string; cards: string[]; secrets?: Opened; /** A card's name. */ called: (card: string) => string; /** What can be done about them. */ then: (change: string) => string }) {
  const [keys, passwords] = [cards.filter(signs).map(called), cards.filter((c) => !signs(c)).map(called)];
  const several = [
    ...(passwords.length ? [`${passwords.length === 1 ? "the password" : "the passwords"} of ${list(passwords)}`] : []),
    ...(keys.length ? [`the signing keys of ${list(keys)}, enough to fake ${keys.length === 1 ? "its" : "their"} calls to your apps`] : []),
    ...(secrets ? [secretsKnown(secrets)] : []),
  ];
  if (several.length > 1)
    return (
      <div className="tw-may">
        <p>{who} may still know:</p>
        <ul>
          {several.map((s) => (
            <li key={s}>{s}</li>
          ))}
        </ul>
        <p>{then("change them")}</p>
      </div>
    );
  return (
    <>
      {passwords.length > 0 && (
        <p>
          {who} may still know the {passwords.length === 1 ? "password" : "passwords"} of {list(passwords)}. {then(passwords.length === 1 ? "change it" : "change them")}
        </p>
      )}
      {keys.length > 0 && (
        <p>
          {who} may still know the signing keys of {list(keys)}, and could send your apps calls that look like they come from {keys.length === 1 ? "it" : "them"}. {then("switch them")}
        </p>
      )}
      {secrets && (
        <p>
          {knewSecrets(who, secrets, cards.length > 0)} {then("change the ones that matter")}
        </p>
      )}
    </>
  );
}

/** Keys for several buckets say nobody's name, so no list here has them: where they are, for whoever may look. `n`: how many, where that's known. */
export function Several({ n }: { n?: number }) {
  const session = useSession();
  const may = session.status !== "signed_in" || session.user.admin;
  return (
    <>
      {n === 1 ? "1 key opens several buckets, so it isn't" : `${n ? `${n} keys` : "Some keys"} open several buckets, so they aren't`} listed here.{" "}
      {may ? (
        <Link className="text-accent hover:underline" href="/dashboard/storage/-/all#keys" target="_blank">
          Open storage keys
        </Link>
      ) : (
        `Whoever runs this roll can look ${n === 1 ? "it" : "them"} up.`
      )}
    </>
  );
}

/**
 * Taking somebody out for good, with the keys they made that go on working. None is ended unless it's
 * ticked: something may run on it. What they said yes to that still runs is ticked: only a person has it.
 */
export function AwayFor({ project, whose, who, named, iGo = who === "You", yeses, says, sure, busy, mayEnd, cancel, run }: { project: WorkspaceProject; /** One person, or everybody a group takes along. */ whose: readonly Whose[]; /** Their name or names, or "You". */ who: string; /** Somebody's name, beside a key where several go. */ named?: (user: string) => string; /** Whoever asks goes too, and can change nothing afterwards. */ iGo?: boolean; /** Roles others have for a while because they said yes. */ yeses: SaidYes[]; says: string; sure: string; busy: boolean; mayEnd: boolean; cancel: () => void; run: (end: MadeKey[], /** What they may still know. */ left: Left | undefined, /** What they said yes to that ends too. */ over: SaidYes[]) => void }) {
  const { value: made, error, again } = useMade(project, whose);
  const [ticked, tick] = useState<ReadonlySet<string>>(new Set());
  /** Unticked: these go on. */
  const [stay, keep] = useState<ReadonlySet<string>>(new Set());
  const [late, setLate] = useState(false);
  const card = useCards(project);
  useEffect(() => {
    const id = setTimeout(() => setLate(true), PATIENCE);
    return () => clearTimeout(id);
  }, []);
  const keys = made?.keys ?? [];
  const end = keys.filter((k) => ticked.has(k.id));
  const over = yeses.filter((y) => !stay.has(y.id));
  const flipped = (id: string) => (was: ReadonlySet<string>) => (was.has(id) ? new Set([...was].filter((x) => x !== id)) : new Set([...was, id]));
  const ends = [end.length && (end.length === 1 ? "1 key" : `${end.length} keys`), over.length && (over.length === 1 ? "1 role" : `${over.length} roles`)].filter(Boolean).join(" and ");
  const some = `${keys.length === 1 ? "a key" : `${keys.length} keys`}`;
  const it = keys.length === 1 ? "it" : "them";
  const inside = who === "You" ? "you" : who;
  return (
    <div className="tw-sure" role="group" aria-label={sure}>
      <p>{says}</p>
      {!made && !error && !late && <Connecting shape="lines" rows={2} label={`Looking for keys ${inside} made`} />}
      {!made && (error || late) && <p className="tw-fine">Couldn&apos;t read which keys {inside} made. They go on working.</p>}
      {keys.length > 0 && (
        <fieldset className="tw-made">
          <legend>
            {who} made {some} that {keys.length === 1 ? "goes" : "go"} on working{mayEnd ? `. Tick what should end now.` : `. An admin of ${project.name} can end ${it}.`}
          </legend>
          {mayEnd && keys.length >= MANY && (
            <button type="button" className="tw-link" disabled={busy} onClick={() => tick(end.length === keys.length ? new Set() : new Set(keys.map((k) => k.id)))}>
              {end.length === keys.length ? "Untick all" : `Tick all ${keys.length}`}
            </button>
          )}
          {keys.map((k) => {
            const words = (
              <>
                <span>{k.name}</span>
                <small>{[named && k.maker && named(k.maker), card(k.card).name, k.kind, k.used === null ? "never used" : k.used && `used ${ago(k.used)}`].filter(Boolean).join(", ")}</small>
              </>
            );
            return mayEnd ? (
              <label key={k.id}>
                <input type="checkbox" checked={ticked.has(k.id)} onChange={() => tick(flipped(k.id))} />
                {words}
              </label>
            ) : (
              <div key={k.id}>{words}</div>
            );
          })}
        </fieldset>
      )}
      {yeses.length > 0 && (
        <fieldset className="tw-made">
          <legend>
            {who} said yes to {yeses.length === 1 ? "a role that still runs. Untick it if it should go on." : `${yeses.length} roles that still run. Untick what should go on.`}
          </legend>
          {yeses.map((y) => (
            <label key={y.id}>
              <input type="checkbox" checked={!stay.has(y.id)} onChange={() => keep(flipped(y.id))} />
              <span>{y.name}</span>
              <small>{y.says}</small>
            </label>
          ))}
        </fieldset>
      )}
      {made && made.unnamed > 0 && <p className="tw-fine">{made.unnamed === 1 ? "1 key here doesn't" : `${made.unnamed} keys here don't`} say who made {made.unnamed === 1 ? "it" : "them"}.</p>}
      {made && made.several.length > 0 && (
        <p className="tw-fine">
          {/* Two buckets may count the same key. */}
          <Several n={made.several.length > 1 ? undefined : made.several[0]} />
        </p>
      )}
      {made && <MayKnow who={who} cards={made.knows} secrets={made.secrets} called={(c) => card(c).name} then={(change) => (iGo || !mayEnd ? `An admin of ${project.name} can ${change}.` : `You can ${change} right after.`)} />}
      {made && <Unheard of={made.unheard.map((c) => (c === SECRETS ? "the secrets" : c === ROLES_HAD ? "which roles they had for a while" : card(c).name))} again={() => void again()} />}
      <button type="button" className="tw-small" onClick={cancel} autoFocus>
        Cancel
      </button>
      <button type="button" className="tw-small tw-red" disabled={busy || (!made && !error && !late)} onClick={() => run(end, made, over)}>
        {ends ? `${sure} and end ${ends}` : sure}
      </button>
    </div>
  );
}
