import { createContext, useContext } from "react";
import { tauriApi } from "./client";
import type { BibooApi } from "./types";

export function isTauri(): boolean {
  return typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;
}

/**
 * Real backend inside Tauri; the in-memory mock in a plain browser (`npm run dev`).
 * The mock is loaded lazily so it stays out of the code the installed app runs.
 */
export async function createApi(): Promise<BibooApi> {
  if (isTauri()) return tauriApi;
  const { MockApi, mockOptionsFromUrl } = await import("./mock");
  return new MockApi(mockOptionsFromUrl(window.location.search));
}

export const ApiContext = createContext<BibooApi | null>(null);

export function useApi(): BibooApi {
  const api = useContext(ApiContext);
  if (!api) throw new Error("ApiContext is missing");
  return api;
}

export { toAppError } from "./client";
export type * from "./types";
