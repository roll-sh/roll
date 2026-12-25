/** What a model does for a cluster, by the name the engine has for it. */
export const DOES: Record<string, readonly [string, string]> = {
  chat_completion: ["Answers questions", "Answer questions"],
  text_embedding: ["Searches by meaning", "Search by meaning"],
  sparse_embedding: ["Searches by meaning, word by word", "Search by meaning, word by word"],
  rerank: ["Puts results in order", "Put results in order"],
  completion: ["Writes text", "Write text"],
};

export type Asks = {
  key: string;
  name: string;
  hint?: string;
  /** Sent once and never shown again. */
  secret?: true;
  many?: true;
  optional?: true;
  number?: true;
  /** It's a setting of what it does, not of who it's from. */
  task?: true;
  example?: string;
  value?: string;
  /** Only for these. */
  only?: readonly string[];
};
export type Provider = {
  name: string;
  /** What it can do here, and the model it's done with where nobody says another. Empty where none is sure to be there. */
  does: Record<string, string>;
  /** What the setting that names the model is called. Without one its address or deployment decides. */
  model?: "model_id" | "model";
  /** What the name of one looks like, where that isn't plain. */
  named?: string;
  asks: readonly Asks[];
};

const key: Asks = { key: "api_key", name: "API key", secret: true };
/** The engine has more settings for each. The console takes them all. */
export const PROVIDERS: Record<string, Provider> = {
  openai: {
    name: "OpenAI",
    does: { chat_completion: "gpt-4o-mini", text_embedding: "text-embedding-3-small", completion: "gpt-4o-mini" },
    model: "model_id",
    asks: [
      key,
      { key: "url", name: "Address", optional: true, hint: "Of another server that speaks like OpenAI, as vLLM, Ollama or LiteLLM do. It has to be reachable from the internet.", example: "https://api.openai.com/v1/…" },
      { key: "dimensions", name: "Dimensions", optional: true, number: true, only: ["text_embedding"] },
    ],
  },
  anthropic: { name: "Anthropic", does: { chat_completion: "claude-sonnet-5-5", completion: "claude-sonnet-5-5" }, model: "model_id", asks: [key, { key: "max_tokens", name: "Longest answer, in tokens", number: true, task: true, value: "1024" }] },
  mistral: { name: "Mistral", does: { chat_completion: "mistral-small-latest", text_embedding: "mistral-embed", completion: "mistral-small-latest" }, model: "model", asks: [key] },
  googlevertexai: {
    name: "Google Vertex AI",
    does: { chat_completion: "gemini-2.5-flash", text_embedding: "text-embedding-005", rerank: "", completion: "gemini-2.5-flash" },
    model: "model_id",
    asks: [
      { key: "project_id", name: "Project" },
      { key: "location", name: "Location", optional: true, value: "us-central1", only: ["text_embedding", "completion", "chat_completion"] },
      { key: "service_account_json", name: "Service account, as JSON", secret: true, many: true },
    ],
  },
  googleaistudio: { name: "Google AI Studio", does: { text_embedding: "gemini-embedding-001", completion: "gemini-2.5-flash" }, model: "model_id", asks: [key] },
  azureopenai: {
    name: "Azure OpenAI",
    does: { chat_completion: "", text_embedding: "", completion: "" },
    asks: [
      { key: "resource_name", name: "Resource", example: "my-resource" },
      { key: "deployment_id", name: "Deployment" },
      { key: "api_version", name: "API version", value: "2024-10-21" },
      { ...key, optional: true },
      { key: "entra_id", name: "Or an Entra ID token", secret: true, optional: true },
    ],
  },
  amazonbedrock: {
    name: "Amazon Bedrock",
    does: { text_embedding: "amazon.titan-embed-text-v2:0", completion: "" },
    model: "model",
    named: "Its id as Bedrock lists it, which begins with who made it.",
    asks: [
      { key: "region", name: "Region", value: "us-east-1" },
      { key: "access_key", name: "Access key", secret: true },
      { key: "secret_key", name: "Secret key", secret: true },
    ],
  },
  cohere: { name: "Cohere", does: { text_embedding: "embed-english-v3.0", rerank: "rerank-english-v3.0", completion: "command-r" }, model: "model_id", asks: [key] },
  voyageai: { name: "Voyage AI", does: { text_embedding: "voyage-3.5", rerank: "rerank-2.5" }, model: "model_id", asks: [key] },
  jinaai: { name: "Jina AI", does: { text_embedding: "jina-embeddings-v3", rerank: "jina-reranker-v2-base-multilingual" }, model: "model_id", asks: [key] },
  deepseek: { name: "DeepSeek", does: { chat_completion: "deepseek-chat", completion: "deepseek-chat" }, model: "model_id", asks: [key, { key: "url", name: "Address", optional: true, example: "https://api.deepseek.com/chat/completions" }] },
  hugging_face: { name: "Hugging Face", does: { chat_completion: "", text_embedding: "", sparse_embedding: "", rerank: "", completion: "" }, asks: [{ key: "url", name: "Address of its endpoint", hint: "It has to be reachable from the internet." }, key] },
};

