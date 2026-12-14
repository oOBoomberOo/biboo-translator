import { act, fireEvent, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it } from "vitest";
import { App } from "../App";
import { MOCK_SETUP_FOLDERS, type MockOptions } from "../api/mock";
import { renderWithApi } from "../test/render";

const GB = 1024 ** 3;
const OLD_DIR = "C:\\Users\\you\\AppData\\Local\\BibooDesktop\\library";
const NEW_DIR = "D:\\Manga\\Biboo library";

async function openAdvanced(options: MockOptions = {}) {
  const user = userEvent.setup();
  const r = renderWithApi(<App />, options);
  await user.click(await screen.findByRole("button", { name: "Settings" }));
  await user.click(await screen.findByRole("button", { name: /^Advanced/ }));
  return { user, ...r };
}

const input = (label: string) => screen.getByLabelText(label) as HTMLInputElement;
const describedText = (el: HTMLElement) =>
  (el.getAttribute("aria-describedby") ?? "")
    .split(" ")
    .map((id) => document.getElementById(id)?.textContent ?? "")
    .join(" ");

describe("Settings", () => {
  it("shows a port conflict next to the field and puts the old value back", async () => {
    const { user, api } = await openAdvanced();
    const port = input("Translator port");
    expect(port.value).toBe("8000");
    await user.clear(port);
    await user.type(port, "8080");
    fireEvent.blur(port);

    await screen.findByText("Another program is already using 8080.");
    await waitFor(() => expect(input("Translator port").value).toBe("8000"));
    expect(describedText(input("Translator port"))).toBe("Another program is already using 8080.");
    expect(api.calls.find((c) => c.command === "update_settings")!.args).toEqual({
      patch: { advanced: { translatorPort: 8080 } },
    });
    expect(api.settings.advanced.translatorPort).toBe(8000);

    await user.clear(port);
    await user.type(port, "8001{Enter}");
    await waitFor(() => expect(api.settings.advanced.translatorPort).toBe(8001));
    expect(screen.queryByText("Another program is already using 8080.")).toBeNull();
  });

  it("shows the reader release and lets stable move to preview", async () => {
    const { user, api } = await openAdvanced({ readerChannel: "stable" });
    const channel = screen.getByRole("combobox", { name: "Reader" }) as HTMLSelectElement;
    expect(channel.value).toBe("stable");
    expect(screen.getByText(/^Suwayomi v2\.4\.2512 \(stable\) · checked today, /)).toBeTruthy();

    await user.selectOptions(channel, "preview");
    await waitFor(() => expect(api.settings.advanced.readerChannel).toBe("preview"));
    expect(api.calls.find((c) => c.command === "update_settings")!.args).toEqual({
      patch: { advanced: { readerChannel: "preview" } },
    });
  });

  it("refuses stable while it is older than the library's reader and keeps preview", async () => {
    const { user, api } = await openAdvanced({ readerChannel: "preview" });
    const channel = screen.getByRole("combobox", { name: "Reader" }) as HTMLSelectElement;
    await user.selectOptions(channel, "stable");
    await screen.findByText(
      "Stable (v2.4.2373) is older than the reader that last opened your library (v2.4.2512), so it can't read it yet.",
    );
    await waitFor(() =>
      expect((screen.getByRole("combobox", { name: "Reader" }) as HTMLSelectElement).value).toBe("preview"),
    );
    expect(api.settings.advanced.readerChannel).toBe("preview");
  });

  it("puts the message on the field named by the error, not the one that was edited", async () => {
    const { user, api } = await openAdvanced();
    api.failNext("update_settings", {
      code: "portInUse",
      message: "The reader can't keep 4568 with this change.",
      field: "advanced.readerPort",
    });
    const port = input("Translator port");
    await user.clear(port);
    await user.type(port, "8001{Enter}");

    await screen.findByText("The reader can't keep 4568 with this change.");
    expect(describedText(input("Reader address"))).toBe("The reader can't keep 4568 with this change.");
    expect(input("Translator port").getAttribute("aria-describedby")).toBeNull();
    await waitFor(() => expect(input("Translator port").value).toBe("8000"));

    // No field: shown once at the top of the page.
    api.failNext("update_settings", { code: "io", message: "Settings couldn't be saved." });
    await user.click(screen.getByRole("switch", { name: "Start with Windows" }));
    const alert = await screen.findByText("Settings couldn't be saved.");
    expect(alert.closest("li")).toBeNull();
    expect((screen.getByRole("switch", { name: "Start with Windows" }) as HTMLInputElement).checked).toBe(true);
  });

  it("offers only the languages the backend lists", async () => {
    renderWithApi(<App />);
    await userEvent.setup().click(await screen.findByRole("button", { name: "Settings" }));
    const select = (await screen.findByLabelText("Language to translate into")) as HTMLSelectElement;
    expect([...select.options].map((o) => [o.value, o.text])).toEqual([["ENG", "English"]]);
  });
});

