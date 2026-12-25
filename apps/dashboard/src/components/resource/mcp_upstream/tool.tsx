import { useId, useState } from "react";
import { Check } from "lucide-react";
import { Switch } from "@/components/agents/ui/switch";
import { actionOf, constraintsField, constraintsText, definitionText, diffLines, needsAcknowledgement, NO_CURATION, refusedRow, rowKey, seen, stricterThan, type ReviewRow, type ToolAction } from "@/lib/mcp-gateway-api";
import { usePageAddress } from "../address";
import { Beside } from "../beside";
import { useOpenCard } from "../open";
import { AskAdmins } from "../people";
import { Folded, Pick, Setting, TextField } from "../settings";
import { Button } from "../states";
import { beyond } from "./overview";
import { useOpenServer } from "./data";
import { added, allowed, argsOf, dated, does, found, moreChanged, undecided, unusable, when } from "./words";

const kinds = { tool: "tool", prompt: "prompt", resource: "resource" } as const;

/** One tool, prompt or resource: what agents are told about it, and whether they may use it. Its words come from outside, so they're only ever text. */
export function Tool({ row }: { row: ReviewRow }) {
  const { up, detail, manages, wrong, busy, byOf, set, allow, forget } = useOpenServer();
  const { card, project } = useOpenCard();
  const { go } = usePageAddress();
  const key = rowKey(row);
  const kind = kinds[row.kind];
  const now = row.now ?? row.pinned;
  const text = row.curation?.description ?? (typeof now?.description === "string" ? now.description : "");
  const args = argsOf(row);
  const wait = busy === key;
  const decide = row.state === "new" || (row.state === "changed" && (undecided(row) || manages));
  const read = needsAcknowledgement(row);
  /** It was allowed with what roll found in it: still said, to whoever comes later too. */
  const known = row.state === "offered" && !refusedRow(row);
  // What the server says it does, as it is now: an admin may have it count as more.
  const its = row.state === "changed" && row.kind === "tool" ? actionOf(row.now) : row.pinnedAction;
  return (
    <Beside title={<span className="mu-mono">{seen(row.name)}</span>} label={seen(row.name)} close={() => go({ tool: null })}>
      <div className="mu-tool">
        {undecided(row) && <p data-bad="">{card.name} changed it. Agents can&apos;t call it until {manages ? "you decide" : "an admin decides"}.</p>}
        {row.state === "changed" && !undecided(row) && <p>It&apos;s off, and {card.name} changed it since it was allowed.</p>}
        {row.state === "gone" && <p>{card.name} doesn&apos;t have it any more, so agents can&apos;t call it.</p>}
        {row.state === "skipped" && <p>Agents can&apos;t use it: {seen(row.reason ?? "")}.</p>}
        {row.state === "new" && !unusable(row) && <p>Not allowed yet. This is what agents are told about it.</p>}

        {row.state === "changed" ? <Changes row={row} /> : text && <p className="mu-says">{seen(text)}</p>}
        {manages && detail.value && row.state === "offered" && (
          <label className="mu-on">
            Agents may use it
            <Switch checked={allowed(row)} disabled={wait} onCheckedChange={(on) => set(row, on)} />
          </label>
        )}
        {!!args.length && (
          <>
            <h3>Takes</h3>
            <dl className="mu-args">
              {args.map((a) => (
                <div key={a.name} data-is={a.is}>
                  <dt>
                    {seen(a.name)}
                    {a.is ? <i>{a.is === "gone" ? "not any more" : a.is}</i> : a.needed && <i>needed</i>}
                  </dt>
                  {a.says && <dd>{seen(a.says)}</dd>}
                </div>
              ))}
            </dl>
          </>
        )}
        {!!row.findings?.length && (
          <div className="mu-found" data-known={known || undefined}>
            <h3>{known ? "What roll found in it" : "Look at this first"}</h3>
            <ul>
              {row.findings.map((f, i) => (
                <li key={i}>
                  {found[f.kind] ?? f.kind}
                  <q>{seen(f.span)}</q>
                </li>
              ))}
            </ul>
            {unusable(row) && <p>Nobody can read all of it, so nobody can allow it. Only {card.name} can change that.</p>}
          </div>
        )}
        {row.state === "changed" && its && row.pinnedAction && its !== row.pinnedAction && (
          <p data-bad={its === "delete" || undefined}>
            {card.name} says now that it {does[its].toLowerCase()}. When it was allowed, it said that it {does[row.pinnedAction].toLowerCase()}.
          </p>
        )}
        {wrong[key] && (
          <p data-bad="" role="alert">
            {wrong[key]}
          </p>
        )}
        {!manages ? (
          (decide || !allowed(row)) && row.state !== "skipped" && row.state !== "gone" && (
            <p>
              Only admins decide what agents may use. <AskAdmins />
            </p>
          )
        ) : !up.reviewed_at ? null : decide && !unusable(row) ? (
          <div className="mu-decide">
            <Button data-main="" disabled={wait} onClick={() => void allow(row, read)}>
              <Check />
              {wait ? "One moment…" : read ? "I've read it, allow it" : row.state === "changed" ? "Allow the new version" : "Allow it"}
            </Button>
            {undecided(row) && <Button onClick={() => set(row, false)}>Turn it off</Button>}
          </div>
        ) : row.state === "gone" ? (
          <div className="mu-decide">
            <Button disabled={wait} onClick={() => void forget(row)}>
              Take it off the list
            </Button>
          </div>
        ) : null}

        <dl className="mu-facts">
          {row.action && row.state !== "skipped" && (
            <div>
              <dt>Does</dt>
              <dd>{does[row.action]}</dd>
            </div>
          )}
          {row.listedAs && (
            <div>
              <dt>Agents call it</dt>
              <dd>
                <code title={row.listedAs}>{row.listedAs}</code>
              </dd>
            </div>
          )}
          {row.seenAt && (
            <div>
              <dt>{row.state === "new" ? "Here since" : row.state === "gone" ? "Gone since" : "Changed"}</dt>
              <dd>{when(row.seenAt)}</dd>
            </div>
          )}
          {row.kind === "tool" && row.pinned && (
            <div>
              <dt>Calls</dt>
              <dd>
                <button className="rp-place" onClick={() => go({ place: "calls", of: row.name })}>
                  See them
                </button>
              </dd>
            </div>
          )}
        </dl>
        {row.action && beyond(up, project.role, row.action) && <p>Your agents can&apos;t call it: a {project.role} only {project.role === "viewer" ? "reads" : "reads and writes"}.</p>}
        {row.action && its && its !== row.action && <p className="mu-quiet">{card.name} says it {does[its].toLowerCase()}. An admin has it count as more.</p>}
        <div className="mu-folds">
          {now && (
            <Folded title="The whole definition">
              <pre>{definitionText(now, row.kind) || "It has a name and nothing else."}</pre>
            </Folded>
          )}
          {manages && row.pinned && row.curation && <Seen row={row} />}
        </div>
        {row.pinned && up.reviewed_at && (
          <p className="mu-quiet">
            What this server may do was last decided {up.reviewed_by ? `by ${byOf(up.reviewed_by)} ` : ""}on {dated(up.reviewed_at)}.
          </p>
        )}
        {!now && row.state === "offered" && <p className="mu-quiet">What this {kind} says isn&apos;t known until {card.name} answers.</p>}
      </div>
    </Beside>
  );
}

