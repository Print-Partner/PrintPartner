import { useEffect, useId, useRef, useState, type KeyboardEvent, type RefObject } from "react";
import type { FilterOption } from "./queueFilters";

type Choice = { key: string | undefined; text: string };

const ITEMS = '[role="menuitemradio"], [role="menuitem"]';

function itemNodes(menu: HTMLElement | null): HTMLElement[] {
  return [...(menu?.querySelectorAll<HTMLElement>(ITEMS) ?? [])];
}

/** Focuses the item at `index`, wrapping, so -1 is the last item. */
function focusItem(menu: HTMLElement | null, index: number) {
  const nodes = itemNodes(menu);
  if (nodes.length > 0) nodes[(index + nodes.length) % nodes.length]?.focus();
}

/**
 * A filter control: a button that opens a menu of radio items, "All" first and then one
 * per value with its count. Arrow keys, Home and End move between items; Enter or Space
 * picks; Escape closes and returns focus to the button.
 */
export function FilterMenu({
  label,
  allText,
  options,
  active,
  buttonRef,
  onOpen,
  onPick,
}: {
  label: string;
  allText: string;
  /** "loading" while the values are still being read. */
  options: readonly FilterOption[] | "loading";
  active: string | undefined;
  buttonRef: RefObject<HTMLButtonElement | null>;
  onOpen?: () => void;
  onPick: (key: string | undefined) => void;
}) {
  /** Closed, or open with the index of the item to focus first. */
  const [openAt, setOpenAt] = useState<number | null>(null);
  const menuId = useId();
  const menuRef = useRef<HTMLDivElement | null>(null);
  const choices: Choice[] =
    options === "loading"
      ? []
      : [
          { key: undefined, text: allText },
          ...options.map((option) => ({ key: option.key, text: `${option.label} (${option.count})` })),
        ];
  const activeText = options === "loading" ? undefined : options.find((o) => o.key === active)?.label;
  const selectedIndex = Math.max(
    0,
    choices.findIndex((choice) => choice.key === active),
  );

  const open = openAt !== null;
  const loading = options === "loading";
  // openAt changes only when the menu opens or closes, so focus moves on open and when the
  // values arrive, never as counts change.
  useEffect(() => {
    if (openAt !== null) focusItem(menuRef.current, openAt);
  }, [openAt, loading]);

  const show = (index: number) => {
    onOpen?.();
    setOpenAt(index);
  };
  const close = (refocus: boolean) => {
    setOpenAt(null);
    if (refocus) buttonRef.current?.focus();
  };
  const pick = (key: string | undefined) => {
    close(true);
    if (key !== active) onPick(key);
  };

  const onButtonKey = (event: KeyboardEvent) => {
    if (event.key === "ArrowDown" || event.key === "ArrowUp") {
      event.preventDefault();
      show(event.key === "ArrowUp" ? -1 : selectedIndex);
    }
  };
  const onMenuKey = (event: KeyboardEvent) => {
    const index = itemNodes(menuRef.current).indexOf(document.activeElement as HTMLElement);
    switch (event.key) {
      case "ArrowDown":
        event.preventDefault();
        focusItem(menuRef.current, index + 1);
        break;
      case "ArrowUp":
        event.preventDefault();
        focusItem(menuRef.current, index - 1);
        break;
      case "Home":
        event.preventDefault();
        focusItem(menuRef.current, 0);
        break;
      case "End":
        event.preventDefault();
        focusItem(menuRef.current, -1);
        break;
      case "Escape":
        event.preventDefault();
        close(true);
        break;
      case "Tab":
        close(false);
        break;
      case "Enter":
      case " ": {
        event.preventDefault();
        const choice = choices[index];
        if (choice) pick(choice.key);
        break;
      }
    }
  };

  return (
    <div
      className="pp-filter"
      onBlur={(event) => {
        if (open && !event.currentTarget.contains(event.relatedTarget as Node | null)) setOpenAt(null);
      }}
    >
      <button
        ref={buttonRef}
        type="button"
        className="pp-button pp-filter-button"
        aria-haspopup="menu"
        aria-expanded={open}
        aria-controls={open ? menuId : undefined}
        data-active={active !== undefined || undefined}
        onClick={() => (open ? close(false) : show(selectedIndex))}
        onKeyDown={onButtonKey}
      >
        {activeText === undefined ? label : `${label}: ${activeText}`}
      </button>
      {open && (
        <div
          ref={menuRef}
          id={menuId}
          role="menu"
          aria-label={label}
          tabIndex={-1}
          className="pp-filter-menu"
          onKeyDown={onMenuKey}
        >
          {options === "loading" ? (
            <div role="menuitem" aria-disabled="true" tabIndex={-1} className="pp-filter-item">
              Loading {label.toLowerCase()}s
            </div>
          ) : (
            choices.map((choice) => (
              <div
                key={choice.key ?? "all"}
                role="menuitemradio"
                aria-checked={choice.key === active}
                tabIndex={-1}
                className="pp-filter-item"
                onClick={() => pick(choice.key)}
              >
                {choice.text}
              </div>
            ))
          )}
        </div>
      )}
    </div>
  );
}