describe("Library folder move", () => {
  it("keeps the old folder while moving, shows progress, and switches when done", async () => {
    const { user, api } = await openAdvanced({ autoMove: false });
    expect(screen.getByText(OLD_DIR)).toBeTruthy();

    await user.click(screen.getByRole("button", { name: "Change…" }));
    await waitFor(() =>
      expect(api.calls.find((c) => c.command === "update_settings")?.args).toEqual({
        patch: { advanced: { libraryDir: NEW_DIR } },
      }),
    );
    expect(api.calls.find((c) => c.command === "choose_folder")!.args).toEqual({ purpose: "library" });
    await screen.findByText("Moving your library");
    expect(screen.getByText(OLD_DIR)).toBeTruthy();
    expect(screen.queryByText(NEW_DIR)).toBeNull();

    act(() => api.moveProgress(7.9 * GB));
    await screen.findByText("Moving your library — 7.9 of 18.4 GB");
    expect(screen.getByRole("progressbar", { name: "Moving your library" })).toBeTruthy();
    expect((screen.getByRole("button", { name: "Change…" }) as HTMLButtonElement).disabled).toBe(true);
    expect(screen.getByText(OLD_DIR)).toBeTruthy();

    act(() => api.moveProgress(18.4 * GB, "verifying"));
    await screen.findByText("Moving your library — checking the copied files");

    act(() => api.finishMove());
    await screen.findByText(NEW_DIR);
    expect(screen.queryByText(OLD_DIR)).toBeNull();
    expect(screen.getByText("Your library was moved.")).toBeTruthy();
    expect((screen.getByRole("button", { name: "Change…" }) as HTMLButtonElement).disabled).toBe(false);
  });

  it("shows a move that was already running when the window opened, without waiting for an event", async () => {
    const user = userEvent.setup();
    const { api } = renderWithApi(<App />, { autoMove: false, movingAtStart: true });
    await screen.findByRole("navigation");
    await waitFor(() => expect(api.calls.some((c) => c.command === "get_library_move_progress")).toBe(true));

    // No library-move-progress event is ever emitted in this test (autoMove is off).
    await user.click(screen.getByRole("button", { name: "Settings" }));
    await screen.findByText("Moving your library — 7.9 of 18.4 GB");
    expect(screen.getByRole("button", { name: /^Advanced/ }).getAttribute("aria-expanded")).toBe("true");
    expect(screen.getByText(OLD_DIR)).toBeTruthy();
    expect((screen.getByRole("button", { name: "Change…" }) as HTMLButtonElement).disabled).toBe(true);
    expect(api.calls.filter((c) => c.command === "get_library_move_progress").length).toBeGreaterThanOrEqual(2);
  });

  it("says plainly when the move failed and keeps the old folder", async () => {
    const { user, api } = await openAdvanced({ autoMove: false });
    await user.click(screen.getByRole("button", { name: "Change…" }));
    await screen.findByText("Moving your library");
    act(() => api.moveProgress(3 * GB));
    act(() => api.failMove());

    await screen.findByText("Your library couldn't be moved. Nothing was changed.");
    expect(screen.getByText(OLD_DIR)).toBeTruthy();
    expect(api.settings.advanced.libraryDir).toBe(OLD_DIR);
    expect((screen.getByRole("button", { name: "Change…" }) as HTMLButtonElement).disabled).toBe(false);
  });

  it("does nothing when the folder picker is cancelled", async () => {
    const { user, api } = await openAdvanced({ autoMove: false });
    api.folderChoices.library = null;
    await user.click(screen.getByRole("button", { name: "Change…" }));
    await waitFor(() => expect(api.calls.some((c) => c.command === "choose_folder")).toBe(true));
    expect(api.calls.some((c) => c.command === "update_settings")).toBe(false);
    expect(screen.queryByText(/Moving your library/)).toBeNull();
  });
});

