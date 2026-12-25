import { useState } from "react";
import { fireEvent, render, screen } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import type { Desk } from "./desk";
import { FolderIn } from "./folder";
import { going, type Folder } from "./folder-files";

vi.mock("../people", () => ({ AskAdmins: () => null }));

const file = (path: string, text = "x") => Object.defineProperty(new File([text], path.split("/").at(-1)!), "webkitRelativePath", { value: path });

it("says what of a folder goes, and sends nothing before that's confirmed", async () => {
  const send = vi.fn();
  const handEnv = vi.fn();
  function Page() {
    const [folder, set] = useState<Desk["folder"]>();
    const desk = {
      app: { name: "production", env: { value: { approvals: 0 } }, service: { value: { build: { builder: "auto" } } } },
      rights: { past: false, deploy: true },
      folder,
      takeFolder: (next?: Promise<Folder>) => (next ? void next.then(set) : set(undefined)),
      alsoSend: (path: string) => set((f) => ({ ...(f as Folder), also: [path] })),
      act: { folder: send.mockResolvedValue(undefined) },
      handEnv,
      visit: () => {},
    } as unknown as Desk;
    return <FolderIn desk={desk} wide />;
  }
  render(<Page />);
  const files = [file("shop/src/index.js"), file("shop/package.json"), file("shop/.gitignore", "dist"), file("shop/dist/a.js"), file("shop/.env", "KEY=secret"), file("shop/node_modules/a/index.js"), file("shop/server.key"), file("shop/dev.db")];
  fireEvent.change(screen.getByLabelText("The app's folder"), { target: { files } });
  await screen.findByText("dist and node_modules aren't sent");
  // The focus follows the paint, which a busy machine does a moment later.
  await vi.waitFor(() => expect(document.activeElement?.tagName).toBe("FORM"));
  fireEvent.click(screen.getByRole("button", { name: /^3 files/ }));
  screen.getByText("src");
  expect(send).not.toHaveBeenCalled();

  // A file named like a key goes only when somebody says so.
  fireEvent.click(screen.getByRole("button", { name: "Send server.key anyway" }));
  fireEvent.click(screen.getByRole("button", { name: "Deploy to Production" }));
  const [folder, message] = send.mock.calls[0];
  expect(going(folder).files.map((f) => f.path).sort()).toEqual([".gitignore", "package.json", "server.key", "src/index.js"]);
  expect(message).toBe("shop, 4 files");

  // The .env isn't sent: its values are for Variables, which asks before it saves them.
  fireEvent.click(screen.getByRole("button", { name: "Add its values to Variables" }));
  await vi.waitFor(() => expect(handEnv).toHaveBeenCalledWith("KEY=secret"));
});
