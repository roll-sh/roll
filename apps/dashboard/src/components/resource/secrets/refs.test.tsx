import { useState } from "react";
import { fireEvent, render, screen } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import { Typed } from "../values";
import type { Project, Secret } from "./data";
import { TakesIn, wrongRefs } from "./refs";

const row = (id: string, staging: boolean, production: boolean) => ({ id, key: id.split("/").at(-1), path: id.slice(0, id.lastIndexOf("/")) || "/", cells: { staging: staging ? {} : null, production: production ? {} : null } }) as unknown as Secret;
const envs = [
  { slug: "staging", name: "Staging" },
  { slug: "production", name: "Production" },
];
/** `closed`: environments whose values they may not see. `unlisted`: ones whose names they may not even see. */
const project = (closed: string[] = [], unlisted: string[] = []) =>
  ({
    envs,
    overview: { value: { environments: envs } },
    secrets: [row("/HOST", true, true), row("/USER", true, false), row("/db/PASS", true, false)],
    folders: ["/db", "/hidden"],
    grids: { value: ["/", "/db"].map((path) => ({ path, environments: ["staging", "production"].filter((e) => !unlisted.includes(e)) })) },
    look: (folder: string) => (folder === "/hidden" ? "closed" : "open"),
    opens: (env: string) => !closed.includes(env),
    may: (env: string) => !closed.includes(env),
    open: () => {},
    half: false,
  }) as unknown as Project;

it("offers the names a value can take in, and Enter takes one instead of saving", () => {
  const save = vi.fn();
  const now = { value: "" };
  function Field({ into }: { into: string[] }) {
    const [value, set] = useState("");
    now.value = value;
    return (
      <TakesIn of={project()} path="/" into={into} self="DATABASE_URL" value={value} set={set}>
        <Typed value={value} set={set} label="Value" enter={save} />
      </TakesIn>
    );
  }
  const { rerender } = render(<Field into={[]} />);
  const field = screen.getByLabelText<HTMLTextAreaElement>("Value");
  const type = (value: string) => fireEvent.change(field, { target: { value } });
  const offered = () => screen.queryAllByRole("option").map((o) => o.textContent);

  type("postgres://${");
  // The value is typed before it's said where it goes.
  expect(offered()).toEqual(["HOST", "USER", "productionEnvironment", "stagingEnvironment"]);
  rerender(<Field into={["production"]} />);
  // USER isn't in Production, where this goes.
  expect(offered()).toEqual(["HOST", "stagingEnvironment"]);
  fireEvent.keyDown(field, { key: "ArrowDown" });
  // The field has the focus, so it names the one that's on.
  expect(document.getElementById(field.getAttribute("aria-activedescendant")!)?.textContent).toBe("stagingEnvironment");
  fireEvent.keyDown(field, { key: "Enter" });
  expect(now.value).toBe("postgres://${staging.");
  // A folder they may not look in isn't named.
  expect(offered()).toEqual(["HOST", "USER", "dbFolder"]);
  type("postgres://${staging.db.P");
  fireEvent.keyDown(field, { key: "Enter" });
  expect(now.value).toBe("postgres://${staging.db.PASS}");
  expect(save).not.toHaveBeenCalled();

  expect(offered()).toEqual([]);
  fireEvent.keyDown(field, { key: "Enter" });
  expect(save).toHaveBeenCalledOnce();
});

it("says before it's saved what a value takes in that isn't there", () => {
  const wrong = (value: string, into = ["staging", "production"], closed?: string[], unlisted?: string[]) => wrongRefs(value, "URL", { of: project(closed, unlisted), path: "/", into });
  expect(wrong("${HOST} ${staging.db.PASS} $${LITERAL} 100%")).toEqual([]);
  expect(wrong("${USER} ${USER}")).toEqual(["There's no USER in Production"]);
  expect(wrong("${NOPE}")).toEqual(["There's no NOPE in Staging and Production"]);
  expect(wrong("${production.db.PASS}")).toEqual(["There's no PASS in db in Production"]);
  expect(wrong("${URL}")).toEqual(["URL can't take in itself"]);
  expect(wrong("${qa.HOST}")).toEqual(["There's no environment qa here"]);
  // It may be a piece of a password, and the field is covered: it's said once, without it.
  expect(wrong("ab${x!7Kq}z ${two\nlines}")).toEqual(["What's between ${ and } isn't a name, so it stays as it is"]);
  expect(wrong("${production.HOST}", ["staging"], ["production"])).toEqual(["You can't see values in Production, so none can come from there"]);
  // It couldn't go there either, so nobody has to say first where it goes.
  expect(wrong("${production.HOST}", [], ["production"])).toEqual(["You can't see values in Production, so none can come from there"]);
  // What isn't known isn't said: that would tell somebody what's in a folder they may not look in.
  expect(wrong("${staging.hidden.X}")).toEqual([]);
  expect(wrong("${NOPE}", ["production"], ["production"], ["production"])).toEqual([]);
});
