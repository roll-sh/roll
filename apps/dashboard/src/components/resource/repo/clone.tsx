import { useState, type ReactNode } from "react";
import { Check, Copy, X } from "lucide-react";
import { Popover, PopoverClose, PopoverPopup, PopoverTitle, PopoverTrigger } from "@/components/agents/ui/popover";
import { Switch } from "@/components/agents/ui/switch";
import { copySecret } from "@/lib/clipboard";
import { mcpCommand } from "@/lib/ci";
import { codeApi, type CodeInfo, type Repo } from "@/lib/code-api";
import { useCopied } from "../top-row";
import { Button } from "../states";
import { useShownOnce } from "../here";
import { whyOf } from "./words";

type Way = { name: string; code: string; says?: ReactNode; more?: ReactNode; /** It holds a token. */ secret?: boolean };
const signIn = "Not signed in on this computer yet? Run roll login first.";
const cloning = (r: Repo): Way[] => [
  { name: "roll", code: `roll clone ${r.full_name}`, says: signIn },
  { name: "git", code: `git clone ${r.clone_url}`, says: "git asks for a name and a password: any name, and a roll token as the password." },
];
const pushing = (r: Repo): Way[] => [
  { name: "Code you have", code: `git remote add origin ${r.clone_url}\nroll push`, says: signIn },
  { name: "From nothing", code: `roll clone ${r.full_name} && cd ${r.name}\necho "# ${r.name}" > README.md\nroll commit -m "First commit"\nroll push`, says: signIn },
  { name: "Without a checkout", code: `roll land -R ${r.full_name} -m "First commit" README.md`, says: "Lands the files you name in one go. This is what agents use." },
];

/** An agent works on it without a clone, through roll's MCP server. */
function useForAgents(repo: Repo, info: CodeInfo | null, manages: boolean): Way {
  const [token, setToken] = useShownOnce<string>("the new token");
  const [apart, setApart] = useState(false);
  const [state, set] = useState<{ busy?: boolean; wrong?: string }>({});
  const open = !!info && !info.auth.required;
  const make = async () => {
    set({ busy: true });
    try {
      const made = await codeApi.createToken(repo.owner, "agent");
      setToken(made.token, { name: `${repo.owner}'s token agent`, end: () => codeApi.revokeToken(repo.owner, made.id) });
      set({});
    } catch (e) {
      set({ wrong: whyOf(e) });
    }
  };
  return {
    name: "Agents",
    secret: !!token,
    code: mcpCommand(codeApi.mcpUrl() + (apart ? "?lockdown=1" : ""), open ? null : token),
    says: token ? `It has a new token of ${repo.owner}'s in it, which is only shown now. It works on everything of ${repo.owner}'s, not only on this repository.` : "For Claude Code. The agent reads, opens pull requests and lands without a clone.",
    more: (
      <>
        <label className="rr-apart">
          <Switch size="sm" checked={apart} onCheckedChange={setApart} />
          Keep what outsiders wrote away from it
        </label>
        {!open && !token && manages && (
          <>
            <Button disabled={state.busy} onClick={() => void make()}>
              {state.busy ? "Making it…" : "Make a token for it"}
            </Button>
            <p className="rr-quiet">It will work on everything of {repo.owner}&apos;s, not only on this repository.</p>
          </>
        )}
        {state.wrong && (
          <p className="rr-wrong" role="alert">
            No token was made: {state.wrong}
          </p>
        )}
      </>
    ),
  };
}

/** One way at a time, ready to copy. */
function Ways({ ways }: { ways: readonly Way[] }) {
  const [name, pick] = useState(ways[0].name);
  const [copied, copy] = useCopied();
  const [taken, take] = useState("");
  const way = ways.find((w) => w.name === name)!;
  const done = way.secret ? taken === way.code : copied;
  return (
    <>
      <div className="rr-ways">
        {ways.map((w) => (
          <button key={w.name} className="rp-place" aria-pressed={w === way} onClick={() => pick(w.name)}>
            {w.name}
          </button>
        ))}
      </div>
      <div className="rr-code">
        <pre>{way.code}</pre>
        <Button onClick={() => (way.secret ? void copySecret(way.code).then(() => take(way.code), () => {}) : copy(way.code))}>
          {done ? <Check /> : <Copy />}
          {done ? "Copied" : "Copy"}
        </Button>
      </div>
      {way.says && <p className="rr-quiet">{way.says}</p>}
      {way.more && <div className="rr-more">{way.more}</div>}
    </>
  );
}

type Props = { repo: Repo; info: CodeInfo | null; /** Makes tokens for its owner. */ manages: boolean };
export function Clone(props: Props) {
  return (
    <Popover>
      <PopoverTrigger className="rp-button" data-main="">
        Clone
      </PopoverTrigger>
      <PopoverPopup align="end" sideOffset={10} className="rr-clone">
        <Cloning {...props} />
      </PopoverPopup>
    </Popover>
  );
}
function Cloning({ repo, info, manages }: Props) {
  const agents = useForAgents(repo, info, manages);
  return (
    <div>
      <div className="rr-title">
        <PopoverTitle render={<h2 />}>Clone {repo.full_name}</PopoverTitle>
        <PopoverClose className="rp-place rp-more" aria-label="Close">
          <X />
        </PopoverClose>
      </div>
      <Ways ways={[...cloning(repo), agents]} />
    </div>
  );
}

/** A repository nothing was pushed to yet. It goes on by itself when something is. */
export function FirstPush({ repo }: { repo: Repo }) {
  return (
    <div className="rr-first">
      <h2>Push your code</h2>
      <Ways ways={pushing(repo)} />
      <p className="rr-waiting">
        <i />
        Waiting for the first push to {repo.default_branch}
      </p>
    </div>
  );
}
