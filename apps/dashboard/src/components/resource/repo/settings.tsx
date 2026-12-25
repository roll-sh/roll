import { createContext, useContext, useState, type ComponentProps, type ReactNode } from "react";
import { ArrowUpRight, ChevronRight } from "lucide-react";
import { Switch as Switched } from "@/components/agents/ui/switch";
import { confirmAction } from "@/components/confirm-dialog";
import { Link } from "@/components/link";
import { codeApi, validRepoName, type LandMethod, type Queue, type Ref, type Repo, type RepoSettings, type ReviewRules, type ReviewSettings } from "@/lib/code-api";
import { hostLabel, remoteHost } from "@/lib/hosts";
import { safeUrl } from "@/lib/integrations-api";
import { setKnown, useKnown, type Heard as Known } from "@/lib/known";
import { onlyMine, saveMine } from "@/lib/only-mine";
import { managesOrg, orgsApi, type Org } from "@/lib/orgs-api";
import { parseGlobs, tightened } from "@/lib/review";
import { ApiError, callQuiet } from "@/lib/roll-api";
import { workspaceApi } from "@/lib/workspace-api";
import { repo as cardOf } from "@/lib/workspace-resources";
import { workspace } from "@/lib/workspace-store";
import { usePageAddress } from "../address";
import { useOpenCard } from "../open";
import { AddButton, AddLine, Choice as Choices, DeleteForGood, Folded, Line as OneLine, Lines, Pick as Picks, Setting, SettingsPage, TextField as Typed, useKept } from "../settings";
import { Failed, Wait } from "../states";
import { pathOf, setRepo, type App, type Repository } from "./data";
import { listed, tomlWrong, whyOf } from "./words";
import { OtherChecks, Webhooks } from "./webhooks";

export type Kept = ReturnType<typeof useKept>;
/** For whoever may read these and not change them: what counts stands there in words, with nothing to press. */
const Fixed = createContext(false);
const Stands = ({ children }: { children: ReactNode }) => <span className="rr-stands">{children}</span>;
const Switch = (p: ComponentProps<typeof Switched>) => (useContext(Fixed) ? <Stands>{p.checked ? "Yes" : "No"}</Stands> : <Switched {...p} />);
const TextField = (p: ComponentProps<typeof Typed>) => (useContext(Fixed) ? <Stands>{p.value || "None"}</Stands> : <Typed {...p} />);
const Line = (p: ComponentProps<typeof OneLine>) => <OneLine {...p} remove={useContext(Fixed) ? undefined : p.remove} />;
const Adds = ({ none, children }: { /** Nothing is there yet. */ none: boolean; children: ReactNode }) => (useContext(Fixed) ? none && <p className="rr-quiet">None</p> : <div className="rr-adds">{children}</div>);
type OneOf<T, L> = { value: T; options: readonly (readonly [T, L])[]; onChange: (v: T) => void; label: string };
const Choice = <T extends string>(p: OneOf<T, string>) => (useContext(Fixed) ? <Stands>{p.options.find(([v]) => v === p.value)?.[1]}</Stands> : <Choices {...p} />);
const Pick = <T extends string | number>(p: OneOf<T, ReactNode> & { plain?: boolean }) => (useContext(Fixed) ? <Stands>{p.options.find(([v]) => v === p.value)?.[1] ?? p.value}</Stands> : <Picks {...p} />);

