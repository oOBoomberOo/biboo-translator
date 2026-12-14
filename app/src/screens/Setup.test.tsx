import { act, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it } from "vitest";
import { App } from "../App";
import type { MockApi } from "../api/mock";
import { renderWithApi } from "../test/render";

const commands = (api: MockApi) => api.calls.map((c) => c.command);
const settle = () => act(() => new Promise<void>((r) => setTimeout(r, 50)));

describe("Biboo is not set up", () => {
  it("shows the backend's sentence and offers nothing that tries to set up", async () => {
    const user = userEvent.setup();
    const { api } = renderWithApi(<App />, { setup: "notSetUp" });

    await screen.findByRole("heading", { name: "Biboo can't start" });
    expect(screen.getByText("Biboo isn't set up on this PC. Run the installer again.")).toBeTruthy();
    // No main navigation, and no control that tries to set up or repair.
    expect(screen.queryByRole("navigation")).toBeNull();
    expect(screen.getAllByRole("button").map((b) => b.textContent?.trim())).toEqual([
      "Show details",
      "Save error report",
    ]);
    expect(screen.queryByRole("list")).toBeNull();

    await user.click(screen.getByRole("button", { name: "Show details" }));
    const details = document.querySelector(".details")!;
    expect(details.textContent).toContain("Checked: docker command — found.");
    expect(details.textContent).toContain("no install record");
    expect(details.textContent).toContain("Log: %LOCALAPPDATA%\\BibooDesktop\\logs\\setup.log");

    await settle();
    expect(commands(api)).not.toContain("repair_setup");
  });
});

describe("Repair", () => {
  it("offers Repair setup after a repair that didn't finish, and starts it", async () => {
    const user = userEvent.setup();
    const { api } = renderWithApi(<App />, { setup: "failed" });

    await screen.findByRole("heading", { name: "Repair didn't finish" });
    expect(screen.getByText("There isn't enough free space on drive C: to download the translator.")).toBeTruthy();
    expect(screen.queryByRole("navigation")).toBeNull();
    expect(commands(api)).not.toContain("repair_setup");

    await user.click(screen.getByRole("button", { name: "Repair setup" }));
    await screen.findByRole("heading", { name: "Repairing Biboo" });
    expect(commands(api).filter((c) => c === "repair_setup")).toHaveLength(1);

    act(() => api.finishRepair());
    await screen.findByRole("navigation");
  });

  it("shows the backend's message when the repair can't start", async () => {
    const user = userEvent.setup();
    const { api } = renderWithApi(<App />, { setup: "failed" });
    api.failNext("repair_setup", { code: "runtimeStopped", message: "Docker isn't running." });

    await user.click(await screen.findByRole("button", { name: "Repair setup" }));
    expect((await screen.findByRole("alert")).textContent).toBe("Docker isn't running.");
    expect(screen.getByRole("heading", { name: "Repair didn't finish" })).toBeTruthy();
  });

  it("shows the four steps with progress while a repair runs", async () => {
    renderWithApi(<App />, { setup: "repairing" });

    await screen.findByRole("heading", { name: "Repairing Biboo" });
    const steps = within(screen.getByRole("list")).getAllByRole("listitem");
    expect(steps.map((s) => s.querySelector(".label")?.textContent)).toEqual([
      "Checking your PC",
      "Checking your graphics card",
      "Downloading the translator",
      "Starting the reader",
    ]);
    expect(steps.map((s) => s.querySelector(".sr")?.textContent)).toEqual([
      "Done",
      "Done",
      "In progress",
      "Not started",
    ]);
    expect(within(steps[2]).getByText("3.1 of 4.9 GB")).toBeTruthy();
    expect(within(steps[2]).getByRole("progressbar", { name: "Downloading the translator" })).toBeTruthy();
    expect(screen.queryByRole("button")).toBeNull();
    // Setup is the installer's job: nothing here describes a first run.
    expect(document.body.textContent).not.toMatch(/only happens once|Setting up Biboo|Docker Desktop/);
  });

  it("goes back to the reason when a repair is rolled back", async () => {
    const { api } = renderWithApi(<App />, { setup: "repairing" });
    await screen.findByRole("heading", { name: "Repairing Biboo" });

    act(() =>
      api.emit("setup-progress", {
        phase: "failed",
        steps: api.setup.steps.map((s) => (s.state === "running" ? { ...s, state: "failed" as const } : s)),
        error: { code: "io", message: "The translator couldn't be downloaded. Biboo is running as before." },
      }),
    );
    await waitFor(() => expect(screen.getByRole("heading", { name: "Repair didn't finish" })).toBeTruthy());
    expect(screen.getByText("The translator couldn't be downloaded. Biboo is running as before.")).toBeTruthy();
    expect(screen.getByRole("button", { name: "Repair setup" })).toBeTruthy();
  });
});
