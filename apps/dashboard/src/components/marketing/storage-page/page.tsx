import { Days } from "./days";
import { Hero } from "./hero";
import { Over } from "./over";
import { Tools } from "./tools";
import { Tracing } from "./tracing";
import "./storage.css";

/**
 * The storage page: a desk covered in files. Each scene is one thing roll storage does with a
 * file, and you do it there with your own hands (docs/marketing.md, "The storage page").
 */
export function StorageDesk({ start, note }: { start: string; note?: string }) {
  return (
    <div className="st-page">
      <Hero start={start} note={note} />
      <Over />
      <Days />
      <Tracing />
      <Tools start={start} />
    </div>
  );
}