type Props = { repo: Repo; all: Repository; /** This roll runs apps. */ builds: boolean; /** The project's apps built from it, where this roll runs apps. Without a value nobody knows yet. */ apps?: Pick<Known<readonly App[]>, "value" | "error" | "again">; /** Runs it: may change all of this. */ manages: boolean };
export function Settings({ repo, all, builds, apps, manages }: Props) {
  const kept = useKept();
  const { card, can, close, remove } = useOpenCard();
  const ref = repo.full_name;
  const uses = (apps?.value ?? []).map((a) => a.name);
  const show = (patch: Partial<Repo>) => setRepo(card.ref, (r) => ({ ...r, ...patch }));
  const save = (patch: RepoSettings) => codeApi.updateRepo(ref, patch).then((r) => (setRepo(card.ref, () => r), r));
  /** `from`: what I saw. The checks are saved as one list, which somebody else may have changed since. */
  const send = ({ required_checks: checks, ...rest }: RepoSettings, from: RepoSettings) =>
    !checks ? save(rest) : saveMine({ at: `checks of ${ref}`, read: async () => ({ list: (await codeApi.repo(ref)).required_checks }), write: async (list) => (await save({ ...rest, required_checks: list })).required_checks }, (now) => onlyMine(from.required_checks ?? [], checks, now));
  /** Shown at once, saved, and with the way back. */
  const change = (patch: RepoSettings, say?: string) => {
    const was = Object.fromEntries(Object.keys(patch).map((k) => [k, repo[k as keyof Repo] ?? (k === "description" ? "" : undefined)])) as RepoSettings;
    show(patch as Partial<Repo>);
    // Making it public always asks, so no Undo does it.
    const back = was.visibility !== "public";
    void kept.save(() => send(patch, was), {
      say,
      undo: back
        ? () => {
            show(was as Partial<Repo>);
            return send(was, patch);
          }
        : undefined,
      back: () => show(was as Partial<Repo>),
    });
  };
  const fixed = (children: ReactNode, first = false) => (
    <Fixed value={!manages}>
      {first && !manages && <p className="rr-quiet">Only people who manage {repo.owner}&apos;s repositories can change these.</p>}
      {children}
    </Fixed>
  );
  return (
    <SettingsPage
      kept={kept}
      sections={[
        { id: "general", title: "General", children: fixed(<General repo={repo} builds={builds} kept={kept} change={change} />, true) },
        { id: "landing", title: "Landing", children: fixed(<Landing repo={repo} all={all} change={change} />) },
        { id: "reviews", title: "Reviews", children: fixed(<Reviews repo={repo} kept={kept} />) },
        ...(manages
          ? [
              {
                id: "webhooks",
                title: "Webhooks",
                children: (
                  <>
                    <Webhooks of={ref} kept={kept} />
                    <OtherChecks repo={repo} />
                  </>
                ),
              },
              { id: "more", title: "More", children: <More repo={repo} /> },
            ]
          : []),
        ...(manages && can.manage
          ? [
              {
                id: "delete",
                title: "Delete",
                last: true,
                children: apps && !apps.value ? (
                  <Setting
                    name={`Delete ${repo.name}`}
                    hint={apps.error ? <span className="rr-wrong" role="alert">roll couldn&apos;t read which apps are built from it, and those can&apos;t be deployed again without it. So it can&apos;t be deleted just now.</span> : "Reading which apps are built from it…"}
                    control={
                      apps.error && (
                        <button className="ls-button" onClick={() => void apps.again()}>
                          Try again
                        </button>
                      )
                    }
                  />
                ) : (
                  <DeleteForGood
                    name={repo.name}
                    what="repository"
                    says={
                      <>
                        Its history, pull requests, issues and previews go with it.{" "}
                        {uses.length > 0 && `${listed(uses)} ${uses.length > 1 ? "keep" : "keeps"} running what ${uses.length > 1 ? "they run" : "it runs"} now, and can't be deployed from it again. `}
                        {repo.remote && `The repository on ${remoteHost(repo.remote)} stays.`}
                      </>
                    }
                    done={async () => {
                      await codeApi.deleteRepo(ref);
                      close();
                      // Its card stands for nothing now. The canvas takes it off its own way where this person may.
                      if (remove) remove();
                      else workspace.forget("repo", card.ref);
                    }}
                  />
                ),
              },
            ]
          : []),
      ]}
    />
  );
}

type Change = (patch: RepoSettings, say?: string) => void;

