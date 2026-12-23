export type Shape = "lock" | "shield" | "envelope" | "mark" | "plane";

const SIZE = 240;

type Draw = (pen: CanvasRenderingContext2D) => void;

/** Outlines are opaque and faces faint, so particles gather along the edges. */
const face = (pen: CanvasRenderingContext2D, path: Path2D) => {
  pen.globalAlpha = 0.16;
  pen.fill(path);
  pen.globalAlpha = 1;
  pen.stroke(path);
};

const drawings: Record<Shape, Draw> = {
  lock(pen) {
    pen.stroke(new Path2D("M78 108V78a42 42 0 0 1 84 0v30"));
    const body = new Path2D();
    body.roundRect(52, 108, 136, 104, 18);
    face(pen, body);
    pen.stroke(new Path2D("M112 148a8 8 0 1 0 16 0a8 8 0 1 0-16 0M120 158v22"));
  },
  shield(pen) {
    face(pen, new Path2D("M120 24 200 54V112C200 164 166 200 120 218 74 200 40 164 40 112V54Z"));
    pen.stroke(new Path2D("M86 118 110 143 156 94"));
  },
  envelope(pen) {
    const body = new Path2D();
    body.roundRect(24, 58, 192, 128, 16);
    face(pen, body);
    pen.stroke(new Path2D("M30 68 108 128Q120 137 132 128L210 68"));
    pen.stroke(new Path2D("M32 178 92 124M208 178 148 124"));
  },
  /** The folded M of the logo, from `public/logo.svg`. */
  mark(pen) {
    const scale = 0.27;
    pen.translate(120 - 510 * scale, 120 - 512 * scale);
    pen.scale(scale, scale);
    pen.lineWidth /= scale;
    for (const fold of [
      "M228 352 142 749Q136 776 163 776H224C291 776 326 746 340 683L379 506Z",
      "M878 343 802 685C788 748 753 776 686 776H625Q598 776 604 749L685 384Z",
      "M228 352C244 278 310 258 362 310L532 480 413 644 390 638 270 518C226 474 211 429 225 366Z",
      "M430 518 762 269C826 221 896 262 878 343 869 383 844 415 804 445L534 647C486 683 434 682 390 638 365 613 381 555 430 518Z",
    ]) {
      face(pen, new Path2D(fold));
    }
  },
  plane(pen) {
    face(pen, new Path2D("M218 28 24 100 100 138Z"));
    face(pen, new Path2D("M218 28 100 138 140 216Z"));
  },
};

/** `count` points on a shape as x, y, z, each from about -1 to 1. */
export function sampleShape(shape: Shape, count: number): Float32Array<ArrayBuffer> {
  const canvas = document.createElement("canvas");
  canvas.width = SIZE;
  canvas.height = SIZE;
  const points = new Float32Array(count * 3);
  const pen = canvas.getContext("2d", { willReadFrequently: true });
  if (!pen) return points;
  pen.lineWidth = 7;
  pen.lineCap = "round";
  pen.lineJoin = "round";
  drawings[shape](pen);

  const { data } = pen.getImageData(0, 0, SIZE, SIZE);
  // Running total of the coverage: a draw from it lands on a pixel as often as it is opaque.
  const totals = new Uint32Array(SIZE * SIZE);
  let sum = 0;
  for (let i = 0; i < totals.length; i++) {
    sum += data[i * 4 + 3] ?? 0;
    totals[i] = sum;
  }
  for (let i = 0; i < count; i++) {
    const pixel = firstAbove(totals, Math.random() * sum);
    const x = (pixel % SIZE) + Math.random();
    const y = Math.floor(pixel / SIZE) + Math.random();
    points.set([(x / SIZE) * 2 - 1, 1 - (y / SIZE) * 2, (Math.random() - 0.5) * 0.24], i * 3);
  }
  return points;
}

function firstAbove(totals: Uint32Array, value: number) {
  let low = 0;
  let high = totals.length - 1;
  while (low < high) {
    const middle = (low + high) >> 1;
    if ((totals[middle] ?? 0) > value) high = middle;
    else low = middle + 1;
  }
  return low;
}
