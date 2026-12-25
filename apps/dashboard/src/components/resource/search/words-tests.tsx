import { useMemo, useState } from "react";
import { SquareTerminal } from "lucide-react";
import { confirmAction } from "@/components/confirm-dialog";
import { formatCount } from "@/lib/format-count";
import { esJson } from "@/lib/search-api";
import { experimentStatus, percent, promotePath, type Comparison, type ExperimentResult, type StoredExperiment } from "@/lib/search-analytics";
import { mappingFields } from "@/lib/search-console";
import { offerOf } from "@/lib/search-playground";
import { CopyButton } from "../copy";
import { Folded } from "../settings";
import { Button } from "../states";
import { dateAt } from "../trace";
import { useMade, useSearch, why } from "./data";
import { useOnce } from "./once";
import { between, byOf, counts, startOfTest, verdict } from "./scored";
import { useSearched } from "./words-rule";
import "./score.css";

type Kept = Record<string, StoredExperiment[]>;

/** Two ways of searching, each for a part of the people, and what they picked. The counts are there for everybody: they hold no words. */
export function Tests({ all }: { all: readonly ExperimentResult[] }) {
  const { cluster: c, can } = useSearch();
  const apps = [...new Set(all.map((x) => x.application))].sort();
  // Whether one still runs is the application's to say, which only an admin's own requests reach.
  const [kept, set] = useOnce<Kept>(`${c.id} ${can.manage} ${apps.join("\n")}`, async () => {
    const read = (a: string) => esJson<{ experiments?: StoredExperiment[] }>(c.id, "GET", `/_application/search_application/${encodeURIComponent(a)}`);
    return can.manage ? Object.fromEntries(await Promise.all(apps.map(async (a) => [a, (await read(a).catch(() => ({ experiments: undefined }))).experiments ?? []] as const))) : {};
  });
  return (
    <div className="ns-rowsof">
      <div className="se-models se-words se-score">
        <div>
          {!all.length && (
            <section>
              <header>
                <div>
                  <h2>No test has run yet</h2>
                  <p>A test searches in two ways at once, each for half of the people who use your app. What they click tells which one is better.</p>
                </div>
              </header>
            </section>
          )}
          {all.map((x) => (
            <Test key={`${x.application} ${x.experiment}`} x={x} stored={kept?.[x.application]?.find((e) => e.id === x.experiment)} promoted={(variant) => set({ ...kept, [x.application]: (kept?.[x.application] ?? []).map((e) => (e.id === x.experiment ? { ...e, promoted: { variant, at: Date.now() } } : e)) })} />
          ))}
          <Folded title="How a test starts">
            <Start />
          </Folded>
        </div>
      </div>
    </div>
  );
}

