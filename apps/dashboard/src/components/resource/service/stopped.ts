import { confirmAction } from "@/components/confirm-dialog";
import { PRODUCTION } from "@/lib/apps-services";
import { showNotice } from "@/lib/notice";
import type { Env } from "./data";
import type { Rights } from "./rights";
import { envName, sentence, stamp } from "./words";

/** "Deploys are stopped until Jan 2, 09:00. Holidays." */
export const stoppedOf = ({ until, reason }: NonNullable<Env["frozen"]>) => `Deploys are stopped${until ? ` until ${stamp(until)}` : ""}.${reason ? ` ${sentence(reason).replace(/([^.!?])$/, "$1.")}` : ""}`;

/** Before a deploy: whether it goes past a stop, which an admin says each time. Undefined: it doesn't go. */
export async function pastStop(env: Pick<Env, "name" | "frozen"> | undefined, rights: Pick<Rights, "past">): Promise<boolean | undefined> {
  if (!env?.frozen) return false;
  const says = stoppedOf(env.frozen);
  if (!rights.past) return void showNotice({ text: `${says} An admin can still deploy.` });
  return (await confirmAction(`Deploy to ${envName(env.name)} anyway? ${says} The audit log keeps that you did.`, { action: "Deploy anyway" })) || undefined;
}

/** Before what Production's visitors notice: one yes, which says what that is. Anywhere else one press does it. */
export const goesOn = async (env: string, says: string, action: string) => env !== PRODUCTION || confirmAction(says, { action, danger: false });
