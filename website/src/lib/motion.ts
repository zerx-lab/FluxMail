import { useSyncExternalStore } from "react";

let paused = false;
const listeners = new Set<() => void>();

export function subscribeMotion(listener: () => void) {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

export const motionPaused = () => paused;

export function toggleMotion() {
  paused = !paused;
  for (const listener of listeners) listener();
}

/** Whether the visitor stopped the background motion on this page. */
export const useMotionPaused = () =>
  useSyncExternalStore(subscribeMotion, motionPaused, () => false);