function General({ repo, builds, kept, change }: { repo: Repo; builds: boolean; kept: Kept; change: Change }) {
  const { go } = usePageAddress();
  const { card, project } = useOpenCard();
  const at = card.ref;
  const branches = useKnown<Ref[]>(`${pathOf(at)}/refs`, { read: () => callQuiet(`${pathOf(at)}/refs`) });
  const [topics, setTopics] = useState<string>();
  const main = repo.default_branch;
  const names = [main, ...(branches.value ?? []).map((b) => b.name).filter((b) => b !== main)];

  const rename = (name: string) => {
    let left = "";
    return kept.save(
      async () => {
        const r = await codeApi.updateRepo(repo.full_name, { name });
        const spot = project.resources.find((x) => x.kind === "repo" && x.ref === at);
        if (project.id && !spot) return setRepo(at, () => r);
        // The card is known by the old name, so it's put down again under the new one, where it was.
        workspace.added(project.id, cardOf(r), spot?.x ?? 0, spot?.y ?? 0);
        // It has its new name by now: a card that can't follow is no reason to say that it wasn't saved.
        try {
          if (spot) await workspaceApi.place(project.id, "repo", r.full_name, spot.x, spot.y);
        } catch {
          workspace.forget("repo", r.full_name);
          setRepo(at, () => r);
          left = ". Only its card in this project still has the old name";
          return;
        }
        go({ card: "repo:" + r.full_name }, true);
        if (spot) await workspace.unplace(project.id, "repo", at).catch(() => void (left = ". Its card with the old name is still in this project too"));
      },
      { say: () => `It's ${name} now. Links to the old name still work${left}` },
    );
  };
  const seen = async (visibility: Repo["visibility"]) => {
    if (visibility === "public" && !(await confirmAction(`Make ${repo.full_name} public? Anyone on the internet can read and clone its code, its history, its pull requests and its issues.`, { action: "Make it public" }))) return;
    change({ visibility }, visibility === "public" ? "Anyone can read it now" : "Only people with access can read it now");
  };
  return (
    <>
      <Setting
        name="Name"
        hint={`Part of its address: ${repo.owner}/${repo.name}.`}
        control={<TextField name="Name" value={repo.name} save={(name) => void rename(name)} wrong={(v) => (validRepoName(v) ? undefined : "1 to 100 letters, digits, dots, dashes or underscores, and not ending in .git")} />}
      />
      <Setting name="Description" control={<TextField words name="Description" placeholder="One line about it" value={repo.description ?? ""} save={(description) => change({ description })} />} />
      {repo.topics && (
        <Setting
          name="Topics"
          hint="What it's about, in up to 20 words."
          control={
            <TextField
              words
              name="Topics"
              placeholder="shop storefront"
              value={topics ?? repo.topics.join(" ")}
              wrong={(v) => {
                const all = wordsOf(v);
                const bad = all.find((t) => !/^[a-z0-9-]+$/.test(t));
                return bad ? `${bad} can only have letters, digits and dashes` : all.length > 20 ? "At most 20" : undefined;
              }}
              save={(v) => {
                setTopics(undefined);
                change({ topics: wordsOf(v) });
              }}
            />
          }
        />
      )}
      <Setting
        name="Who can read it"
        hint={repo.visibility === "public" ? "Anyone on the internet can read and clone it." : `Only people with access through ${repo.owner}, and whoever is invited to it.`}
        control={
          <Choice
            label="Who can read it"
            value={repo.visibility}
            options={[
              ["public", "Public"],
              ["private", "Private"],
            ]}
            onChange={(v) => void seen(v)}
          />
        }
      />
      <Setting
        name="Main branch"
        hint={builds ? "Pull requests land here, and the project's apps are built from it." : "Pull requests land here."}
        control={<Pick label="Main branch" value={main} options={names.map((b) => [b, b] as const)} onChange={(default_branch) => change({ default_branch }, `Pull requests land on ${default_branch}`)} />}
      />
      <Elsewhere repo={repo} at={at} kept={kept} />
    </>
  );
}
/** As the API keeps them: lowercase, each once, in order. */
const wordsOf = (v: string) => [...new Set(v.toLowerCase().split(/[\s,]+/).filter(Boolean))].sort();

