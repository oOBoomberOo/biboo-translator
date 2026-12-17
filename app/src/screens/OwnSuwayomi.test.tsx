import { screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it } from "vitest";
import { App } from "../App";
import { MOCK_READERS, type MockOptions } from "../api/mock";
import { renderWithApi } from "../test/render";

async function openSettings(options: MockOptions = {}) {
  const user = userEvent.setup();
  const r = renderWithApi(<App />, options);
  await user.click(await screen.findByRole("button", { name: "Settings" }));
  await screen.findByRole("heading", { name: "Suwayomi" });
  return { user, ...r };
}

const mode = () => screen.getByRole("combobox", { name: "Which Suwayomi Biboo uses" }) as HTMLSelectElement;
const field = (label: string) => screen.getByLabelText(label) as HTMLInputElement | HTMLSelectElement;

describe("Settings: your own Suwayomi", () => {
  it("finds the folders from the address and switches over as a whole", async () => {
    const { user, api } = await openSettings();
    expect(mode().value).toBe("managed");
    expect(screen.queryByLabelText("Address")).toBeNull();

    await user.selectOptions(mode(), "external");
    // Choosing it saves nothing yet.
    expect(api.calls.some((c) => c.command === "update_settings")).toBe(false);
    await user.type(field("Address"), MOCK_READERS.docker);
    await user.click(screen.getByRole("button", { name: "Find folders" }));

    await screen.findByText(/Found from your Suwayomi's Docker container\. Suwayomi v2\.0\.1727\./);
    expect(screen.getByText(/downloads chapters as CBZ files; Biboo translates those too/)).toBeTruthy();
    expect((field("Downloads folder: path") as HTMLInputElement).value).toBe("D:\\Suwayomi\\downloads");
    expect(field("Local source folder: kind").value).toBe("volume");
    expect((field("Local source folder: volume name") as HTMLInputElement).value).toBe("suwayomi_data");

    await user.click(screen.getByRole("button", { name: "Use this Suwayomi" }));
    await waitFor(() => expect(api.settings.advanced.readerMode).toBe("external"));
    expect(api.calls.find((c) => c.command === "update_settings")!.args).toEqual({
      patch: {
        advanced: {
          readerMode: "external",
          externalReader: {
            url: MOCK_READERS.docker,
            username: "",
            downloads: { kind: "folder", path: "D:\\Suwayomi\\downloads", volume: "", subpath: "" },
            local: { kind: "volume", path: "", volume: "suwayomi_data", subpath: "local" },
          },
        },
      },
    });
    await screen.findByText(/Biboo is switching to your Suwayomi/);
  });

  it("names a missing login and keeps a saved password out of the window", async () => {
    const { user, api } = await openSettings();
    await user.selectOptions(mode(), "external");
    await user.type(field("Address"), MOCK_READERS.login);
    await user.click(screen.getByRole("button", { name: "Find folders" }));
    await screen.findByText(/Your Suwayomi asks for a login, so Biboo can't see your library/);

    await user.type(field("Username"), "me");
    await user.type(field("Password"), "pw");
    await user.click(screen.getByRole("button", { name: "Find folders" }));
    await screen.findByText(/Found from your Suwayomi's settings\./);
    await user.click(screen.getByRole("button", { name: "Use this Suwayomi" }));
    await waitFor(() => expect(api.externalPassword).toBe("pw"));
    expect(api.settings.advanced.externalReader.password).toBe("");
    await waitFor(() => expect((field("Password") as HTMLInputElement).placeholder).toBe("Saved — type to change"));
    expect((field("Password") as HTMLInputElement).value).toBe("");

    // Saving again without typing it keeps it.
    await user.click(screen.getByRole("button", { name: "Save changes" }));
    await waitFor(() => expect(api.calls.filter((c) => c.command === "update_settings")).toHaveLength(2));
    const last = api.calls.filter((c) => c.command === "update_settings")[1]!.args as {
      patch: { advanced: { externalReader: Record<string, unknown> } };
    };
    expect(last.patch.advanced.externalReader).not.toHaveProperty("password");
    expect(api.externalPassword).toBe("pw");
  });

  it("hides Biboo's own reader settings while the user's Suwayomi is in use, and switching back saves at once", async () => {
    const { user, api } = await openSettings({ externalReader: "ok" });
    expect(mode().value).toBe("external");
    await user.click(screen.getByRole("button", { name: /^Advanced/ }));
    expect(screen.queryByLabelText("Reader address")).toBeNull();
    expect(screen.queryByText("Library folder")).toBeNull();
    expect(screen.queryByRole("combobox", { name: "Reader" })).toBeNull();
    expect(screen.queryByRole("button", { name: "Import from an existing setup…" })).toBeNull();

    await user.selectOptions(mode(), "managed");
    await waitFor(() => expect(api.settings.advanced.readerMode).toBe("managed"));
    await screen.findByText("Biboo uses its own Suwayomi again.");
    expect(screen.getByLabelText("Reader address")).toBeTruthy();
  });
});

describe("Home: problems with your own Suwayomi", () => {
  it("offers Open Settings and Check again, which clears them when fixed", async () => {
    const user = userEvent.setup();
    const { api } = renderWithApi(<App />, { externalReader: "problems" });
    const problems = await screen.findByRole("region", { name: "Problems" });
    const row = within(problems)
      .getByText("Your Suwayomi asks for a login, so Biboo can't see your library")
      .closest("li")!;
    expect(within(row).getByRole("button", { name: /^Open Settings/ })).toBeTruthy();
    expect(within(row).queryByRole("button", { name: /^Try again/ })).toBeNull();

    await user.click(within(row).getByRole("button", { name: /^Check again/ }));
    await waitFor(() =>
      expect(screen.queryByText("Your Suwayomi asks for a login, so Biboo can't see your library")).toBeNull(),
    );
    expect(api.calls.some((c) => c.command === "retry_problem")).toBe(true);

    renderWithApi(<App />, { externalReader: "problems" });
    await user.click((await screen.findAllByRole("button", { name: /^Open Settings/ }))[0]!);
    await screen.findByRole("heading", { name: "Suwayomi" });
  });
});
