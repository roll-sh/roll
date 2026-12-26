import { useCallback, useLayoutEffect, useState, type ReactNode } from "react";
import { Check, ChevronDown, KeyRound, Plus, X } from "lucide-react";
import { Menu, MenuItem, MenuPopup, MenuTrigger } from "@/components/agents/ui/menu";
import { Popover, PopoverClose, PopoverPopup, PopoverTitle, PopoverTrigger } from "@/components/agents/ui/popover";
import { notOpen } from "@/lib/not-open";
import type { Bucket } from "@/lib/storage-api";
import { usePageAddress } from "../address";
import { useOpenCard } from "../open";
import { AskAdmins, OnlyRoll } from "../people";
import { CopyButton } from "../copy";
import { useHere as useLeft, useStill } from "../here";
import { Button } from "../states";
import { Apps } from "./apps";
import { BranchMenu } from "./branches";
import { CopyIt } from "./copy";
import { openness, useHere } from "./data";
import { useDesk } from "./desk";
import { mayOf, NewKey, useKeys } from "./keys";

type Key = { id: string; secret: string };
/** How each tool wants it. */
const TOOLS = {
  env: [".env", (b, k) => `AWS_ENDPOINT_URL="${b.endpoint}"\nAWS_REGION="${b.region}"\nAWS_ACCESS_KEY_ID="${k.id}"\nAWS_SECRET_ACCESS_KEY="${k.secret}"\nBUCKET="${b.name}"`],
  node: [
    "Node.js",
    (b, k) =>
      `import { S3Client, PutObjectCommand } from "@aws-sdk/client-s3";\n\nconst s3 = new S3Client({\n  endpoint: "${b.endpoint}",\n  region: "${b.region}",\n  forcePathStyle: true,\n  credentials: {\n    accessKeyId: "${k.id}",\n    secretAccessKey: "${k.secret}",\n  },\n});\n\nawait s3.send(new PutObjectCommand({\n  Bucket: "${b.name}",\n  Key: "hello.txt",\n  Body: "hello",\n}));`,
  ],
  python: [
    "Python",
    (b, k) =>
      `import boto3\n\ns3 = boto3.client(\n    "s3",\n    endpoint_url="${b.endpoint}",\n    region_name="${b.region}",\n    aws_access_key_id="${k.id}",\n    aws_secret_access_key="${k.secret}",\n)\n\ns3.put_object(Bucket="${b.name}", Key="hello.txt", Body=b"hello")`,
  ],
  cli: [
    "AWS CLI",
    (b, k) =>
      `export AWS_ENDPOINT_URL=${b.endpoint}\nexport AWS_REGION=${b.region}\nexport AWS_ACCESS_KEY_ID=${k.id}\nexport AWS_SECRET_ACCESS_KEY=${k.secret}\n\naws s3 cp photo.jpg s3://${b.name}/\naws s3 ls s3://${b.name}/`,
  ],
  rclone: [
    "rclone",
    (b, k) => `# ~/.config/rclone/rclone.conf\n[${b.name}]\ntype = s3\nprovider = Other\nendpoint = ${b.endpoint}\nregion = ${b.region}\naccess_key_id = ${k.id}\nsecret_access_key = ${k.secret}\nforce_path_style = true\n\n# rclone copy ./photos ${b.name}:${b.name}/photos`,
  ],
} satisfies Record<string, readonly [string, (b: Bucket, k: Key) => string]>;
type Tool = keyof typeof TOOLS;

const nothing = () => {};
/** Around the ways in: a new key's secret stays while this is open, also when choosing an app takes their place. `here` is whether it still is, for the bucket a key was asked for. */
function Around({ children }: { children: (here: (bucket: string) => boolean) => ReactNode }) {
  const { bucket } = useHere();
  const { watch } = useDesk();
  const open = useLeft(nothing);
  const still = useStill(bucket.name);
  useLayoutEffect(watch, [watch]);
  return children(useCallback((asked) => open() && still(asked), [open, still]));
}