/** Another host it's kept on too, and how that goes. */
function Elsewhere({ repo, at, kept }: { repo: Repo; at: string; kept: Kept }) {
  const [asking, set] = useState(false);
  const fixed = useContext(Fixed);
  const r = repo.remote;
  if (!r) return null;
  const name = remoteHost(r);
  // The other host says it, and that host is somebody's choice.
  const there = safeUrl(r.web_url);
  const { state, behind, error } = r.mirror;
  const says = !r.connected
    ? `Disconnected. ${error ? error + ". " : ""}It keeps landing here, and nothing goes to ${name} until it's connected again.`
    : state === "paused"
      ? `Paused. ${error ?? `${name} and roll have different commits`}. Merge them on one side, and roll goes on.`
      : state === "error"
        ? `The last push failed. ${error ?? "No reason was given"}. roll keeps trying.`
        : `Every landing is pushed there${behind ? `, ${behind} still to go` : ""}.${r.default_branch_protected === false ? ` People can also push to ${repo.default_branch} there, which can pause this. Protect it on ${name} so that only roll can.` : ""}`;
  const again = async () => {
    set(true);
    await kept.save(() => codeApi.reconnectRepo(repo.full_name, {}).then((next) => setRepo(at, () => next)), { say: `Looked at ${name} again` });
    set(false);
  };
  return (
    <Setting
      name={`Also on ${hostLabel(r)}`}
      hint={says}
      control={
        <>
          {/* The server refuses another look for GitHub's App, which has no connection here. */}
          {!fixed && r.connected && state === "paused" && !(r.kind === "github" && !r.connection) && (
            <button className="ls-button" disabled={asking} onClick={() => void again()}>
              {asking ? "Looking…" : "Look again"}
            </button>
          )}
          {!fixed && !r.connected && (
            <Link className="ls-button" href={`/${repo.full_name}/settings#general`}>
              Connect it again
            </Link>
          )}
          {there ? (
            <a className="ls-button" data-quiet="" href={there} target="_blank" rel="noreferrer">
              {r.path}
              <ArrowUpRight />
            </a>
          ) : (
            <Stands>{r.path}</Stands>
          )}
        </>
      }
    />
  );
}

const ways: readonly (readonly [LandMethod, string])[] = [
  ["squash", "Become one"],
  ["rebase", "Stay as they are"],
];
function Landing({ repo, all, change }: { repo: Repo; all: Repository; change: Change }) {
  const { card } = useOpenCard();
  const queued = repo.land_policy !== "post_merge";
  const path = `${pathOf(card.ref)}/queue`;
  const queue = useKnown<Queue>(path, { read: () => callQuiet(path) });
  const methods = repo.land_methods ?? ["rebase", "squash"];
  const usual = repo.default_land_method ?? "rebase";
  const checks = repo.required_checks;
  // What ran on it so far, to pick from.
  const ran = (all.ci.value?.checks ?? []).map((c) => c.name).filter((c) => !checks.includes(c));
  const need = (c: string) => change({ required_checks: [...checks, c] }, `${c} must pass`);
  return (
    <>
      <Setting
        name="When a pull request lands"
        hint={queued ? `The queue tests them together, and only what passes reaches ${repo.default_branch}.` : `At once. Checks run on ${repo.default_branch} afterwards.`}
        control={
          <Choice
            label="When a pull request lands"
            value={queued ? "queue" : "post_merge"}
            options={[
              ["queue", "After the queue"],
              ["post_merge", "At once"],
            ]}
            onChange={(land_policy) => change({ land_policy })}
          />
        }
      />
      <Setting name="Its commits" control={<Choice label="Its commits" value={usual} options={ways} onChange={(m) => change({ default_land_method: m, land_methods: methods.length > 1 ? methods : [m] })} />} />
      <Setting
        name="A pull request can choose the other way"
        control={<Switch checked={methods.length > 1} aria-label="A pull request can choose the other way" onCheckedChange={(both) => change({ land_methods: both ? ["rebase", "squash"] : [usual], default_land_method: usual })} />}
      />
      {queued && (
        <Setting name="Checks that must pass first" hint="Before a pull request may join the queue.">
          {checks.length > 0 && (
            <Lines>
              {checks.map((c) => (
                <Line key={c} label={`Don't wait for ${c}`} remove={() => change({ required_checks: checks.filter((x) => x !== c) }, `${c} isn't needed any more`)}>
                  <b>{c}</b>
                  <span className="ls-gap" />
                </Line>
              ))}
            </Lines>
          )}
          <Adds none={!checks.length}>
            {ran.slice(0, 6).map((c) => (
              <AddButton key={c} onClick={() => need(c)}>
                {c}
              </AddButton>
            ))}
            <AddLine hint="The check's name" check={(v) => (checks.includes(v) ? "It's here already" : undefined)} add={need}>
              {ran.length ? "Another check" : "Add a check"}
            </AddLine>
          </Adds>
        </Setting>
      )}
      <FromFile repo={repo} queue={queue} queued={queued} />
    </>
  );
}

