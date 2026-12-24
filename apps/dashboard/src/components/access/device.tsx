import { MonitorSmartphone } from "lucide-react";
import { useEffect, useState } from "react";
import { accessApi } from "@/lib/access-api";
import { takeReturn } from "@/lib/return-to";
import { ago } from "@/lib/time";
import { AllowForm } from "./allow-form";
import { askingOf, NotRolls } from "./consent";
import { cardButton, cardPrimary, ConsentPage, Head, LoadState, Problem } from "./consent-frame";
import { useSignedInLoad } from "./consent-load";

/**
 * `/oauth/device`: a device signing in to roll (RFC 8628, as `roll login --no-browser` does over
 * SSH). The person enters the code the device shows, sees what asks and from where, and chooses
 * what it may do, on the same form as the consent screen. Its code arrives in the link the device
 * printed (`?code=`), or is typed here.
 */
export function Device({ search }: { search: Record<string, unknown> }) {
  // Back here: the address kept while signing in is used up.
  useEffect(() => void takeReturn(), []);
  const [code, setCode] = useState(typeof search.code === "string" ? search.code : "");
  const [entered, setEntered] = useState(Boolean(code));
  return (
    <ConsentPage>
      {entered ? (
        <Ask code={code} again={() => setEntered(false)} />
      ) : (
        <form
          onSubmit={(e) => {
            e.preventDefault();
            if (code.trim()) setEntered(true);
          }}
        >
          <Head title="Sign a device in" sub="Enter the code your device shows." step={code ? "typing" : "start"} />
          <input
            autoFocus
            aria-label="The code your device shows"
            value={code}
            onChange={(e) => setCode(e.target.value)}
            placeholder="BCDF-GHJK"
            maxLength={12}
            autoCapitalize="characters"
            autoComplete="off"
            spellCheck={false}
            className="h-12 w-full rounded-lg border border-line-2 bg-bg px-3 text-center font-mono text-[20px] tracking-[0.18em] uppercase outline-none transition-colors placeholder:text-subtle focus:border-accent/60"
          />
          <button type="submit" className={`${cardPrimary} mt-2.5 w-full`} disabled={!code.trim()}>
            Continue
          </button>
        </form>
      )}
    </ConsentPage>
  );
}

function Ask({ code, again }: { code: string; again: () => void }) {
  const loaded = useSignedInLoad(() => accessApi.device(code), [code]);
  const [done, setDone] = useState<null | "allowed" | "waits" | "denied">(null);
  if (done) return <Done how={done} />;
  if (loaded.state === "error") {
    return (
      <Problem title="That code didn't work" text={loaded.error.replace(/[.:]?\s*$/, ".")} next="">
        <button onClick={again} className={`${cardButton} w-full`}>
          Enter another code
        </button>
      </Problem>
    );
  }
  if (loaded.state !== "ready") return <LoadState loaded={loaded} what="sign this device in" />;
  const { me, value: request } = loaded;
  const catalog = request.client.first_party ? loaded.cli : loaded.catalog;
  if (request.not_allowed) return <Problem title={`${request.client.name} can't sign in`} text={`${request.not_allowed}.`} next="" />;
  const asked = ago(request.created_at / 1000, Date.now() / 1000);
  const client = { ...request.client, uri: request.client.uri ?? undefined, redirect_uris: [], created_at: 0, last_used_at: null };
  return (
    <AllowForm
      me={me}
      catalog={catalog}
      clientName={request.client.name}
      scope={request.scope}
      onAllow={async (a) => {
        const { pending } = await accessApi.allowDevice(request.user_code, a);
        setDone(pending ? "waits" : "allowed");
      }}
      onDeny={async () => {
        await accessApi.denyDevice(request.user_code);
        setDone("denied");
      }}
      head={{ title: `Sign ${request.client.name} in to roll`, sub: "Check that your device shows this code.", asking: askingOf(client) }}
      intro={
        <div className="mb-4">
          <p className="rounded-lg border border-line-2 bg-bg py-2.5 text-center font-mono text-[20px] tracking-[0.18em]">{request.user_code}</p>
          <p className="mt-2 flex items-center justify-center gap-1.5 text-[12px] text-subtle">
            <MonitorSmartphone className="size-3.5" /> asked {asked}
            {request.network ? ` from ${request.network}` : ""}
          </p>
          {request.network && !request.same_network && (
            <p className="mt-2 text-[12.5px] leading-relaxed text-danger">
              That&apos;s another network than the one you&apos;re on. It&apos;s expected for a server you reach over SSH; if you didn&apos;t start it there, deny it.
            </p>
          )}
        </div>
      }
      notice={
        <>
          {!request.client.first_party && <NotRolls client={client} />}
          <p>roll never sends you a code to enter. If someone gave you this one, they&apos;re trying to get into your account.</p>
        </>
      }
    />
  );
}

function Done({ how }: { how: "allowed" | "waits" | "denied" }) {
  const [title, text] = {
    allowed: ["The device is signed in", "Go back to it: it carries on by itself. Revoke it any time in MCP & access."],
    waits: ["The device is signed in, and waits for an admin", "It works once an admin approves it (they're mailed)."],
    denied: ["Refused", "The device isn't signed in. You can close this page."],
  }[how];
  return (
    <div>
      <Head title={title} sub={how === "denied" ? "Nothing was connected." : "You can close this page."} step={how === "denied" ? "start" : "done"} />
      <p className="text-[13px] leading-relaxed text-muted">{text}</p>
    </div>
  );
}