describe("Import from an existing setup (Advanced)", () => {
  it("lists every setup with its status, adds one from a folder, and brings it over", async () => {
    const { user, api } = await openAdvanced({ handledCandidates: true });
    await user.click(screen.getByRole("button", { name: "Import from an existing setup…" }));

    await screen.findByText("D:\\DesktopArchive\\biboo-translator");
    expect(
      api.calls.find(
        (c) => c.command === "scan_import_candidates" && (c.args as { includeHandled: boolean }).includeHandled,
      ),
    ).toBeTruthy();
    expect(screen.getByText(/Already brought over/)).toBeTruthy();
    expect(screen.getByText(/You chose not now/)).toBeTruthy();
    expect(screen.getAllByRole("button", { name: /^Bring it over/ })).toHaveLength(2);

    // A folder without a setup: the backend's notFound message, inline.
    api.folderChoices.import = "C:\\Users\\you\\Pictures";
    await user.click(screen.getByRole("button", { name: "Choose a folder…" }));
    await screen.findByText("There's no manga library in that folder.");
    expect(api.calls.find((c) => c.command === "choose_folder")!.args).toEqual({ purpose: "import" });

    // A folder with a setup is added to the list.
    api.folderChoices.import = MOCK_SETUP_FOLDERS[0];
    await user.click(screen.getByRole("button", { name: "Choose a folder…" }));
    await screen.findByText(MOCK_SETUP_FOLDERS[0]);
    expect(screen.queryByText("There's no manga library in that folder.")).toBeNull();
    expect(api.calls.filter((c) => c.command === "add_import_folder").map((c) => c.args)).toEqual([
      { path: "C:\\Users\\you\\Pictures" },
      { path: MOCK_SETUP_FOLDERS[0] },
    ]);

    await user.click(screen.getByRole("button", { name: `Bring it over — ${MOCK_SETUP_FOLDERS[0]}` }));
    await screen.findByRole("heading", { name: "Bringing over your library" });
    expect(api.calls.find((c) => c.command === "start_import")!.args).toEqual({ candidateId: "manual-3" });
  });

  it("can bring over a setup that was already brought over before", async () => {
    const { user, api } = await openAdvanced({ handledCandidates: true });
    await user.click(screen.getByRole("button", { name: "Import from an existing setup…" }));
    await user.click(
      await screen.findByRole("button", { name: "Bring it over — D:\\DesktopArchive\\biboo-translator" }),
    );
    await waitFor(() =>
      expect(api.calls.find((c) => c.command === "start_import")?.args).toEqual({ candidateId: "folder-archive" }),
    );
  });
});