/** What roll.toml on main says. It's changed there, so a pull request can't loosen its own rules. */
function FromFile({ repo, queue, queued }: { repo: Repo; queue: Known<Queue>; queued: boolean }) {
  const s = queue.value?.settings;
  if (!s) return null;
  const facts: [string, string][] = [
    ...(queued
      ? ([
          ["Checks in the queue", s.checks ? listed(s.checks) || "None" : "Every check in the file"],
          ["Checks on a pull request", listed(s.change_checks) || "None"],
          ["They must pass before it's queued", s.require_change_checks ? "Yes" : "No"],
          ["Tested together", `Up to ${s.batch_size}`],
          ["A test may take", s.timeout_s % 60 ? `${s.timeout_s} seconds` : `${s.timeout_s / 60} minutes`],
        ] as [string, string][])
      : []),
    [`What breaks ${repo.default_branch} is reverted`, s.auto_revert ? "By itself" : "By a person"],
  ];
  const wrong = s.error ? tomlWrong(s.error) : undefined;
  return (
    <Folded title="What roll.toml sets" says={wrong ? <em className="rr-wrong">{wrong.line ? `Line ${wrong.line} is wrong` : "Couldn't be read"}</em> : queued ? `Up to ${s.batch_size} tested together` : undefined}>
      {wrong && (
        <div className="rr-toml" role="alert">
          <p className="rr-wrong">
            {wrong.line ? `Line ${wrong.line}: ` : ""}
            {wrong.why}
          </p>
          {wrong.code && <pre>{wrong.code}</pre>}
          <p className="rr-quiet">Nothing in the file counts until that&apos;s put right. This counts instead:</p>
        </div>
      )}
      <Lines>
        {facts.map(([name, says]) => (
          <Line key={name}>
            <span>{name}</span>
            <span className="ls-gap" />
            <b data-wide title={says}>
              {says}
            </b>
          </Line>
        ))}
        <Line>
          <Link className="rr-leads" href={`/${repo.full_name}/blob/${repo.default_branch}/roll.toml`}>
            Open roll.toml
            <ChevronRight />
          </Link>
        </Line>
      </Lines>
    </Folded>
  );
}

