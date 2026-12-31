import { useCallback, useEffect, useState } from "react";
import { Answer } from "./answer";
import { Chat } from "./chat";
import { BEFORE, type Line } from "./log";
import { Names } from "./names";
import { Once } from "./once";
import { Record } from "./record";
import { Rex } from "./rex";
import "./secrets-page.css";

const NAMES = "who-may-look";

/**
 * The secrets page: somebody asks for the .env file in a chat, and the page follows what happens to
 * it. Then who may read a value, changing it once, a bot that uses it, and the log all of that is
 * written to, which the visitor's own doings on the page end up in.
 */
export function SecretsPage() {
  const [lines, setLines] = useState<readonly Line[]>(() => BEFORE.map(([, text]) => ({ at: 0, text })));
  // The visitor's clock, not the server's.
  useEffect(() => {
    const now = Date.now();
    setLines(BEFORE.map(([ago, text]) => ({ at: now - ago * 1000, text })));
  }, []);
  const record = useCallback((text: string) => setLines((l) => [...l, { at: Date.now(), text }]), []);
  return (
    <div className="sc-page">
      <Chat next={NAMES} />
      <Names id={NAMES} record={record} />
      <Once record={record} />
      <Rex record={record} />
      <Record lines={lines} />
      <Answer />
    </div>
  );
}
