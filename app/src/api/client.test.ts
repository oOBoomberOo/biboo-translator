import { afterEach, describe, expect, it } from "vitest";
import { tauriApi } from "./client";
import { MockApi } from "./mock";

type Internals = { invoke: (command: string) => Promise<unknown> };
const host = window as unknown as { __TAURI_INTERNALS__?: Internals };

afterEach(() => {
  delete host.__TAURI_INTERNALS__;
});

describe("Backend commands", () => {
  it("never calls the commands the installer made unnecessary", async () => {
    // Stand in for the Tauri bridge, call every function of the real client, and record
    // which backend command each one invokes.
    const invoked: string[] = [];
    host.__TAURI_INTERNALS__ = {
      invoke: async (command) => {
        invoked.push(command);
      },
    };
    const client = tauriApi as unknown as Record<string, (...args: unknown[]) => Promise<unknown>>;
    const names = Object.keys(client).filter((name) => name !== "listen");
    for (const name of names) await client[name]({}, {});

    expect(invoked).toHaveLength(names.length);
    expect(invoked).toContain("repair_setup");
    expect(invoked).toContain("get_setup_state");
    expect(invoked).not.toContain("retry_setup");
    expect(invoked).not.toContain("open_docker_download");

    // The mock offers exactly what the client does, so no screen can reach a removed command.
    const mock = new MockApi() as unknown as Record<string, unknown>;
    expect(typeof mock.retrySetup).toBe("undefined");
    expect(typeof mock.openDockerDownload).toBe("undefined");
    for (const name of names) expect(typeof mock[name]).toBe("function");
  });
});