const rules: readonly { key: "require_codeowners" | "count_ai_approval" | "block_on_request_changes" | "dismiss_stale" | "require_resolved_threads" | "allow_self_approval"; name: string; hint?: string }[] = [
  { key: "require_codeowners", name: "Code owners must approve", hint: "Whoever CODEOWNERS names for the files it changes." },
  { key: "count_ai_approval", name: "A bot's approval counts", hint: "roll's reviewer and review apps." },
  { key: "block_on_request_changes", name: "A request for changes holds it back" },
  { key: "dismiss_stale", name: "New commits need a new approval" },
  { key: "require_resolved_threads", name: "Every comment must be resolved" },
  { key: "allow_self_approval", name: "Its author can approve it" },
];
function Reviews({ repo, kept }: { repo: Repo; kept: Kept }) {
  const { card } = useOpenCard();
  const path = `${pathOf(card.ref)}/review-settings`;
  const heard = useKnown<ReviewSettings>(path, { read: () => callQuiet(path) });
  if (!heard.value) return heard.error ? <Failed what="its review rules" error={heard.error} again={heard.again} /> : <Wait />;
  const { settings, effective, file, codeowners } = heard.value;
  const by = file?.path ?? ".roll/review.yaml";
  const tight = new Set(tightened(settings, effective));
  const show = (patch: Partial<ReviewRules>) => setKnown<ReviewSettings>(path, (was) => ({ ...was, settings: { ...was.settings, ...patch }, effective: { ...was.effective, ...patch } }));
  const save = (patch: Partial<ReviewRules>) => codeApi.updateReviewSettings(repo.full_name, patch).then((next) => (setKnown<ReviewSettings>(path, () => next), next));
  /** `from`: what I saw. What needs no review is saved as one list, which somebody else may have changed since. */
  const send = ({ auto_approve: auto, ...rest }: Partial<ReviewRules>, from: Partial<ReviewRules>) => {
    if (!auto) return save(rest);
    const key = (r: (typeof auto)[number]) => r.paths.join();
    return saveMine({ at: path, read: async () => ({ list: (await codeApi.reviewSettings(repo.full_name)).settings.auto_approve }), write: async (list) => (await save({ ...rest, auto_approve: list })).settings.auto_approve, key }, (now) => onlyMine(from.auto_approve ?? [], auto, now, key));
  };
  const change = (patch: Partial<ReviewRules>, say?: string) => {
    const was = Object.fromEntries(Object.keys(patch).map((k) => [k, settings[k as keyof ReviewRules]])) as Partial<ReviewRules>;
    show(patch);
    void kept.save(() => send(patch, was), {
      say,
      undo: () => {
        show(was);
        return send(was, patch);
      },
      // The file may hold some of it: what counted before, not what was set.
      back: () => setKnown<ReviewSettings>(path, () => heard.value!),
    });
  };
  const auto = settings.auto_approve;
  const narrowed = JSON.stringify(auto) !== JSON.stringify(effective.auto_approve);
  return (
    <>
      <Setting
        name="Approvals it needs"
        hint={tight.has("required_approvals") ? `${by} asks for ${effective.required_approvals}, so that many are needed.` : undefined}
        control={<Pick label="Approvals it needs" value={settings.required_approvals} options={Array.from({ length: 21 }, (_, n) => [n, n ? String(n) : "None"] as const)} onChange={(required_approvals) => change({ required_approvals })} />}
      />
      {rules.map(({ key, name, hint }) => (
        <Setting
          key={key}
          name={name}
          hint={tight.has(key) ? `Set by ${by}.` : hint}
          control={<Switch checked={effective[key]} disabled={tight.has(key)} aria-label={name} onCheckedChange={(v) => change({ [key]: v })} />}
        />
      ))}
      <Setting name="Needs no review" hint="Pull requests that change nothing but these.">
        {auto.length > 0 && (
          <Lines>
            {auto.map((rule, i) => {
              const says = rule.paths.join(", ") || "Any file";
              const put = (next?: typeof rule) => auto.flatMap((r, j) => (j === i ? (next ?? []) : r));
              return (
                <Line key={says + i} label={`${says} needs a review again`} remove={() => change({ auto_approve: put() }, `${says} needs a review again`)}>
                  <code data-wide title={says}>
                    {says}
                  </code>
                  <span className="ls-gap" />
                  <Pick
                    plain
                    label={`What may change in ${says}`}
                    value={rule.comment_only ? "comments" : "all"}
                    options={[...(rule.paths.length ? [["all", "Any change"] as const] : []), ["comments", "Comments and spaces only"]]}
                    onChange={(v) => change({ auto_approve: put({ ...rule, comment_only: v === "comments" }) })}
                  />
                </Line>
              );
            })}
          </Lines>
        )}
        {narrowed && (
          <p className="rr-quiet">
            {by} allows less: {effective.auto_approve.map((r) => (r.paths.join(", ") || "any file") + (r.comment_only ? " (comments only)" : "")).join("; ") || "nothing"}.
          </p>
        )}
        <Adds none={!auto.length}>
          <AddLine hint="docs/**, **/*.md" add={(v) => change({ auto_approve: [...auto, { paths: parseGlobs(v), comment_only: false }] })}>
            Add files
          </AddLine>
          {!auto.some((r) => !r.paths.length) && <AddButton onClick={() => change({ auto_approve: [...auto, { paths: [], comment_only: true }] })}>Comments in any file</AddButton>}
        </Adds>
      </Setting>
      {[...(file?.errors ?? []).map((e) => [by, e]), ...codeowners.errors.map((e) => [codeowners.path ?? "CODEOWNERS", e])].map(([where, e]) => (
        <p key={where + e} className="rr-wrong" role="alert">
          {where} can&apos;t be read as it is: {e}
        </p>
      ))}
      <Folded title="CODEOWNERS" says={codeowners.path ? `${codeowners.rules.length} ${codeowners.rules.length === 1 ? "rule" : "rules"}` : "No file"}>
        {codeowners.path ? (
          <>
            <p className="rr-quiet">
              From {codeowners.path} on {repo.default_branch}. Where several match a file, the last one counts.
            </p>
            <Lines>
              {codeowners.rules.map((r) => (
                <Line key={r.line}>
                  <code data-wide title={r.pattern}>
                    {r.pattern}
                  </code>
                  <span className="ls-gap" />
                  <b data-wide title={r.owners.join(" ")}>
                    {r.owners.join(" ") || "Nobody"}
                  </b>
                </Line>
              ))}
            </Lines>
          </>
        ) : (
          <p className="rr-quiet">Put a file called CODEOWNERS on {repo.default_branch}, at the top, or in .roll, .github or docs. It says who has to approve a change to which files.</p>
        )}
      </Folded>
    </>
  );
}