/** A key, and what to paste. */
export function Ways({ first, here }: { first?: boolean; here: (bucket: string) => boolean }) {
  const { bucket: b } = useHere();
  const { can } = useOpenCard();
  const { go } = usePageAddress();
  const desk = useDesk();
  const heard = useKeys(b.name);
  const [tool, set] = useState<Tool>("env");
  const [making, make] = useState(false);
  const keys = heard.value?.keys ?? [];
  const key = keys.find((k) => k.id === desk.picked) ?? keys[0];
  const secret = key && desk.made[key.id]?.secret_access_key;
  const code = TOOLS[tool][1](b, { id: key?.id ?? "<key id>", secret: secret ?? "<its secret>" });
  const address = (b.public_url ?? b.url).replace(/\/$/, "") + "/";
  return (
    <>
      {notOpen(heard.error) ? (
        <p className="bk-say">It takes a key. <OnlyRoll>can make one</OnlyRoll></p>
      ) : can.contents ? (
        making || (heard.value && !key) ? (
          <NewKey key={b.name} here={() => here(b.name)} first={first} close={key && (() => make(false))} />
        ) : (
          key && (
            <div className="bk-key">
              <Menu>
                <MenuTrigger className="rp-button" aria-label={`Key ${key.name}`}>
                  <KeyRound />
                  <b>{key.name}</b>
                  <span>{mayOf(key)}</span>
                  <ChevronDown />
                </MenuTrigger>
                <MenuPopup align="start" className="min-w-64">
                  {keys.map((k) => (
                    <MenuItem key={k.id} onClick={() => desk.pick(k.id)}>
                      <span className="truncate">{k.name}</span>
                      <small className="text-muted">{mayOf(k)}</small>
                      {k === key && <Check className="ml-auto" />}
                    </MenuItem>
                  ))}
                </MenuPopup>
              </Menu>
              <button type="button" className="rp-place" onClick={() => make(true)}>
                <Plus />
                New key
              </button>
            </div>
          )
        )
      ) : (
        <p className="bk-say">
          It takes a key, and making one takes the right to open private files. <AskAdmins />
        </p>
      )}
      {heard.error && !heard.value && !notOpen(heard.error) && (
        <p className="bk-say">
          Couldn&apos;t read its keys.{" "}
          <button type="button" className="bx-inline" onClick={() => void heard.again()}>
            Try again
          </button>
        </p>
      )}
      <div className="bk-tools" role="group" aria-label="Tool">
        {(Object.keys(TOOLS) as Tool[]).map((t) => (
          <button key={t} type="button" className="rp-place" aria-pressed={t === tool} onClick={() => set(t)}>
            {TOOLS[t][0]}
          </button>
        ))}
      </div>
      <div className="bk-code" data-first={first}>
        <pre>{code}</pre>
        <div>
          <small data-now={!!secret || undefined}>{secret ? "Copy it now. The secret isn't shown again." : key ? "A key's secret is only shown when it's made." : can.contents && heard.value ? "Make a key and it's filled in here." : ""}</small>
          {secret ? <CopyButton key={key.id + tool} secret={() => Promise.resolve(code)} /> : <CopyIt text={code}>Copy</CopyIt>}
        </div>
      </div>
      {openness(b) !== "private" && (
        <div className="bk-served">
          <span>Public files are at</span>
          <code title={address}>{address.replace(/^https?:\/\//, "")}</code>
          <CopyIt text={address} what="the public address" />
        </div>
      )}
      {!first && (
        <button type="button" className="rp-place bk-all" onClick={() => (desk.set(false), go({ place: "settings", item: "keys" }))}>
          All keys and addresses
        </button>
      )}
    </>
  );
}

export function Connect() {
  const { bucket } = useHere();
  const { open, set } = useDesk();
  return (
    <Popover open={open} onOpenChange={set}>
      <PopoverTrigger className="rp-button" data-main="">
        Connect
      </PopoverTrigger>
      <PopoverPopup align="end" sideOffset={10}>
        <div className="bk-connect">
          <header>
            <PopoverTitle render={<h2 />}>Connect to {bucket.name}</PopoverTitle>
            <BranchMenu />
            <PopoverClose className="rp-place" aria-label="Close">
              <X />
            </PopoverClose>
          </header>
          <Around>
            {(here) => (
              <Apps>
                <Ways here={here} />
              </Apps>
            )}
          </Around>
        </div>
      </PopoverPopup>
    </Popover>
  );
}

/** Nothing is in it yet, so filling it is what the page is about. */
export function First() {
  const { bucket } = useHere();
  const { can } = useOpenCard();
  const { go } = usePageAddress();
  return (
    <section className="bk-first" aria-label="Connect">
      <h2>{bucket.name} is empty</h2>
      <p>
        {can.change ? "Add files, or let an app write to it." : "Files that are put in it show up here."}
        {can.change && (
          <Button data-main onClick={() => go({ place: "files" })}>
            Add files
          </Button>
        )}
      </p>
      <Around>
        {(here) => (
          <Apps>
            <Ways first here={here} />
          </Apps>
        )}
      </Around>
    </section>
  );
}
