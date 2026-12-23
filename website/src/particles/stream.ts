import {
  attribute,
  colorToken,
  createProgram,
  DOT,
  type Frame,
  mountScene,
  type Scene,
} from "./scene";

/** Upper bound of the streams the shader can hold. */
const MAX_STREAMS = 6;

// Positions depend only on the particle's seed and the time, so nothing is uploaded per frame.
const VERTEX = `#version 300 es
precision highp float;
layout(location = 0) in vec4 a_seed;
layout(location = 1) in float a_stream;
uniform vec2 u_path[${MAX_STREAMS * 4}];
uniform vec2 u_size;
uniform vec2 u_pointer;
uniform float u_force;
uniform float u_time;
uniform float u_ratio;
uniform float u_spread;
uniform vec3 u_from;
uniform vec3 u_to;
out vec4 v_color;

const float TAU = 6.2831853;

void main() {
  int i = int(a_stream) * 4;
  vec2 a = u_path[i], b = u_path[i + 1], c = u_path[i + 2], d = u_path[i + 3];

  float t = fract(a_seed.x + u_time * mix(0.045, 0.095, a_seed.y));
  float s = 1.0 - t;
  vec2 p = s * s * s * a + 3.0 * s * s * t * b + 3.0 * s * t * t * c + t * t * t * d;
  vec2 heading = 3.0 * s * s * (b - a) + 6.0 * s * t * (c - b) + 3.0 * t * t * (d - c);
  vec2 normal = normalize(vec2(-heading.y, heading.x) + vec2(1e-4));

  // Loose in the middle, gathered at both ends.
  float open = sin(t * 3.14159265);
  float ripple = sin(t * 7.0 + a_seed.x * TAU + u_time * 0.7) * 0.4;
  p += normal * (a_seed.z + ripple) * open * u_spread;

  vec2 away = p - u_pointer;
  float reach = length(away);
  p += away / max(reach, 1.0) * u_force * 46.0 * exp(-reach * reach / 9000.0);

  vec2 clip = p / u_size * 2.0 - 1.0;
  gl_Position = vec4(clip.x, -clip.y, 0.0, 1.0);
  gl_PointSize = mix(1.8, 4.6, a_seed.w * a_seed.w) * u_ratio;

  float visible = smoothstep(0.0, 0.1, t) * (1.0 - smoothstep(0.9, 1.0, t));
  v_color = vec4(mix(u_from, u_to, smoothstep(0.1, 0.75, t)), visible * mix(0.22, 0.8, a_seed.w));
}`;

interface Point {
  x: number;
  y: number;
}

/**
 * Particles flowing from every `[data-stream-source]` in `root` into `[data-stream-target]`:
 * many mailboxes, one window.
 */
export function mountStream(canvas: HTMLCanvasElement, root: HTMLElement) {
  return mountScene(canvas, (gl): Scene => {
    const count = innerWidth < 768 ? 1100 : 3800;
    const program = createProgram(gl, VERTEX, DOT);
    // oxlint-disable-next-line react/rules-of-hooks -- WebGL, not a hook
    gl.useProgram(program);
    const uniform = (name: string) => gl.getUniformLocation(program, name);
    const at = {
      path: uniform("u_path"),
      size: uniform("u_size"),
      pointer: uniform("u_pointer"),
      force: uniform("u_force"),
      time: uniform("u_time"),
      ratio: uniform("u_ratio"),
      spread: uniform("u_spread"),
      from: uniform("u_from"),
      to: uniform("u_to"),
    };

    const seeds = new Float32Array(count * 4);
    for (let i = 0; i < count; i++) {
      // The sum of three draws bunches the particles along the middle of a stream.
      const offset = ((Math.random() + Math.random() + Math.random()) / 1.5 - 1) * 1.1;
      seeds.set([Math.random(), Math.random(), offset, Math.random()], i * 4);
    }
    attribute(gl, 0, 4, seeds);

    let streams = 0;
    let force = 0;
    const pointer: Point = { x: 0, y: 0 };

    function assign(next: number) {
      streams = next;
      attribute(
        gl,
        1,
        1,
        Float32Array.from({ length: count }, (_, i) => i % streams),
      );
    }

    return {
      resize({ width, height, ratio }: Frame) {
        const path = measurePaths(canvas, root);
        if (path.length && path.length / 8 !== streams) assign(path.length / 8);
        gl.uniform2fv(at.path, path);
        gl.uniform2f(at.size, width, height);
        gl.uniform1f(at.ratio, ratio);
        gl.uniform1f(at.spread, Math.min(58, width * 0.05));
        gl.uniform3fv(at.from, colorToken(canvas, "--muted"));
        gl.uniform3fv(at.to, colorToken(canvas, "--accent"));
      },
      draw({ time, delta, pointer: target }: Frame) {
        if (!streams) return;
        const ease = 1 - Math.exp(-delta * 9);
        if (target) {
          // A pointer that just arrived pushes from where it is, not from where it left.
          if (force < 0.01) Object.assign(pointer, target);
          pointer.x += (target.x - pointer.x) * ease;
          pointer.y += (target.y - pointer.y) * ease;
        }
        force += ((target ? 1 : 0) - force) * ease;
        gl.uniform2f(at.pointer, pointer.x, pointer.y);
        gl.uniform1f(at.force, force);
        // Starts part way in, so the first picture already shows full streams.
        gl.uniform1f(at.time, time + 20);
        gl.drawArrays(gl.POINTS, 0, count);
      },
    };
  });
}

/** Four control points per stream, in CSS pixels from the canvas corner. */
function measurePaths(canvas: HTMLCanvasElement, root: HTMLElement) {
  const origin = canvas.getBoundingClientRect();
  const target = root.querySelector("[data-stream-target]")?.getBoundingClientRect();
  if (!target) return [];
  const middle = target.left + target.width / 2 - origin.left;
  const top = target.top - origin.top;

  return [...root.querySelectorAll("[data-stream-source]")]
    .map((source) => source.getBoundingClientRect())
    .filter((box) => box.width > 0)
    .slice(0, MAX_STREAMS)
    .flatMap((box) => {
      const x = box.left + box.width / 2 - origin.left;
      const y = box.top + box.height / 2 - origin.top;
      // Lands on its own side of the window, clear of the headline in the middle.
      const landing = middle + (x - middle) * 0.62;
      const drop = top + 28 - y;
      return [
        x,
        y,
        x + (landing - x) * 0.1,
        y + drop * 0.55,
        landing,
        y + drop * 0.6,
        landing,
        y + drop,
      ];
    });
}
