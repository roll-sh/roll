import type { ReactNode } from "react";
import { secretsIssuer, type Sync } from "@/lib/secrets-api";
import { useKnown } from "@/lib/known";
import type { PageProps } from "../page";
import { CopyText, Fact, Fold } from "../values";
import { Code } from "./connect";
import { googleProvider } from "./connections";
import { cloudOf } from "./syncs";
import { word } from "./ways";

export const useIssuer = () => useKnown<string>("/v1/secrets/oidc#issuer", { read: async () => (await secretsIssuer()).issuer }).value;
const text = (v: unknown) => (typeof v === "string" ? v : "");

/** What to run in the cloud so that it trusts this one sync, by its name. */
function trusting(s: Sync, issuer: string) {
  const t = s.target;
  if (s.kind.startsWith("azure"))
    return `az ad app federated-credential create --id ${word(text(t.client_id))} --parameters '${JSON.stringify({ name: `roll-${s.id.replace("_", "-")}`, issuer, subject: s.subject, audiences: ["api://AzureADTokenExchange"] }, null, 2)}'`;
  if (!s.kind.startsWith("google")) return undefined;
  const pool = text(t.workload_identity_provider).replace(/^\/\/iam\.googleapis\.com\//, "").replace(/\/providers\/.*$/, "");
  const account = text(t.service_account_email);
  return [`gcloud iam service-accounts add-iam-policy-binding ${word(account)}`, `  --project=${word(account.split("@")[1]?.split(".")[0] ?? text(t.project))}`, "  --role=roles/iam.workloadIdentityUser", `  --member=${word(`principal://iam.googleapis.com/${pool}/subject/${s.subject}`)}`].join(" \\\n");
}

export function Trusts({ s, open }: { s: Sync; open: boolean; project: PageProps["project"] }) {
  const issuer = useIssuer();
  const run = issuer && trusting(s, issuer);
  const inside: ReactNode = (
    <>
      {run && <Code>{run}</Code>}
      <div className="sk-facts">
        <Fact name="It's called">
          <span className="sk-its-id">
            <code title={s.subject}>{s.subject}</code>
            <CopyText text={s.subject!} label="Copy what it's called" />
          </span>
        </Fact>
      </div>
    </>
  );
  const cloud = cloudOf(s.kind);
  return open ? (
    <section className="sk-trusts">
      <h3>{run ? `${cloud} has to trust it once. Run this there` : `${cloud} has to trust it once, by this name`}</h3>
      {inside}
    </section>
  ) : (
    <Fold title={`How ${cloud} trusts it`}>{inside}</Fold>
  );
}

/** What a cloud needs once before any sync can sign in to it without a key. */
export function Once({ kind, project }: { kind: string; project: PageProps["project"] }) {
  const issuer = useIssuer();
  if (!issuer || !kind.startsWith("google")) return null;
  return (
    <Fold title="Make the identity provider, once for this project">
      <Code>{googleProvider({ issuer, project: project.id })}</Code>
    </Fold>
  );
}
