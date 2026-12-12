import { computed, ErrorBoundary, type Component } from "nsh";
import { ExtensionHost } from "fluxmail/native";

/** A trusted contribution inside this bundle, not an independent security principal. */
export interface UiModule {
  readonly id: string;
  readonly version: number;
  readonly minApi: number;
  readonly requires?: Readonly<Record<string, number>>;
  readonly enabled?: () => boolean;
  readonly component: Component;
}

// Dependencies precede consumers. A missing, disabled, ambiguous or cyclic
// dependency excludes only its branch, never the native shell.
function resolve(modules: readonly UiModule[], api: number): UiModule[] {
  const catalog = new Map<string, UiModule | null>();
  for (const entry of modules) {
    catalog.set(entry.id, catalog.has(entry.id) ? null : entry);
  }
  const seen = new Set<string>();
  const active = new Map<string, UiModule>();
  function visit(id: string): UiModule | undefined {
    if (seen.has(id)) return active.get(id);
    seen.add(id);
    const entry = catalog.get(id);
    if (!entry || entry.minApi > api || entry.enabled?.() === false) return;
    for (const [name, minimum] of Object.entries(entry.requires ?? {})) {
      const dependency = visit(name);
      if (!dependency || dependency.version < minimum) return;
    }
    active.set(id, entry);
    return entry;
  }
  for (const id of catalog.keys()) visit(id);
  return [...active.values()];
}

/** Keep siblings mounted while one module is disabled or upgraded. */
export function ModuleHost(props: { modules: readonly UiModule[] }) {
  const api = ExtensionHost.apiVersion();
  const active = computed(() => resolve(props.modules, api));
  return (
    <Each of={active()} key={(entry) => `${entry.id}:${entry.version}`}>
      {(entry) => {
        const Contribution = entry().component;
        return (
          <ErrorBoundary fallback={(error: unknown) => {
            console.warn(`FluxMail module ${entry().id} stopped`, error);
            return null;
          }}>
            <Contribution />
          </ErrorBoundary>
        );
      }}
    </Each>
  );
}
