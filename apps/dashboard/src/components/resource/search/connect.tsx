import { useState } from "react";
import { Eye, EyeOff, KeyRound, X } from "lucide-react";
import { Popover, PopoverClose, PopoverPopup, PopoverTitle, PopoverTrigger } from "@/components/agents/ui/popover";
import { useDraft } from "@/lib/drafts";
import { searchApi, type NewSearchKey, type SearchCluster } from "@/lib/search-api";
import { CopyButton } from "../copy";
import { useCovered } from "../covered";
import { useOpenCard } from "../open";
import { AskAdmins } from "../people";
import { Pick } from "../settings";
import { BranchMenu } from "./branch-menu";
import { calledIn, markOf, rightsOf, useSearch, why } from "./data";
import { EXPIRES, MadeWith, namesIn, useMadeWith } from "./settings-parts";
import { accessOf, snippet, TOOL_NAME, TOOLS, type Access, type Tool } from "./snippets";
import { sameEyes } from "@/lib/known";
import { madeUnseen, useShownOnce, useStill } from "../here";

const HIDDEN = "••••••••";
const covered = (a: Access): Access => (a.user === undefined ? { key: HIDDEN } : { user: a.user, password: HIDDEN });

/** How code signs in to it, with a key made for it here: it's in this answer only, and forgotten when this closes. */
function Code({ cluster, tool, made, keep }: { cluster: SearchCluster; tool: Tool; made?: NewSearchKey; keep: (k: NewSearchKey, name: string) => void }) {
  const can = rightsOf(useOpenCard().can, cluster);
  const [name, call] = useState("app");
  const [indexes, reach] = useState("");
  const [expires, until] = useState(0);
  const [busy, work] = useState(false);
  const [failed, fail] = useState("");
  const [open, show] = useState(false);
  useCovered(open, () => show(false));
  const user = cluster.flavor === "opensearch";
  const access: Access = made ? accessOf(made) : user ? { user: "<user>", password: "<password>" } : { key: "<key>" };
  const makes = can.manage && can.contents;
  return (
    <div className="ns-code">
      <pre tabIndex={0}>{snippet(tool, cluster, made && !open ? covered(access) : access)}</pre>
      <div>
        {made ? (
          <>
            <p data-calm="">Copy it now, roll can&apos;t show it again.</p>
            <button className="rp-place" onClick={() => show(!open)}>
              {open ? <EyeOff /> : <Eye />}
              {open ? "Hide" : "Show"}
            </button>
            <CopyButton label="Copy" secret={async () => snippet(tool, cluster, access)} refused={fail} />
          </>
        ) : makes ? (
          <form
            className="se-make"
            onSubmit={async (e) => {
              e.preventDefault();
              if (!name.trim() || busy) return;
              work(true);
              fail("");
              try {
                const only = namesIn(indexes), same = sameEyes();
                const key = await searchApi.createKey(cluster.id, name.trim(), "data", expires || undefined, only.length ? only : undefined);
                if (same()) keep(key, name.trim());
              } catch (e) {
                fail(why(e));
              }
              work(false);
            }}
          >
            <label>
              <span>{user ? "A user for" : "A key for"}</span>
              <input value={name} aria-label="What it's for" maxLength={60} spellCheck={false} autoCapitalize="off" onChange={(e) => call(e.target.value)} />
            </label>
            <label>
              <span>Indexes</span>
              <input value={indexes} aria-label="Indexes it reaches" placeholder="Every index, or logs-*" spellCheck={false} autoCapitalize="none" autoComplete="off" onChange={(e) => reach(e.target.value)} />
            </label>
            <div>
              <span>How long</span>
              <Pick label="How long it works" value={expires} options={EXPIRES} onChange={until} />
            </div>
            <footer>
              <p data-calm="">{`It reads and writes ${namesIn(indexes).length ? "those" : "every index"}.`}</p>
              <button className="rp-button" data-main="" disabled={busy || !name.trim()}>
                <KeyRound />
                {busy ? "Making it" : user ? "Make a user" : "Make a key"}
              </button>
            </footer>
          </form>
        ) : (
          <>
            <p data-calm="">
              Admins make its keys. <AskAdmins environment={markOf(cluster)} />
            </p>
            <CopyButton label="Copy" text={snippet(tool, cluster, access)} />
          </>
        )}
      </div>
      {failed && (
        <p role="alert" className="se-refused">
          {failed}
        </p>
      )}
    </div>
  );
}

