import { useState } from "react";
import { confirmAction } from "@/components/confirm-dialog";
import { authorizeHref, browser, gatewayApi, needsAcknowledgement, NO_CURATION, offeredKeys, reviewBody, reviewRows, rowKey, withoutLanding, type Curation, type ItemKind, type ReviewRow, type Upstream } from "@/lib/mcp-gateway-api";
import type { Heard } from "@/lib/known";
import { showNotice } from "@/lib/notice";
import { ApiError } from "@/lib/roll-api";
import { usePageAddress } from "../address";
import { listed } from "../repo/words";
import { heardDetail, setDetail, setServer, type Detail, type Server } from "./data";
import { whyOf } from "./words";

/** How the address names a tool, a prompt or a resource. */
export const askedFor = (r: Pick<ReviewRow, "kind" | "name">) => (r.kind === "tool" ? r.name : rowKey(r));
export const pickedOf = (rows: readonly ReviewRow[], asked: string | undefined) => (asked ? (rows.find((r) => askedFor(r) === asked) ?? null) : undefined);

const turned = (r: ReviewRow, on: boolean) => `Agents can${on ? "" : "'t"} use ${r.name}${on ? "" : " any more"}`;

type All = { server: Heard<Upstream | null>; detail: Heard<Detail>; rows: readonly ReviewRow[] };
type Actions = Pick<Server, "wrong" | "busy" | "open" | "set" | "allow" | "forget" | "curate"> & {
  /** Allows exactly these, beside what's allowed already. */
  review: (key: string, more: readonly ReviewRow[], read?: boolean, without?: ReviewRow) => Promise<boolean>;
};
/** What an admin decides about its tools. Each shows at once, and says so where it wasn't kept. */
export function useActions(ref: string, name: string, { server, detail, rows }: All): Actions {
  const { go } = usePageAddress();
  const [wrong, say] = useState<Readonly<Record<string, string>>>({});
  const [busy, work] = useState<string | null>(null);
  const failed = (key: string, text?: string) => say(({ [key]: _, ...rest }) => (text ? { ...rest, [key]: text } : rest));

  const open = (r: ReviewRow) => go({ tool: askedFor(r) });
  const show = (r: ReviewRow, curation: Curation) => {
    const list = `${r.kind}s` as "tools" | "prompts" | "resources";
    setDetail(ref, (d) => ({ ...d, [list]: d[list]?.map((t) => (t.name === r.name ? { ...t, curation, ...(r.kind === "tool" && { action: curation.action ?? r.pinnedAction ?? r.action }) } : t)) }));
    setServer(ref, (u) => (curation.hidden ? { ...u, [list]: u[list]?.filter((t) => t.name !== r.name) } : u));
  };
  const curate = async (r: ReviewRow, change: Partial<Curation>, undone = false) => {
    const was = r.curation ?? NO_CURATION;
    const now = { ...was, ...change };
    failed(rowKey(r));
    show(r, now);
    try {
      const kept = r.kind === "tool" ? await gatewayApi.curate(ref, r.name, change) : await gatewayApi.curateItem(ref, r.kind as ItemKind, r.name, change);
      // Its name in an agent's list can be another now.
      const list = `${r.kind}s` as "tools" | "prompts" | "resources";
      setDetail(ref, (d) => ({ ...d, [list]: d[list]?.map((t) => (t.name === r.name ? { ...t, listed_as: kept.listed_as } : t)) }));
      void server.again();
      const back = Object.fromEntries(Object.keys(change).map((k) => [k, was[k as keyof Curation]])) as Partial<Curation>;
      const says = change.hidden === undefined ? `Agents see ${r.name} differently now` : turned(r, !change.hidden);
      showNotice(undone ? { text: change.hidden === undefined ? "Undone" : says } : { text: says, action: { label: "Undo", run: () => void curate({ ...r, curation: now }, back, true) } });
      return true;
    } catch (e) {
      show(r, was);
      failed(rowKey(r), whyOf(e));
      return false;
    }
  };

  const review: Actions["review"] = async (key, more, read, without) => {
    if (!(await deletes(more))) return false;
    failed(key);
    work(key);
    try {
      // A review keeps exactly what it names, so what somebody else allowed meanwhile has to be in it. These go as they were read.
      const fresh = await gatewayApi.upstream(ref);
      const these = new Map(more.map((r) => [rowKey(r), r]));
      const now = (fresh.reachable ? reviewRows(fresh) : rows).map((r) => these.get(rowKey(r)) ?? r);
      now.push(...more.filter((r) => !now.includes(r)));
      const picked = new Set([...offeredKeys(now), ...these.keys()]);
      if (without) picked.delete(rowKey(without));
      const rest = now.filter((r) => !picked.has(rowKey(r)) && !(without && rowKey(r) === rowKey(without)));
      const undecided = rest.filter((r) => r.state === "changed");
      const unseen = rest.filter((r) => r.state === "offered");
      if (undecided.length || unseen.length) {
        const does = without ? `Take ${without.name} off` : `Allow ${listed(more.map((r) => r.name))}`;
        const [it, stays] = undecided.length > 1 ? ["them", "They stay"] : ["it", "It stays"];
        const goes = unseen.length && `${listed(unseen.map((r) => r.name))} ${unseen.length > 1 ? "go" : "goes"} off with this and can't be allowed again: ${unseen.length > 1 ? "their definitions hold" : "its definition holds"} characters nobody can see.`;
        const yes = await confirmAction(
          [undecided.length ? `${does} before you've decided about ${listed(undecided.map((r) => r.name))}? ${stays} off until you allow ${it} too, and what was set for ${it} here is forgotten.` : `${does}?`, goes].filter(Boolean).join(" "),
          { action: without ? "Take it off" : "Allow it", keep: "Go back", danger: false },
        );
        if (!yes) return false;
      }
      heardDetail(ref, await gatewayApi.review(ref, reviewBody(now, picked, new Set(read ? more.filter(needsAcknowledgement).map(rowKey) : []))));
      await server.again();
      return true;
    } catch (e) {
      if (e instanceof ApiError && e.status === 409) {
        await detail.again();
        failed(key, `${name} changed it while you were reading. This is how it is now.`);
      } else failed(key, whyOf(e));
      return false;
    } finally {
      work(null);
    }
  };

  // Every agent that may delete can at once, so it's asked for by name.
  const deletes = async (more: readonly ReviewRow[]) => {
    const its = more.filter((r) => r.action === "delete");
    if (!its.length) return true;
    return confirmAction(`Let agents delete with ${listed(its.map((r) => r.name))}? Every admin's agents can then use ${its.length > 1 ? "them" : "it"} without asking anybody. What they delete at ${name} may be gone for good.`, { action: "Allow it", danger: true });
  };

  return {
    wrong,
    busy,
    open,
    curate,
    review,
    // What nobody has read yet is opened first.
    set: async (r, on) => {
      if (on && (r.state === "new" || r.state === "changed")) open(r);
      else if (!on || (await deletes([r]))) void curate(r, { hidden: !on });
    },
    allow: async (r, read) => {
      if (!(await review(rowKey(r), [r], read))) return;
      if (r.curation?.hidden) return void curate(r, { hidden: false });
      const undo = () => void curate(r, { hidden: true }, true);
      showNotice({ text: turned(r, true), action: { label: "Undo", run: undo } });
    },
    forget: async (r) => {
      if (await review(rowKey(r), [], false, r)) go({ tool: null }, true);
    },
  };
}

/** One's own sign-in at the outside server: the browser goes there and comes back to this page. */
export function useSignIn(ref: string): Server["signIn"] {
  const [state, set] = useState<{ busy: boolean; wrong?: string }>({ busy: false });
  const run = async () => {
    set({ busy: true });
    try {
      const { authorize_url } = await gatewayApi.connect(ref, location.pathname + withoutLanding(location.search));
      const to = authorizeHref(authorize_url);
      if (!to) throw new Error("It answered with an address roll won't open");
      browser.leave(to);
    } catch (e) {
      set({ busy: false, wrong: whyOf(e) });
    }
  };
  return { ...state, run: () => void run(), clear: () => set({ busy: false }) };
}
