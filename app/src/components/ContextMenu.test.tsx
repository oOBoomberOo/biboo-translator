import { act, fireEvent, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import { App } from "../App";
import { renderWithApi } from "../test/render";
import { useContextMenu } from "./ContextMenu";

function Harness({ onSelect }: { onSelect: (label: string) => void }) {
  const menu = useContextMenu();
  const items = () => ["Open", "Rename", "Remove"].map((label) => ({ label, onSelect: () => onSelect(label) }));
  return (
    <>
      <ul>
        <li data-testid="row" {...menu.bind(items)}>
          <input type="checkbox" aria-label="Pick row" />
          <button type="button">Row action</button>
        </li>
      </ul>
      <button type="button">Elsewhere</button>
      {menu.node}
    </>
  );
}

const setup = () => {
  const onSelect = vi.fn();
  render(<Harness onSelect={onSelect} />);
  const row = screen.getByTestId("row");
  const rowButton = screen.getByRole("button", { name: "Row action" });
  return { onSelect, row, rowButton, user: userEvent.setup() };
};
const focused = () => document.activeElement?.textContent;

afterEach(() => vi.restoreAllMocks());

describe("Default right-click menu", () => {
  it("is suppressed everywhere except in text fields", async () => {
    const user = userEvent.setup();
    renderWithApi(<App />);
    await user.click(await screen.findByRole("button", { name: "Series" }));
    await screen.findByText("Spy x Family");

    // fireEvent returns false when the event's default action was prevented.
    expect(fireEvent.contextMenu(screen.getByRole("navigation"))).toBe(false);
    expect(fireEvent.contextMenu(screen.getByRole("heading", { name: "Series" }))).toBe(false);
    expect(fireEvent.contextMenu(screen.getByRole("combobox", { name: "Sort" }))).toBe(false);
    expect(fireEvent.contextMenu(document.body)).toBe(false);
    expect(fireEvent.contextMenu(screen.getByRole("searchbox", { name: "Search series" }))).toBe(true);

    const textarea = document.body.appendChild(document.createElement("textarea"));
    expect(fireEvent.contextMenu(textarea)).toBe(true);
    textarea.remove();
  });
});

describe("Row menu", () => {
  it("opens at the pointer on right-click with menu roles and focus on the first item", () => {
    const { row } = setup();
    expect(screen.queryByRole("menu")).toBeNull();

    expect(fireEvent.contextMenu(row, { clientX: 120, clientY: 80 })).toBe(false);
    const menu = screen.getByRole("menu");
    expect(menu.style.left).toBe("120px");
    expect(menu.style.top).toBe("80px");
    expect(screen.getAllByRole("menuitem").map((i) => i.textContent)).toEqual(["Open", "Rename", "Remove"]);
    expect(focused()).toBe("Open");
  });

  it("stays inside the window when opened near the right and bottom edges", () => {
    const { row } = setup();
    vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockImplementation(function (this: HTMLElement) {
      const size = this.getAttribute("role") === "menu" ? { width: 200, height: 150 } : { width: 0, height: 0 };
      return { ...size, left: 0, top: 0, right: 0, bottom: 0, x: 0, y: 0, toJSON: () => ({}) };
    });

    fireEvent.contextMenu(row, { clientX: window.innerWidth - 10, clientY: window.innerHeight - 10 });
    const menu = screen.getByRole("menu");
    expect(menu.style.left).toBe(`${window.innerWidth - 200 - 4}px`);
    expect(menu.style.top).toBe(`${window.innerHeight - 150 - 4}px`);
  });

  it("moves with the arrow keys, Home and End, and Enter runs the item", async () => {
    const { row, user, onSelect } = setup();
    fireEvent.contextMenu(row, { clientX: 10, clientY: 10 });

    await user.keyboard("{ArrowDown}");
    expect(focused()).toBe("Rename");
    await user.keyboard("{ArrowDown}{ArrowDown}");
    expect(focused()).toBe("Open"); // wraps
    await user.keyboard("{ArrowUp}");
    expect(focused()).toBe("Remove");
    await user.keyboard("{Home}");
    expect(focused()).toBe("Open");
    await user.keyboard("{End}");
    expect(focused()).toBe("Remove");
    await user.keyboard("{ArrowUp}{Enter}");

    expect(onSelect.mock.calls).toEqual([["Rename"]]);
    expect(screen.queryByRole("menu")).toBeNull();
  });

  it("opens from the Menu key and from Shift+F10 on a focused row, and Escape gives focus back", async () => {
    const { rowButton, user, onSelect } = setup();
    rowButton.focus();

    await user.keyboard("{ContextMenu}");
    expect(screen.getByRole("menu")).toBeTruthy();
    expect(focused()).toBe("Open");
    await user.keyboard("{Escape}");
    expect(screen.queryByRole("menu")).toBeNull();
    expect(document.activeElement).toBe(rowButton);

    await user.keyboard("{Shift>}{F10}{/Shift}");
    expect(screen.getByRole("menu")).toBeTruthy();
    await user.keyboard("{Enter}");
    expect(onSelect.mock.calls).toEqual([["Open"]]);
    expect(document.activeElement).toBe(rowButton);

    // F10 alone is not a menu key.
    await user.keyboard("{F10}");
    expect(screen.queryByRole("menu")).toBeNull();
  });

  it("gives focus back to the row after a right-click when nothing in the row had focus", async () => {
    const { row, rowButton, user } = setup();
    fireEvent.contextMenu(row, { clientX: 10, clientY: 10 });
    await user.keyboard("{Escape}");
    expect(document.activeElement).toBe(rowButton);
  });

  it("closes on a click outside, on scroll and when the window loses focus, without running an item", async () => {
    const { row, user, onSelect } = setup();
    const open = () => fireEvent.contextMenu(row, { clientX: 10, clientY: 10 });

    open();
    await user.click(screen.getByRole("button", { name: "Elsewhere" }));
    expect(screen.queryByRole("menu")).toBeNull();

    open();
    expect(screen.getByRole("menu")).toBeTruthy();
    act(() => void document.dispatchEvent(new Event("scroll")));
    expect(screen.queryByRole("menu")).toBeNull();

    open();
    expect(screen.getByRole("menu")).toBeTruthy();
    act(() => void window.dispatchEvent(new Event("blur")));
    expect(screen.queryByRole("menu")).toBeNull();

    // A press inside the menu is not "outside".
    open();
    fireEvent.mouseDown(screen.getByRole("menuitem", { name: "Remove" }));
    expect(screen.getByRole("menu")).toBeTruthy();
    expect(onSelect).not.toHaveBeenCalled();
  });
});
