import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it } from "vitest";
import { ApiContext } from "../api";
import { MockApi } from "../api/mock";
import { fakeScroll, renderWithApi, SeriesHarness } from "../test/render";
import { ROW_HEIGHT } from "./Series";

const rows = () => document.querySelectorAll<HTMLLIElement>(".vrows > li");
const chipCount = (name: RegExp) => {
  const chip = screen.getByRole("button", { name });
  return Number(chip.querySelector(".n")?.textContent?.replace(/,/g, ""));
};

describe("Series list", () => {
  it("renders a bounded window of rows for 200 series and the right rows after scrolling", async () => {
    const { api } = renderWithApi(<SeriesHarness />, { seriesCount: 240 });
    await screen.findByText("Spy x Family");

    const list = screen.getByTestId("series-list");
    const ul = within(list).getByRole("list", { name: "Series" });
    expect(ul.style.height).toBe(`${240 * ROW_HEIGHT}px`);
    expect(rows().length).toBeGreaterThan(5);
    expect(rows().length).toBeLessThanOrEqual(24);
    expect(rows()[0].getAttribute("aria-setsize")).toBe("240");

    const scrollTo = fakeScroll(list);
    act(() => scrollTo(150 * ROW_HEIGHT));

    // The backend's row 150 for this query, fetched independently.
    const expected = await new MockApi({ seriesCount: 240 }).listSeries({
      filter: "all",
      sort: "recentlyUpdated",
      offset: 150,
      limit: 1,
    });
    await waitFor(() => {
      const li = document.querySelector('.vrows > li[data-index="150"]');
      expect(li?.textContent).toContain(expected.items[0].title);
    });
    expect(document.querySelector('.vrows > li[data-index="0"]')).toBeNull();
    expect(rows().length).toBeLessThanOrEqual(24);

    // Pages are fetched with offset/limit, never the whole library.
    const listCalls = api.calls
      .filter((c) => c.command === "list_series")
      .map((c) => c.args as { offset: number; limit: number });
    expect(listCalls.every((a) => a.limit <= 50)).toBe(true);
    expect(listCalls.some((a) => a.offset <= 150 && a.offset + a.limit > 150)).toBe(true);
  });

  it("turns translation off for every matching result with Select all N results, and the counts follow", async () => {
    const user = userEvent.setup();
    const { api } = renderWithApi(<SeriesHarness />);
    await screen.findByText("Spy x Family");
    const offBefore = chipCount(/^Off/);

    await user.type(screen.getByRole("searchbox", { name: "Search series" }), "Witch");
    await waitFor(() => expect(screen.queryByText("Spy x Family")).toBeNull());
    const matching = await api.listSeries({
      search: "Witch",
      filter: "all",
      sort: "recentlyUpdated",
      offset: 0,
      limit: 500,
    });
    const willChange = matching.items.filter((r) => r.enabled).length;
    expect(matching.total).toBeGreaterThan(1);

    await user.click(screen.getByRole("checkbox", { name: `Select ${matching.items[0].title}` }));
    expect(screen.getByText("1 selected")).toBeTruthy();

    await user.click(screen.getByRole("button", { name: `Select all ${matching.total} results` }));
    expect(screen.getByText(`${matching.total} selected`)).toBeTruthy();

    await user.click(screen.getByRole("button", { name: "Turn translation off" }));
    await waitFor(() => expect(api.calls.some((c) => c.command === "set_series_enabled_matching")).toBe(true));
    const call = api.calls.find((c) => c.command === "set_series_enabled_matching")!;
    expect(call.args).toEqual({ search: "Witch", filter: "all", enabled: false });
    expect(api.calls.some((c) => c.command === "set_series_enabled")).toBe(false);

    await waitFor(() => expect(chipCount(/^Off/)).toBe(offBefore + willChange));
    expect(screen.getByRole("status").textContent).toBe(`Translation turned off for ${willChange} series.`);
    expect(screen.queryByText(/selected$/)).toBeNull();
  });

  it("opens the series in the reader from the row, but not from its checkbox or switch", async () => {
    const user = userEvent.setup();
    const { api } = renderWithApi(<SeriesHarness />);
    await screen.findByText("Spy x Family");
    const opens = () => api.calls.filter((c) => c.command === "open_series_in_reader").map((c) => c.args);

    await user.click(screen.getByRole("checkbox", { name: "Select Spy x Family" }));
    await user.click(screen.getByRole("switch", { name: "Translate automatically — Spy x Family" }));
    expect(opens()).toEqual([]);

    await user.click(screen.getByText("Spy x Family"));
    await waitFor(() => expect(opens()).toEqual([{ seriesId: 1 }]));

    const open = screen.getByRole("button", { name: "Open Nige Jouzu no Wakagimi in the reader" });
    open.focus();
    await user.keyboard("{Enter}");
    await waitFor(() => expect(opens()).toEqual([{ seriesId: 1 }, { seriesId: 3 }]));
  });

  it("sends only the picked ids for a normal bulk change", async () => {
    const user = userEvent.setup();
    const { api } = renderWithApi(<SeriesHarness />);
    await screen.findByText("Spy x Family");
    await user.click(screen.getByRole("checkbox", { name: "Select Spy x Family" }));
    await user.click(screen.getByRole("checkbox", { name: "Select Nige Jouzu no Wakagimi" }));
    expect(screen.getByText("2 selected")).toBeTruthy();
    // Not narrowed: no "select all results" offer.
    expect(screen.queryByRole("button", { name: /^Select all/ })).toBeNull();

    await user.click(screen.getByRole("button", { name: "Turn translation off" }));
    await waitFor(() => expect(api.calls.some((c) => c.command === "set_series_enabled")).toBe(true));
    expect(api.calls.find((c) => c.command === "set_series_enabled")!.args).toEqual({ ids: [1, 3], enabled: false });
    await waitFor(() =>
      expect(
        (screen.getByRole("switch", { name: "Translate automatically — Spy x Family" }) as HTMLInputElement).checked,
      ).toBe(false),
    );
  });

  it("flips a switch immediately and rolls it back when saving fails", async () => {
    const { api } = renderWithApi(<SeriesHarness />, { latencyMs: 40 });
    await screen.findByText("Spy x Family");
    api.failNext("set_series_enabled", { code: "io", message: "Couldn't save the change." });

    const sw = screen.getByRole("switch", { name: "Translate automatically — Spy x Family" }) as HTMLInputElement;
    expect(sw.checked).toBe(true);
    fireEvent.click(sw);
    expect(sw.checked).toBe(false); // optimistic

    await screen.findByText("Couldn't save the change. The change was undone.");
    expect(
      (screen.getByRole("switch", { name: "Translate automatically — Spy x Family" }) as HTMLInputElement).checked,
    ).toBe(true);
    expect(api.items.find((i) => i.id === 1)!.enabled).toBe(true);
  });

  it("shows chips and grey placeholder rows before the first page arrives", async () => {
    const { api } = renderWithApi(<SeriesHarness />, { latencyMs: 80 });
    // First frame: the request is still in flight.
    expect(api.calls.filter((c) => c.command === "list_series")).toHaveLength(1);
    expect(screen.queryByText("Spy x Family")).toBeNull();
    expect(document.querySelectorAll(".vrows > li.loading")).toHaveLength(8);
    expect(screen.getByRole("list", { name: "Series" }).getAttribute("aria-busy")).toBe("true");
    for (const name of ["All", "Translating", "Waiting", "Off", "Problems"]) {
      const chip = screen.getByRole("button", { name: new RegExp(`^${name}`) });
      expect(chip.querySelector(".n")?.textContent).toBe("");
    }
    expect(screen.queryByText(/^No series/)).toBeNull();

    await screen.findByText("Spy x Family");
    expect(document.querySelectorAll(".vrows > li.loading")).toHaveLength(0);
    expect(chipCount(/^All/)).toBe(200);
  });

  it("keeps the previous results on screen while a new search loads", async () => {
    const user = userEvent.setup();
    const { api } = renderWithApi(<SeriesHarness />, { latencyMs: 150 });
    await screen.findByText("Spy x Family");
    const before = api.calls.filter((c) => c.command === "list_series").length;

    await user.type(screen.getByRole("searchbox", { name: "Search series" }), "Witch");
    await waitFor(() => expect(api.calls.filter((c) => c.command === "list_series").length).toBeGreaterThan(before));
    // The search request is in flight: old rows are still shown, not blanked or replaced by placeholders.
    expect(screen.getByText("Spy x Family")).toBeTruthy();
    expect(document.querySelectorAll(".vrows > li.loading")).toHaveLength(0);
    expect(screen.getByRole("list", { name: "Series" }).getAttribute("aria-busy")).toBe("true");

    await waitFor(() => expect(screen.queryByText("Spy x Family")).toBeNull());
    expect(screen.getAllByText(/Witch$/).length).toBeGreaterThan(0);
  });

  it("shows one plain line with Try again when the first load fails", async () => {
    const user = userEvent.setup();
    const api = new MockApi();
    api.failNext("list_series", { code: "io", message: "Your series couldn't be loaded." });
    render(
      <ApiContext.Provider value={api}>
        <SeriesHarness />
      </ApiContext.Provider>,
    );

    await screen.findByText("Your series couldn't be loaded.");
    expect(screen.getAllByText("Your series couldn't be loaded.")).toHaveLength(1);
    expect(document.querySelectorAll(".vrows > li")).toHaveLength(0);
    await user.click(screen.getByRole("button", { name: "Try again" }));
    await screen.findByText("Spy x Family");
    expect(screen.queryByText("Your series couldn't be loaded.")).toBeNull();
  });

  it("shows the no-results state and clears the search", async () => {
    const user = userEvent.setup();
    renderWithApi(<SeriesHarness />);
    await screen.findByText("Spy x Family");
    await user.type(screen.getByRole("searchbox", { name: "Search series" }), "xyz");
    await screen.findByText("No series match “xyz”");
    await user.click(screen.getByRole("button", { name: "Clear search" }));
    await screen.findByText("Spy x Family");
  });

  it("moves through rows with the arrow keys beyond the rendered window", async () => {
    const user = userEvent.setup();
    renderWithApi(<SeriesHarness />);
    await screen.findByText("Spy x Family");
    const first = screen.getByRole("switch", { name: "Translate automatically — Spy x Family" });
    first.focus();
    await user.keyboard("{End}");
    await waitFor(() => {
      const li = document.activeElement?.closest("li");
      expect(li?.getAttribute("data-index")).toBe("199");
      expect(document.activeElement?.getAttribute("role")).toBe("switch");
    });
    await user.keyboard("{ArrowUp}");
    await waitFor(() => expect(document.activeElement?.closest("li")?.getAttribute("data-index")).toBe("198"));
  });
});