/** What was allowed against what it says now. What isn't in its words or in what it takes is told line by line. */
function Changes({ row }: { row: ReviewRow }) {
  const says = (d: ReviewRow["now"]) => (typeof d?.description === "string" ? seen(d.description) : "");
  const [was, now] = [says(row.pinned), says(row.now)];
  const [before, fresh, after] = added(was, now);
  return (
    <>
      {was !== now ? (
        <>
          <h3>It said</h3>
          <p>{was || "Nothing."}</p>
          <h3>It says now</h3>
          <p className="mu-says">
            {before}
            {fresh && <ins>{fresh}</ins>}
            {after || (!now && "Nothing.")}
          </p>
        </>
      ) : (
        <p className="mu-says">{now}</p>
      )}
      {moreChanged(row) && <Lined row={row} />}
    </>
  );
}
function Lined({ row }: { row: ReviewRow }) {
  const lines = diffLines(definitionText(row.pinned, row.kind), definitionText(row.now, row.kind));
  const near = lines.map((l, i) => lines.slice(Math.max(0, i - 1), i + 2).some((n) => n.kind !== "same"));
  return (
    <>
      <h3>Everything that changed</h3>
      <pre className="mu-diff">
        {lines.map((l, i) =>
          near[i] ? (
            <span key={i} data-is={l.kind}>
              <i>{l.kind === "was" ? "−" : l.kind === "now" ? "+" : " "}</i>
              {l.text.trimStart()}
            </span>
          ) : (
            near[i - 1] && <hr key={i} />
          ),
        )}
      </pre>
    </>
  );
}

