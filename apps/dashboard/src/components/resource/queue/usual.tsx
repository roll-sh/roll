import { setKnown } from "@/lib/known";
import { call } from "@/lib/roll-api";
import { Pick as OneOf, Setting, TextField } from "../settings";
import { Quiet, useDo, useMay } from "../stream/parts";
import { at, useOpenHost, type Host } from "./data";
import { kinds } from "./new-queue";

/** Whether this person can change what a host is for. A server that gives hosts an id takes the change; an older one has no way to. */
export function useUsual() {
  const { host } = useOpenHost();
  const { change } = useMay();
  return !!host.id && change;
}
/** What a host is for, and what a queue in it is when its app doesn't say. */
export function Usual() {
  const { id, host, heard } = useOpenHost();
  const { wrong, run } = useDo();
  const save = (change: Partial<Pick<Host, "description" | "default_queue_type">>) =>
    void run("save", "Not saved", async () => {
      await call("PATCH", at(id), change);
      setKnown<Host>(at(id), (h) => ({ ...h, ...change }));
      void heard.again();
    });
  return (
    <>
      <Setting name="What it's for" control={<TextField name="What it's for" words placeholder="Receipts and e-mails" value={host.description} save={(description) => save({ description })} />} />
      <Setting name="New queues are" hint="Where the app that makes one doesn't say. Those that are there stay as they are." control={<OneOf label="New queues are" value={host.default_queue_type} options={kinds} onChange={(default_queue_type) => save({ default_queue_type })} />} />
      {wrong && <Quiet bad>{wrong}</Quiet>}
    </>
  );
}
