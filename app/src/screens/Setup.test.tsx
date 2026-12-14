import { screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it } from "vitest";
import { App } from "../App";
import { renderWithApi } from "../test/render";

describe("Setup: Docker missing", () => {
  it("shows the needs-Docker screen, its details, and retries setup until Docker is found", async () => {
    const user = userEvent.setup();
    const { api } = renderWithApi(<App />, { setup: "runtimeMissing", retriesUntilDocker: 2 });

    await screen.findByRole("heading", { name: "Biboo needs Docker to run" });
    expect(
      screen.getByText(/it isn't installed on this PC\. Install Docker Desktop, then click Try again\./),
    ).toBeTruthy();
    expect(document.body.textContent).not.toMatch(/free/i);
    // No main navigation while setup isn't ready.
    expect(screen.queryByRole("navigation")).toBeNull();

    await user.click(screen.getByRole("button", { name: "Show details" }));
    const details = document.querySelector(".details")!;
    expect(details.textContent).toContain("Checked: docker command — not found.");
    expect(details.textContent).toContain("Docker Desktop — not installed.");
    expect(details.textContent).toContain("Log: %LOCALAPPDATA%\\BibooDesktop\\logs\\setup.log");

    await user.click(screen.getByRole("button", { name: "Get Docker Desktop" }));
    expect(api.calls.some((c) => c.command === "open_docker_download")).toBe(true);

    // First retry: still missing, and the screen says it checked.
    await user.click(screen.getByRole("button", { name: "Try again" }));
    await screen.findByText(/^Checked again at /);
    expect(screen.getByRole("heading", { name: "Biboo needs Docker to run" })).toBeTruthy();

    // Second retry: Docker found, setup continues without a restart.
    await user.click(screen.getByRole("button", { name: "Try again" }));
    await screen.findByRole("heading", { name: "Setting up Biboo" });
    expect(api.calls.filter((c) => c.command === "retry_setup")).toHaveLength(2);
    await waitFor(() =>
      expect(
        screen.getByText("This only happens once. You can close this window; setup continues in the background."),
      ).toBeTruthy(),
    );
  });

  it("explains an unusable runtime with the backend's one-sentence cause", async () => {
    renderWithApi(<App />, { setup: "runtimeUnusable" });
    await screen.findByRole("heading", { name: "Biboo needs Docker to run" });
    expect(screen.getByText(/WSL 2\) is turned off\. Fix that, then click Try again\./)).toBeTruthy();
  });
});
