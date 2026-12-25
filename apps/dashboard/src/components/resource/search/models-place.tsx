import { useCallback, useEffect, useState } from "react";
import { ChevronRight, KeyRound, Plus } from "lucide-react";
import { searchApi, type InferenceSecrets } from "@/lib/search-api";
import { Button, Say } from "../states";
import { useSearch, why } from "./data";
import { calledModel, E5, itsModel, readModels, rolls, sentTo, type Endpoint } from "./models";
import { NewModel } from "./models-new";
import { OneModel } from "./models-one";
import { DOES } from "./providers";
import "../nosql/tables.css";
import "./ask.css";
import "./models.css";

/** The models a cluster may use, and where their keys come from. */
export default function Models() {
  const { cluster: c } = useSearch();
  const [all, set] = useState<Endpoint[]>();
  const [keys, follow] = useState<InferenceSecrets>();
  const [wrong, say] = useState("");
  const [open, show] = useState<string>();
  const [adding, add] = useState(false);
  const read = useCallback(async () => {
    // roll secrets may have nothing to say here, as without a project. The models are there all the same.
    const [models, secrets] = await Promise.all([readModels(c.id), searchApi.inferenceSecrets(c.id).catch(() => undefined)]);
    set(models);
    follow(secrets);
  }, [c.id]);
  const again = useCallback(() => {
    say("");
    read().catch((e) => say(why(e)));
  }, [read]);
  useEffect(again, [again]);

  if (!all) return wrong ? <Say title="Couldn't read the models" action={<Button onClick={again}>Try again</Button>}>{wrong}</Say> : null;
  const follows = (e: Endpoint) => keys?.bindings.find((b) => b.endpoint === e.inference_id);
  const one = all.find((e) => e.inference_id === open);
  const visit = (id: string) => (add(false), show(id));
  return (
    <div className="ns-rowsof">
      <div className="se-models">
        <div>
          <header>
            <p>With a model an index can be searched by what texts mean, and answer questions. roll runs one for meaning itself, and others are asked at their provider with your key.</p>
            <Button data-main={!adding || undefined} aria-expanded={adding} onClick={() => (show(undefined), add(true))}>
              <Plus />
              Add a model
            </Button>
          </header>
          <ul>
            {all.map((e) => {
              const key = follows(e);
              return (
                <li key={e.inference_id}>
                  <button aria-expanded={open === e.inference_id} onClick={() => visit(e.inference_id)}>
                    <span>
                      <strong>{e.inference_id === E5.id ? "roll's own" : calledModel(e.inference_id)}</strong>
                      <small>{[rolls(e) ? "" : sentTo(e), itsModel(e)].filter(Boolean).join(", ")}</small>
                    </span>
                    <span>{DOES[e.task_type]?.[0] ?? e.task_type}</span>
                    <span data-bad={key?.status === "error" || undefined}>
                      {key && <KeyRound />}
                      {rolls(e) ? "No key needed" : key?.status === "error" ? "Its key didn't get here" : key ? key.key : ""}
                    </span>
                    <ChevronRight />
                  </button>
                </li>
              );
            })}
          </ul>
        </div>
      </div>
      {adding ? (
        <NewModel
          taken={all.map((e) => e.inference_id)}
          keys={keys}
          close={() => add(false)}
          made={async (id) => {
            await read();
            visit(id);
          }}
        />
      ) : (
        one && <OneModel key={one.inference_id} model={one} follows={follows(one)} read={read} close={() => show(undefined)} />
      )}
    </div>
  );
}