/** The settings a key of roll secrets stands for: the key, and what Azure takes instead of one. */
const KEYED = ["api_key", "entra_id"];
/** roll secrets passes on an API key and nothing else. */
export const keyed = (provider: string) => PROVIDERS[provider]!.asks.some((a) => a.key === "api_key");
export const asksOf = (provider: string, does: string, stored: boolean) => PROVIDERS[provider]!.asks.filter((a) => (!a.only || a.only.includes(does)) && !(stored && KEYED.includes(a.key)));
/** What proves who's asking, which can be changed later. */
export const secretsOf = (provider: string) => PROVIDERS[provider]?.asks.filter((a) => a.secret) ?? [];

/** Bedrock wants to be told who made a model, which its name says: `eu.anthropic.claude…`. */
const MAKERS: Record<string, string> = { amazon: "amazontitan", anthropic: "anthropic", cohere: "cohere", ai21: "ai21labs", meta: "meta", mistral: "mistral" };
export const makerOf = (model: string) => MAKERS[model.split(".").find((p) => p in MAKERS) ?? ""];

export type New = { provider: string; does: string; model: string; /** As they were typed. */ said: (key: string) => string; /** Its key comes from roll secrets. */ stored: boolean };
/** What's missing or wrong, or what the engine is sent. */
export function configOf({ provider, does, model, said, stored }: New): { no: string } | { config: Record<string, unknown> } {
  const p = PROVIDERS[provider]!;
  const settings: Record<string, unknown> = {};
  const task: Record<string, unknown> = {};
  // Google has one of its own for putting results in order.
  if (p.model && !model.trim() && !(provider === "googlevertexai" && does === "rerank")) return { no: "Say which model." };
  if (p.model && model.trim()) settings[p.model] = model.trim();
  if (provider === "amazonbedrock") {
    const maker = makerOf(model);
    if (!maker) return { no: "Give the model's id as Bedrock lists it, which begins with who made it, as amazon.titan-embed-text-v2:0." };
    settings.provider = maker;
  }
  for (const a of asksOf(provider, does, stored)) {
    const v = said(a.key).trim();
    if (!v && !a.optional) return { no: `It needs this: ${a.name}.` };
    if (v && a.number && !/^[1-9]\d*$/.test(v)) return { no: `${a.name} is a whole number.` };
    if (v) (a.task ? task : settings)[a.key] = a.number ? Number(v) : v;
  }
  if (provider === "azureopenai" && !stored && !settings.api_key && !settings.entra_id) return { no: "It needs an API key or an Entra ID token." };
  return { config: { service: provider, service_settings: settings, ...(Object.keys(task).length && { task_settings: task }) } };
}

export const ID = /^[a-z0-9]([a-z0-9._-]{0,98}[a-z0-9])?$/;
/** What it's called here where nobody says: like its model, and never like one that's there. */
export function idFor(provider: string, model: string, taken: readonly string[]) {
  const like = (model || PROVIDERS[provider]!.name).toLowerCase().replace(/[^a-z0-9.]+/g, "-").replace(/^[^a-z0-9]+|[^a-z0-9]+$/g, "").slice(0, 90).replace(/[^a-z0-9]+$/, "");
  for (let n = 1; ; n++) {
    const id = n === 1 ? like : `${like}-${n}`;
    if (!taken.includes(id)) return id;
  }
}
