import { useLayoutEffect, useState } from "react";
import { Eye, EyeOff, X } from "lucide-react";
import { Popover, PopoverClose, PopoverPopup, PopoverTitle, PopoverTrigger } from "@/components/agents/ui/popover";
import { PG_SNIPPETS, pgSnippet } from "@/lib/pg-snippets";
import type { Branch } from "@/lib/roll-api";
import { CopyButton } from "../copy";
import { useCovered } from "../covered";
import { useStill } from "../here";
import { useOpenCard } from "../open";
import { AskAdmins } from "../people";
import { UsedBy } from "../used-by";
import { why } from "../why";
import { BranchMenu } from "./branch-menu";
import { signsIn, uriOf, useDb } from "./data";

const tools = ["uri", ...PG_SNIPPETS, "env"] as const;
type Tool = (typeof tools)[number];
const NAME: Record<Tool, string> = { uri: "URL", psql: "psql", node: "Node.js", python: "Python", go: "Go", prisma: "Prisma", env: ".env" };
const written = (tool: Tool, uri: string) => (tool === "uri" ? uri : tool === "env" ? `DATABASE_URL="${uri}"` : pgSnippet(tool, uri));

/** The connection string of a branch as each tool wants it. The password is asked for when it's shown or copied, and forgotten when it's covered again or this closes. */
function useAccess(b: Branch, tool: Tool) {
  const { card } = useOpenCard();
  const { db } = useDb();
  const [shown, set] = useState("");
  const [failed, fail] = useState("");
  const [asking, ask] = useState(false);
  const still = useStill(b.id);
  // An answer for the branch they chose before isn't this one's address.
  const here = () => still(b.id);
  useLayoutEffect(() => {
    set("");
    fail("");
  }, [b.id]);
  useCovered(shown, () => set(""));
  // One without a role of its own yet gets it when somebody copies. The role has the branch's id.
  // Whoever may not see the password isn't told where it is either, until it has one.
  const masked = signsIn(db, b)?.replace(":redacted@", ":••••••••@") ?? `postgres://${b.id}:••••••••@${/:\/\/(?:[^@/]*@)?(.+)$/.exec(b.connection_uri ?? "")?.[1] ?? "…"}`;
  return {
    code: written(tool, shown || masked),
    shown: !!shown,
    failed,
    asking,
    of: `${b.id} ${tool}`,
    fail,
    whole: () => uriOf(card.ref, b.id).then((uri) => (here() && fail(""), written(tool, uri))),
    reveal: async () => {
      if (shown) return set("");
      ask(true);
      try {
        const uri = await uriOf(card.ref, b.id);
        if (here()) (set(uri), fail(""));
      } catch (e) {
        if (here()) fail(why(e));
      }
      ask(false);
    },
  };
}

function Tools({ list, tool, pick }: { list: readonly Tool[]; tool: Tool; pick: (t: Tool) => void }) {
  return (
    <div className="pg-tools" role="group" aria-label="Tool">
      {list.map((t) => (
        <button key={t} className="rp-place" aria-pressed={t === tool} onClick={() => pick(t)}>
          {NAME[t]}
        </button>
      ))}
    </div>
  );
}

function Code({ access, label = "Copy" }: { access: ReturnType<typeof useAccess>; label?: string }) {
  const { can } = useOpenCard();
  if (!can.contents)
    return (
      <div className="pg-code">
        <pre>{access.code}</pre>
        <div>
          <p>
            Only admins can see its password. <AskAdmins />
          </p>
        </div>
      </div>
    );
  return (
    <div className="pg-code">
      <pre>{access.code}</pre>
      <div>
        {access.failed && <p role="alert">{access.failed}</p>}
        <button className="rp-place" disabled={access.asking} onClick={() => void access.reveal()}>
          {access.shown ? <EyeOff /> : <Eye />}
          {access.shown ? "Hide password" : "Show password"}
        </button>
        <CopyButton label={label} of={access.of} secret={access.whole} refused={access.fail} />
      </div>
    </div>
  );
}

function Inside() {
  const { card } = useOpenCard();
  const { db, branch } = useDb();
  const [own, choose] = useState<string>();
  const [tool, pick] = useState<Tool>("uri");
  const to = db.branches.find((b) => b.id === own) ?? branch;
  const access = useAccess(to, tool);
  return (
    <div className="pg-connect">
      <header>
        <PopoverTitle render={<h2 />}>Connect to {card.name}</PopoverTitle>
        <BranchMenu value={to} pick={(b) => choose(b.id)} />
        <PopoverClose className="rp-place" aria-label="Close">
          <X />
        </PopoverClose>
      </header>
      <Tools list={tools} tool={tool} pick={pick} />
      <Code access={access} />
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

/** Nobody has connected to it yet, so connecting is what the page is about. */
export function First() {
  const { card, usedBy } = useOpenCard();
  const { branch } = useDb();
  const [tool, pick] = useState<Tool>("uri");
  const access = useAccess(branch, tool);
  const waiting = "Waiting for the first connection";
  const linked = usedBy.length > 0;
  return (
    <section className="pg-first" aria-label="Connect">
      <h2>{linked ? waiting : `Connect to ${card.name}`}</h2>
      <p role="status">
        <i />
        {linked ? <UsedBy one="has its address" all="have its address" /> : waiting}
      </p>
      {linked && <h3>Connect something else</h3>}
      <Tools list={tools} tool={tool} pick={pick} />
      {/* The room of the longest: the box grows, and nothing above it moves. */}
      <div className="pg-longest">
        <Code access={access} />
      </div>
    </section>
  );
}
