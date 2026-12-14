import { cleanup } from "@testing-library/react";
import { afterEach } from "vitest";
import { disposeMocks } from "./render";

afterEach(() => {
  cleanup();
  disposeMocks();
});
