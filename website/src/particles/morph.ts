import { motionPaused, subscribeMotion } from "~/lib/motion";
import {
  attribute,
  colorToken,
  createProgram,
  DOT,
  type Frame,
  mountScene,
  type Scene,
} from "./scene";
import { sampleShape, type Shape } from "./shapes";

const SECONDS = 1.5;
/** Share of a change that is spent waiting for the last particles to leave. */
const STAGGER = 0.4;

const VERTEX = `#version 300 es
precision highp float;
layout(location = 0) in vec4 a_seed;
layout(location = 1) in vec3 a_from;
layout(location = 2) in vec3 a_to;
uniform float u_progress;
uniform float u_time;
uniform float u_ratio;
uniform float u_scale;
uniform vec2 u_size;
uniform vec2 u_tilt;
uniform vec3 u_ink;
uniform vec3 u_accent;
out vec4 v_color;

const float TAU = 6.2831853;

void main() {
  float k = clamp((u_progress - a_seed.x * ${STAGGER}) / ${1 - STAGGER}, 0.0, 1.0);
  k = k * k * (3.0 - 2.0 * k);
  vec3 p = mix(a_from, a_to, k);
  // Swings out on the way and is back in place on arrival.
  p += sin(k * 3.14159265) * 0.42 * vec3(cos(a_seed.y * TAU), sin(a_seed.y * TAU), a_seed.z - 0.5);
  p.xy += 0.008 * vec2(sin(u_time * 0.9 + a_seed.y * TAU), cos(u_time * 0.7 + a_seed.z * TAU));

  // One particle in nine drifts around the shape instead of building it.
  float stray = step(0.89, a_seed.w);
  float orbit = a_seed.y * TAU + u_time * (0.05 + 0.08 * a_seed.z);
  p = mix(p, vec3(cos(orbit), sin(orbit), a_seed.z - 0.5) * (1.05 + 0.35 * a_seed.x), stray);

  float cy = cos(u_tilt.x), sy = sin(u_tilt.x), cx = cos(u_tilt.y), sx = sin(u_tilt.y);
  p = vec3(p.x * cy + p.z * sy, p.y, p.z * cy - p.x * sy);
  p = vec3(p.x, p.y * cx - p.z * sx, p.z * cx + p.y * sx);
  float near = 3.2 / (3.2 - p.z);

  gl_Position = vec4(p.xy * near * u_scale / u_size * 2.0, 0.0, 1.0);
  gl_PointSize = mix(1.4, 3.2, a_seed.z) * near * u_ratio;
  v_color = vec4(mix(u_accent, u_ink, step(0.62, a_seed.y)), mix(0.35, 0.95, a_seed.z) * (1.0 - 0.6 * stray));
}`;

/** How far the cloud leans towards a pointer `offset` into an axis of length `size`. */
const lean = (offset: number, size: number) =>
  Math.max(-1, Math.min(1, (offset / size) * 2 - 1)) * 0.38;

export interface Morph {
  show(shape: Shape): void;
  dispose(): void;
}

/** A cloud of particles that settles into one shape and regroups into the next. */
export function mountMorph(canvas: HTMLCanvasElement, first: Shape): Morph | undefined {
  const count = innerWidth < 768 ? 3200 : 7000;
  const shapes = new Map<Shape, Float32Array<ArrayBuffer>>();
  const points = (shape: Shape) => {
    let found = shapes.get(shape);
    if (!found) {
      found = sampleShape(shape, count);
      shapes.set(shape, found);
    }
    return found;
  };

  const seeds = Float32Array.from({ length: count * 4 }, Math.random);
  const still = matchMedia("(prefers-reduced-motion: reduce)");
  let shown = first;
  let from = Float32Array.from({ length: count * 3 }, () => (Math.random() - 0.5) * 3.4);
  let progress = 0;
  let stale = true;

  /** Where every particle is now, so an interrupted change continues from there. */
  function current() {
    const to = points(shown);
    return from.map((start, i) => {
      const delay = (seeds[Math.floor(i / 3) * 4] ?? 0) * STAGGER;
      const linear = Math.min(Math.max((progress - delay) / (1 - STAGGER), 0), 1);
      const eased = linear * linear * (3 - 2 * linear);
      return start + ((to[i] ?? 0) - start) * eased;
    });
  }

  const mounted = mountScene(canvas, (gl): Scene => {
    const program = createProgram(gl, VERTEX, DOT);
    // oxlint-disable-next-line react/rules-of-hooks -- WebGL, not a hook
    gl.useProgram(program);
    const uniform = (name: string) => gl.getUniformLocation(program, name);
    const at = {
      progress: uniform("u_progress"),
      time: uniform("u_time"),
      ratio: uniform("u_ratio"),
      scale: uniform("u_scale"),
      size: uniform("u_size"),
      tilt: uniform("u_tilt"),
      ink: uniform("u_ink"),
      accent: uniform("u_accent"),
    };
    attribute(gl, 0, 4, seeds);
    const buffers = [attribute(gl, 1, 3, from), attribute(gl, 2, 3, points(shown))] as const;
    stale = false;
    const tilt = { x: 0, y: 0 };

    return {
      resize({ width, height, ratio }: Frame) {
        gl.uniform2f(at.size, width, height);
        gl.uniform1f(at.ratio, ratio);
        gl.uniform1f(at.scale, Math.min(width, height) * 0.38);
        gl.uniform3fv(at.ink, colorToken(canvas, "--ink"));
        gl.uniform3fv(at.accent, colorToken(canvas, "--accent"));
      },
      draw({ time, delta, pointer, width, height }: Frame) {
        if (stale) {
          for (const [buffer, data] of [
            [buffers[0], from],
            [buffers[1], points(shown)],
          ] as const) {
            gl.bindBuffer(gl.ARRAY_BUFFER, buffer);
            gl.bufferSubData(gl.ARRAY_BUFFER, 0, data);
          }
          stale = false;
        }
        // Without motion the shape is simply there.
        progress = still.matches || motionPaused() ? 1 : Math.min(progress + delta / SECONDS, 1);
        const ease = 1 - Math.exp(-delta * 4);
        tilt.x +=
          ((pointer ? lean(pointer.x, width) : Math.sin(time * 0.35) * 0.3) - tilt.x) * ease;
        tilt.y += ((pointer ? lean(pointer.y, height) : 0) - tilt.y) * ease;
        gl.uniform2f(at.tilt, tilt.x, tilt.y);
        gl.uniform1f(at.progress, progress);
        gl.uniform1f(at.time, time);
        gl.drawArrays(gl.POINTS, 0, count);
      },
    };
  });
  if (!mounted) return undefined;
  // Pausing halfway through a change, or before the canvas is on screen, finishes the shape.
  const unsubscribe = subscribeMotion(mounted.refresh);

  return {
    show(shape) {
      if (shape === shown) return;
      from = current();
      shown = shape;
      stale = true;
      progress = 0;
      mounted.refresh();
    },
    dispose() {
      unsubscribe();
      mounted.dispose();
    },
  };
}
