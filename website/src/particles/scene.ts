import { motionPaused, subscribeMotion } from "~/lib/motion";

export interface Frame {
  /** Seconds of motion so far. Stands still while the scene is paused. */
  time: number;
  delta: number;
  /** CSS pixels. */
  width: number;
  height: number;
  ratio: number;
  /** Pointer in CSS pixels from the canvas corner, absent when it is elsewhere. */
  pointer: { x: number; y: number } | undefined;
}

export interface Scene {
  resize(frame: Frame): void;
  draw(frame: Frame): void;
}

export interface MountedScene {
  /** Draws once even while motion is stopped. */
  refresh(): void;
  dispose(): void;
}

const MAX_RATIO = 2;

/**
 * Runs a scene on a canvas. Frames are only drawn while the canvas is on screen, the tab is
 * visible, and the visitor accepts motion; otherwise the last picture stays.
 */
export function mountScene(
  canvas: HTMLCanvasElement,
  create: (gl: WebGL2RenderingContext) => Scene,
): MountedScene | undefined {
  const context = canvas.getContext("webgl2", {
    alpha: true,
    antialias: false,
    depth: false,
    powerPreference: "low-power",
  });
  if (!context) return undefined;
  const gl = context;

  const still = matchMedia("(prefers-reduced-motion: reduce)");
  const dark = matchMedia("(prefers-color-scheme: dark)");
  const abort = new AbortController();
  const { signal } = abort;

  let scene = create(gl);
  let request = 0;
  let last = 0;
  let onScreen = false;
  let lost = false;
  let pointer: { x: number; y: number } | undefined;
  const frame: Frame = { time: 0, delta: 0, width: 0, height: 0, ratio: 1, pointer: undefined };

  const running = () => onScreen && !lost && !document.hidden && !still.matches && !motionPaused();

  function paint() {
    if (lost || !frame.width) return;
    if (pointer) {
      const box = canvas.getBoundingClientRect();
      frame.pointer = { x: pointer.x - box.left, y: pointer.y - box.top };
    } else {
      frame.pointer = undefined;
    }
    gl.viewport(0, 0, canvas.width, canvas.height);
    gl.clearColor(0, 0, 0, 0);
    gl.clear(gl.COLOR_BUFFER_BIT);
    scene.draw(frame);
  }

  function tick(now: number) {
    request = 0;
    // A long gap means the scene was off screen: continue where it stopped.
    frame.delta = last ? Math.min((now - last) / 1000, 0.05) : 0;
    frame.time += frame.delta;
    last = now;
    paint();
    schedule();
  }

  function schedule() {
    if (running()) {
      request ||= requestAnimationFrame(tick);
    } else {
      cancelAnimationFrame(request);
      request = 0;
      last = 0;
    }
  }

  function refresh() {
    frame.delta = 0;
    if (!running()) paint();
  }

  function measure() {
    frame.width = canvas.clientWidth;
    frame.height = canvas.clientHeight;
    frame.ratio = Math.min(devicePixelRatio, MAX_RATIO);
    canvas.width = Math.round(frame.width * frame.ratio);
    canvas.height = Math.round(frame.height * frame.ratio);
    if (lost || !frame.width) return;
    scene.resize(frame);
    // Resizing clears the canvas, so it is painted again right away.
    paint();
  }

  const sizes = new ResizeObserver(measure);
  sizes.observe(canvas);
  const visibility = new IntersectionObserver(([entry]) => {
    onScreen = entry?.isIntersecting ?? false;
    schedule();
  });
  visibility.observe(canvas);

  document.addEventListener("visibilitychange", schedule, { signal });
  still.addEventListener("change", schedule, { signal });
  dark.addEventListener("change", measure, { signal });
  const unsubscribe = subscribeMotion(schedule);

  window.addEventListener(
    "pointermove",
    (event) => {
      pointer = event.pointerType === "mouse" ? { x: event.clientX, y: event.clientY } : undefined;
    },
    { passive: true, signal },
  );
  document.documentElement.addEventListener("pointerleave", () => (pointer = undefined), {
    signal,
  });

  canvas.addEventListener(
    "webglcontextlost",
    (event) => {
      event.preventDefault();
      lost = true;
      schedule();
    },
    { signal },
  );
  canvas.addEventListener(
    "webglcontextrestored",
    () => {
      lost = false;
      scene = create(gl);
      measure();
      schedule();
    },
    { signal },
  );

  return {
    refresh,
    dispose() {
      abort.abort();
      unsubscribe();
      sizes.disconnect();
      visibility.disconnect();
      cancelAnimationFrame(request);
      gl.getExtension("WEBGL_lose_context")?.loseContext();
    },
  };
}

export function createProgram(gl: WebGL2RenderingContext, vertex: string, fragment: string) {
  const program = gl.createProgram();
  for (const [type, source] of [
    [gl.VERTEX_SHADER, vertex],
    [gl.FRAGMENT_SHADER, fragment],
  ] as const) {
    const shader = gl.createShader(type);
    if (!shader) continue;
    gl.shaderSource(shader, source);
    gl.compileShader(shader);
    gl.attachShader(program, shader);
  }
  gl.linkProgram(program);
  if (!gl.getProgramParameter(program, gl.LINK_STATUS) && !gl.isContextLost()) {
    throw new Error(`particle shader: ${gl.getProgramInfoLog(program)}`);
  }
  // Colors leave the shaders already multiplied by their alpha.
  gl.enable(gl.BLEND);
  gl.blendFunc(gl.ONE, gl.ONE_MINUS_SRC_ALPHA);
  return program;
}

/** Fills a float attribute and returns its buffer. */
export function attribute(
  gl: WebGL2RenderingContext,
  location: number,
  size: number,
  data: Float32Array<ArrayBuffer>,
) {
  const buffer = gl.createBuffer();
  gl.bindBuffer(gl.ARRAY_BUFFER, buffer);
  gl.bufferData(gl.ARRAY_BUFFER, data, gl.STATIC_DRAW);
  gl.enableVertexAttribArray(location);
  gl.vertexAttribPointer(location, size, gl.FLOAT, false, 0, 0);
  return buffer;
}

/** A `#rrggbb` custom property as red, green and blue from 0 to 1. */
export function colorToken(element: Element, name: string): [number, number, number] {
  const value = Number.parseInt(
    getComputedStyle(element).getPropertyValue(name).trim().slice(1),
    16,
  );
  return [((value >> 16) & 255) / 255, ((value >> 8) & 255) / 255, (value & 255) / 255];
}

/** One soft round dot per particle. */
export const DOT = `#version 300 es
precision mediump float;
in vec4 v_color;
out vec4 color;
void main() {
  float edge = 1.0 - smoothstep(0.3, 0.5, length(gl_PointCoord - 0.5));
  float alpha = v_color.a * edge;
  color = vec4(v_color.rgb * alpha, alpha);
}`;
