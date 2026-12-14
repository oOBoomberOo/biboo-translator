import { act, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import { ApiContext } from "../api";
import { MockApi, type MockOptions } from "../api/mock";
import type { Overview } from "../api/types";
import { App } from "../App";
import { createErrorLogger } from "../lib/errorCapture";
import { Root } from "../Root";
import { renderWithApi } from "../test/render";
import { ErrorBoundary } from "./ErrorBoundary";
import { SaveErrorReport } from "./SaveErrorReport";

const PRIVACY =
  "The report includes your settings, recent logs and the names of your series. Nothing is sent anywhere.";
const SAVED = "Saved to your Desktop: Biboo error report 2026-12-14 14-05.zip. Send this file to the developer.";

const logged = (api: MockApi) => api.calls.filter((c) => c.command === "log_window_error").map((c) => c.args);
const saves = (api: MockApi) => api.calls.filter((c) => c.command === "save_error_report").length;
const settle = () => act(() => new Promise<void>((r) => setTimeout(r, 20)));

function renderRoot(options: MockOptions = {}) {
  const api = new MockApi(options);
  return { api, ...render(<Root api={api} />) };
}

const windowError = (message: string, error?: Error) =>
  act(() => void window.dispatchEvent(new ErrorEvent("error", { message, error })));
const rejection = (reason: unknown) =>
  act(() => void window.dispatchEvent(Object.assign(new Event("unhandledrejection"), { reason })));

afterEach(() => vi.restoreAllMocks());

describe("Window errors are logged", () => {
  it("logs an uncaught error with its stack", async () => {
    const { api } = renderRoot();
    await screen.findByRole("navigation");
    const error = new TypeError("x is not a function");

    windowError("Uncaught TypeError: x is not a function", error);
    expect(logged(api)).toEqual([
      { message: "Uncaught TypeError: x is not a function", stack: error.stack, source: "error" },
    ]);
  });

  it("logs an unhandled promise rejection, whether or not the reason is an Error", async () => {
    const { api } = renderRoot();
    await screen.findByRole("navigation");
    const error = new Error("request failed");

    rejection(error);
    rejection("plain text reason");
    rejection({ code: "io", message: "disk" });
    expect(logged(api)).toEqual([
      { message: "request failed", stack: error.stack, source: "unhandledrejection" },
      { message: "plain text reason", source: "unhandledrejection" },
      { message: '{"code":"io","message":"disk"}', source: "unhandledrejection" },
    ]);
  });

  it("sends the same message once when it repeats in a row, and again after a different one", async () => {
    const { api } = renderRoot();
    await screen.findByRole("navigation");

    windowError("first");
    windowError("first");
    rejection("first");
    expect(logged(api)).toHaveLength(1);
    windowError("second");
    windowError("first");
    expect(logged(api).map((l) => (l as { message: string }).message)).toEqual(["first", "second", "first"]);
  });

  it("stops listening when the app is removed", async () => {
    const { api, unmount } = renderRoot();
    await screen.findByRole("navigation");
    unmount();
    windowError("after unmount");
    expect(logged(api)).toEqual([]);
  });

  it("never lets a failing log call surface", async () => {
    const api = new MockApi();
    api.logWindowError = () => {
      throw new Error("bridge is gone");
    };
    const log = createErrorLogger(api);
    expect(() => log({ message: "a" })).not.toThrow();
    api.logWindowError = () => Promise.reject(new Error("refused"));
    expect(() => log({ message: "b" })).not.toThrow();
    await settle();
  });
});

describe("A screen that fails to render", () => {
  it("is replaced by the fallback, logged as a render error, and can save a report", async () => {
    vi.spyOn(console, "error").mockImplementation(() => undefined);
    const user = userEvent.setup();
    const api = new MockApi();
    // An overview the screens can't render.
    api.getOverview = async () => ({ recent: [] }) as unknown as Overview;
    render(<Root api={api} />);

    await screen.findByRole("heading", { name: "Something went wrong" });
    expect(screen.getByText("Biboo ran into a problem showing this screen.")).toBeTruthy();
    expect(screen.getAllByRole("button").map((b) => b.textContent)).toEqual(["Save error report", "Reload"]);
    expect(screen.queryByText(PRIVACY)).toBeNull();

    const [entry] = logged(api) as { message: string; stack: string; source: string }[];
    expect(logged(api)).toHaveLength(1);
    expect(entry.source).toBe("render");
    expect(entry.message).toMatch(/phase|undefined/);
    expect(entry.stack).toContain("App");

    await user.click(screen.getByRole("button", { name: "Save error report" }));
    await screen.findByText(SAVED);
    expect(saves(api)).toBe(1);
  });

  it("reloads the window from the fallback", async () => {
    vi.spyOn(console, "error").mockImplementation(() => undefined);
    const user = userEvent.setup();
    const api = new MockApi();
    const reload = vi.fn();
    const Boom = (): never => {
      throw new Error("boom");
    };
    render(
      <ApiContext.Provider value={api}>
        <ErrorBoundary log={createErrorLogger(api)} onReload={reload}>
          <Boom />
        </ErrorBoundary>
      </ApiContext.Provider>,
    );

    await user.click(await screen.findByRole("button", { name: "Reload" }));
    expect(reload).toHaveBeenCalledTimes(1);
    expect(logged(api)).toMatchObject([{ message: "boom", source: "render" }]);
  });
});

describe("Save error report", () => {
  it("is busy while saving, then names the saved file", async () => {
    const user = userEvent.setup();
    const { api } = renderWithApi(<SaveErrorReport />);
    // The save finishes only when the test says so.
    let finish!: () => void;
    let calls = 0;
    api.saveErrorReport = () => {
      calls++;
      return new Promise((resolve) => {
        finish = () => resolve({ path: "C:\\Users\\you\\Desktop\\Biboo error report 2026-12-14 14-05.zip" });
      });
    };
    const button = screen.getByRole("button", { name: "Save error report" }) as HTMLButtonElement;
    expect(screen.getByRole("status").textContent).toBe("");

    await user.click(button);
    expect(button.textContent).toBe("Saving…");
    expect(button.disabled).toBe(true);
    await user.click(button); // ignored while busy
    expect(calls).toBe(1);
    expect(screen.getByRole("status").textContent).toBe("");

    act(() => finish());
    expect((await screen.findByText(SAVED)).getAttribute("role")).toBe("status");
    expect(button.textContent).toBe("Save error report");
    expect(button.disabled).toBe(false);
  });

  it("uses the last part of the path as the file name, for either kind of slash", async () => {
    const user = userEvent.setup();
    const { api } = renderWithApi(<SaveErrorReport />);
    api.saveErrorReport = async () => ({ path: "C:/Users/you/Desktop/report 1.zip" });
    await user.click(screen.getByRole("button", { name: "Save error report" }));
    await screen.findByText("Saved to your Desktop: report 1.zip. Send this file to the developer.");
  });

  it("shows the backend's message when saving fails, and clears it on the next try", async () => {
    const user = userEvent.setup();
    const { api } = renderWithApi(<SaveErrorReport />);
    api.failNext("save_error_report", { code: "io", message: "The report couldn't be saved to your Desktop." });

    await user.click(screen.getByRole("button", { name: "Save error report" }));
    expect((await screen.findByRole("alert")).textContent).toBe("The report couldn't be saved to your Desktop.");
    expect(screen.queryByText(SAVED)).toBeNull();
    expect((screen.getByRole("button", { name: "Save error report" }) as HTMLButtonElement).disabled).toBe(false);

    await user.click(screen.getByRole("button", { name: "Save error report" }));
    await screen.findByText(SAVED);
    expect(screen.queryByRole("alert")).toBeNull();
  });
});

describe("Where Save error report is offered", () => {
  it("is on the screen for a PC that isn't set up and for a repair that didn't finish, next to Show details", async () => {
    const user = userEvent.setup();
    for (const setup of ["notSetUp", "failed"] as const) {
      const { api, unmount } = renderWithApi(<App />, { setup });
      await screen.findByRole("button", { name: "Show details" });
      const row = screen.getByRole("button", { name: "Show details" }).parentElement!;
      await user.click(within(row).getByRole("button", { name: "Save error report" }));
      await screen.findByText(SAVED);
      expect(saves(api)).toBe(1);
      expect(screen.queryByText(PRIVACY)).toBeNull();
      unmount();
    }
  });

  it("is in the details of each Home problem", async () => {
    const user = userEvent.setup();
    const { api } = renderWithApi(<App />);
    const details = await screen.findByRole("button", { name: /^Details/ });
    expect(screen.queryByRole("button", { name: "Save error report" })).toBeNull();

    await user.click(details);
    const area = document.getElementById(details.getAttribute("aria-controls")!)!;
    expect(area.textContent).toContain("Tried 3 times. Page 7 couldn't be read.");
    await user.click(within(area).getByRole("button", { name: "Save error report" }));
    await within(area).findByText(SAVED);
    expect(saves(api)).toBe(1);
    expect(screen.queryByText(PRIVACY)).toBeNull();
  });

  it("is in Settings under Advanced next to Open log folder, with the line about what the report holds", async () => {
    const user = userEvent.setup();
    const { api } = renderWithApi(<App />);
    await user.click(await screen.findByRole("button", { name: "Settings" }));
    await screen.findByRole("heading", { name: "Settings" });
    expect(screen.queryByText(PRIVACY)).toBeNull();

    await user.click(await screen.findByRole("button", { name: /^Advanced/ }));
    const row = (await screen.findByRole("button", { name: "Open log folder" })).parentElement!;
    const button = within(row).getByRole("button", { name: "Save error report" });
    expect(screen.getAllByText(PRIVACY)).toHaveLength(1);
    expect(row.compareDocumentPosition(screen.getByText(PRIVACY)) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();

    await user.click(button);
    await waitFor(() => expect(saves(api)).toBe(1));
    await screen.findByText(SAVED);
  });
});
