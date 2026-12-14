import { render } from "@testing-library/react";
import { useState, type ReactElement } from "react";
import { ApiContext } from "../api";
import { MockApi, type MockOptions } from "../api/mock";
import type { SeriesQuery } from "../App";
import { SeriesScreen } from "../screens/Series";

const created: MockApi[] = [];
export function disposeMocks() {
  created.splice(0).forEach((m) => m.dispose());
}

export function renderWithApi(ui: ReactElement, options: MockOptions = {}) {
  const api = new MockApi(options);
  created.push(api);
  const result = render(<ApiContext.Provider value={api}>{ui}</ApiContext.Provider>);
  return { api, ...result };
}

export function SeriesHarness({ initial }: { initial?: Partial<SeriesQuery> }) {
  const [query, setQuery] = useState<SeriesQuery>({ search: "", filter: "all", sort: "recentlyUpdated", ...initial });
  return <SeriesScreen query={query} setQuery={setQuery} goTo={() => undefined} />;
}

/** jsdom has no layout; give an element a scrollTop we control. */
export function fakeScroll(el: HTMLElement) {
  let value = 0;
  Object.defineProperty(el, "scrollTop", {
    configurable: true,
    get: () => value,
    set: (v: number) => {
      value = v;
    },
  });
  return (to: number) => {
    value = to;
    el.dispatchEvent(new Event("scroll"));
  };
}
