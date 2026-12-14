import { act, cleanup, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it } from "vitest";
import { App } from "../App";
import type { ImportCandidate } from "../api/types";
import { formatSize } from "../lib/format";
import { renderWithApi } from "../test/render";
import { ImportDialog, sizeLine } from "./ImportDialog";

const GB = 1024 ** 3;
const candidate = (bytes: number, freeBytes: number): ImportCandidate => ({
  id: "c",
  path: "C:\\x",
  source: "composeLabels",
  series: 10,
  translatedPages: 1287,
  bytes,
  freeBytes,
  running: false,
  status: "new",
});

describe("Import dialog", () => {
  it("formats sizes the way Explorer shows them, with one decimal", () => {
    expect(sizeLine(candidate(18.4 * GB, 114.9 * GB))).toBe("This will use 18.4 GB. You have 114.9 GB free.");
    expect(formatSize(18.44 * GB)).toBe("18.4 GB");
    expect(formatSize(18.46 * GB)).toBe("18.5 GB");
    expect(formatSize(1234.5 * GB)).toBe("1,234.5 GB");
    expect(formatSize(1 * GB)).toBe("1.0 GB");
    expect(formatSize(300 * 1024 ** 2)).toBe("300 MB");
  });

  it("refuses when there isn't enough free space", async () => {
    const { api } = renderWithApi(<App />, { importCandidate: true, freeBytes: 9.2 * GB });
    await screen.findByRole("dialog", { name: "Bring over your library from your existing setup?" });
    expect(
      screen.getByText("This needs 18.4 GB, but you only have 9.2 GB free. Free up 9.2 GB, then click Check again."),
    ).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Bring it over" })).toBeNull();
    expect(screen.getByRole("button", { name: "Check again" })).toBeTruthy();
    expect(api.calls.some((c) => c.command === "start_import")).toBe(false);
  });

  it("shows the found library and starts the copy", async () => {
    const user = userEvent.setup();
    const { api } = renderWithApi(<App />, { importCandidate: true });
    await screen.findByRole("dialog");
    expect(
      screen.getByText(
        "We found a manga library in C:\\Users\\you\\Desktop\\biboo-translator: 10 series, 1,287 translated pages. It will be copied. Your old setup will be stopped after copying; its files are kept.",
      ),
    ).toBeTruthy();
    expect(screen.getByText("This will use 18.4 GB. You have 114.9 GB free.")).toBeTruthy();

    await user.click(screen.getByRole("button", { name: "Bring it over" }));
    await screen.findByRole("heading", { name: "Bringing over your library" });
    expect(api.calls.find((c) => c.command === "start_import")!.args).toEqual({
      candidateId: "compose-biboo-translator",
    });
  });

  it("promises to stop the old setup only when it was found through Docker", () => {
    const noop = async () => undefined;
    for (const source of ["folderScan", "manual"] as const) {
      renderWithApi(
        <ImportDialog
          candidate={{ ...candidate(GB, 2 * GB), source }}
          onAccept={noop}
          onDecline={noop}
          onRecheck={noop}
        />,
      );
      expect(
        screen.getByText(
          "We found a manga library in C:\\x: 10 series, 1,287 translated pages. It will be copied; your existing setup is not changed.",
        ),
      ).toBeTruthy();
      expect(screen.queryByText(/will be stopped/)).toBeNull();
      cleanup();
    }

    renderWithApi(<ImportDialog candidate={candidate(GB, 2 * GB)} onAccept={noop} onDecline={noop} onRecheck={noop} />);
    expect(
      screen.getByText(/It will be copied\. Your old setup will be stopped after copying; its files are kept\.$/),
    ).toBeTruthy();
  });

  it("says on the done screen whether the old setup was stopped, and where its files are", async () => {
    const user = userEvent.setup();
    const { api } = renderWithApi(<App />, { importCandidate: true });
    await screen.findByRole("dialog");
    await user.click(screen.getByRole("button", { name: "Bring it over" }));
    await screen.findByRole("heading", { name: "Bringing over your library" });
    const done = (oldSetupStopped: boolean, oldSetupPath?: string) =>
      act(() =>
        api.emit("import-progress", {
          state: "done",
          copiedBytes: 18.4 * GB,
          totalBytes: 18.4 * GB,
          blankChaptersFound: [],
          oldSetupStopped,
          ...(oldSetupPath ? { oldSetupPath } : {}),
        }),
      );

    done(true);
    await screen.findByRole("heading", { name: "Your library is here" });
    expect(
      screen.getByText("Your old setup was stopped. Its files are still in C:\\Users\\you\\Desktop\\biboo-translator."),
    ).toBeTruthy();
    expect(screen.queryByText("Your existing setup was not changed.")).toBeNull();

    // The folder the backend reports wins over the one the window remembered.
    done(true, "D:\\Old\\manga-stack");
    expect(screen.getByText("Your old setup was stopped. Its files are still in D:\\Old\\manga-stack.")).toBeTruthy();
    expect(screen.queryByText(/biboo-translator/)).toBeNull();

    done(false);
    expect(screen.getByText("Your existing setup was not changed.")).toBeTruthy();
    expect(screen.queryByText(/was stopped/)).toBeNull();
  });

  it("waits for first-run setup to finish, then offers the existing setup", async () => {
    const { api } = renderWithApi(<App />, { setup: "progress", importCandidate: true });
    await screen.findByText("Setting up Biboo");
    await act(async () => {
      await new Promise((r) => setTimeout(r, 50));
    }); // let effects and pending calls run
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(api.calls.some((c) => c.command === "scan_import_candidates")).toBe(false);

    act(() => api.finishSetup());
    await screen.findByRole("dialog", { name: "Bring over your library from your existing setup?" });
  });

  it("does not offer a setup with nothing in it", async () => {
    renderWithApi(<App />, { emptyCandidate: true, importCandidate: true });
    const dialog = await screen.findByRole("dialog");
    expect(dialog.textContent).toContain("C:\\Users\\you\\Desktop\\biboo-translator");

    cleanup();
    const { api } = renderWithApi(<App />, { emptyCandidate: true });
    await screen.findByRole("navigation");
    await waitFor(() => expect(api.calls.some((c) => c.command === "scan_import_candidates")).toBe(true));
    await act(async () => {
      await new Promise((r) => setTimeout(r, 50));
    });
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  it("offers only setups that were neither brought over nor declined", async () => {
    const { api } = renderWithApi(<App />, { handledCandidates: true });
    await screen.findByRole("navigation");
    await waitFor(() => expect(api.calls.some((c) => c.command === "scan_import_candidates")).toBe(true));
    expect(api.calls.find((c) => c.command === "scan_import_candidates")!.args).toEqual({ includeHandled: false });
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  it("Not now declines and closes the dialog", async () => {
    const user = userEvent.setup();
    const { api } = renderWithApi(<App />, { importCandidate: true });
    await screen.findByRole("dialog");
    await user.click(screen.getByRole("button", { name: "Not now" }));
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(api.calls.some((c) => c.command === "decline_import")).toBe(true);
  });
});