/** What an admin changes about how agents see it. Its own definition stays as the server says it. */
function Seen({ row }: { row: ReviewRow }) {
  const { curate } = useOpenServer();
  const c = row.curation ?? NO_CURATION;
  const change = (to: Parameters<typeof curate>[1]) => void curate(row, to);
  const tool = row.kind === "tool";
  const set = [c.alias, c.description, c.action, c.resource_arg, Object.keys(c.constraints ?? {}).length].filter(Boolean).length;
  const stricter = row.pinnedAction ? stricterThan(row.pinnedAction) : [];
  return (
    <Folded title="How agents see it" says={set ? `${set} changed` : "As it is"}>
      <Setting name="Name" hint={row.listedAs && <code>{row.listedAs}</code>} control={<TextField name="Its name for agents" value={c.alias ?? ""} placeholder={row.name} save={(v) => change({ alias: v || null })} />} />
      {tool && <Setting name="Description" hint="Agents read this instead." control={<TextField words name="Its description for agents" value={c.description ?? ""} placeholder="As the server says it" save={(v) => change({ description: v || null })} />} />}
      {tool && stricter.length > 0 && row.pinnedAction && (
        <Setting
          name="Counts as"
          hint="Who may call it follows from this."
          control={
            <Pick<ToolAction>
              label="Counts as"
              value={c.action ?? row.pinnedAction}
              options={[row.pinnedAction, ...stricter].map((a) => [a, does[a]] as const)}
              onChange={(a) => change({ action: a === row.pinnedAction ? null : a })}
            />
          }
        />
      )}
      {tool && !!row.resourceArgs?.length && (
        <Setting
          name="What a call is about"
          hint="A token's rules can then allow it for some values only."
          control={
            <Pick
              label="What a call is about"
              value={c.resource_arg ?? ""}
              options={[["", "Not said"] as const, ...[...new Set([...row.resourceArgs, ...(c.resource_arg ? [c.resource_arg] : [])])].map((a) => [a, a] as const)]}
              onChange={(a) => change({ resource_arg: a || null })}
            />
          }
        />
      )}
      {tool && <Limits row={row} />}
    </Folded>
  );
}

const example = '{"small": {"amount": {"max": 100}}}';
/** Named limits on what it's called with, which a token's rules can ask for. */
function Limits({ row }: { row: ReviewRow }) {
  const { curate } = useOpenServer();
  const kept = constraintsText(row.curation?.constraints);
  const [typed, type] = useState<string>();
  const [no, say] = useState(false);
  const id = useId();
  const save = async () => {
    const sets = constraintsField(typed ?? "");
    if (!sets) return say(true);
    if (await curate(row, { constraints: sets })) type(undefined);
  };
  return (
    <Setting name="Limits on what it's called with" hint="Named sets, as JSON. A token's rules can then allow only calls within one.">
      <textarea
        className="mu-json"
        value={typed ?? kept}
        placeholder={example}
        rows={typed || kept ? 6 : 2}
        aria-label={`Limits on what ${row.name} is called with`}
        aria-invalid={no}
        aria-describedby={no ? id : undefined}
        spellCheck={false}
        onChange={(e) => {
          type(e.target.value);
          say(false);
        }}
        onKeyDown={(e) => {
          if (e.key !== "Escape" || typed === undefined) return;
          e.preventDefault();
          e.stopPropagation();
          type(undefined);
          say(false);
        }}
      />
      {no && (
        <p id={id} data-bad="">
          This isn&apos;t JSON yet.
        </p>
      )}
      {typed !== undefined && typed !== kept && (
        <div className="mu-decide">
          <button className="ls-button" onClick={() => void save()}>
            Save
          </button>
          <button className="ls-button" data-quiet="" onClick={() => type(undefined)}>
            Cancel
          </button>
        </div>
      )}
    </Setting>
  );
}
