import { Link } from "../link";
import { Panel } from "../ui";
import { useWaiting } from "./use-waiting";
import { WaitingRows } from "./waiting-list";

const SHOWN = 5;

/** What waits for your yes, at the top of the access page: the same rows the top bar's button opens. Nothing while none wait. */
export function WaitingPanel() {
  const { requests, secrets, previews, count } = useWaiting();
  if (!count) return null;
  return (
    <Panel
      title="Waiting for you"
      aside={
        <Link href="/dashboard/access/approvals" className="reach text-[12px] text-accent hover:underline">
          {count > SHOWN ? `All ${count}` : "Open approvals"}
        </Link>
      }
    >
      <div className="[&>div]:px-5 [&_li]:px-5">
        <WaitingRows requests={requests} secrets={secrets} previews={previews} most={SHOWN} />
      </div>
    </Panel>
  );
}