const rightClick = (title: string) => fireEvent.contextMenu(screen.getByText(title), { clientX: 200, clientY: 100 });
const menuLabels = () => screen.getAllByRole("menuitem").map((i) => i.textContent);
const choose = (user: ReturnType<typeof userEvent.setup>, name: string) =>
  user.click(screen.getByRole("menuitem", { name }));
const callsTo = (api: MockApi, command: string) => api.calls.filter((c) => c.command === command).map((c) => c.args);

describe("Series row menu", () => {
  it("opens the reader, switches automatic translation and selects from a row's menu", async () => {
    const user = userEvent.setup();
    const { api } = renderWithApi(<SeriesHarness />);
    await screen.findByText("Spy x Family");
    const sw = () => screen.getByRole("switch", { name: "Translate automatically — Spy x Family" }) as HTMLInputElement;
    const pick = () => screen.getByRole("checkbox", { name: "Select Spy x Family" }) as HTMLInputElement;

    rightClick("Spy x Family");
    expect(menuLabels()).toEqual(["Open in reader", "Translate again…", "Turn automatic translation off", "Select"]);
    await choose(user, "Open in reader");
    expect(screen.queryByRole("menu")).toBeNull();
    await waitFor(() => expect(callsTo(api, "open_series_in_reader")).toEqual([{ seriesId: 1 }]));

    rightClick("Spy x Family");
    await choose(user, "Turn automatic translation off");
    await waitFor(() => expect(callsTo(api, "set_series_enabled")).toEqual([{ ids: [1], enabled: false }]));
    await waitFor(() => expect(sw().checked).toBe(false));

    rightClick("Spy x Family");
    expect(menuLabels()[2]).toBe("Turn automatic translation on");
    await choose(user, "Select");
    expect(pick().checked).toBe(true);
    expect(screen.getByText("1 selected")).toBeTruthy();

    rightClick("Spy x Family");
    expect(menuLabels()[3]).toBe("Deselect");
    await choose(user, "Deselect");
    expect(pick().checked).toBe(false);
    // Choosing from the menu never counts as a click on the row.
    expect(callsTo(api, "open_series_in_reader")).toHaveLength(1);
  });

  it("offers the bulk actions on a row that is part of a selection of several", async () => {
    const user = userEvent.setup();
    const { api } = renderWithApi(<SeriesHarness />);
    await screen.findByText("Spy x Family");
    await user.click(screen.getByRole("checkbox", { name: "Select Spy x Family" }));

    // One selected row is not a multi-selection.
    rightClick("Spy x Family");
    expect(menuLabels()).toContain("Deselect");
    await user.keyboard("{Escape}");

    await user.click(screen.getByRole("checkbox", { name: "Select Nige Jouzu no Wakagimi" }));
    rightClick("Spy x Family");
    expect(menuLabels()).toEqual(["Turn on for 2 series", "Turn off for 2 series", "Clear selection"]);
    await user.keyboard("{Escape}");

    // A row outside the selection keeps its own menu.
    rightClick("Shinobi Ramen Club");
    expect(menuLabels()).toContain("Select");
    await user.keyboard("{Escape}");

    rightClick("Nige Jouzu no Wakagimi");
    await choose(user, "Turn off for 2 series");
    await waitFor(() => expect(callsTo(api, "set_series_enabled")).toEqual([{ ids: [1, 3], enabled: false }]));

    rightClick("Spy x Family");
    await choose(user, "Turn on for 2 series");
    await waitFor(() => expect(callsTo(api, "set_series_enabled")[1]).toEqual({ ids: [1, 3], enabled: true }));

    rightClick("Spy x Family");
    await choose(user, "Clear selection");
    expect(screen.queryByText("2 selected")).toBeNull();
    expect(screen.queryByRole("toolbar", { name: "Selected series" })).toBeNull();
  });

  it("opens from the keyboard on a focused row and gives focus back to it", async () => {
    const user = userEvent.setup();
    renderWithApi(<SeriesHarness />);
    await screen.findByText("Spy x Family");
    const sw = screen.getByRole("switch", { name: "Translate automatically — Nige Jouzu no Wakagimi" });
    sw.focus();

    await user.keyboard("{Shift>}{F10}{/Shift}");
    expect(menuLabels()[0]).toBe("Open in reader");
    expect(document.activeElement).toBe(screen.getAllByRole("menuitem")[0]);
    await user.keyboard("{Escape}");
    expect(document.activeElement).toBe(sw);

    await user.keyboard("{ContextMenu}");
    expect(screen.getByRole("menu")).toBeTruthy();
  });
});

