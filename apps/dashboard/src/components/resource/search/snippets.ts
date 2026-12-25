import { envPrefix, type NewSearchKey, type SearchCluster } from "@/lib/search-api";

export const TOOLS = ["node", "python", "go", "ruby", "curl", "env"] as const;
export type Tool = (typeof TOOLS)[number];
export const TOOL_NAME: Record<Tool, string> = { node: "Node.js", python: "Python", go: "Go", ruby: "Ruby", curl: "curl", env: ".env" };

/** What a client signs in with: a key, or for OpenSearch, which has none, a user of its own. */
export type Access = { key: string; user?: undefined } | { user: string; password: string };
export const accessOf = (k: NewSearchKey): Access => (k.api_key ? { key: k.api_key } : { user: k.username ?? "", password: k.password ?? "" });

/** A first search in the client people use for it. */
export function snippet(tool: Tool, c: SearchCluster, a: Access): string {
  const env = envPrefix(c.flavor);
  if (tool === "env") return [`${env}_URL=${c.url}`, ...(a.user === undefined ? [`${env}_API_KEY=${a.key}`] : [`${env}_USERNAME=${a.user}`, `${env}_PASSWORD="${a.password}"`])].join("\n");
  if (tool === "curl") return `curl "${c.url}/products/_search?q=shoes" \\\n  ${a.user === undefined ? `-H "Authorization: ApiKey ${a.key}"` : `-u '${a.user}:${a.password}'`}`;
  if (a.user === undefined)
    return {
      node: `// npm i @elastic/elasticsearch
import { Client } from "@elastic/elasticsearch";

const search = new Client({
  node: "${c.url}",
  auth: { apiKey: "${a.key}" },
});
const { hits } = await search.search({ index: "products", query: { match: { title: "shoes" } } });`,
      python: `# pip install elasticsearch
from elasticsearch import Elasticsearch

search = Elasticsearch("${c.url}", api_key="${a.key}")
found = search.search(index="products", query={"match": {"title": "shoes"}})`,
      go: `// go get github.com/elastic/go-elasticsearch/v9
search, err := elasticsearch.NewClient(elasticsearch.Config{
  Addresses: []string{"${c.url}"},
  APIKey:    "${a.key}",
})`,
      ruby: `# gem install elasticsearch
require "elasticsearch"

search = Elasticsearch::Client.new(url: "${c.url}", api_key: "${a.key}")
found = search.search(index: "products", q: "title:shoes")`,
    }[tool];
  return {
    node: `// npm i @opensearch-project/opensearch
import { Client } from "@opensearch-project/opensearch";

const search = new Client({
  node: "${c.url}",
  auth: { username: "${a.user}", password: "${a.password}" },
});
const { body } = await search.search({ index: "products", body: { query: { match: { title: "shoes" } } } });`,
    python: `# pip install opensearch-py
from opensearchpy import OpenSearch

search = OpenSearch(hosts=["${c.url}"], http_auth=("${a.user}", "${a.password}"))
found = search.search(index="products", body={"query": {"match": {"title": "shoes"}}})`,
    go: `// go get github.com/opensearch-project/opensearch-go/v4
search, err := opensearchapi.NewClient(opensearchapi.Config{
  Client: opensearch.Config{
    Addresses: []string{"${c.url}"},
    Username:  "${a.user}",
    Password:  "${a.password}",
  },
})`,
    ruby: `# gem install opensearch-ruby
require "opensearch"

search = OpenSearch::Client.new(url: "${c.url}", user: "${a.user}", password: "${a.password}")
found = search.search(index: "products", q: "title:shoes")`,
  }[tool];
}
