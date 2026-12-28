import { createServerFn } from "@tanstack/react-start";
import { getRequestHeader } from "@tanstack/react-start/server";
import {
  detectPlatform,
  LATEST_MANIFEST,
  parseMirrorManifest,
  type ReleaseState,
} from "./release";

const FRESH_MS = 5 * 60_000;
let cached: { at: number; value: ReleaseState } | undefined;

async function readRelease(): Promise<ReleaseState> {
  try {
    const response = await fetch(LATEST_MANIFEST, { signal: AbortSignal.timeout(4000) });
    const release = response.ok ? parseMirrorManifest(await response.json()) : undefined;
    if (release) return { state: "ready", release };
    console.error(`release manifest is not usable (HTTP ${response.status})`);
  } catch (error) {
    console.error("release manifest could not be read", error);
  }
  return { state: "unavailable" };
}

export const getRelease = createServerFn({ method: "GET" }).handler(async () => {
  if (!cached || Date.now() - cached.at > FRESH_MS) {
    const value = await readRelease();
    // A failed read is not kept, so the next visitor tries again.
    if (value.state === "unavailable") return value;
    cached = { at: Date.now(), value };
  }
  return cached.value;
});

export const getVisitorPlatform = createServerFn({ method: "GET" }).handler(
  () => detectPlatform(getRequestHeader("user-agent") ?? "") ?? null,
);