function Test({ x, stored, promoted }: { x: ExperimentResult; stored?: StoredExperiment; promoted: (variant: string) => void }) {
  const { cluster: c, can } = useSearch();
  const [busy, work] = useState("");
  const [wrong, say] = useState("");
  const now = experimentStatus(stored, Date.now());
  const ready = can.manage && (now.kind === "running" || now.kind === "ended");
  const { goals, worth } = counts(x);
  const use = async (variant: string) => {
    if (!(await confirmAction(`Search with ${variant} for everybody? It becomes how ${x.application} searches, and ${now.kind === "running" ? "the test ends now" : "the test stays ended"}. This can be done once for a test.`, { action: "Use it" }))) return;
    work(variant);
    say("");
    try {
      await esJson(c.id, "POST", promotePath(x.application, x.experiment), { variant });
      promoted(variant);
    } catch (e) {
      say(why(e));
    }
    work("");
  };
  return (
    <section>
      <header>
        <div>
          <h2>{x.experiment}</h2>
          <p>
            {`In ${x.application}. `}
            {now.kind === "running" ? (
              <>
                <i className="se-ab-on" aria-hidden />
                {stored?.ends_at ? `Runs until ${dateAt(stored.ends_at / 1000)}.` : "Runs until somebody ends it."}
              </>
            ) : now.kind === "ended" ? (
              "It has ended."
            ) : now.kind === "promoted" ? (
              `${now.variant} is used for everybody${stored?.promoted?.at ? ` since ${dateAt(stored.promoted.at / 1000)}` : ""}.`
            ) : null}
          </p>
        </div>
      </header>
      <div className="se-ab">
        <table>
          <thead>
            <tr>
              <th>Way</th>
              <th title="One person's search counts once an hour">Searches</th>
              <th>Clicked something</th>
              {goals && <th title="What your app counts as a success: a sale, a sign-up">Reached the goal</th>}
              {worth && <th title="The sum of what your app sent along">Worth</th>}
              <th>Found nothing</th>
              <th title="95 of 100 searches were at least this quick">Took</th>
              {ready && <th aria-label="Use it" />}
            </tr>
          </thead>
          <tbody>
            {x.variants.map((v) => (
              <tr key={v.name}>
                <th scope="row">
                  {v.name}
                  {v.name === x.baseline && <small>The others are compared with it</small>}
                </th>
                <td>{formatCount(v.searches)}</td>
                <Share value={v.ctr} within={v.ctr_interval} against={v.name === x.baseline ? null : v.vs_baseline?.ctr} does="clicks" />
                {goals && <Share value={v.conversion_rate} within={v.conversion_rate_interval} against={v.name === x.baseline ? null : v.vs_baseline?.conversion_rate} does="goals" />}
                {worth && <td>{v.value.toLocaleString("en-US", { maximumFractionDigits: 2 })}</td>}
                <td>{v.no_hit_rate == null ? "" : percent(v.no_hit_rate)}</td>
                <td>{v.p95_latency_ms == null ? "" : `under ${formatCount(v.p95_latency_ms)} ms`}</td>
                {ready && (
                  <td>
                    <Button disabled={!!busy} onClick={() => void use(v.name)}>
                      {busy === v.name ? "Changing it" : "Use for everybody"}
                    </Button>
                  </td>
                )}
              </tr>
            ))}
          </tbody>
        </table>
      </div>
      {wrong && <p role="alert">{wrong}</p>}
    </section>
  );
}

/** A share, where it really is, and what that says against the way it's compared with (`null`: it's that one). */
function Share({ value, within, against, does }: { value: number | null; within?: [number, number] | null; against: Comparison | undefined | null; does: string }) {
  const said = against === null ? undefined : verdict(against, does);
  const by = against?.difference;
  return (
    <td>
      {value === null ? "" : percent(value)}
      {within && <small title="With 95 of 100 chances">{between(within)}</small>}
      {said && (
        <small data-sure={said.sure} title={against?.p_value == null ? undefined : `p ${against.p_value < 0.001 ? "under 0.001" : against.p_value.toFixed(3)}`}>
          {said.says}
          {said.sure && by != null && ` (${byOf(by)} points)`}
        </small>
      )}
    </td>
  );
}

/** A test is a part of a search application: the name under which an app searches. */
function Start() {
  const { cluster: c, can, write } = useSearch();
  const { first } = useSearched();
  const made = useMade(c, first || undefined);
  const text = useMemo(() => {
    const fields = made.value ? offerOf(mappingFields(JSON.parse(made.value))).text : [];
    return first ? startOfTest(first, fields.slice(0, 4)) : "";
  }, [made.value, first]);
  return (
    <>
      <p>Your app searches through a search application, a name that stands for a way of searching. Give it a test with two ways, and everybody keeps the one they got first. Your app tells roll what was clicked.</p>
      {text && (
        <div className="ns-code">
          <pre tabIndex={0}>{text}</pre>
          <div>
            <CopyButton text={text} plain className="rp-place" />
            {can.manage && can.contents && (
              <button className="rp-place" title="It's only written there. You run it" onClick={() => write(text)}>
                <SquareTerminal />
                Write it in Console
              </button>
            )}
          </div>
        </div>
      )}
      <p>While it runs its ways and their weights stay as they are, so that the counts are about one thing.</p>
    </>
  );
}
