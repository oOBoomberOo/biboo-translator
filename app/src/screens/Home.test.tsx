import { act, fireEvent, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it } from "vitest";
import { App } from "../App";
import type { MockApi } from "../api/mock";
import type { RecentGroup } from "../api/types";
import { chapterRangeLabel, problemLabel } from "../lib/format";
import { renderWithApi } from "../test/render";

const callsTo = (api: MockApi, command: string) => api.calls.filter((c) => c.command === command).map((c) => c.args);
const showRecent = (api: MockApi, recent: RecentGroup[]) =>
  act(() => api.emit("overview-changed", { ...api.overview(), recent }));

describe("Home: Problems", () => {
  it("labels a problem without a series by its message alone", () => {
    expect(problemLabel("", "Repair couldn't run. Nothing was changed.")).toBe(
      "Repair couldn't run. Nothing was changed.",
    );
    expect(problemLabel(" ", "x")).toBe("x");
    expect(problemLabel("Chainsaw Man", "Chapter 1 couldn't be translated")).toBe(
      "Chainsaw Man — Chapter 1 couldn't be translated",
    );
  });
});

describe("Home: Recently translated", () => {
  it('labels a group of one chapter "Chapter 1", not "Chapters 1–1"', async () => {
    const { api } = renderWithApi(<App />);
    await screen.findByRole("heading", { name: "Recently translated" });
    const finishedAt = "2026-12-14T13:00:00Z";
    showRecent(api, [
      { seriesId: 900, series: "Chainsaw Man", chapters: "Chapters 1–1", chapterIds: ["a"], finishedAt },
      { seriesId: 901, series: "Dandadan", chapters: "Chapters 7–7", chapterIds: ["b", "c"], finishedAt },
      { seriesId: 902, series: "Frieren", chapters: "Chapters 10–12", chapterIds: ["d", "e", "f"], finishedAt },
    ]);

    expect(screen.getByText("Chainsaw Man — Chapter 1")).toBeTruthy();
    expect(screen.getByText("Dandadan — Chapter 7")).toBeTruthy();
    expect(screen.getByText("Frieren — Chapters 10–12")).toBeTruthy();
    expect(screen.queryByText(/Chapters 1–1/)).toBeNull();
    expect(screen.getByRole("button", { name: "Translate again — Chainsaw Man — Chapter 1" })).toBeTruthy();

    expect(chapterRangeLabel("Chapters 4–5", 1)).toBe("Chapter 4");
    expect(chapterRangeLabel("Chapters 10.5–10.5", 2)).toBe("Chapter 10.5");
    expect(chapterRangeLabel("Chapter 48", 1)).toBe("Chapter 48");
    expect(chapterRangeLabel("Chapters 10–12", 3)).toBe("Chapters 10–12");
  });

  it("opens the reader and translates that row again from its menu; the button stays", async () => {
    const user = userEvent.setup();
    const { api } = renderWithApi(<App />);
    const row = await screen.findByText("Spy x Family — Chapters 10–11");
    expect(screen.getByRole("button", { name: "Translate again — Spy x Family — Chapters 10–11" })).toBeTruthy();

    fireEvent.contextMenu(row, { clientX: 300, clientY: 400 });
    expect(screen.getAllByRole("menuitem").map((i) => i.textContent)).toEqual(["Open in reader", "Translate again"]);
    await user.click(screen.getByRole("menuitem", { name: "Open in reader" }));
    await waitFor(() => expect(callsTo(api, "open_series_in_reader")).toEqual([{ seriesId: 1 }]));
    expect(callsTo(api, "retranslate")).toEqual([]);

    fireEvent.contextMenu(row, { clientX: 300, clientY: 400 });
    await user.click(screen.getByRole("menuitem", { name: "Translate again" }));
    await waitFor(() => expect(callsTo(api, "retranslate")).toEqual([{ seriesId: 1, chapterIds: ["1-10", "1-11"] }]));
  });

  it("opens the row menu from the keyboard on the row's button", async () => {
    const user = userEvent.setup();
    renderWithApi(<App />);
    const button = await screen.findByRole("button", { name: "Translate again — Spy x Family — Chapters 10–11" });
    button.focus();
    await user.keyboard("{ContextMenu}");
    expect(screen.getByRole("menu")).toBeTruthy();
    await user.keyboard("{Escape}");
    expect(document.activeElement).toBe(button);
  });
});
