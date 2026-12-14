import {
  useCallback,
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
  type KeyboardEvent,
  type MouseEvent,
  type ReactNode,
} from "react";

export interface MenuItem {
  label: string;
  onSelect: () => void;
}

/** Space kept between the menu and the window edge. */
const EDGE = 4;
const NOT_TEXT_INPUTS = new Set(["checkbox", "radio", "range", "button", "submit", "reset", "file", "color", "image"]);

/** Text fields keep the system menu (copy, paste, spelling). */
function isTextField(target: EventTarget | null): boolean {
  if (!(target instanceof Element)) return false;
  const field = target.closest("input, textarea");
  if (!field) return false;
  return field instanceof HTMLTextAreaElement || !NOT_TEXT_INPUTS.has((field as HTMLInputElement).type);
}

/** Stops the WebView's own right-click menu everywhere except in text fields. Returns the undo function. */
export function blockDefaultContextMenu(doc: Document): () => void {
  const onContextMenu = (e: Event) => {
    if (!isTextField(e.target)) e.preventDefault();
  };
  doc.addEventListener("contextmenu", onContextMenu);
  return () => doc.removeEventListener("contextmenu", onContextMenu);
}

interface OpenMenu {
  x: number;
  y: number;
  items: MenuItem[];
  /** Gets focus back when the menu closes. */
  origin: HTMLElement | null;
  seq: number;
}

/**
 * One menu per screen. `bind(items)` gives a row the handlers that open it: right-click, the
 * Menu key and Shift+F10. Render `node` once, outside the rows.
 */
export function useContextMenu() {
  const [open, setOpen] = useState<OpenMenu | null>(null);
  const seq = useRef(0);
  const close = useCallback(() => setOpen(null), []);

  const show = (row: HTMLElement, items: MenuItem[], point: { x: number; y: number } | null) => {
    if (!items.length) return;
    const active = document.activeElement;
    const origin =
      active instanceof HTMLElement && row.contains(active)
        ? active
        : (row.querySelector<HTMLElement>("button:not([disabled])") ?? null);
    if (!point) {
      const rect = (origin ?? row).getBoundingClientRect();
      point = { x: rect.left, y: rect.bottom };
    }
    setOpen({ ...point, items, origin, seq: ++seq.current });
  };

  const bind = (items: () => MenuItem[]) => ({
    onContextMenu: (e: MouseEvent<HTMLElement>) => {
      e.preventDefault();
      // A menu opened from the keyboard arrives without a pointer position.
      const fromKeyboard = e.clientX === 0 && e.clientY === 0;
      show(e.currentTarget, items(), fromKeyboard ? null : { x: e.clientX, y: e.clientY });
    },
    onKeyDown: (e: KeyboardEvent<HTMLElement>) => {
      if (e.key !== "ContextMenu" && !(e.key === "F10" && e.shiftKey)) return;
      e.preventDefault();
      show(e.currentTarget, items(), null);
    },
  });

  // A new key per opening: each menu starts with its own position and focus.
  const node: ReactNode = open ? <ContextMenu key={open.seq} menu={open} onClose={close} /> : null;
  return { bind, node };
}

function ContextMenu({ menu, onClose }: { menu: OpenMenu; onClose: () => void }) {
  const ref = useRef<HTMLDivElement>(null);
  const [pos, setPos] = useState({ left: menu.x, top: menu.y });

  const buttons = () => [...(ref.current?.querySelectorAll<HTMLButtonElement>('[role="menuitem"]') ?? [])];

  // Keep the whole menu inside the window, then put focus on the first item.
  useLayoutEffect(() => {
    const el = ref.current;
    if (!el) return;
    const { width, height } = el.getBoundingClientRect();
    setPos({
      left: Math.max(EDGE, Math.min(menu.x, window.innerWidth - width - EDGE)),
      top: Math.max(EDGE, Math.min(menu.y, window.innerHeight - height - EDGE)),
    });
    buttons()[0]?.focus({ preventScroll: true });
  }, [menu.x, menu.y]);

  const dismiss = useCallback(() => {
    // Hand focus back only if the menu still has it, so a click elsewhere keeps its own target.
    const active = document.activeElement;
    if (!active || active === document.body || ref.current?.contains(active)) {
      menu.origin?.focus({ preventScroll: true });
    }
    onClose();
  }, [menu.origin, onClose]);

  useEffect(() => {
    const onMouseDown = (e: Event) => {
      if (!ref.current?.contains(e.target as Node)) dismiss();
    };
    document.addEventListener("mousedown", onMouseDown, true);
    window.addEventListener("scroll", dismiss, true);
    window.addEventListener("resize", dismiss);
    window.addEventListener("blur", dismiss);
    return () => {
      document.removeEventListener("mousedown", onMouseDown, true);
      window.removeEventListener("scroll", dismiss, true);
      window.removeEventListener("resize", dismiss);
      window.removeEventListener("blur", dismiss);
    };
  }, [dismiss]);

  const onKeyDown = (e: KeyboardEvent<HTMLDivElement>) => {
    const all = buttons();
    const at = all.indexOf(document.activeElement as HTMLButtonElement);
    const to: Record<string, number> = {
      ArrowDown: (at + 1) % all.length,
      ArrowUp: (at - 1 + all.length) % all.length,
      Home: 0,
      End: all.length - 1,
    };
    if (e.key in to) {
      e.preventDefault();
      all[to[e.key]]?.focus();
    } else if (e.key === "Escape" || e.key === "Tab") {
      e.preventDefault();
      dismiss();
    }
    // Keys pressed in the menu are not for the row underneath.
    e.stopPropagation();
  };

  return (
    <div className="menu" role="menu" ref={ref} style={pos} onKeyDown={onKeyDown}>
      {menu.items.map((item) => (
        <button
          type="button"
          role="menuitem"
          tabIndex={-1}
          key={item.label}
          onClick={() => {
            dismiss();
            item.onSelect();
          }}
        >
          {item.label}
        </button>
      ))}
    </div>
  );
}
