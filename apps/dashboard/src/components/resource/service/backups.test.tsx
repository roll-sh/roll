import { act, fireEvent, render, screen } from "@testing-library/react";
import { beforeEach, expect, it, vi } from "vitest";
import { appsApi, type Backup, type Environment, type Service, type VolumeWork } from "@/lib/apps-api";
import { useNotice } from "@/lib/notice";
import { Backups } from "./backups";
import type { App, Env } from "./data";
import { useDisk, type Desk } from "./desk";

vi.mock("@/components/confirm-dialog", () => ({ confirmAction: async () => true }));
const NOW = Date.now();
const made = (minutes: number): Backup => ({ id: String(NOW - minutes * 60_000), at: NOW - minutes * 60_000, size: 1024 });
const [older, old] = [made(3000), made(1500)];
const restore = vi.spyOn(appsApi, "restore");
const backups = vi.spyOn(appsApi, "backups");
const again = vi.fn(async () => {});
const environments = ["production", "staging"].map((name) => ({ name, ephemeral: false }));
beforeEach(() => {
  vi.clearAllMocks();
  vi.spyOn(appsApi, "environment").mockResolvedValue({ name: "staging", state: "running" } as Environment);
});

function Page({ place = "backups" }: { place?: string }) {
  const env = { name: "production", state: "running", active: { id: "dep_1" } } as unknown as Env;
  const app = {
    id: "svc_1", name: "production", acting: null, again, show: vi.fn(),
    service: { value: { name: "shop", run: { type: "web", volume: { mount: "/data", size_gb: 1 } }, environments } as unknown as Service },
    env: { value: env }, events: { value: [] }, backups: { value: [old, older] },
    act: async (_what: string, _failed: string, run: () => Promise<unknown>) => run(),
  } as unknown as App;
  const disk = useDisk(app, "usr_1", place, vi.fn());
  const desk = { app, act: disk, workOf: disk.workOf, asked: { item: older.id }, go: vi.fn(), visit: vi.fn(), choose: vi.fn(), who: () => ({ name: "", kind: "person", me: true }), can: { in: () => ({ manage: true, contents: true }) }, rights: { deploy: true, service: true, values: true } } as unknown as Desk;
  const said = useNotice()?.text;
  return place === "backups" ? <Backups desk={desk} /> : <p>{said}</p>;
}
const press = async (name: string) => act(async () => void fireEvent.click(await screen.findByRole("button", { name })));

it("says a restore is done, with the way back, where the answer comes once it is", async () => {
  const before = made(0);
  restore.mockResolvedValueOnce(older as unknown as VolumeWork).mockResolvedValueOnce(before as unknown as VolumeWork);
  backups.mockResolvedValue([before, old, older]);
  render(<Page />);
  await press("Restore");
  expect(await screen.findByText(/Production's files are restored to/)).toBeInTheDocument();
  expect(again).toHaveBeenCalled();
  await press("Undo");
  expect(restore).toHaveBeenLastCalledWith("svc_1", "production", before.id, undefined);
  expect(await screen.findByText("Production has what it had before")).toBeInTheDocument();

  // Copied elsewhere, it's said of that one.
  restore.mockResolvedValueOnce(older as unknown as VolumeWork);
  await press("Copy");
  expect(restore).toHaveBeenLastCalledWith("svc_1", "staging", older.id, "production");
  expect(await screen.findByText(/Production's files from .* are copied to Staging/)).toBeInTheDocument();
});

it("tells whoever went elsewhere on the page meanwhile", async () => {
  let done = (_: VolumeWork) => {};
  restore.mockReturnValueOnce(new Promise((answer) => void (done = answer)));
  backups.mockResolvedValue([old, older]);
  const { rerender } = render(<Page />);
  await press("Restore");
  rerender(<Page place="overview" />);
  await act(async () => done(older as unknown as VolumeWork));
  expect(await screen.findByText("The files of Production are restored")).toBeInTheDocument();
});
