import { useReducer, useSyncExternalStore } from "react";
import { useCopy } from "~/lib/copy";
import { AppIcon } from "./app-icon";

const KEY = "fluxmail-theme";
type Theme = "light" | "dark";

/** Inline script for the document head, so a chosen theme paints before hydration. */
export const themeScript = `try{var t=localStorage.getItem(${JSON.stringify(KEY)});if(t==="light"||t==="dark")document.documentElement.dataset.theme=t}catch(e){}`;

const subscribe = (onChange: () => void) => {
  const media = matchMedia("(prefers-color-scheme: dark)");
  media.addEventListener("change", onChange);
  return () => media.removeEventListener("change", onChange);
};

const readTheme = (): Theme => {
  const chosen = document.documentElement.dataset.theme;
  if (chosen === "light" || chosen === "dark") return chosen;
  return matchMedia("(prefers-color-scheme: dark)").matches ? "dark" : "light";
};

/** Switches the site between its light and dark palettes and remembers the choice. */
export function ThemeToggle() {
  const { theme } = useCopy();
  const current = useSyncExternalStore(subscribe, readTheme, () => "light" as const);
  const [, rerender] = useReducer((count: number) => count + 1, 0);
  const next: Theme = current === "dark" ? "light" : "dark";
  const label = next === "dark" ? theme.toDark : theme.toLight;
  return (
    <button
      type="button"
      onClick={() => {
        document.documentElement.dataset.theme = next;
        try {
          localStorage.setItem(KEY, next);
        } catch {
          // Private mode: the switch still works for this page.
        }
        rerender();
      }}
      aria-label={label}
      title={label}
      className="press grid size-9 place-items-center rounded-lg border border-line text-muted hover:bg-sunken hover:text-ink"
    >
      <AppIcon name={next === "dark" ? "moon" : "sun"} size={16} />
    </button>
  );
}
