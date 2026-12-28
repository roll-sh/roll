import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import type { ComponentProps } from "react";
import { beforeEach, expect, it, vi } from "vitest";
import type { PublicCert } from "@/lib/secrets-api";
import { unfinished } from "@/lib/whose-tab";
import { OpenCard } from "../open";
import { PublicForm, PublicOpened } from "./cert-public";
import type { Project } from "./data";
import type { Room } from "./several";
import { Sources } from "./sources";

const TYPED = "-----BEGIN RSA PRIVATE KEY-----example-new";
const app = { id: "gha_1", name: "deploy", app_id: 1, installation_id: 2, api_base: "https://api.github.com", repositories: ["web"], permissions: { contents: "read" }, created_at: 1, created_by: "usr_1" };
const send = vi.hoisted(() => vi.fn());
const asked = vi.hoisted(() => ({ item: "gha_1" as string | undefined }));
vi.mock("@/lib/secrets-call", () => ({ send }));
vi.mock("./read", async (all) => ({ ...(await all<typeof import("./read")>()), read: async (path: string) => (path.endsWith("/github-apps") ? [app] : path.endsWith("/syncs") ? { syncs: [], kinds: [] } : []) }));
vi.mock("../address", async (all) => ({ ...(await all<typeof import("../address")>()), usePageAddress: () => ({ asked, go: () => {}, link: () => "" }) }));
vi.mock("./who", () => ({ useWho: () => () => "maya" }));

const envs = [{ slug: "production", name: "Production", position: 0 }];
const room = { of: { envs, mine: envs, secrets: [], folders: [], changed: () => {} } as unknown as Project, project: { id: "prj_1", name: "shop", resources: [] }, can: { manage: true, change: true } } as unknown as Room;
const type = (name: string, value: string) => fireEvent.change(screen.getByLabelText(name), { target: { value } });
/** Nowhere: in no field either. */
const nowhere = (value: string) => {
  expect(document.body.innerHTML).not.toContain(value);
  for (const f of document.querySelectorAll<HTMLInputElement>("input, textarea")) expect(f.value).not.toContain(value);
};
beforeEach(() => void send.mockReset());

it("a source's new key is sent once and gone from the page after it; one that's refused leaves the old one in place", async () => {
  render(
    <OpenCard value={{ card: { name: "secrets" }, project: room.project, can: room.can, usedBy: [], actions: [], close: () => {} } as unknown as ComponentProps<typeof OpenCard>["value"]}>
      <Sources {...room} />
    </OpenCard>,
  );
  fireEvent.click(await screen.findByText("Replace its private key"));
  expect(unfinished()).toBe(false);
  type("Its private key", TYPED);
  send.mockRejectedValueOnce(new Error("GitHub refused it"));
  fireEvent.click(screen.getByText("Try it and save"));
  expect((await screen.findByRole("alert")).textContent).toBe("It wasn't taken, the old one stays: GitHub refused it");
  expect(send).toHaveBeenCalledTimes(1);
  expect(unfinished()).toBe(true);

  send.mockResolvedValueOnce(app);
  fireEvent.click(screen.getByText("Try it and save"));
  await waitFor(() => expect(screen.queryByText("Try it and save")).toBeNull());
  expect(send).toHaveBeenCalledTimes(2);
  expect(send).toHaveBeenLastCalledWith("PATCH", "/v1/secrets/projects/prj_1/github-apps/gha_1", { private_key: TYPED });
  nowhere("example-new");
  // The page lets go of it in an effect, which can run after the text is there.
  await waitFor(() => expect(unfinished()).toBe(false));
});

const cert = { id: "pct_1", name: "web", directory_url: "https://acme-v02.api.letsencrypt.org/directory", domains: ["example.com"], dns_provider: "cloudflare", status: "issued", serial: "01", not_after: 1, renewals_asked: 0, created_at: 1, created_by: "usr_1" } as PublicCert;

it("the DNS login of a new certificate is sent once", async () => {
  send.mockResolvedValue(cert);
  const done = vi.fn();
  render(<PublicForm project="prj_1" back={() => {}} done={done} />);
  type("Domains", "example.com");
  type("API token", "example-dns");
  fireEvent.click(screen.getByText("Get it"));
  await waitFor(() => expect(done).toHaveBeenCalledWith("pct_1"));
  expect(send).toHaveBeenCalledTimes(1);
  expect(send).toHaveBeenCalledWith("POST", "/v1/secrets/projects/prj_1/public-certs", { name: "example-com", directory_url: cert.directory_url, domains: ["example.com"], dns_provider: "cloudflare", dns_credential: "example-dns" });
});

it("another DNS login takes the old one's place once and is gone from the page; one that's refused changes nothing", async () => {
  render(<PublicOpened room={room} x={cert} again={async () => {}} />);
  fireEvent.click(screen.getByText("Change it"));
  // What it has now is never shown.
  expect(screen.getByLabelText<HTMLTextAreaElement>("API token").value).toBe("");
  expect(unfinished()).toBe(false);
  type("API token", "example-dns");
  send.mockRejectedValueOnce(new Error("Cloudflare refused it"));
  fireEvent.click(screen.getByText("Save"));
  expect((await screen.findByRole("alert")).textContent).toBe("Couldn't change web: Cloudflare refused it");
  expect(unfinished()).toBe(true);

  send.mockResolvedValueOnce(cert);
  fireEvent.click(screen.getByText("Save"));
  await screen.findByText("Change it");
  expect(send).toHaveBeenCalledTimes(2);
  expect(send).toHaveBeenLastCalledWith("PATCH", "/v1/secrets/projects/prj_1/public-certs/pct_1", { dns_credential: "example-dns" });
  nowhere("example-dns");
  await waitFor(() => expect(unfinished()).toBe(false));
});
