import { describe, expect, it } from "vitest";
import { copiesOf, fits, goneSays, near, ours, refusedBy } from "./models";
import { configOf, idFor } from "./providers";

const said = (v: Record<string, string>) => (k: string) => v[k] ?? "";

describe("a new model", () => {
  it("puts each provider's settings where the engine reads them, and says what's missing", () => {
    expect(configOf({ provider: "amazonbedrock", does: "completion", model: "eu.anthropic.claude-x", stored: false, said: said({ region: "eu-west-1", access_key: "AK", secret_key: "SK" }) })).toEqual({
      config: { service: "amazonbedrock", service_settings: { model: "eu.anthropic.claude-x", provider: "anthropic", region: "eu-west-1", access_key: "AK", secret_key: "SK" } },
    });
    expect(configOf({ provider: "googlevertexai", does: "rerank", model: "", stored: false, said: said({ project_id: "p", location: "us", service_account_json: "{}" }) })).toEqual({ config: { service: "googlevertexai", service_settings: { project_id: "p", service_account_json: "{}" } } });
    expect(configOf({ provider: "anthropic", does: "chat_completion", model: "claude", stored: false, said: said({ api_key: "k", max_tokens: "1024" }) })).toMatchObject({ config: { task_settings: { max_tokens: 1024 } } });
    expect(configOf({ provider: "azureopenai", does: "completion", model: "", stored: false, said: said({ resource_name: "r", deployment_id: "d", api_version: "v" }) })).toHaveProperty("no");
  });
  it("sends no typed key along with one of roll secrets", () => {
    expect(configOf({ provider: "openai", does: "chat_completion", model: "m", stored: true, said: said({ api_key: "typed" }) })).toEqual({ config: { service: "openai", service_settings: { model_id: "m" } } });
  });
  it("is called like its model, and like no other", () => {
    expect(idFor("amazonbedrock", "amazon.titan-embed-text-v2:0", [])).toBe("amazon.titan-embed-text-v2-0");
    expect(idFor("azureopenai", "", ["azure-openai"])).toBe("azure-openai-2");
  });
});

describe("the models there are", () => {
  const e5 = { inference_id: ".multilingual-e5-small-elasticsearch", task_type: "text_embedding", service: "elasticsearch", service_settings: { model_id: ".multilingual-e5-small" } };
  const elser = { inference_id: ".elser-2-elasticsearch", task_type: "sparse_embedding", service: "elasticsearch", service_settings: { model_id: ".elser_model_2" } };
  const own = { inference_id: "mine", task_type: "text_embedding", service: "openai", service_settings: { dimensions: 1536 } };
  it("are those that run: people's own, then roll's", () => expect(ours([e5, elser, own]).map((e) => e.inference_id)).toEqual(["mine", e5.inference_id]));
  it("fit a field with as many dimensions", () => {
    expect([fits(e5, 384), fits(e5, 1536), fits(own, 1536), fits(own, undefined)]).toEqual([true, false, true, true]);
  });
  it("put texts in order by how near they are", () => {
    expect(near("text_embedding", { text_embedding: [{ embedding: [1, 0] }, { embedding: [0, 2] }, { embedding: [3, 0] }] }).map((n) => n.at)).toEqual([1, 0]);
    expect(near("sparse_embedding", { sparse_embedding: [{ embedding: { a: 1 } }, { embedding: { a: 2 } }, { embedding: { a: 3 } }] }).map((n) => n.at)).toEqual([1, 0]);
    expect(near("rerank", { rerank: [{ index: 1, relevance_score: 0.9 }, { index: 0, relevance_score: 0.1 }] }).map((n) => n.at)).toEqual([1, 0]);
  });
  it("say why their provider refused, without the engine's words around it", () => {
    expect(refusedBy("OpenAI", "Received an authentication error status code for request from inference entity id [m] status [401]. Error message: [Incorrect API key provided.]")).toBe("OpenAI doesn't take this key. It says: Incorrect API key provided.");
    const never = "Could not complete inference endpoint creation as validation call to service threw an exception.: ";
    expect(refusedBy("models.example.com", `${never}Connection refused (os error 111)`)).toMatch(/^models\.example\.com doesn't answer\. Look whether its address/);
    expect(refusedBy("OpenAI", "Inference endpoint [m]: request timed out")).toBe("OpenAI doesn't answer. Try again in a moment.");
    expect(refusedBy("OpenAI", "Inference endpoint [m] already exists")).toBe("Inference endpoint [m] already exists");
  });
  it("stay, with their key, on branches made since", () => {
    const branch = (name: string, parent_at: number | null, created_at: number) => ({ id: name, name, parent_at, created_at });
    expect(copiesOf([branch("before", null, 99), branch("after", null, 101), branch("later, from earlier", 50, 200)], 100_500)).toEqual(["after"]);
    expect(goneSays("mini", ["help"], ["catalog-dev", "catalog-undo-x7k2"], true)).toBe('Delete mini? Apps that ask "help" get no answer after this. Branches made since keep a copy with the key: catalog-dev, catalog-undo-x7k2.');
    expect(goneSays("mini", ["help", "shop"], [], false)).toBe('Delete mini? Apps that ask "help" or "shop" get no answer after this.');
  });
});
