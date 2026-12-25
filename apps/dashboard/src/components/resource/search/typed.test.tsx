import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, expect, it } from "vitest";
import { forget, useTyped } from "./typed";

afterEach(cleanup);

function Form({ form }: { form?: string }) {
  const [t, set] = useTyped("sc_1", form, "all", () => ({ host: "", password: "" }), (t) => ({ ...t, password: "" }));
  return (["host", "password"] as const).map((k) => <input key={k} aria-label={k} value={t[k]} onChange={(e) => set({ ...t, [k]: e.target.value })} />);
}
const has = () => ["host", "password"].map((k) => (screen.getByLabelText(k) as HTMLInputElement).value);
const type = (form?: string) => {
  render(<Form form={form} />);
  fireEvent.change(screen.getByLabelText("host"), { target: { value: "db.example.com" } });
  fireEvent.change(screen.getByLabelText("password"), { target: { value: "hunter2" } });
  expect(has()).toEqual(["db.example.com", "hunter2"]);
  cleanup();
  render(<Form form={form} />);
};

it("has what was typed again after the page was left, but no password, until it's made", () => {
  type("database");
  expect(has()).toEqual(["db.example.com", ""]);
  cleanup();
  forget("sc_1", "database");
  render(<Form form="database" />);
  expect(has()).toEqual(["", ""]);
});

it("keeps nothing of a change to what's there", () => {
  type();
  expect(has()).toEqual(["", ""]);
});