/** Each thing it's reached by, for a client that asks for them one by one. */
function Addresses({ cluster: c }: { cluster: SearchCluster }) {
  const shown = !!useMadeWith(c);
  const rows = [
    ["Address", c.url],
    ["Host", c.host],
    ["Port", String(c.port)],
    ["Its own user", c.username],
  ];
  return (
    <div className="ns-addresses">
      <dl>
        {rows.map(([name, value]) => (
          <div key={name}>
            <dt>{name}</dt>
            <dd>{value}</dd>
            <CopyButton what={`Copy: ${name}`} text={value} />
          </div>
        ))}
      </dl>
      <p data-calm="">{`${shown ? "" : `roll can't show the password of ${c.username}. An admin gives it a new one in Settings. `}An app needs only a key.`}</p>
    </div>
  );
}

function Ways({ cluster }: { cluster: SearchCluster }) {
  const { card } = useOpenCard();
  // The language somebody chose is the one they want the next time.
  const [tool, pick] = useDraft<Tool | "all">(`search-connect:${card.ref}`, () => "node");
  const [made, keep] = useShownOnce<{ of: string; key: NewSearchKey }>("the new key");
  const still = useStill(cluster.id);
  return (
    <>
      <MadeWith of={cluster} />
      <div className="ns-tools" role="group" aria-label="Language">
        {[...TOOLS, "all" as const].map((t) => (
          <button key={t} className="rp-place" aria-pressed={t === tool} onClick={() => pick(t)}>
            {t === "all" ? "Address" : TOOL_NAME[t]}
          </button>
        ))}
      </div>
      {tool === "all" ? <Addresses cluster={cluster} /> : <Code key={cluster.id} cluster={cluster} tool={tool} made={made?.of === cluster.id ? made.key : undefined} keep={(key, name) => {
        const late = { name: `The ${cluster.flavor === "opensearch" ? "user" : "key"} ${name}`, end: () => searchApi.revokeKey(cluster.id, key.id) };
        // Made for the branch they chose before: it isn't shown under this one's name.
        if (still(cluster.id)) keep({ of: cluster.id, key }, late);
        else madeUnseen(late);
      }} />}
    </>
  );
}

function Inside() {
  const { card } = useOpenCard();
  const { cluster, all } = useSearch();
  const [own, choose] = useState<string>();
  const to = all.find((c) => c.id === own) ?? cluster;
  return (
    <div className="ns-connect">
      <header>
        <PopoverTitle render={<h2 />}>Connect to {card.name}</PopoverTitle>
        {all.length > 1 && <BranchMenu value={to} pick={(c) => choose(c.id)} />}
        <PopoverClose className="rp-place" aria-label="Close">
          <X />
        </PopoverClose>
      </header>
      <Ways cluster={to} />
    </div>
  );
}

export function Connect() {
  return (
    <Popover>
      <PopoverTrigger className="rp-button" data-main="">
        Connect
      </PopoverTrigger>
      <PopoverPopup align="end" sideOffset={10}>
        <Inside />
      </PopoverPopup>
    </Popover>
  );
}

/** Nothing is in it and nobody has searched it yet, so connecting is what the page is about. */
export function First() {
  const { card } = useOpenCard();
  const { cluster, all } = useSearch();
  return (
    <section className="ns-first" aria-label="Connect">
      <h2>Connect to {all.length > 1 ? `${card.name}, ${calledIn(all, cluster)}` : card.name}</h2>
      <Ways cluster={cluster} />
      <p role="status">
        <i />
        Waiting for the first document
      </p>
    </section>
  );
}