/** Settings with pages of their own. */
const rest = [
  ["Collaborators", "collaborators"],
  ["roll's reviewer, and what it learned", "reviewer"],
  ["CI runners", "runners"],
  ["CI usage", "usage"],
  ["Pictures", "pictures"],
  ["Audit log", "audit"],
] as const;
function More({ repo }: { repo: Repo }) {
  const { leave } = usePageAddress();
  const orgs = useKnown<Org[]>("/v1/orgs", {
    // Without accounts there are none to move it to.
    read: () => orgsApi.list().catch((e: unknown) => (e instanceof ApiError && e.status === 404 ? [] : Promise.reject(e))),
  });
  const to = (orgs.value ?? []).filter((o) => managesOrg(o.role) && o.name !== repo.owner);
  const [wrong, set] = useState<string>();
  const move = async (org: string) => {
    set(undefined);
    if (!(await confirmAction(`Move ${repo.full_name} to ${org}? ${org}'s members reach it from then on, as far as their role there goes, and ${repo.owner}'s don't. Links to its old address keep working.`, { action: "Move it", word: repo.name }))) return;
    try {
      leave("/" + (await codeApi.transferRepo(repo.full_name, org)).full_name);
    } catch (e) {
      set(whyOf(e));
    }
  };
  return (
    <>
      <Setting>
        <Lines>
          {rest.map(([name, at]) => (
            <Line key={at}>
              <Link className="rr-leads" href={`/${repo.full_name}/settings#${at}`}>
                {name}
                <ChevronRight />
              </Link>
            </Line>
          ))}
        </Lines>
      </Setting>
      {to.length > 0 && (
        <Setting
          name="Move it to another organisation"
          hint={wrong ? <span className="rr-wrong" role="alert">It wasn&apos;t moved: {wrong}</span> : "One you manage. Its history, pull requests and issues go along."}
          control={<Pick label="Move it to" value="" options={[["", "Move to"], ...to.map((o) => [o.name, o.display_name || o.name] as const)]} onChange={(o) => o && void move(o)} />}
        />
      )}
    </>
  );
}
