import { useId, useState } from "react";
import { Check, ChevronDown, GitBranch, Plus } from "lucide-react";
import { Menu, MenuItem, MenuPopup, MenuSeparator, MenuTrigger } from "@/components/agents/ui/menu";
import { ShellDialog } from "@/components/lazy-dialogs";
import { formatBytes } from "@/lib/roll-api";
import { bucketNameError, storageApi, type Bucket } from "@/lib/storage-api";
import { usePageAddress } from "../address";
import { useOpenCard } from "../open";
import { Button } from "../states";
import { asked, heard, inOrder, keeps, setBucket, useBranches, useHere, why } from "./data";
import { useDesk } from "./desk";
import { when } from "./files/words";

/** Chooses the bucket itself or a branch of it, which is a bucket of its own. Nothing where there's only the one. */
export function BranchMenu() {
  const { main, bucket } = useHere();
  const { can } = useOpenCard();
  const { setBranching } = useDesk();
  if (!main.branches.length) return null;
  return (
    <Menu>
      <MenuTrigger className="rp-place bu-branch" aria-label={"Bucket " + bucket.name}>
        <GitBranch />
        <span>{bucket.name}</span>
        <ChevronDown />
      </MenuTrigger>
      <MenuPopup align="start">
        <Copies />
        {can.change && can.contents && (
          <>
            <MenuSeparator />
            <MenuItem onClick={() => setBranching(true)}>
              <Plus />
              New branch
            </MenuItem>
          </>
        )}
      </MenuPopup>
    </Menu>
  );
}

/** The bucket and its branches, each with what it takes and when it was made, read once the menu is open. */
function Copies() {
  const { main, bucket } = useHere();
  const { go } = usePageAddress();
  const branches = useBranches(main).value;
  return [{ name: main.name, deep: 0, of: main }, ...inOrder(main, branches)].map(({ name, deep, of: b }) => {
    return (
      <MenuItem key={name} className="bu-copy" style={deep ? { paddingLeft: 8 + Math.min(deep, 4) * 14 } : undefined} onClick={() => go({ branch: name === main.name ? null : name })}>
        <span>
          {name}
          <small>{!b ? "\u00a0" : b === main ? size(b) : `${keeps(b) ? `${size(b)} of its own` : "Nothing changed in it"}, made ${when(b.created_at)}`}</small>
        </span>
        {name === bucket.name && <Check className="ml-auto" />}
      </MenuItem>
    );
  });
}
const size = (b: Bucket) => formatBytes(keeps(b)).replace(" ", "\u00a0");

/** What a branch didn't get from its bucket, in words. Somebody else may set these there, or set them again. */
export function without(left: readonly string[], name: string) {
  const says: string[] = [];
  if (left.some((k) => ["public", "policy", "acl"].includes(k))) says.push(`${name} starts private: only an admin can open it to anyone. A file that was made public itself stays public.`);
  const reports = [left.includes("logging") && "who opens files", left.includes("inventory") && "the list of its files"].filter((s) => s !== false);
  if (reports.length) says.push(`${reports.join(" and ").replace(/^./, (c) => c.toUpperCase())} ${reports.length > 1 ? "aren't" : "isn't"} written to another bucket.`);
  if (left.includes("replication")) says.push("Its files aren't copied to another bucket.");
  return says.join(" ");
}

/** Names a branch of the open bucket, and opens it. */
export function NewBranch({ open, close, gone }: { open: boolean; close: () => void; gone: () => void }) {
  const { main, bucket } = useHere();
  const { again } = useBranches(main);
  const { go } = usePageAddress();
  const [name, type] = useState(`${bucket.name}-`);
  const [state, say] = useState<{ busy?: boolean; wrong?: string }>({});
  const [made, setMade] = useState<{ name: string; without: string }>();
  const reason = useId();
  const show = (name: string) => go({ branch: name });
  const make = async () => {
    const wrong = name === `${bucket.name}-` ? "Say what it's for" : bucketNameError(name)?.replace(/\.$/, "");
    if (wrong) return say({ wrong });
    say({ busy: true });
    try {
      const { left_out = [], ...branch } = await asked(storageApi.branch(bucket.name, name));
      heard(branch);
      setBucket(bucket.name, (b) => ({ ...b, branches: [...b.branches.filter((n) => n !== name), name] }));
      void again();
      if (left_out.length) return setMade({ name, without: without(left_out, name) }), say({});
      close();
      show(name);
    } catch (e) {
      say({ wrong: why(e) });
    }
  };
  if (made)
    return (
      <ShellDialog open={open} onClose={close} onExited={gone} title={`${made.name} is there`} footer={<Button data-main onClick={() => (close(), show(made.name))}>Open it</Button>}>
        <div className="bx-ask">
          <p>{made.without}</p>
        </div>
      </ShellDialog>
    );
  return (
    <ShellDialog
      open={open}
      onClose={close}
      onExited={gone}
      busy={state.busy}
      title={`Branch ${bucket.name}`}
      footer={
        <>
          <Button disabled={state.busy} onClick={close}>
            Cancel
          </Button>
          <Button data-main disabled={state.busy} onClick={() => void make()}>
            {state.busy ? "Making it" : "Make branch"}
          </Button>
        </>
      }
    >
      <form
        className="bx-ask bk-naming"
        onSubmit={(e) => {
          e.preventDefault();
          void make();
        }}
      >
        <p>It has every file of {bucket.name} as they are now, and stores nothing until something changes in it. What&apos;s changed in one isn&apos;t seen in the other.</p>
        <input autoFocus value={name} aria-label="The branch's name" aria-invalid={!!state.wrong} aria-describedby={state.wrong && reason} autoComplete="off" spellCheck={false} onChange={(e) => (type(e.target.value.toLowerCase()), say({}))} />
        {state.wrong && (
          <p id={reason} data-wrong role="alert">
            {state.wrong}
          </p>
        )}
      </form>
    </ShellDialog>
  );
}