describe("Translate again dialog", () => {
  const TITLE = "Nige Jouzu no Wakagimi"; // 12 downloaded chapters in the mock
  const openDialog = async (user: ReturnType<typeof userEvent.setup>) => {
    rightClick(TITLE);
    await choose(user, "Translate again…");
    const dialog = await screen.findByRole("dialog", { name: `Translate ${TITLE} again` });
    const from = (await within(dialog).findByRole("combobox", { name: "From chapter" })) as HTMLSelectElement;
    const to = within(dialog).getByRole("combobox", { name: "To chapter" }) as HTMLSelectElement;
    return { dialog, from, to };
  };
  const shown = (select: HTMLSelectElement) => select.selectedOptions[0]?.textContent;

  it("translates exactly the chosen range again, swapping the ends when they cross", async () => {
    const user = userEvent.setup();
    const { api } = renderWithApi(<SeriesHarness />);
    await screen.findByText(TITLE);
    const { dialog, from, to } = await openDialog(user);

    expect(callsTo(api, "list_chapters")).toEqual([{ seriesId: 3 }]);
    expect([...from.options].map((o) => o.textContent)).toEqual(
      Array.from({ length: 12 }, (_, i) => `Chapter ${i + 1}`),
    );
    expect([shown(from), shown(to)]).toEqual(["Chapter 1", "Chapter 12"]);
    expect(within(dialog).getByText("12 chapters will be translated again")).toBeTruthy();

    await user.selectOptions(to, "Chapter 3");
    expect(within(dialog).getByText("3 chapters will be translated again")).toBeTruthy();
    // From after To: the two trade places.
    await user.selectOptions(from, "Chapter 7");
    expect([shown(from), shown(to)]).toEqual(["Chapter 3", "Chapter 7"]);
    expect(within(dialog).getByText("5 chapters will be translated again")).toBeTruthy();
    // To before From: same.
    await user.selectOptions(to, "Chapter 2");
    expect([shown(from), shown(to)]).toEqual(["Chapter 2", "Chapter 3"]);
    await user.selectOptions(from, "Chapter 3");
    expect(within(dialog).getByText("1 chapter will be translated again")).toBeTruthy();

    await user.selectOptions(to, "Chapter 5");
    expect(callsTo(api, "retranslate")).toEqual([]);
    await user.click(within(dialog).getByRole("button", { name: "Translate again" }));
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(callsTo(api, "retranslate")).toEqual([{ seriesId: 3, chapterIds: ["3-3", "3-4", "3-5"] }]);
    expect(screen.getByRole("status").textContent).toBe(`3 chapters of ${TITLE} will be translated again.`);
  });

  it("uses the chapters in the order the backend returns them", async () => {
    const user = userEvent.setup();
    const { api } = renderWithApi(<SeriesHarness />);
    await screen.findByText(TITLE);
    api.listChapters = async () => [
      { id: "c-pro", name: "Prologue", number: 0, translated: true },
      { id: "c-10", name: "Chapter 10", number: 10, translated: true },
      { id: "c-10-5", name: "Chapter 10.5", number: 10.5, translated: false },
      { id: "c-2", name: "Chapter 2 (redo)", number: 11, translated: false },
    ];
    const { dialog, from, to } = await openDialog(user);
    expect([shown(from), shown(to)]).toEqual(["Prologue", "Chapter 2 (redo)"]);

    await user.selectOptions(from, "Chapter 10");
    await user.click(within(dialog).getByRole("button", { name: "Translate again" }));
    await waitFor(() =>
      expect(callsTo(api, "retranslate")).toEqual([{ seriesId: 3, chapterIds: ["c-10", "c-10-5", "c-2"] }]),
    );
  });

  it("Cancel and Escape close it without translating, and focus returns to the row", async () => {
    const user = userEvent.setup();
    const { api } = renderWithApi(<SeriesHarness />);
    await screen.findByText(TITLE);
    const rowOf = () => screen.getByText(TITLE).closest("li")!;

    let { dialog } = await openDialog(user);
    await user.click(within(dialog).getByRole("button", { name: "Cancel" }));
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(rowOf().contains(document.activeElement)).toBe(true);

    ({ dialog } = await openDialog(user));
    expect(dialog.contains(document.activeElement)).toBe(true);
    await user.keyboard("{Escape}");
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(rowOf().contains(document.activeElement)).toBe(true);
    expect(callsTo(api, "retranslate")).toEqual([]);
  });

  it("shows the backend's message in the dialog when translating again fails", async () => {
    const user = userEvent.setup();
    const { api } = renderWithApi(<SeriesHarness />);
    await screen.findByText(TITLE);
    const { dialog } = await openDialog(user);

    api.failNext("retranslate", { code: "runtimeStopped", message: "Docker isn't running, so nothing was queued." });
    await user.click(within(dialog).getByRole("button", { name: "Translate again" }));
    expect((await within(dialog).findByRole("alert")).textContent).toBe("Docker isn't running, so nothing was queued.");
    expect(screen.getByRole("dialog")).toBeTruthy();

    // The same choice can be sent again.
    await user.click(within(dialog).getByRole("button", { name: "Translate again" }));
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(callsTo(api, "retranslate")).toHaveLength(2);
  });

  it("shows the backend's message when the chapters can't be listed", async () => {
    const user = userEvent.setup();
    const { api } = renderWithApi(<SeriesHarness />);
    await screen.findByText(TITLE);
    api.failNext("list_chapters", { code: "notFound", message: "That series is no longer in your library." });

    rightClick(TITLE);
    await choose(user, "Translate again…");
    const dialog = await screen.findByRole("dialog", { name: `Translate ${TITLE} again` });
    expect((await within(dialog).findByRole("alert")).textContent).toBe("That series is no longer in your library.");
    expect((within(dialog).getByRole("button", { name: "Translate again" }) as HTMLButtonElement).disabled).toBe(true);
    expect(within(dialog).queryByRole("combobox")).toBeNull();
  });
});