describe("Repair setup (Advanced)", () => {
  const startRepair = async (user: ReturnType<typeof userEvent.setup>) => {
    await user.click(screen.getByRole("button", { name: "Repair setup" }));
    await screen.findByRole("heading", { name: "Repairing Biboo" });
  };
  const backOnSettings = () => screen.findByRole("heading", { name: "Settings" });

  it('says "Repair finished." only once the repair is done, not when it starts', async () => {
    const { user, api } = await openAdvanced();
    await startRepair(user);
    expect(api.calls.filter((c) => c.command === "repair_setup")).toHaveLength(1);
    expect(screen.queryByText("Repair finished.")).toBeNull();

    act(() => api.finishRepair());
    await backOnSettings();
    expect((await screen.findByText("Repair finished.")).getAttribute("role")).toBe("status");

    // The line belongs to that visit to Settings.
    await user.click(screen.getByRole("button", { name: "Home" }));
    await user.click(screen.getByRole("button", { name: "Settings" }));
    await backOnSettings();
    await user.click(screen.getByRole("button", { name: /^Advanced/ }));
    await screen.findByRole("button", { name: "Repair setup" });
    expect(screen.queryByText("Repair finished.")).toBeNull();
  });

  it("says nothing when the backend has accepted the repair but not reported progress yet", async () => {
    const { user, api } = await openAdvanced();
    api.repairSetup = async () => undefined; // returns at once; no progress event yet
    await user.click(screen.getByRole("button", { name: "Repair setup" }));
    await act(() => new Promise<void>((r) => setTimeout(r, 50)));
    expect(screen.getByRole("heading", { name: "Settings" })).toBeTruthy();
    expect(screen.queryByText("Repair finished.")).toBeNull();

    act(() => api.emit("setup-progress", { phase: "checkingPc", steps: api.setup.steps }));
    await screen.findByRole("heading", { name: "Repairing Biboo" });
    act(() => api.finishRepair());
    await screen.findByText("Repair finished.");
  });

  it("says nothing when the repair fails", async () => {
    const { user, api } = await openAdvanced();
    await startRepair(user);

    act(() =>
      api.emit("setup-progress", {
        phase: "failed",
        steps: api.setup.steps,
        error: { code: "io", message: "The translator couldn't be downloaded." },
      }),
    );
    await screen.findByRole("heading", { name: "Repair didn't finish" });

    // Even if Biboo becomes ready later, that repair did not finish.
    act(() => api.finishRepair());
    await backOnSettings();
    await user.click(screen.getByRole("button", { name: /^Advanced/ }));
    await screen.findByRole("button", { name: "Repair setup" });
    expect(screen.queryByText("Repair finished.")).toBeNull();
  });

  it("says nothing when the repair was rolled back and the previous setup runs again", async () => {
    const { user, api } = await openAdvanced();
    await startRepair(user);

    act(() => api.rollBackRepair());
    await backOnSettings();
    expect(api.overview().problems[0].id).toBe("repair");
    await user.click(screen.getByRole("button", { name: /^Advanced/ }));
    await screen.findByRole("button", { name: "Repair setup" });
    expect(screen.queryByText("Repair finished.")).toBeNull();
  });

  it("takes the line back when the rolled-back problem arrives after Biboo is ready", async () => {
    const { user, api } = await openAdvanced();
    await startRepair(user);

    // The phase event first, the overview with the problem a moment later.
    act(() => api.emit("setup-progress", { phase: "ready", steps: api.setup.steps }));
    await backOnSettings();
    await screen.findByText("Repair finished.");
    // Recognised by its id; the same problem carries other messages too.
    act(() => api.rollBackRepair("Repair couldn't start, so nothing was changed"));
    await waitFor(() => expect(screen.queryByText("Repair finished.")).toBeNull());
  });

  it("shows the backend's message and no result when the repair can't start", async () => {
    const { user, api } = await openAdvanced();
    api.failNext("repair_setup", { code: "busy", message: "Your library is being moved. Try again after that." });
    await user.click(screen.getByRole("button", { name: "Repair setup" }));
    await screen.findByText("Your library is being moved. Try again after that.");
    expect(screen.queryByText("Repair finished.")).toBeNull();

    // A repair that runs later without being started here is not this page's to report.
    act(() => api.emit("setup-progress", { phase: "checkingPc", steps: api.setup.steps }));
    await screen.findByRole("heading", { name: "Repairing Biboo" });
    act(() => api.finishRepair());
    await backOnSettings();
    await user.click(screen.getByRole("button", { name: /^Advanced/ }));
    await screen.findByRole("button", { name: "Repair setup" });
    expect(screen.queryByText("Repair finished.")).toBeNull();
  });
});
