import { useEffect, useState } from "react";
import { platformLine } from "~/content/site";
import { useCopy } from "~/lib/copy";
import { useMotionPaused } from "~/lib/motion";
import { MorphCanvas, MotionToggle } from "./particle-canvas";

const shapes = ["mark", "envelope", "plane"] as const;
const SHAPE_MS = 4500;

/** The download page until the first release: particles that keep folding into something new. */
export function ComingSoon() {
  const { download } = useCopy();
  const paused = useMotionPaused();
  const [index, setIndex] = useState(0);

  useEffect(() => {
    if (paused || matchMedia("(prefers-reduced-motion: reduce)").matches) return undefined;
    const timer = setInterval(() => setIndex((shown) => (shown + 1) % shapes.length), SHAPE_MS);
    return () => clearInterval(timer);
  }, [paused]);

  return (
    <section className="night relative flex min-h-[calc(100svh-4rem)] flex-col bg-paper bg-[radial-gradient(60%_55%_at_50%_38%,var(--wash),transparent)] text-center text-ink">
      <div className="relative min-h-72 flex-1 mask-y-from-85%">
        <MorphCanvas shape={shapes[index] ?? shapes[0]} />
      </div>
      <div className="shell flex flex-col items-center pb-14 md:pb-20">
        <h1 className="text-display">{download.soon}</h1>
        <p className="mt-5 text-lg text-muted md:text-xl">{download.soonLead}</p>
        <p className="mt-3 font-mono text-xs tracking-[0.14em] text-muted uppercase">{platformLine}</p>
        <p className="mt-2 text-sm text-muted">{download.mobile}</p>
        <MotionToggle className="mt-8" />
      </div>
    </section>
  );
}
