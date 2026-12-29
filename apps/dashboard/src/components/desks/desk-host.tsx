import { useLocation, useRouter } from "@tanstack/react-router";
import { useEffect } from "react";
import { useSession } from "@/lib/accounts-session";
import { useOperatorToken } from "@/lib/code-token";
import { useDeskKeys } from "@/lib/desk-keys";
import { bindRouter, deskHere, endOnTime } from "@/lib/desk-switch";
import { openDesks } from "@/lib/desks";
import { useOrgs } from "@/lib/org-scope";
import { useWorkspace } from "@/lib/workspace-store";
import { DrawAhead } from "./ahead";
import { DeskMenu } from "./desk-menu";
import { DeskStage } from "./stage";

/**
 * What the desks need on every dashboard page and between two of them (docs/desks.md): whose they
 * are, which one the open page is on, their keys, the desktop app's menu, the temporary ones' end,
 * what a swipe draws, and the desks nobody opened yet, drawn ahead for it.
 */
export function DeskHost() {
  const router = useRouter();
  const session = useSession();
  const operator = useOperatorToken();
  const orgs = useOrgs();
  const ws = useWorkspace();
  const place = useLocation({ select: (l) => l.pathname + (l.searchStr ?? "") });
  const key = useLocation({ select: (l) => (l.state as { __TSR_key?: string }).__TSR_key });
  const account = session.status === "signed_in" ? session.user.id : session.status !== "loading" && operator ? "operator" : null;
  useEffect(() => bindRouter(router), [router]);
  useEffect(() => {
    if (account) openDesks(account);
  }, [account]);
  useEffect(() => {
    if (/^\/dashboard(\/|$|\?)/.test(place)) deskHere(place, key);
  }, [place, key, account, orgs.status, ws.status]);
  useEffect(() => {
    if (!account) return;
    endOnTime();
    const every = setInterval(endOnTime, 30_000);
    const back = () => document.visibilityState === "visible" && endOnTime();
    document.addEventListener("visibilitychange", back);
    return () => {
      clearInterval(every);
      document.removeEventListener("visibilitychange", back);
    };
  }, [account]);
  useDeskKeys();
  return (
    <>
      <DeskStage />
      {account && <DrawAhead />}
      <DeskMenu />
    </>
  );
}
