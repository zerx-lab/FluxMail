import { useEffect, useRef, useState } from "react";
import { useCopy } from "~/lib/copy";
import { toggleMotion, useMotionPaused } from "~/lib/motion";
import type { Morph } from "~/particles/morph";
import type { Shape } from "~/particles/shapes";

const canvasClass = "particles pointer-events-none absolute inset-0 size-full";

/** Decoration is not worth a visitor's limited data. */
const savesData = () =>
  "connection" in navigator &&
  (navigator.connection as { saveData?: boolean } | undefined)?.saveData === true;

/** Runs once the browser has nothing better to do, so the first screen is never held up. */
function whenIdle(run: () => void) {
  if ("requestIdleCallback" in window) {
    const id = requestIdleCallback(run, { timeout: 2500 });
    return () => cancelIdleCallback(id);
  }
  const id = setTimeout(run, 400);
  return () => clearTimeout(id);
}

/** Streams from the mailboxes around it into the product window. Fills its section. */
export function StreamCanvas() {
  const canvas = useRef<HTMLCanvasElement>(null);
  const [ready, setReady] = useState(false);

  useEffect(() => {
    if (savesData()) return undefined;
    let dispose: (() => void) | undefined;
    let left = false;
    const cancel = whenIdle(() => {
      void import("~/particles/stream").then(({ mountStream }) => {
        const root = canvas.current?.parentElement;
        if (left || !canvas.current || !root) return;
        const mounted = mountStream(canvas.current, root);
        dispose = mounted?.dispose;
        setReady(Boolean(mounted));
      });
    });
    return () => {
      left = true;
      cancel();
      dispose?.();
    };
  }, []);

  return (
    <canvas
      ref={canvas}
      aria-hidden="true"
      data-ready={ready || undefined}
      className={canvasClass}
    />
  );
}

/** A particle cloud in the given shape. Loads when it is about to scroll into view. */
export function MorphCanvas({ shape }: { shape: Shape }) {
  const canvas = useRef<HTMLCanvasElement>(null);
  const morph = useRef<Morph>(undefined);
  const wanted = useRef(shape);
  const [ready, setReady] = useState(false);

  useEffect(() => {
    wanted.current = shape;
    morph.current?.show(shape);
  }, [shape]);

  useEffect(() => {
    if (!canvas.current || savesData()) return undefined;
    let left = false;
    const near = new IntersectionObserver(
      ([entry]) => {
        if (!entry?.isIntersecting) return;
        near.disconnect();
        void import("~/particles/morph").then(({ mountMorph }) => {
          if (left || !canvas.current) return;
          morph.current = mountMorph(canvas.current, wanted.current);
          setReady(Boolean(morph.current));
        });
      },
      { rootMargin: "300px" },
    );
    near.observe(canvas.current);
    return () => {
      left = true;
      near.disconnect();
      morph.current?.dispose();
      morph.current = undefined;
    };
  }, []);

  return (
    <canvas
      ref={canvas}
      aria-hidden="true"
      data-ready={ready || undefined}
      className={canvasClass}
    />
  );
}

/** Stops and resumes the particles. Hidden when the system already asks for less motion. */
export function MotionToggle({ className = "" }: { className?: string }) {
  const paused = useMotionPaused();
  const { motion } = useCopy();
  return (
    <button
      type="button"
      onClick={toggleMotion}
      className={`press inline-flex min-h-9 items-center gap-2 rounded-full border border-line bg-card/70 px-3.5 text-sm text-muted hover:text-ink motion-reduce:hidden ${className}`}
    >
      <svg width="10" height="10" viewBox="0 0 10 10" fill="currentColor" aria-hidden="true">
        <path d={paused ? "M2 0.5v9l7-4.5z" : "M1.5 0.5h2.5v9H1.5zM6 0.5h2.5v9H6z"} />
      </svg>
      {paused ? motion.play : motion.pause}
    </button>
  );
}
